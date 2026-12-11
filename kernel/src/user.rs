//! First ring-3 demonstration and the `int 0x40` system call gate.
//!
//! A tiny position-independent image is copied into a private user page, the
//! kernel switches CR3 to that address space, and `iretq` drops to CPL 3. The
//! program issues `write` and `exit` through the VANTHEOR syscall vector; the exit
//! handler rebuilds a kernel resume frame so the CPU returns to the boot path.

use core::{
    arch::global_asm,
    fmt::Write,
    ptr, slice,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use vantheor_serial::SerialPort;

use crate::arch::{USER_CODE_SELECTOR, trap};
use crate::memory;

const TRAP_FRAME_BYTES: usize = 176;
const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 1;
/// A ring-3 program hands the kernel one complete browser tile.
const SYS_PRESENT_FRAME: u64 = 2;
const STDOUT: u64 = 1;
const MAX_WRITE_BYTES: u64 = 128;
/// Longest program name `exec` accepts, matching the process table.
const MAX_PROGRAM_NAME: usize = 16;
/// Browser tile edge and byte size (8 x 8 BGRA pixels).
const FRAME_EDGE: u64 = 8;
const FRAME_BYTES: u64 = FRAME_EDGE * FRAME_EDGE * 4;

static EXIT_STATUS: AtomicU64 = AtomicU64::new(u64::MAX);
static SYSCALL_LOGGED: AtomicBool = AtomicBool::new(false);
/// Set once a ring-3 program has delivered a frame through [`SYS_PRESENT_FRAME`].
static BROWSER_FRAME_READY: AtomicBool = AtomicBool::new(false);
/// Latest browser frame produced by a ring-3 program, copied in by the kernel.
static mut BROWSER_FRAME: [u8; FRAME_BYTES as usize] = [0; FRAME_BYTES as usize];

#[repr(C, align(16))]
struct FrameStorage([u8; TRAP_FRAME_BYTES]);

// Frames live in .bss: kernel-only, identity mapped, never visible to ring 3.
static mut ENTRY_FRAME: FrameStorage = FrameStorage([0; TRAP_FRAME_BYTES]);
static mut RESUME_FRAME: FrameStorage = FrameStorage([0; TRAP_FRAME_BYTES]);

global_asm!(
    r#"
    // Copied verbatim into the user code page; all references are PC-relative.
    .section .text.vantheor_user_demo,"ax",@progbits
    .balign 16
    .global vantheor_user_demo_start
    vantheor_user_demo_start:
        jmp 1f
    2:  .ascii "VANTHEOR user: hello from ring 3\n"
    3:
    .equ vantheor_user_demo_len, 3b - 2b
    1:  mov eax, 1
        mov edi, 1
        lea rsi, [rip + 2b]
        // Intel-syntax `offset` forces an immediate; a bare symbol would
        // assemble as a memory load from the absolute address `len`.
        mov edx, offset vantheor_user_demo_len
        int 0x40
        mov eax, 0
        xor edi, edi
        int 0x40
    9:  jmp 9b
    .global vantheor_user_demo_end
    vantheor_user_demo_end:
    "#
);

global_asm!(
    r#"
    // Second ring-3 image: paints the same 8x8 browser tile the compositor
    // self-test expects and hands it to the kernel with `present_frame`.
    // Colour words are little-endian BGRA, matching `compose::tile_pixel`.
    .section .text.vantheor_browser_demo,"ax",@progbits
    .balign 16
    .global vantheor_browser_demo_start
    vantheor_browser_demo_start:
        sub rsp, 256                 // 8x8 BGRA frame on the user stack
        xor rcx, rcx                 // pixel index 0..63
    1:  mov r10, rcx
        shr r10, 3                   // y = index / 8
        mov r11, rcx
        and r11, 7                   // x = index % 8
        cmp r10, 2
        jb 2f                        // y < 2: title bar
        je 3f                        // y == 2: divider
        mov eax, 0xffffffff           // page body
        jmp 4f
    2:  mov eax, 0xffd04040           // red control at x = 1
        cmp r11, 1
        je 4f
        mov eax, 0xff40c040           // green control at x = 2
        cmp r11, 2
        je 4f
        mov eax, 0xff182c60           // title-bar background
        jmp 4f
    3:  mov eax, 0xfff5ddd0           // divider row
    4:  mov dword ptr [rsp + rcx*4], eax
        inc rcx
        cmp rcx, 64
        jb 1b
        mov eax, 2                    // SYS_PRESENT_FRAME
        mov rdi, rsp                  // frame pointer inside the user stack
        mov esi, 256                  // frame bytes
        int 0x40
        mov eax, 0                    // SYS_EXIT
        xor edi, edi
        int 0x40
    9:  jmp 9b
    .global vantheor_browser_demo_end
    vantheor_browser_demo_end:
    "#
);

global_asm!(
    r#"
    // Loads a prepared trap frame and returns to CPL 3.
    .section .text.vantheor_user_enter,"ax",@progbits
    .global vantheor_user_enter
    .global vantheor_user_resume
    vantheor_user_enter:
        mov [rip + vantheor_user_kernel_rsp], rsp
        // Preserve the SysV callee-saved registers: iretq below loads the user
        // frame into rbx/rbp/r12-r15, and the exit path must hand the caller's
        // original values back or the kernel compiler's assumptions break.
        mov [rip + vantheor_user_saved_rbx], rbx
        mov [rip + vantheor_user_saved_rbp], rbp
        mov [rip + vantheor_user_saved_r12], r12
        mov [rip + vantheor_user_saved_r13], r13
        mov [rip + vantheor_user_saved_r14], r14
        mov [rip + vantheor_user_saved_r15], r15
        mov rsp, rdi
        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rdi
        pop rsi
        pop rbp
        pop rbx
        pop rdx
        pop rcx
        pop rax
        add rsp, 16
        iretq
    // An exit syscall iretq's here with the saved kernel stack, then restores
    // the callee-saved registers and ret unwinds into `run`.
    vantheor_user_resume:
        mov rbx, [rip + vantheor_user_saved_rbx]
        mov rbp, [rip + vantheor_user_saved_rbp]
        mov r12, [rip + vantheor_user_saved_r12]
        mov r13, [rip + vantheor_user_saved_r13]
        mov r14, [rip + vantheor_user_saved_r14]
        mov r15, [rip + vantheor_user_saved_r15]
        ret

    .section .data.vantheor_user_state,"aw",@progbits
    .balign 8
    .global vantheor_user_kernel_rsp
    vantheor_user_kernel_rsp:
        .quad 0
    vantheor_user_saved_rbx:
        .quad 0
    vantheor_user_saved_rbp:
        .quad 0
    vantheor_user_saved_r12:
        .quad 0
    vantheor_user_saved_r13:
        .quad 0
    vantheor_user_saved_r14:
        .quad 0
    vantheor_user_saved_r15:
        .quad 0
    "#
);

unsafe extern "C" {
    fn vantheor_user_enter(frame: *const trap::TrapFrame);
    static vantheor_user_resume: u8;
    static vantheor_user_demo_start: u8;
    static vantheor_user_demo_end: u8;
    static vantheor_browser_demo_start: u8;
    static vantheor_browser_demo_end: u8;
    static mut vantheor_user_kernel_rsp: u64;
}

/// Runs the ring-3 demonstration and reports its exit status.
pub fn run() -> Result<(), &'static str> {
    // SAFETY: Both symbols bound the contiguous demo blob emitted above.
    let code = unsafe {
        demo_image(
            &raw const vantheor_user_demo_start as *const u8,
            &raw const vantheor_user_demo_end as *const u8,
        )
    };
    let status = enter_user(code)?;

    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR kernel: user exit status={status}");
    Ok(())
}

/// Runs the second ring-3 image, which produces the browser tile the
/// compositor consumes, and reports that the frame arrived through the syscall
/// gate. The image is still a demo program, not the full browser engine.
pub fn run_browser_frame() -> Result<(), &'static str> {
    BROWSER_FRAME_READY.store(false, Ordering::SeqCst);
    // SAFETY: Both symbols bound the contiguous browser-demo blob.
    let code = unsafe {
        demo_image(
            &raw const vantheor_browser_demo_start as *const u8,
            &raw const vantheor_browser_demo_end as *const u8,
        )
    };
    let status = enter_user(code)?;
    if !BROWSER_FRAME_READY.load(Ordering::SeqCst) {
        return Err("browser demo exited without presenting a frame");
    }

    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR user: browser frame produced bytes={} ring3 exit={status}",
        FRAME_BYTES
    );
    Ok(())
}

/// Returns the frame most recently delivered by a ring-3 program.
pub fn browser_frame() -> Option<&'static [u8]> {
    if !BROWSER_FRAME_READY.load(Ordering::SeqCst) {
        return None;
    }
    // SAFETY: The ready flag is only set after the whole array was copied, and
    // only one user program runs at a time on the bootstrap CPU.
    Some(unsafe {
        slice::from_raw_parts(&raw const BROWSER_FRAME as *const u8, FRAME_BYTES as usize)
    })
}

/// Validates and describes a blob inside the kernel image.
unsafe fn demo_image(start: *const u8, end: *const u8) -> &'static [u8] {
    let length = end as usize - start as usize;
    // SAFETY: The caller passes both symbols of one contiguous text blob.
    unsafe { slice::from_raw_parts(start, length) }
}

/// Creates a private address space, drops to CPL 3 for `code`, and returns the
/// program's exit status after the kernel root is restored.
fn enter_user(code: &[u8]) -> Result<u64, &'static str> {
    EXIT_STATUS.store(u64::MAX, Ordering::SeqCst);

    let space = memory::create_user_space(code)?;
    // SAFETY: The new root shares every kernel mapping and adds the user pages.
    unsafe { memory::activate_root(space.root) };

    let entry = &raw mut ENTRY_FRAME as *mut trap::TrapFrame;
    trap::user_entry_frame(entry, space.entry, space.stack_top);
    // SAFETY: ENTRY_FRAME holds a complete ring-3 frame in the active root.
    unsafe { vantheor_user_enter(entry.cast_const()) };

    // Control returns here only after the exit syscall's kernel resume frame.
    // SAFETY: The kernel root was saved before the switch.
    unsafe { memory::activate_root(memory::kernel_root()) };

    let status = EXIT_STATUS.load(Ordering::SeqCst);
    if status == u64::MAX {
        return Err("user program did not exit through the syscall gate");
    }
    Ok(status)
}

/// Dispatches a software interrupt taken through the ring-3 syscall gate.
///
/// Returns the RSP the entry stub resumes from: either the user frame (to
/// continue the program) or a kernel resume frame that returns to boot code.
pub(crate) fn handle_syscall(frame: *mut trap::TrapFrame) -> u64 {
    // SAFETY: The stub passes a live frame built on the user kernel stack.
    let frame = unsafe { &mut *frame };
    if trap::caller_cs(frame) != u64::from(USER_CODE_SELECTOR | 3) {
        fatal("syscall gate reached outside ring 3");
    }

    // Once the process scheduler owns ring 3, every syscall belongs to a
    // process: exit, yield and I/O are handled there instead of the demo path.
    if crate::proc::active() {
        return crate::proc::on_syscall(frame as *mut trap::TrapFrame);
    }

    let (number, first, second, third) = trap::syscall_args(frame);
    match number {
        SYS_WRITE => {
            let written = write_user_range(first, second, third);
            trap::set_syscall_result(frame, written);
            frame as *mut _ as u64
        }
        SYS_PRESENT_FRAME => {
            let length = second;
            let end = first.checked_add(length);
            let in_user_range = first >= memory::USER_BASE
                && length == FRAME_BYTES
                && end.is_some_and(|end| end <= memory::USER_STACK_TOP);
            if !in_user_range {
                trap::set_syscall_result(frame, u64::MAX);
                return frame as *mut _ as u64;
            }
            // SAFETY: The source range was bounded to the mapped user window,
            // and the destination is the kernel-owned frame buffer.
            unsafe {
                ptr::copy_nonoverlapping(
                    first as *const u8,
                    &raw mut BROWSER_FRAME as *mut u8,
                    FRAME_BYTES as usize,
                );
            }
            BROWSER_FRAME_READY.store(true, Ordering::SeqCst);
            trap::set_syscall_result(frame, FRAME_BYTES);
            frame as *mut _ as u64
        }
        SYS_EXIT => {
            EXIT_STATUS.store(first, Ordering::SeqCst);
            resume_frame()
        }
        _ => {
            trap::set_syscall_result(frame, u64::MAX);
            frame as *mut _ as u64
        }
    }
}

fn fatal(message: &str) -> ! {
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR kernel: error: {message}");
    crate::halt();
}

/// Enters ring 3 with a prepared frame and returns when a syscall or timer
/// hands control back to kernel code.
///
/// # Safety
/// `frame` must point at a complete ring-3 trap frame that stays mapped in the
/// address space activated by the caller.
pub(crate) unsafe fn enter_frame(frame: *const trap::TrapFrame) {
    // SAFETY: The caller guarantees a complete frame and the user root.
    unsafe { vantheor_user_enter(frame) };
}

/// Builds the kernel resume frame that unwinds back into the enter caller.
pub(crate) fn resume_frame() -> u64 {
    let resume_rip = &raw const vantheor_user_resume as u64;
    // SAFETY: The value is written once by vantheor_user_enter in ring 0.
    let kernel_rsp = unsafe { ptr::read_volatile(&raw const vantheor_user_kernel_rsp) };
    let resume = &raw mut RESUME_FRAME as *mut trap::TrapFrame;
    trap::kernel_resume_frame(resume, resume_rip, kernel_rsp);
    resume as u64
}

/// Copies a bounded program name out of the caller's address space.
///
/// Used by `exec`, which names the installed file to run in the same process.
/// Only plain file names are accepted: a path cannot escape the `/apps` volume
/// namespace the kernel builds from the bytes.
pub(crate) fn read_program_name(
    address: u64,
    length: u64,
) -> Result<([u8; MAX_PROGRAM_NAME], usize), &'static str> {
    if length == 0 || length > MAX_PROGRAM_NAME as u64 {
        return Err("program name is invalid");
    }
    let end = address
        .checked_add(length)
        .ok_or("program name address overflow")?;
    if address < memory::USER_BASE || end > memory::USER_STACK_TOP {
        return Err("program name is outside the user window");
    }
    // SAFETY: The range was bounded to the mapped user window, which the active
    // user root keeps readable from ring 0.
    let source = unsafe { slice::from_raw_parts(address as *const u8, length as usize) };
    let mut name = [0u8; MAX_PROGRAM_NAME];
    for (index, byte) in source.iter().enumerate() {
        if !(byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-') {
            return Err("program name has unsupported characters");
        }
        name[index] = *byte;
    }
    Ok((name, length as usize))
}

/// Copies a bounded, validated user buffer to the console.
///
/// Returns the byte count, or `u64::MAX` when the request is outside the mapped
/// user window. Shared by the demo syscall path and the process scheduler.
pub(crate) fn write_user_range(descriptor: u64, address: u64, length: u64) -> u64 {
    let end = address.checked_add(length);
    let in_user_range = address >= memory::USER_BASE
        && length != 0
        && length <= MAX_WRITE_BYTES
        && end.is_some_and(|end| end <= memory::USER_STACK_TOP);
    if descriptor != STDOUT || !in_user_range {
        return u64::MAX;
    }
    // SAFETY: The range was bounded to the mapped user window, which the active
    // user root keeps readable from ring 0.
    let bytes = unsafe { slice::from_raw_parts(address as *const u8, length as usize) };
    let mut serial = unsafe { SerialPort::com1() };
    if !SYSCALL_LOGGED.swap(true, Ordering::SeqCst) {
        let _ = writeln!(serial, "VANTHEOR kernel: ring 3 syscall verified cs=0x23");
    }
    match core::str::from_utf8(bytes) {
        Ok(text) => {
            let _ = serial.write_str(text);
        }
        Err(_) => {
            let _ = writeln!(serial, "VANTHEOR kernel: ring 3 wrote non-UTF-8 bytes");
        }
    }
    length
}

/// Validates a user buffer a syscall is about to read or write.
///
/// Every pointer a ring-3 program passes comes through here first, so a bogus
/// address becomes a syscall error instead of a kernel fault.
pub(crate) fn user_range(address: u64, length: u64, limit: usize) -> Result<(), &'static str> {
    let end = address
        .checked_add(length)
        .ok_or("user buffer address overflow")?;
    if address < memory::USER_BASE
        || length == 0
        || length > limit as u64
        || end > memory::USER_STACK_TOP
    {
        return Err("user buffer is outside the mapped window");
    }
    Ok(())
}

/// Copies a validated user range into kernel memory.
///
/// Used by a pipe write, where the process hands the kernel bytes that must
/// survive a scheduling round trip. Rejects anything outside the user window.
pub(crate) fn read_user_buffer(
    address: u64,
    length: u64,
    out: &mut [u8],
) -> Result<usize, &'static str> {
    user_range(address, length, out.len())?;
    // SAFETY: The range was bounded to the mapped user window, which the active
    // user root keeps readable from ring 0.
    let source = unsafe { slice::from_raw_parts(address as *const u8, length as usize) };
    out[..source.len()].copy_from_slice(source);
    Ok(source.len())
}

/// Copies kernel bytes into a validated user range.
///
/// Used by a pipe read that completes after the process was blocked: the kernel
/// runs on that process's page table, so the copy lands in its own memory.
pub(crate) fn write_user_buffer(address: u64, bytes: &[u8]) -> Result<(), &'static str> {
    user_range(address, bytes.len() as u64, bytes.len())?;
    // SAFETY: The range was bounded to the mapped user window, and the caller
    // runs on the page table of the process that owns the buffer.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
    }
    Ok(())
}
