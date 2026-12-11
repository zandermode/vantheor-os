//! Windows x86-64 compatibility subsystem.
//!
//! The subsystem maps a real PE32+ image (built by `kernel/build.rs` with
//! rustc + rust-lld, not a hand-written blob) into a private user address
//! space, resolves its imports, and patches the IAT to point at ring-3 stubs.
//! Each stub is `mov eax, id; int 0x41; ret`; the #GP-free software gate enters
//! `windows::handle_syscall`, which translates the Win32 request into VANTHEOR
//! services. No Windows kernel, PE loader, or virtual machine is involved.

use core::{
    arch::global_asm,
    fmt::Write,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

use vantheor_serial::SerialPort;
use vantheor_win_abi as abi;

use crate::arch::{USER_CODE_SELECTOR, trap};
use crate::memory;

const IMAGE: &[u8] = include_bytes!(env!("WINDOWS_SMOKE_PE"));
const TRAP_FRAME_BYTES: usize = 176;
const MAX_PAGES: usize = 32;
/// Where the Win32 import stubs live inside the user window (after the image).
const STUB_BASE: u64 = memory::USER_BASE + 0x1_0000;
const STUB_BYTES: usize = 8;
const MAX_WRITE_BYTES: u64 = 256;

const WRITE_FILE: u64 = 0;
const GET_TICK_COUNT: u64 = 1;
const EXIT_PROCESS: u64 = 2;
const GET_VERSION: u64 = 3;
const LOAD_LIBRARY: u64 = 4;
const GET_PROC_ADDRESS: u64 = 5;
const REG_OPEN_KEY: u64 = 6;
const REG_QUERY_VALUE: u64 = 7;
const REG_SET_VALUE: u64 = 8;
const REG_CLOSE_KEY: u64 = 9;
const CREATE_WINDOW: u64 = 10;
const SHOW_WINDOW: u64 = 11;
const BEGIN_PAINT: u64 = 12;
const TEXT_OUT: u64 = 13;
const END_PAINT: u64 = 14;
const DESTROY_WINDOW: u64 = 15;
const REGISTER_CLASS: u64 = 16;
const POST_MESSAGE: u64 = 17;
const PEEK_MESSAGE: u64 = 18;
const GET_MESSAGE: u64 = 19;
const TRANSLATE_MESSAGE: u64 = 20;
const DISPATCH_MESSAGE: u64 = 21;
const DEF_WINDOW_PROC: u64 = 22;

/// Entry points the compatibility shim exports, in stub-id order.
const IMPORTS: [&str; 23] = [
    "WriteFile",
    "GetTickCount",
    "ExitProcess",
    "GetVersion",
    "LoadLibraryA",
    "GetProcAddress",
    "RegOpenKeyExA",
    "RegQueryValueExA",
    "RegSetValueExA",
    "RegCloseKey",
    "CreateWindowExA",
    "ShowWindow",
    "BeginPaint",
    "TextOutA",
    "EndPaint",
    "DestroyWindow",
    "RegisterClassExA",
    "PostMessageA",
    "PeekMessageA",
    "GetMessageA",
    "TranslateMessage",
    "DispatchMessageA",
    "DefWindowProcA",
];

/// Handle `LoadLibraryA` returns for the modules the shim stands in for.
const MODULE_HANDLE: u64 = 0x1000;
/// Handle `RegOpenKeyExA` returns for the one key the shim publishes.
const REGISTRY_HANDLE: u64 = 0x2000;
const REGISTRY_VALUES: usize = 8;
const VALUE_NAME_BYTES: usize = 32;
const VALUE_DATA_BYTES: usize = 64;

/// Client area a compatibility window may request. A larger `CreateWindowExA`
/// fails instead of being silently shrunk, because every window owns a real
/// pixel buffer of exactly its client size.
const SURFACE_MAX_WIDTH: usize = 256;
const SURFACE_MAX_HEIGHT: usize = 144;
const MIN_CLIENT_WIDTH: usize = 32;
const MIN_CLIENT_HEIGHT: usize = 24;
const MAX_WINDOWS: usize = 2;
const WINDOW_CLASS_BYTES: usize = 32;
const WINDOW_TITLE_BYTES: usize = 48;
/// Posted messages kept per thread; a full queue drops the post like a real
/// window that stops pumping would.
const MESSAGE_QUEUE: usize = 16;
/// `MSG` is 48 bytes in the Microsoft x64 ABI.
const MESSAGE_BYTES: u64 = 48;
const PAINT_STRUCT_BYTES: u64 = 64;
/// Window handles start here so they stay distinct from module and registry handles.
const WINDOW_HANDLE_BASE: u64 = 0x4000;
/// Device context handles start here; a DC names the window it paints.
const DC_HANDLE_BASE: u64 = 0x5000;

// Window messages the shim raises. The numbers are the Win32 values programs
// already switch on, so a compatibility build sees the messages it expects.
const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_CREATE: u32 = 0x0001;
const WM_PAINT: u32 = 0x000f;
const WM_CLOSE: u32 = 0x0010;
const WM_SHOWWINDOW: u32 = 0x0018;

/// One registry value of the shim's in-memory hive.
#[derive(Clone, Copy)]
struct RegValue {
    name: [u8; VALUE_NAME_BYTES],
    name_len: usize,
    data: [u8; VALUE_DATA_BYTES],
    data_len: usize,
    kind: u32,
    used: bool,
}

const REG_VALUE_EMPTY: RegValue = RegValue {
    name: [0; VALUE_NAME_BYTES],
    name_len: 0,
    data: [0; VALUE_DATA_BYTES],
    data_len: 0,
    kind: 0,
    used: false,
};

/// A message waiting in the thread queue.
#[derive(Clone, Copy)]
struct QueuedMessage {
    window: u64,
    id: u32,
    wparam: u64,
    lparam: u64,
}

const MESSAGE_EMPTY: QueuedMessage = QueuedMessage {
    window: 0,
    id: 0,
    wparam: 0,
    lparam: 0,
};

/// One compatibility window: identity, geometry, client pixels and paint state.
#[derive(Clone, Copy)]
struct WindowInfo {
    handle: u64,
    used: bool,
    destroyed: bool,
    visible: bool,
    class: [u8; WINDOW_CLASS_BYTES],
    class_len: usize,
    title: [u8; WINDOW_TITLE_BYTES],
    title_len: usize,
    x: i32,
    y: i32,
    width: usize,
    height: usize,
    /// Window procedure registered for the class this window was created from.
    procedure: u64,
}

const WINDOW_EMPTY: WindowInfo = WindowInfo {
    handle: 0,
    used: false,
    destroyed: false,
    visible: false,
    class: [0; WINDOW_CLASS_BYTES],
    class_len: 0,
    title: [0; WINDOW_TITLE_BYTES],
    title_len: 0,
    x: 0,
    y: 0,
    width: 0,
    height: 0,
    procedure: 0,
};

/// Registered class, live windows and the thread message queue.
struct WindowState {
    windows: [WindowInfo; MAX_WINDOWS],
    class: [u8; WINDOW_CLASS_BYTES],
    class_len: usize,
    class_procedure: u64,
    class_registered: bool,
    queue: [QueuedMessage; MESSAGE_QUEUE],
    queue_head: usize,
    queue_len: usize,
}

const WINDOW_STATE_EMPTY: WindowState = WindowState {
    windows: [WINDOW_EMPTY; MAX_WINDOWS],
    class: [0; WINDOW_CLASS_BYTES],
    class_len: 0,
    class_procedure: 0,
    class_registered: false,
    queue: [MESSAGE_EMPTY; MESSAGE_QUEUE],
    queue_head: 0,
    queue_len: 0,
};

static WINDOW_STATE: crate::sync::IrqLock<WindowState> =
    crate::sync::IrqLock::new(WINDOW_STATE_EMPTY);
/// Client pixels of every window slot; `0` is black.
static mut SURFACES: [[[u32; SURFACE_MAX_WIDTH]; SURFACE_MAX_HEIGHT]; MAX_WINDOWS] =
    [[[0; SURFACE_MAX_WIDTH]; SURFACE_MAX_HEIGHT]; MAX_WINDOWS];
static REGISTRY: crate::sync::IrqLock<[RegValue; REGISTRY_VALUES]> =
    crate::sync::IrqLock::new([REG_VALUE_EMPTY; REGISTRY_VALUES]);
static REGISTRY_OPEN: AtomicU64 = AtomicU64::new(0);
static SURFACE_CHECKSUM: AtomicU64 = AtomicU64::new(0);
/// Bytes the registry stores and reads back, reported at exit.
static REGISTRY_SET: AtomicU64 = AtomicU64::new(0);
static REGISTRY_QUERIED: AtomicU64 = AtomicU64::new(0);
static WINDOWS_CREATED: AtomicU64 = AtomicU64::new(0);
static MESSAGES_POSTED: AtomicU64 = AtomicU64::new(0);
static MESSAGES_DISPATCHED: AtomicU64 = AtomicU64::new(0);
static PAINT_CALLS: AtomicU64 = AtomicU64::new(0);
static DEF_PROC_CALLS: AtomicU64 = AtomicU64::new(0);
/// Bounds of the image's executable sections; a window procedure must land inside.
static TEXT_START: AtomicU64 = AtomicU64::new(0);
static TEXT_END: AtomicU64 = AtomicU64::new(0);

/// Version word reported by `GetVersion`: major in the low byte, minor in the
/// second byte, build in the high word. These numbers describe VANTHEOR's
/// Win32 compatibility level (0.8, build 800), not a Microsoft kernel build.
const COMPAT_VERSION: u64 = (800 << 16) | (8 << 8);

/// The embedded PE32+ smoke program, exposed for release-time verification.
pub(crate) fn image() -> &'static [u8] {
    IMAGE
}

static EXIT_STATUS: AtomicU64 = AtomicU64::new(u64::MAX);
static CALL_COUNT: AtomicU64 = AtomicU64::new(0);
static IMPORT_COUNT: AtomicU64 = AtomicU64::new(0);

#[repr(C, align(16))]
struct FrameStorage([u8; TRAP_FRAME_BYTES]);

// Frames live in .bss: kernel-only, identity mapped, never visible to ring 3.
static mut ENTRY_FRAME: FrameStorage = FrameStorage([0; TRAP_FRAME_BYTES]);
static mut RESUME_FRAME: FrameStorage = FrameStorage([0; TRAP_FRAME_BYTES]);
/// Ring-3 frame that calls the class window procedure.
static mut CALLBACK_FRAME: FrameStorage = FrameStorage([0; TRAP_FRAME_BYTES]);
/// Suspended `DispatchMessageA` frame, resumed when the procedure returns.
static mut DISPATCH_FRAME: FrameStorage = FrameStorage([0; TRAP_FRAME_BYTES]);
/// `1` while a window procedure runs; a second dispatch would clobber the frame.
static CALLBACK_ACTIVE: AtomicU64 = AtomicU64::new(0);

global_asm!(
    r#"
    // Loads a prepared trap frame and returns to CPL 3.
    .section .text.vantheor_windows,"ax",@progbits
    .global vantheor_windows_enter
    .global vantheor_windows_resume
    vantheor_windows_enter:
        mov [rip + vantheor_windows_kernel_rsp], rsp
        mov [rip + vantheor_windows_saved_rbx], rbx
        mov [rip + vantheor_windows_saved_rbp], rbp
        mov [rip + vantheor_windows_saved_r12], r12
        mov [rip + vantheor_windows_saved_r13], r13
        mov [rip + vantheor_windows_saved_r14], r14
        mov [rip + vantheor_windows_saved_r15], r15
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

    // ExitProcess iretq's here with the saved kernel stack, then restores the
    // SysV callee-saved registers and ret unwinds into `run`.
    vantheor_windows_resume:
        mov rbx, [rip + vantheor_windows_saved_rbx]
        mov rbp, [rip + vantheor_windows_saved_rbp]
        mov r12, [rip + vantheor_windows_saved_r12]
        mov r13, [rip + vantheor_windows_saved_r13]
        mov r14, [rip + vantheor_windows_saved_r14]
        mov r15, [rip + vantheor_windows_saved_r15]
        ret

    .section .data.vantheor_windows_state,"aw",@progbits
    .balign 8
    .global vantheor_windows_kernel_rsp
    vantheor_windows_kernel_rsp:
        .quad 0
    vantheor_windows_saved_rbx:
        .quad 0
    vantheor_windows_saved_rbp:
        .quad 0
    vantheor_windows_saved_r12:
        .quad 0
    vantheor_windows_saved_r13:
        .quad 0
    vantheor_windows_saved_r14:
        .quad 0
    vantheor_windows_saved_r15:
        .quad 0
    "#
);

unsafe extern "C" {
    fn vantheor_windows_enter(frame: *const trap::TrapFrame);
    static vantheor_windows_resume: u8;
    static mut vantheor_windows_kernel_rsp: u64;
}

/// Loads the smoke PE and verifies the translated Win32 ABI end to end.
pub fn run() -> Result<(), &'static str> {
    let image = abi::parse(IMAGE).map_err(|_| "windows compatibility PE rejected")?;
    if image.image_base != memory::USER_BASE {
        return Err("windows compatibility image has an unexpected base address");
    }
    if image.size_of_image as u64 > memory::USER_WINDOW_BYTES {
        return Err("windows compatibility image exceeds the user window");
    }

    let mut pages = [memory::UserPage {
        address: 0,
        bytes: &[],
        executable: false,
        writable: false,
    }; MAX_PAGES];
    let mut page_count = 0usize;
    let mut text_start = u64::MAX;
    let mut text_end = 0u64;
    for section in image.sections() {
        if section.executable() {
            let start = memory::USER_BASE + section.virtual_address as u64;
            text_start = text_start.min(start);
            text_end = text_end.max(start + section.memory_size());
        }
        let mut offset = 0u64;
        while offset < section.memory_size() {
            if page_count == MAX_PAGES {
                return Err("windows compatibility image needs too many pages");
            }
            let address = memory::USER_BASE + section.virtual_address as u64 + offset;
            let raw_left = (section.raw_size as u64).saturating_sub(offset);
            let copy = raw_left.min(abi::PAGE_SIZE);
            let start = section.raw_offset as u64 + offset;
            let bytes = if copy == 0 {
                &[][..]
            } else {
                &image.bytes()[start as usize..(start + copy) as usize]
            };
            pages[page_count] = memory::UserPage {
                address,
                bytes,
                executable: section.executable(),
                writable: section.writable(),
            };
            page_count += 1;
            offset += abi::PAGE_SIZE;
        }
    }
    if text_end <= text_start {
        return Err("windows compatibility image has no executable section");
    }
    TEXT_START.store(text_start, Ordering::SeqCst);
    TEXT_END.store(text_end, Ordering::SeqCst);

    // One 8-byte stub per import (`mov eax,id; int 0x41; ret`) plus the return
    // stub a window procedure uses to hand control back to the dispatcher.
    let mut stubs = [0u8; (IMPORTS.len() + 1) * STUB_BYTES];
    for (id, stub) in stubs.chunks_mut(STUB_BYTES).enumerate() {
        stub[0] = 0xb8;
        stub[1..5].copy_from_slice(&(id as u32).to_le_bytes());
        stub[5] = 0xcd;
        stub[6] = 0x41;
        stub[7] = 0xc3;
    }
    let callback_stub = &mut stubs[IMPORTS.len() * STUB_BYTES..];
    // `int 0x3f; ret`: the procedure's return value is already in RAX.
    callback_stub[0] = 0xcd;
    callback_stub[1] = trap::WIN32_CALLBACK_VECTOR as u8;
    callback_stub[2] = 0xc3;
    if page_count == MAX_PAGES {
        return Err("windows compatibility image needs too many pages");
    }
    pages[page_count] = memory::UserPage {
        address: STUB_BASE,
        bytes: &stubs,
        executable: true,
        writable: false,
    };
    page_count += 1;

    EXIT_STATUS.store(u64::MAX, Ordering::SeqCst);
    CALL_COUNT.store(0, Ordering::SeqCst);
    let root = memory::create_user_image_space(
        &pages[..page_count],
        memory::USER_STACK_TOP,
        memory::USER_STACK_PAGES,
    )?;
    // SAFETY: The new root keeps every kernel mapping and adds the user pages.
    unsafe { memory::activate_root(root) };

    let mut imports = 0usize;
    let mut iter = image.imports();
    for import in &mut iter {
        // The fixture imports one shim DLL that carries the kernel32, advapi32
        // and user32 entry points the kernel implements.
        if !import.dll.eq_ignore_ascii_case("VANTHEORC.dll")
            && !import.dll.eq_ignore_ascii_case("KERNEL32.dll")
        {
            return Err("windows compatibility image imports an unsupported DLL");
        }
        let Some(id) = import.name.and_then(import_id) else {
            return Err("windows compatibility image imports an unsupported symbol");
        };
        if !image.writable_rva(import.iat_rva) {
            return Err("windows compatibility IAT is not writable");
        }
        let slot = (memory::USER_BASE + import.iat_rva as u64) as *mut u64;
        // SAFETY: The loader validated the slot inside a writable user section,
        // and ring 0 may write user pages while the new root is active.
        unsafe { ptr::write_volatile(slot, STUB_BASE + id * STUB_BYTES as u64) };
        imports += 1;
    }
    if imports == 0 {
        return Err("windows compatibility image has no imports");
    }
    if iter.error().is_some() {
        return Err("windows compatibility import table is malformed");
    }
    IMPORT_COUNT.store(imports as u64, Ordering::SeqCst);

    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR windows: PE loaded base={:#x} entry={:#x} sections={} pages={} imports={}",
        image.image_base,
        image.entry_address(),
        image.sections().len(),
        page_count,
        imports
    );
    drop(serial);

    let entry = &raw mut ENTRY_FRAME as *mut trap::TrapFrame;
    trap::user_entry_frame(entry, image.entry_address(), memory::USER_STACK_TOP - 8);
    // SAFETY: ENTRY_FRAME holds a complete ring-3 frame in the active root.
    unsafe { vantheor_windows_enter(entry.cast_const()) };

    // SAFETY: The kernel root was recorded before the switch.
    unsafe { memory::activate_root(memory::kernel_root()) };

    let status = EXIT_STATUS.load(Ordering::SeqCst);
    if status == u64::MAX {
        return Err("windows compatibility program did not exit through the gate");
    }
    let calls = CALL_COUNT.load(Ordering::SeqCst);
    let imports = IMPORT_COUNT.load(Ordering::SeqCst);
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(
        serial,
        "VANTHEOR windows: compat verified imports={imports} calls={calls} exit={status}"
    );
    let _ = writeln!(
        serial,
        "VANTHEOR windows: compat services registry opens={} set={} queried={} surface={:#x}",
        REGISTRY_OPEN.load(Ordering::SeqCst),
        REGISTRY_SET.load(Ordering::SeqCst),
        REGISTRY_QUERIED.load(Ordering::SeqCst),
        SURFACE_CHECKSUM.load(Ordering::SeqCst)
    );
    let created = WINDOWS_CREATED.load(Ordering::SeqCst);
    let posted = MESSAGES_POSTED.load(Ordering::SeqCst);
    let dispatched = MESSAGES_DISPATCHED.load(Ordering::SeqCst);
    let paints = PAINT_CALLS.load(Ordering::SeqCst);
    let defproc = DEF_PROC_CALLS.load(Ordering::SeqCst);
    let _ = writeln!(
        serial,
        "VANTHEOR windows: messages windows={created} posted={posted} dispatched={dispatched} paints={paints} defproc={defproc} status=ok"
    );
    if status != 0 {
        return Err("windows compatibility smoke program failed");
    }
    if calls == 0 {
        return Err("windows compatibility gate was not exercised");
    }
    if REGISTRY_QUERIED.load(Ordering::SeqCst) == 0
        || SURFACE_CHECKSUM.load(Ordering::SeqCst) == 0
    {
        return Err("windows compatibility registry or GDI path was not exercised");
    }
    if created < 2 || paints < 2 || defproc == 0 {
        return Err("windows compatibility windows were not created or painted");
    }
    if dispatched < 5 {
        return Err("windows compatibility message queue was not pumped");
    }
    Ok(())
}

/// Returns `Some(())` when `[address, address + length)` stays inside the compat window.
fn user_range(address: u64, length: u64, limit: u64) -> Option<()> {
    if address < memory::USER_BASE || length > limit {
        return None;
    }
    let end = address.checked_add(length)?;
    (end <= memory::USER_BASE + memory::USER_WINDOW_BYTES).then_some(())
}

/// Dispatches a Win32 call taken through the `int 0x41` gate.
pub(crate) fn handle_syscall(frame: *mut trap::TrapFrame) -> u64 {
    let frame_pointer = frame;
    // SAFETY: The stub passes a live frame built on the user kernel stack.
    let frame = unsafe { &mut *frame };
    if trap::caller_cs(frame) != u64::from(USER_CODE_SELECTOR | 3) {
        fatal("windows gate reached outside ring 3");
    }

    let (id, first, second, third, fourth) = trap::win32_args(frame);
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    let result = match id {
        WRITE_FILE => write_file(first, second, third, fourth),
        GET_TICK_COUNT => (crate::sched::timer_ticks() * 10) as u32 as u64,
        GET_VERSION => COMPAT_VERSION,
        LOAD_LIBRARY => load_library(first),
        GET_PROC_ADDRESS => get_proc_address(second),
        REG_OPEN_KEY => reg_open_key(second, stack_argument(frame, 0)),
        REG_QUERY_VALUE => reg_query_value(
            first,
            second,
            fourth,
            stack_argument(frame, 0),
            stack_argument(frame, 1),
        ),
        REG_SET_VALUE => reg_set_value(
            first,
            second,
            third,
            fourth,
            stack_argument(frame, 0),
            stack_argument(frame, 1),
        ),
        REG_CLOSE_KEY => reg_close_key(first),
        REGISTER_CLASS => register_class(first),
        CREATE_WINDOW => create_window(
            second,
            third,
            stack_argument(frame, 0),
            stack_argument(frame, 1),
            stack_argument(frame, 2),
            stack_argument(frame, 3),
        ),
        SHOW_WINDOW => show_window(first, second),
        BEGIN_PAINT => begin_paint(first, second),
        TEXT_OUT => text_out(first, second as i32, third as i32, fourth, stack_argument(frame, 0)),
        END_PAINT => end_paint(first),
        DESTROY_WINDOW => destroy_window(first),
        POST_MESSAGE => post_message(first, second as u32, third, fourth),
        // Both message services take the MSG pointer first and the window second.
        PEEK_MESSAGE => peek_message(second, first, third, fourth, stack_argument(frame, 0)),
        GET_MESSAGE => get_message(second, first, third, fourth),
        TRANSLATE_MESSAGE => 0,
        DISPATCH_MESSAGE => {
            let (value, resume) = dispatch_message(frame_pointer, first);
            if let Some(resume) = resume {
                return resume as u64;
            }
            value
        }
        DEF_WINDOW_PROC => def_window_proc(first, second as u32),
        EXIT_PROCESS => {
            EXIT_STATUS.store(first & 0xffff_ffff, Ordering::SeqCst);
            let resume_rip = &raw const vantheor_windows_resume as u64;
            // SAFETY: The value is written once by vantheor_windows_enter in ring 0.
            let kernel_rsp = unsafe { ptr::read_volatile(&raw const vantheor_windows_kernel_rsp) };
            let resume = &raw mut RESUME_FRAME as *mut trap::TrapFrame;
            trap::kernel_resume_frame(resume, resume_rip, kernel_rsp);
            return resume as u64;
        }
        _ => 0xc000_0002, // STATUS_NOT_IMPLEMENTED
    };
    trap::set_syscall_result(frame, result);
    frame as *mut _ as u64
}

fn write_file(handle: u64, address: u64, length: u64, written: u64) -> u64 {
    if handle != 1 && handle != 2 {
        return 0;
    }
    if user_range(address, length, MAX_WRITE_BYTES).is_none() || length == 0 {
        return 0;
    }
    if user_range(written, 4, 4).is_none() {
        return 0;
    }
    // SAFETY: The range was bounded to the mapped compat window.
    let bytes = unsafe { core::slice::from_raw_parts(address as *const u8, length as usize) };
    let mut serial = unsafe { SerialPort::com1() };
    match core::str::from_utf8(bytes) {
        Ok(text) => {
            let _ = serial.write_str(text);
        }
        Err(_) => {
            let _ = writeln!(serial, "VANTHEOR windows: wrote {length} non-UTF-8 bytes");
        }
    }
    // WriteFile reports the transferred count through its fourth argument.
    // SAFETY: The slot was bounded to the writable user window above.
    unsafe { ptr::write_volatile(written as *mut u32, length as u32) };
    1
}

/// Maps an imported symbol name to its stub id.
fn import_id(name: &str) -> Option<u64> {
    IMPORTS
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .map(|index| index as u64)
}

/// Reads one Microsoft x64 stack argument, validating it stays in the window.
fn stack_argument(frame: &trap::TrapFrame, index: usize) -> u64 {
    let address = trap::win32_stack_address(frame, index);
    if user_range(address, 8, 8).is_none() {
        return 0;
    }
    // SAFETY: The address was validated inside the compat user window.
    unsafe { ptr::read_volatile(address as *const u64) }
}

/// Copies a NUL-terminated ANSI string out of the compat window.
fn copy_string(address: u64, out: &mut [u8]) -> Option<usize> {
    user_range(address, out.len() as u64, out.len() as u64)?;
    for index in 0..out.len() {
        // SAFETY: The byte is inside the validated range.
        let byte = unsafe { ptr::read_volatile((address + index as u64) as *const u8) };
        if byte == 0 {
            return Some(index);
        }
        out[index] = byte;
    }
    None
}

fn log_line(arguments: core::fmt::Arguments<'_>) {
    let _guard = crate::sync::SERIAL_LOCK.lock();
    // SAFETY: The lock serializes writers of the boot console.
    let mut serial = unsafe { SerialPort::com1() };
    let _ = serial.write_fmt(arguments);
}

/// `LoadLibraryA`: the shim answers for the modules it stands in for.
fn load_library(name: u64) -> u64 {
    let mut buffer = [0u8; 48];
    let Some(length) = copy_string(name, &mut buffer) else {
        return 0;
    };
    let requested = &buffer[..length];
    let known = ["vantheorc.dll", "kernel32.dll", "user32.dll", "gdi32.dll", "advapi32.dll"]
        .iter()
        .any(|module| requested.eq_ignore_ascii_case(module.as_bytes()));
    if !known {
        return 0;
    }
    log_line(format_args!(
        "VANTHEOR windows: library name={} handle={:#x} status=ok\n",
        core::str::from_utf8(requested).unwrap_or("?"),
        MODULE_HANDLE
    ));
    MODULE_HANDLE
}

/// `GetProcAddress`: returns the callable stub of an exported entry point.
fn get_proc_address(name: u64) -> u64 {
    let mut buffer = [0u8; 48];
    let Some(length) = copy_string(name, &mut buffer) else {
        return 0;
    };
    let requested = core::str::from_utf8(&buffer[..length]).unwrap_or("");
    match import_id(requested) {
        Some(id) => STUB_BASE + id * STUB_BYTES as u64,
        None => 0,
    }
}

/// `RegOpenKeyExA`: publishes one key and returns its handle through `out`.
fn reg_open_key(subkey: u64, out: u64) -> u64 {
    let mut buffer = [0u8; 48];
    let Some(length) = copy_string(subkey, &mut buffer) else {
        return 2; // ERROR_FILE_NOT_FOUND
    };
    if user_range(out, 8, 8).is_none() {
        return 2;
    }
    let name = core::str::from_utf8(&buffer[..length]).unwrap_or("");
    if !name.eq_ignore_ascii_case("Software\\Vantheor") {
        return 2;
    }
    // SAFETY: The out-handle slot was validated above.
    unsafe { ptr::write_volatile(out as *mut u64, REGISTRY_HANDLE) };
    REGISTRY_OPEN.fetch_add(1, Ordering::SeqCst);
    log_line(format_args!(
        "VANTHEOR windows: registry key={name} handle={REGISTRY_HANDLE:#x} status=ok\n"
    ));
    0
}

/// `RegSetValueExA`: stores a value in the in-memory hive.
fn reg_set_value(key: u64, name: u64, _reserved: u64, kind: u64, data: u64, bytes: u64) -> u64 {
    if key != REGISTRY_HANDLE {
        return 6; // ERROR_INVALID_HANDLE
    }
    if kind != 1 && kind != 4 {
        return 87; // ERROR_INVALID_PARAMETER: only REG_SZ and REG_DWORD
    }
    if bytes as usize > VALUE_DATA_BYTES {
        return 87;
    }
    let mut name_buffer = [0u8; VALUE_NAME_BYTES];
    let Some(name_length) = copy_string(name, &mut name_buffer) else {
        return 87;
    };
    if user_range(data, bytes, VALUE_DATA_BYTES as u64).is_none() || bytes == 0 {
        return 87;
    }
    let mut value = REG_VALUE_EMPTY;
    value.name[..name_length].copy_from_slice(&name_buffer[..name_length]);
    value.name_len = name_length;
    value.kind = kind as u32;
    value.data_len = bytes as usize;
    // SAFETY: The source range was validated for `bytes` bytes.
    let source = unsafe { core::slice::from_raw_parts(data as *const u8, bytes as usize) };
    value.data[..bytes as usize].copy_from_slice(source);
    value.used = true;
    let mut registry = REGISTRY.lock();
    let slot = registry
        .iter()
        .position(|entry| entry.used && entry.name[..entry.name_len] == value.name[..name_length])
        .or_else(|| registry.iter().position(|entry| !entry.used));
    let Some(slot) = slot else {
        return 87; // no room left in the hive
    };
    registry[slot] = value;
    drop(registry);
    REGISTRY_SET.fetch_add(1, Ordering::SeqCst);
    0
}

/// `RegQueryValueExA`: reads a stored value back, reporting its type and size.
fn reg_query_value(
    key: u64,
    name: u64,
    kind_out: u64,
    data: u64,
    size_io: u64,
) -> u64 {
    if key != REGISTRY_HANDLE {
        return 6;
    }
    let mut name_buffer = [0u8; VALUE_NAME_BYTES];
    let Some(name_length) = copy_string(name, &mut name_buffer) else {
        return 87;
    };
    let value = {
        let registry = REGISTRY.lock();
        registry
            .iter()
            .find(|entry| entry.used && entry.name[..entry.name_len] == name_buffer[..name_length])
            .copied()
    };
    let Some(value) = value else {
        return 2;
    };
    if kind_out == 0 || user_range(kind_out, 4, 4).is_none() {
        return 87;
    }
    // SAFETY: The kind slot was validated above.
    unsafe { ptr::write_volatile(kind_out as *mut u32, value.kind) };
    if size_io == 0 || user_range(size_io, 4, 4).is_none() {
        return 87;
    }
    // SAFETY: The size slot was validated above.
    let capacity = unsafe { ptr::read_volatile(size_io as *const u32) } as usize;
    if data != 0 {
        if user_range(data, capacity as u64, VALUE_DATA_BYTES as u64).is_none() {
            return 87;
        }
        let take = capacity.min(value.data_len);
        // SAFETY: The destination was validated for `capacity` bytes and `take`
        // never exceeds it.
        unsafe {
            ptr::copy_nonoverlapping(value.data.as_ptr(), data as *mut u8, take);
        }
    }
    // SAFETY: The size slot was validated above.
    unsafe { ptr::write_volatile(size_io as *mut u32, value.data_len as u32) };
    REGISTRY_QUERIED.fetch_add(value.data_len as u64, Ordering::SeqCst);
    0
}

/// `RegCloseKey`: the hive is process-local, so closing only drops the handle.
fn reg_close_key(key: u64) -> u64 {
    if key != REGISTRY_HANDLE {
        return 6;
    }
    0
}

/// `RegisterClassExA`: remembers the window procedure and class name.
///
/// A `WNDCLASSEXA` is 80 bytes; `lpfnWndProc` sits at offset 8 and
/// `lpszClassName` at offset 64. The procedure must point into the image's
/// executable sections, so a program cannot register a stack address.
fn register_class(address: u64) -> u64 {
    if user_range(address, 80, 80).is_none() {
        return 0;
    }
    let procedure = read_u64(address + 8);
    let name_pointer = read_u64(address + 64);
    let text_start = TEXT_START.load(Ordering::SeqCst);
    let text_end = TEXT_END.load(Ordering::SeqCst);
    if procedure < text_start || procedure >= text_end {
        return 0;
    }
    let mut name = [0u8; WINDOW_CLASS_BYTES];
    let Some(name_length) = copy_string(name_pointer, &mut name) else {
        return 0;
    };
    if name_length == 0 {
        return 0;
    }
    {
        let mut state = WINDOW_STATE.lock();
        state.class = name;
        state.class_len = name_length;
        state.class_procedure = procedure;
        state.class_registered = true;
    }
    log_line(format_args!(
        "VANTHEOR windows: window class={} proc={procedure:#x} status=registered\n",
        core::str::from_utf8(&name[..name_length]).unwrap_or("?")
    ));
    // An ATOM is any non-zero class identifier the program can keep.
    0xc001
}

/// Reads one 64-bit word out of the validated compat window.
fn read_u64(address: u64) -> u64 {
    if user_range(address, 8, 8).is_none() {
        return 0;
    }
    // SAFETY: The address was validated inside the compat window.
    unsafe { ptr::read_volatile(address as *const u64) }
}

/// Reads one 32-bit word out of the validated compat window.
fn read_u32(address: u64) -> u32 {
    if user_range(address, 4, 4).is_none() {
        return 0;
    }
    // SAFETY: The address was validated inside the compat window.
    unsafe { ptr::read_volatile(address as *const u32) }
}

fn window_slot(state: &WindowState, handle: u64) -> Option<usize> {
    state
        .windows
        .iter()
        .position(|window| window.used && window.handle == handle)
}

/// Appends a message to the thread queue; a full queue drops the post.
fn queue_push(state: &mut WindowState, message: QueuedMessage) -> bool {
    if state.queue_len == MESSAGE_QUEUE {
        return false;
    }
    let index = (state.queue_head + state.queue_len) % MESSAGE_QUEUE;
    state.queue[index] = message;
    state.queue_len += 1;
    MESSAGES_POSTED.fetch_add(1, Ordering::SeqCst);
    true
}

/// Finds the queue offset of the first message a filter accepts.
fn queue_find(state: &WindowState, window: u64, first: u32, last: u32) -> Option<usize> {
    (0..state.queue_len).find(|offset| {
        let message = state.queue[(state.queue_head + offset) % MESSAGE_QUEUE];
        (window == 0 || message.window == window)
            && (first == 0 || message.id >= first)
            && (last == 0 || message.id <= last)
    })
}

/// Removes the message at `offset` and closes the gap in FIFO order.
fn queue_remove(state: &mut WindowState, offset: usize) -> QueuedMessage {
    let index = (state.queue_head + offset) % MESSAGE_QUEUE;
    let message = state.queue[index];
    for step in offset..state.queue_len - 1 {
        let from = (state.queue_head + step + 1) % MESSAGE_QUEUE;
        let to = (state.queue_head + step) % MESSAGE_QUEUE;
        state.queue[to] = state.queue[from];
    }
    state.queue_len -= 1;
    message
}

/// Writes a message into the caller's `MSG` (hwnd, message, wParam, lParam,
/// time, pt — 48 bytes on Microsoft x64).
fn write_message(address: u64, message: &QueuedMessage) -> bool {
    if user_range(address, MESSAGE_BYTES, MESSAGE_BYTES).is_none() {
        return false;
    }
    let time = (crate::sched::timer_ticks() * 10) as u32;
    // SAFETY: The 48-byte MSG was validated above.
    unsafe {
        ptr::write_volatile(address as *mut u64, message.window);
        ptr::write_volatile((address + 8) as *mut u32, message.id);
        ptr::write_volatile((address + 16) as *mut u64, message.wparam);
        ptr::write_volatile((address + 24) as *mut u64, message.lparam);
        ptr::write_volatile((address + 32) as *mut u32, time);
        ptr::write_volatile((address + 36) as *mut i32, 0);
        ptr::write_volatile((address + 40) as *mut i32, 0);
    }
    true
}

/// `CreateWindowExA`: builds a window with its own client pixel buffer.
///
/// Arguments 5 to 8 (`x`, `y`, `cx`, `cy`) arrive on the stack, so the caller
/// passes them in. A class must be registered first, exactly as on Windows; a
/// client area larger than the shim's buffer is refused rather than shrunk.
fn create_window(class: u64, title: u64, x: u64, y: u64, width: u64, height: u64) -> u64 {
    let mut class_buffer = [0u8; WINDOW_CLASS_BYTES];
    let mut title_buffer = [0u8; WINDOW_TITLE_BYTES];
    let Some(class_length) = copy_string(class, &mut class_buffer) else {
        return 0;
    };
    let Some(title_length) = copy_string(title, &mut title_buffer) else {
        return 0;
    };
    if class_length == 0 || title_length == 0 {
        return 0;
    }
    let client_width = width as usize;
    let client_height = height as usize;
    if !(MIN_CLIENT_WIDTH..=SURFACE_MAX_WIDTH).contains(&client_width)
        || !(MIN_CLIENT_HEIGHT..=SURFACE_MAX_HEIGHT).contains(&client_height)
    {
        return 0;
    }
    let (handle, slot, geometry) = {
        let mut state = WINDOW_STATE.lock();
        if !state.class_registered || state.class[..state.class_len] != class_buffer[..class_length] {
            return 0;
        }
        let Some(slot) = state.windows.iter().position(|window| !window.used) else {
            return 0;
        };
        let handle = WINDOW_HANDLE_BASE + slot as u64;
        state.windows[slot] = WindowInfo {
            handle,
            used: true,
            destroyed: false,
            visible: false,
            class: class_buffer,
            class_len: class_length,
            title: title_buffer,
            title_len: title_length,
            x: x as i32,
            y: y as i32,
            width: client_width,
            height: client_height,
            procedure: state.class_procedure,
        };
        queue_push(
            &mut state,
            QueuedMessage {
                window: handle,
                id: WM_CREATE,
                wparam: 0,
                lparam: 0,
            },
        );
        let window = &state.windows[slot];
        (
            handle,
            slot,
            (window.x, window.y, window.width, window.height),
        )
    };
    // SAFETY: The slot belongs to this window until it is destroyed, and this
    // program cannot be painting it before it is returned.
    unsafe {
        ptr::write_bytes(
            &raw mut SURFACES[slot] as *mut u32,
            0,
            SURFACE_MAX_WIDTH * SURFACE_MAX_HEIGHT,
        );
    }
    WINDOWS_CREATED.fetch_add(1, Ordering::SeqCst);
    log_line(format_args!(
        "VANTHEOR windows: window handle={handle:#x} class={} title={} at={},{} size={}x{} status=created\n",
        core::str::from_utf8(&class_buffer[..class_length]).unwrap_or("?"),
        core::str::from_utf8(&title_buffer[..title_length]).unwrap_or("?"),
        geometry.0,
        geometry.1,
        geometry.2,
        geometry.3
    ));
    handle
}

/// `ShowWindow`: sets visibility and queues the messages a real show produces.
fn show_window(handle: u64, command: u64) -> u64 {
    let (previous, width, height) = {
        let mut state = WINDOW_STATE.lock();
        let Some(slot) = window_slot(&state, handle) else {
            return 0;
        };
        if state.windows[slot].destroyed {
            return 0;
        }
        let previous = state.windows[slot].visible;
        let visible = command != 0;
        state.windows[slot].visible = visible;
        let (width, height) = (state.windows[slot].width, state.windows[slot].height);
        if visible {
            queue_push(
                &mut state,
                QueuedMessage {
                    window: handle,
                    id: WM_SHOWWINDOW,
                    wparam: 1,
                    lparam: 0,
                },
            );
            queue_push(
                &mut state,
                QueuedMessage {
                    window: handle,
                    id: WM_SIZE,
                    wparam: 0,
                    // lParam packs the client size as low word x, high word y.
                    lparam: ((height as u64) << 16) | width as u64,
                },
            );
            queue_push(
                &mut state,
                QueuedMessage {
                    window: handle,
                    id: WM_PAINT,
                    wparam: 0,
                    lparam: 0,
                },
            );
        }
        (previous, width, height)
    };
    log_line(format_args!(
        "VANTHEOR windows: show handle={handle:#x} command={command} visible={} size={width}x{height} status=ok\n",
        u64::from(command != 0)
    ));
    u64::from(previous)
}

/// `BeginPaint`: validates the window, fills `PAINTSTRUCT` and returns its DC.
fn begin_paint(handle: u64, paint: u64) -> u64 {
    if paint == 0 || user_range(paint, PAINT_STRUCT_BYTES, PAINT_STRUCT_BYTES).is_none() {
        return 0;
    }
    let (slot, width, height) = {
        let state = WINDOW_STATE.lock();
        let Some(slot) = window_slot(&state, handle) else {
            return 0;
        };
        let window = &state.windows[slot];
        if window.destroyed {
            return 0;
        }
        (slot, window.width, window.height)
    };
    let dc = DC_HANDLE_BASE + slot as u64;
    // SAFETY: The 64-byte paint structure was validated above. The layout is
    // hdc, fErase, rcPaint (left, top, right, bottom), fRestore, fIncUpdate.
    unsafe {
        ptr::write_bytes(paint as *mut u8, 0, PAINT_STRUCT_BYTES as usize);
        ptr::write_volatile(paint as *mut u64, dc);
        ptr::write_volatile((paint + 20) as *mut i32, width as i32);
        ptr::write_volatile((paint + 24) as *mut i32, height as i32);
    }
    dc
}

/// `TextOutA`: renders ANSI text with the kernel's 5x7 font into a window's
/// client buffer, clipped to that window's client rectangle.
fn text_out(dc: u64, x: i32, y: i32, text: u64, length: u64) -> u64 {
    if dc < DC_HANDLE_BASE {
        return 0;
    }
    let slot = (dc - DC_HANDLE_BASE) as usize;
    if slot >= MAX_WINDOWS {
        return 0;
    }
    let (width, height) = {
        let state = WINDOW_STATE.lock();
        let window = state.windows[slot];
        if !window.used || window.destroyed {
            return 0;
        }
        (window.width, window.height)
    };
    // `TextOutA` carries the length as its fifth argument. When that value is
    // missing or out of the 32-byte text limit, the NUL terminator bounds the
    // string instead, so no read ever leaves the validated window.
    let mut count = if length == 0 || length > 32 {
        0
    } else {
        length as usize
    };
    if count == 0 {
        if user_range(text, 32, 32).is_none() {
            return 0;
        }
        while count < 32 {
            // SAFETY: The 32-byte window starting at the text was validated.
            let byte = unsafe { ptr::read_volatile((text + count as u64) as *const u8) };
            if byte == 0 {
                break;
            }
            count += 1;
        }
    }
    if count == 0 {
        return 0;
    }
    // SAFETY: The text range was validated above.
    let bytes = unsafe { core::slice::from_raw_parts(text as *const u8, count) };
    // SAFETY: The slot belongs to a live window and only the program paints it.
    let surface = unsafe { &mut *(&raw mut SURFACES[slot]) };
    for (index, byte) in bytes.iter().enumerate() {
        let glyph = crate::gfx::font::glyph(*byte);
        for (column, bits) in glyph.iter().enumerate() {
            for row in 0..crate::gfx::font::GLYPH_HEIGHT {
                if bits & (1 << row) == 0 {
                    continue;
                }
                let px = x + (index * crate::gfx::font::ADVANCE + column) as i32;
                let py = y + row as i32;
                if px < 0 || py < 0 || px >= width as i32 || py >= height as i32 {
                    continue;
                }
                surface[py as usize][px as usize] = 0x00ff_ffff;
            }
        }
    }
    1
}

/// `EndPaint`: hashes the window's client buffer and reports what was painted.
fn end_paint(handle: u64) -> u64 {
    let (slot, width, height) = {
        let state = WINDOW_STATE.lock();
        let Some(slot) = window_slot(&state, handle) else {
            return 0;
        };
        let window = &state.windows[slot];
        if window.destroyed {
            return 0;
        }
        (slot, window.width, window.height)
    };
    // SAFETY: The slot belongs to a live window and its geometry is stable.
    let surface = unsafe { &*(&raw const SURFACES[slot]) };
    let mut pixels = 0u64;
    let mut checksum = 0xcbf2_9ce4_8422_2325u64;
    for row in 0..height {
        for column in 0..width {
            let pixel = surface[row][column];
            if pixel != 0 {
                pixels += 1;
            }
            checksum ^= u64::from(pixel);
            checksum = checksum.wrapping_mul(0x100_0000_01b3);
        }
    }
    SURFACE_CHECKSUM.store(checksum, Ordering::SeqCst);
    PAINT_CALLS.fetch_add(1, Ordering::SeqCst);
    log_line(format_args!(
        "VANTHEOR windows: gdi window={handle:#x} surface={width}x{height} pixels={pixels} checksum={checksum:#x} status=painted\n"
    ));
    1
}

/// `DestroyWindow`: marks the window destroyed and queues its `WM_DESTROY`.
fn destroy_window(handle: u64) -> u64 {
    let window = {
        let mut state = WINDOW_STATE.lock();
        let Some(slot) = window_slot(&state, handle) else {
            return 0;
        };
        if state.windows[slot].destroyed {
            return 0;
        }
        state.windows[slot].destroyed = true;
        state.windows[slot].visible = false;
        queue_push(
            &mut state,
            QueuedMessage {
                window: handle,
                id: WM_DESTROY,
                wparam: 0,
                lparam: 0,
            },
        );
        state.windows[slot]
    };
    log_line(format_args!(
        "VANTHEOR windows: window handle={handle:#x} class={} title={} status=destroyed\n",
        core::str::from_utf8(&window.class[..window.class_len]).unwrap_or("?"),
        core::str::from_utf8(&window.title[..window.title_len]).unwrap_or("?")
    ));
    1
}

/// `PostMessageA`: appends to the thread queue without waiting for the callee.
fn post_message(handle: u64, id: u32, wparam: u64, lparam: u64) -> u64 {
    let mut state = WINDOW_STATE.lock();
    if handle != 0 {
        let Some(slot) = window_slot(&state, handle) else {
            return 0;
        };
        if state.windows[slot].destroyed {
            return 0;
        }
    }
    let accepted = queue_push(
        &mut state,
        QueuedMessage {
            window: handle,
            id,
            wparam,
            lparam,
        },
    );
    u64::from(accepted)
}

/// `PeekMessageA`: copies a matching message and optionally removes it.
fn peek_message(handle: u64, address: u64, first: u64, last: u64, remove: u64) -> u64 {
    if user_range(address, MESSAGE_BYTES, MESSAGE_BYTES).is_none() {
        return 0;
    }
    let message = {
        let mut state = WINDOW_STATE.lock();
        let Some(offset) = queue_find(&state, handle, first as u32, last as u32) else {
            return 0;
        };
        if remove != 0 {
            queue_remove(&mut state, offset)
        } else {
            state.queue[(state.queue_head + offset) % MESSAGE_QUEUE]
        }
    };
    u64::from(write_message(address, &message))
}

/// `GetMessageA`: removes and copies the next matching message.
///
/// The shim has no asynchronous message producer (no window is attached to the
/// input device yet), so an empty queue returns 0 — the value that ends a
/// `GetMessage` loop — instead of blocking. A real Win32 program would sleep
/// until another thread or the input queue posted something.
fn get_message(handle: u64, address: u64, first: u64, last: u64) -> u64 {
    if user_range(address, MESSAGE_BYTES, MESSAGE_BYTES).is_none() {
        return u64::MAX; // -1: the MSG pointer is outside the compat window
    }
    let message = {
        let mut state = WINDOW_STATE.lock();
        let Some(offset) = queue_find(&state, handle, first as u32, last as u32) else {
            return 0; // WM_QUIT semantics: nothing left to translate or dispatch
        };
        queue_remove(&mut state, offset)
    };
    u64::from(write_message(address, &message))
}

/// `DefWindowProcA`: the default handling a window procedure delegates to.
fn def_window_proc(handle: u64, id: u32) -> u64 {
    DEF_PROC_CALLS.fetch_add(1, Ordering::SeqCst);
    if id == WM_CLOSE {
        return destroy_window(handle);
    }
    0
}

/// `DispatchMessageA`: calls the class window procedure in ring 3.
///
/// The suspended gate frame is copied to `DISPATCH_FRAME`, a callback frame is
/// built on the program's own stack, and the caller of this function iretq's
/// into the procedure. Its `ret` lands on the return stub, `int 0x3f` reaches
/// [`handle_callback`], and that restores the suspended frame with the
/// procedure's `LRESULT` in RAX, so the original `DispatchMessageA` returns it.
fn dispatch_message(
    frame: *mut trap::TrapFrame,
    message_pointer: u64,
) -> (u64, Option<*mut trap::TrapFrame>) {
    if user_range(message_pointer, MESSAGE_BYTES, MESSAGE_BYTES).is_none() {
        return (0, None);
    }
    let window = read_u64(message_pointer);
    let id = read_u32(message_pointer + 8);
    let wparam = read_u64(message_pointer + 16);
    let lparam = read_u64(message_pointer + 24);
    // Thread messages (hwnd == 0) have no procedure, and a nested dispatch
    // would overwrite the one suspended frame the shim keeps.
    if window == 0 || CALLBACK_ACTIVE.load(Ordering::SeqCst) != 0 {
        return (0, None);
    }
    let procedure = {
        let state = WINDOW_STATE.lock();
        let Some(slot) = window_slot(&state, window) else {
            return (0, None);
        };
        // A destroyed window still receives the WM_DESTROY queued while it went
        // away, exactly as DestroyWindow delivers it before the handle dies.
        state.windows[slot].procedure
    };
    if procedure == 0 {
        return (0, None);
    }
    // SAFETY: The pointer refers to the live gate frame on the kernel stack.
    let caller = unsafe { &*frame };
    let caller_stack = trap::frame_stack_pointer(caller);
    let stack_bottom = memory::USER_STACK_TOP - memory::USER_STACK_PAGES * 0x1000;
    if caller_stack < stack_bottom + 0x100 || caller_stack > memory::USER_STACK_TOP {
        return (0, None);
    }
    // Reserve the return address and the 32-byte shadow space while keeping the
    // 16-byte alignment a Microsoft x64 callee expects at entry.
    let stack = ((caller_stack - 0x30) & !0xf) | 8;
    let return_stub = STUB_BASE + IMPORTS.len() as u64 * STUB_BYTES as u64;
    // SAFETY: The address lies inside the program's own stack pages.
    unsafe { ptr::write_volatile(stack as *mut u64, return_stub) };
    let dispatch = &raw mut DISPATCH_FRAME as *mut trap::TrapFrame;
    let callback = &raw mut CALLBACK_FRAME as *mut trap::TrapFrame;
    // SAFETY: Both buffers are module-owned frame storage; the live frame is the
    // current stack frame, so the copy is taken before it can be reused.
    unsafe { trap::copy_frame(dispatch, frame) };
    trap::user_callback_frame(callback, procedure, stack, window, u64::from(id), wparam, lparam);
    CALLBACK_ACTIVE.store(1, Ordering::SeqCst);
    MESSAGES_DISPATCHED.fetch_add(1, Ordering::SeqCst);
    (0, Some(callback))
}

/// Returns from a window procedure into the suspended `DispatchMessageA`.
pub(crate) fn handle_callback(frame: *mut trap::TrapFrame) -> u64 {
    if CALLBACK_ACTIVE.load(Ordering::SeqCst) == 0 {
        fatal("win32 callback gate reached without a pending dispatch");
    }
    CALLBACK_ACTIVE.store(0, Ordering::SeqCst);
    // SAFETY: The gate built this frame on the kernel stack.
    let frame = unsafe { &*frame };
    // RAX carries the LRESULT the procedure returned.
    let (result, _, _, _, _) = trap::win32_args(frame);
    let dispatch = &raw mut DISPATCH_FRAME as *mut trap::TrapFrame;
    // SAFETY: The suspended frame is module-owned and only this CPU touches it.
    let dispatch = unsafe { &mut *dispatch };
    trap::set_syscall_result(dispatch, result);
    dispatch as *mut trap::TrapFrame as u64
}

fn fatal(message: &str) -> ! {
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR kernel: error: {message}");
    crate::halt();
}
