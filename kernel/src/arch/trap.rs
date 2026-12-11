use core::{
    arch::{asm, global_asm},
    fmt::Write,
    mem::{offset_of, size_of},
    ptr,
};

use vantheor_serial::SerialPort;

global_asm!(include_str!("exceptions.S"));

const PAGE_FAULT: u64 = 14;
const EXCEPTION_COUNT: usize = 67;
pub(crate) const SYSCALL_VECTOR: u64 = 0x40;
/// Windows compatibility gate. `int 0x41` carries a Win32 service index in EAX
/// and its arguments in the Microsoft x64 registers.
pub(crate) const WIN32_VECTOR: u64 = 0x41;
/// Return gate for a Win32 window procedure the kernel called. `DispatchMessageA`
/// enters ring 3 with a synthesised frame; the procedure returns through
/// `int 0x3f`, whose handler restores the suspended dispatch frame. Vector 0x3f
/// is the highest spare gate below the ACPI SCI vector.
pub(crate) const WIN32_CALLBACK_VECTOR: u64 = 0x3f;

unsafe extern "C" {
    static vantheor_x86_exception_targets: [u64; EXCEPTION_COUNT];
}

pub(super) unsafe fn entry_addresses() -> &'static [u64; EXCEPTION_COUNT] {
    // SAFETY: The assembly table contains exactly EXCEPTION_COUNT relocated
    // addresses, one per installed gate.
    unsafe { &vantheor_x86_exception_targets }
}

/// Layout shared with the entry stubs. Long mode pushes old RSP and SS for
/// both same-privilege exceptions and IST transitions.
#[repr(C)]
pub(crate) struct TrapFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rdi: u64,
    rsi: u64,
    rbp: u64,
    rbx: u64,
    rdx: u64,
    rcx: u64,
    rax: u64,
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

const _: () = {
    assert!(size_of::<TrapFrame>() == 176);
    assert!(offset_of!(TrapFrame, rax) == 112);
    assert!(offset_of!(TrapFrame, vector) == 120);
    assert!(offset_of!(TrapFrame, error) == 128);
    assert!(offset_of!(TrapFrame, rip) == 136);
    assert!(offset_of!(TrapFrame, rsp) == 160);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn vantheor_x86_exception_dispatch(frame: *mut TrapFrame) -> u64 {
    let frame_address = frame as u64;
    // SAFETY: The entry assembly builds this frame on the active exception stack.
    let frame = unsafe { &mut *frame };

    if frame.vector == SYSCALL_VECTOR {
        // Software interrupts are not acknowledged through the local APIC.
        return crate::user::handle_syscall(frame as *mut TrapFrame);
    }

    if frame.vector == WIN32_VECTOR {
        // The Windows compatibility gate is also a software interrupt raised
        // from ring 3, so it bypasses the device-IRQ acknowledgement below.
        return crate::windows::handle_syscall(frame as *mut TrapFrame);
    }

    if frame.vector == WIN32_CALLBACK_VECTOR {
        // A window procedure the compatibility layer called has returned; the
        // frame it resumes is the suspended `DispatchMessageA` call.
        return crate::windows::handle_callback(frame as *mut TrapFrame);
    }

    if frame.vector >= 32 {
        // The ACPI SCI is level-triggered, so its source must be acknowledged
        // before the local APIC: otherwise the line stays asserted after EOI
        // and the CPU takes the same interrupt again.
        if frame.vector == u64::from(crate::hw::power::SCI_VECTOR) {
            crate::hw::power::on_sci();
            super::apic::eoi();
            return frame_address;
        }
        // The NIC's receive line is level-triggered as well: the handler reads
        // the controller's interrupt cause register, which deasserts it, so it
        // has to run before the local APIC is acknowledged.
        if frame.vector == u64::from(crate::hw::e1000::NET_VECTOR) {
            crate::hw::e1000::on_irq();
            super::apic::eoi();
            return frame_address;
        }
        // The GPU answers with an MSI-X message, which is edge-triggered: the
        // handler only clears the device status and then acknowledges the APIC.
        if frame.vector == u64::from(crate::hw::virtio_gpu::GPU_VECTOR) {
            crate::hw::virtio_gpu::on_irq();
            super::apic::eoi();
            return frame_address;
        }
        // The SATA controller raises a level-triggered INTx line for port
        // changes; the handler clears every pending port cause, which drops it.
        if frame.vector == u64::from(crate::hw::ahci::AHCI_VECTOR) {
            crate::hw::ahci::on_irq();
            super::apic::eoi();
            return frame_address;
        }
        // Device interrupts are acknowledged before any potential thread switch.
        super::apic::eoi();
        return match frame.vector {
            vector if vector == u64::from(super::apic::TIMER_VECTOR) => {
                crate::sched::on_timer(frame as *mut TrapFrame)
            }
            // Application processors run their own timer at the same rate. The
            // tick is counted first, then the processor dispatches from its own
            // run queue, so an application processor really executes threads.
            vector if vector == u64::from(crate::smp::AP_TIMER_VECTOR) => {
                crate::smp::on_ap_timer();
                crate::sched::on_ap_timer(frame as *mut TrapFrame)
            }
            // Translation shootdown: drop the stale page and acknowledge so the
            // boot processor knows every cache is clean before it continues.
            vector if vector == u64::from(crate::smp::TLB_VECTOR) => {
                crate::smp::on_tlb_ipi();
                frame_address
            }
            // Cross-processor wake: the local run queue received a thread, so
            // reconsider what this processor is running before its next tick.
            vector if vector == u64::from(crate::smp::WAKE_VECTOR) => {
                crate::sched::on_wake(frame as *mut TrapFrame)
            }
            vector if vector == u64::from(crate::input::KEYBOARD_VECTOR) => {
                crate::input::on_keyboard_irq();
                frame_address
            }
            vector if vector == u64::from(crate::input::MOUSE_VECTOR) => {
                crate::input::on_mouse_irq();
                frame_address
            }
            _ => frame_address,
        };
    }

    let cr2 = (frame.vector == PAGE_FAULT).then(read_cr2);
    if let Some(address) = cr2 {
        // A write fault on a page shared by `fork` is resolved in place: the
        // page becomes private and the faulting instruction is retried, so the
        // program never sees the difference.
        if crate::memory::copy_on_write_fault(frame.error, address) {
            return frame_address;
        }
    }
    // SAFETY: This ring-0 BSP has sole access to COM1 and expected probes are
    // triggered outside active serial writes. A fatal trap never resumes its caller.
    let mut serial = unsafe { SerialPort::com1() };

    #[cfg(feature = "exception-probe")]
    if probes::recover(frame, cr2, &mut serial) {
        return frame_address;
    }

    let _ = write!(
        serial,
        "VANTHEOR kernel: fatal exception vector={} rip={:#018x} error={:#x} rsp={:#018x}",
        frame.vector, frame.rip, frame.error, frame.rsp,
    );
    if let Some(cr2) = cr2 {
        let _ = write!(serial, " cr2={cr2:#018x}");
    }
    let _ = writeln!(serial);
    // Every fatal trap follows the same shutdown contract as a panic: record
    // the failure in the audit ring, print the summary, then halt forever.
    crate::audit::record(
        crate::audit::Kind::Fault,
        "exception",
        "fatal",
        crate::audit::Status::Failed,
    );
    crate::audit::dump(&mut serial);
    crate::halt();
}

fn read_cr2() -> u64 {
    let address: u64;
    // SAFETY: The exception dispatcher executes in ring 0.
    unsafe {
        asm!("mov {address}, cr2", address = out(reg) address, options(nomem, nostack, preserves_flags));
    }
    address
}

/// Builds the initial trap frame so the scheduler can `iretq` into a new
/// ring-0 kernel thread. Returns the frame address used as its saved RSP.
pub(crate) fn thread_entry_rsp(
    stack_top: u64,
    entry: extern "C" fn() -> !,
) -> Result<u64, &'static str> {
    if stack_top % 16 != 0 || stack_top < (size_of::<TrapFrame>() as u64 + 16) {
        return Err("invalid kernel thread stack");
    }
    let frame_address = (stack_top - size_of::<TrapFrame>() as u64 - 8) & !15;
    let frame = frame_address as *mut TrapFrame;
    // SAFETY: The caller owns the stack region below `stack_top`.
    unsafe {
        ptr::write(
            frame,
            TrapFrame {
                r15: 0,
                r14: 0,
                r13: 0,
                r12: 0,
                r11: 0,
                r10: 0,
                r9: 0,
                r8: 0,
                rdi: 0,
                rsi: 0,
                rbp: 0,
                rbx: 0,
                rdx: 0,
                rcx: 0,
                rax: 0,
                vector: 0,
                error: 0,
                rip: entry as usize as u64,
                cs: super::CODE_SELECTOR as u64,
                rflags: 0x202, // IF=1 so a new thread can be preempted.
                // SysV entry expects RSP % 16 == 8, as if a return address
                // had been pushed. The last eight frame bytes are already dead.
                rsp: stack_top - 8,
                ss: super::DATA_SELECTOR as u64,
            },
        );
    }
    Ok(frame_address)
}

/// Returns the software-interrupt number and its first three arguments.
pub(crate) fn syscall_args(frame: &TrapFrame) -> (u64, u64, u64, u64) {
    (frame.rax, frame.rdi, frame.rsi, frame.rdx)
}

/// Win32 service index (EAX) plus the first four Microsoft x64 arguments.
pub(crate) fn win32_args(frame: &TrapFrame) -> (u64, u64, u64, u64, u64) {
    (frame.rax, frame.rcx, frame.rdx, frame.r8, frame.r9)
}

/// Address of the fifth (or later) Microsoft x64 argument. At function entry
/// `[rsp]` is the return address, `[rsp+8 .. rsp+0x28]` is the 32-byte shadow
/// space for the four register arguments, and the fifth argument starts at
/// `[rsp+0x28]`.
pub(crate) fn win32_stack_address(frame: &TrapFrame, index: usize) -> u64 {
    frame.rsp.wrapping_add(0x28 + (index as u64) * 8)
}

pub(crate) fn set_syscall_result(frame: &mut TrapFrame, value: u64) {
    frame.rax = value;
}

/// User stack pointer the trapped code had when it entered the kernel.
pub(crate) fn frame_stack_pointer(frame: &TrapFrame) -> u64 {
    frame.rsp
}

/// Copies one trap frame, used to suspend a call whose callee runs in ring 3.
///
/// # Safety
/// Both pointers must reference distinct, writable 176-byte frame storage that
/// lives at least until the copied frame is resumed.
pub(crate) unsafe fn copy_frame(destination: *mut TrapFrame, source: *const TrapFrame) {
    // SAFETY: Upheld by the caller's contract.
    unsafe { ptr::copy_nonoverlapping(source, destination, 1) };
}

pub(crate) fn caller_cs(frame: &TrapFrame) -> u64 {
    frame.cs
}

fn frame_with(rip: u64, cs: u64, ss: u64, rflags: u64, rsp: u64) -> TrapFrame {
    TrapFrame {
        r15: 0,
        r14: 0,
        r13: 0,
        r12: 0,
        r11: 0,
        r10: 0,
        r9: 0,
        r8: 0,
        rdi: 0,
        rsi: 0,
        rbp: 0,
        rbx: 0,
        rdx: 0,
        rcx: 0,
        rax: 0,
        vector: 0,
        error: 0,
        rip,
        cs,
        rflags,
        rsp,
        ss,
    }
}

/// Builds the frame that drops the CPU into ring 3.
pub(crate) fn user_entry_frame(frame: *mut TrapFrame, rip: u64, rsp: u64) {
    // SAFETY: The caller provides writable static storage for one frame.
    unsafe {
        ptr::write(
            frame,
            frame_with(
                rip,
                super::USER_CODE_SELECTOR as u64 | 3,
                super::USER_DATA_SELECTOR as u64 | 3,
                0x202,
                rsp,
            ),
        );
    }
}

/// Builds the frame that `iretq` uses to resume kernel execution after a
/// syscall returning from ring 3. Interrupts stay masked to match the launch site.
pub(crate) fn kernel_resume_frame(frame: *mut TrapFrame, rip: u64, rsp: u64) {
    // SAFETY: The caller provides writable static storage for one frame.
    unsafe {
        ptr::write(
            frame,
            frame_with(
                rip,
                super::CODE_SELECTOR as u64,
                super::DATA_SELECTOR as u64,
                0x2,
                rsp,
            ),
        );
    }
}

/// Builds a ring-3 frame that calls `rip` with the Microsoft x64 argument
/// registers, as if the kernel had issued a `call` from the suspended code.
pub(crate) fn user_callback_frame(
    frame: *mut TrapFrame,
    rip: u64,
    rsp: u64,
    rcx: u64,
    rdx: u64,
    r8: u64,
    r9: u64,
) {
    // SAFETY: The caller provides writable static storage for one frame.
    unsafe {
        let mut callback = frame_with(
            rip,
            super::USER_CODE_SELECTOR as u64 | 3,
            super::USER_DATA_SELECTOR as u64 | 3,
            0x202,
            rsp,
        );
        callback.rcx = rcx;
        callback.rdx = rdx;
        callback.r8 = r8;
        callback.r9 = r9;
        ptr::write(frame, callback);
    }
}

#[cfg(feature = "exception-probe")]
pub use probes::{probe, probe_guard};

#[cfg(feature = "exception-probe")]
mod probes {
    use super::*;
    use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

    use crate::arch::{
        CODE_SELECTOR, DATA_SELECTOR, DF, IF, PAGE_FAULT_IST, guard_pages, page_fault_stack,
    };

    const BREAKPOINT: u64 = 3;
    const BREAKPOINT_REGISTER: u64 = 0x4e4f_5641;
    // Low canonical virtual address, outside VMware's inherited EFI mappings.
    const FAULT_ADDRESS: u64 = 0x0000_4000_0000_0000;
    const IDLE: u8 = 0;
    const BREAKPOINT_ARMED: u8 = 1;
    const BREAKPOINT_OBSERVED: u8 = 2;
    const PAGE_FAULT_ARMED: u8 = 3;
    const PAGE_FAULT_OBSERVED: u8 = 4;
    const STACK_GUARD_ARMED: u8 = 5;
    const PAGE_FAULT_PREPARING: u8 = 6;
    static PROBE: AtomicU8 = AtomicU8::new(IDLE);
    static EXPECTED_ADDRESS: AtomicU64 = AtomicU64::new(0);

    global_asm!(
        ".section .text.vantheor_x86_exception_probes,\"ax\",@progbits",
        ".global vantheor_x86_probe_breakpoint",
        ".global vantheor_x86_probe_breakpoint_resume",
        ".global vantheor_x86_probe_page_fault",
        ".global vantheor_x86_probe_page_fault_site",
        ".global vantheor_x86_probe_page_fault_resume",
        "vantheor_x86_probe_breakpoint:",
        "mov eax, {breakpoint_register}",
        "int3",
        "vantheor_x86_probe_breakpoint_resume:",
        "ret",
        "vantheor_x86_probe_page_fault:",
        "mov rax, rdi",
        "vantheor_x86_probe_page_fault_site:",
        "mov rax, [rax]",
        "vantheor_x86_probe_page_fault_resume:",
        "ret",
        breakpoint_register = const BREAKPOINT_REGISTER,
    );

    unsafe extern "C" {
        fn vantheor_x86_probe_breakpoint() -> u64;
        fn vantheor_x86_probe_page_fault(address: u64) -> u64;
        static vantheor_x86_probe_breakpoint_resume: u8;
        static vantheor_x86_probe_page_fault_site: u8;
        static vantheor_x86_probe_page_fault_resume: u8;
    }

    pub fn probe() -> Result<(), &'static str> {
        PROBE
            .compare_exchange(IDLE, BREAKPOINT_ARMED, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "exception probe already started")?;
        // SAFETY: The caller installed the VANTHEOR exception handlers on the BSP.
        let breakpoint_register = unsafe { vantheor_x86_probe_breakpoint() };
        if PROBE.load(Ordering::SeqCst) != BREAKPOINT_OBSERVED
            || breakpoint_register != BREAKPOINT_REGISTER
        {
            PROBE.store(IDLE, Ordering::SeqCst);
            return Err("breakpoint probe did not return through the expected trap frame");
        }
        run_page_fault(FAULT_ADDRESS, BREAKPOINT_OBSERVED, PAGE_FAULT_ARMED)
    }

    /// Read a configured IST guard page after enabling the kernel's own mappings.
    pub fn probe_guard(address: u64) -> Result<(), &'static str> {
        if !guard_pages().contains(&address) {
            return Err("address is not a VANTHEOR IST guard page");
        }
        run_page_fault(address, IDLE, STACK_GUARD_ARMED)
    }

    fn run_page_fault(address: u64, previous: u8, armed: u8) -> Result<(), &'static str> {
        PROBE
            .compare_exchange(
                previous,
                PAGE_FAULT_PREPARING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .map_err(|_| "exception probe already started")?;
        EXPECTED_ADDRESS.store(address, Ordering::SeqCst);
        PROBE.store(armed, Ordering::SeqCst);
        // SAFETY: The handler requires this instruction, the armed address, and
        // the expected trap frame. It resumes at this instruction's successor.
        let page_fault_register = unsafe { vantheor_x86_probe_page_fault(address) };
        let observed = PROBE.load(Ordering::SeqCst);
        EXPECTED_ADDRESS.store(0, Ordering::SeqCst);
        PROBE.store(IDLE, Ordering::SeqCst);
        if observed != PAGE_FAULT_OBSERVED || page_fault_register != address {
            return Err("page-fault probe did not return through the expected trap frame");
        }
        Ok(())
    }

    pub(super) fn recover(
        frame: &mut TrapFrame,
        cr2: Option<u64>,
        serial: &mut SerialPort,
    ) -> bool {
        if frame.error != 0
            || frame.cs != CODE_SELECTOR as u64
            || frame.ss != DATA_SELECTOR as u64
            || frame.rflags & (IF | DF) != 0
        {
            return false;
        }

        let frame_start = (frame as *const TrapFrame) as u64;
        let frame_end = frame_start + size_of::<TrapFrame>() as u64;
        match (frame.vector, PROBE.load(Ordering::SeqCst)) {
            (BREAKPOINT, BREAKPOINT_ARMED)
                if frame.rip == &raw const vantheor_x86_probe_breakpoint_resume as u64
                    && frame.rax == BREAKPOINT_REGISTER
                    && frame_end == frame.rsp & !15 =>
            {
                let _ = writeln!(
                    serial,
                    "VANTHEOR kernel: #BP vector=3 rip={:#018x} error=0x0 stack=boot",
                    frame.rip
                );
                PROBE.store(BREAKPOINT_OBSERVED, Ordering::SeqCst);
                true
            }
            (PAGE_FAULT, armed @ (PAGE_FAULT_ARMED | STACK_GUARD_ARMED))
                if frame.rip == &raw const vantheor_x86_probe_page_fault_site as u64 =>
            {
                let stack = page_fault_stack();
                let Some(address) = cr2 else {
                    return false;
                };
                if address != EXPECTED_ADDRESS.load(Ordering::SeqCst)
                    || frame.rax != address
                    || !stack.contains(&frame_start)
                    || frame_end != stack.end
                    || stack.contains(&frame.rsp)
                {
                    return false;
                }
                let guard = if armed == STACK_GUARD_ARMED {
                    "stack guard "
                } else {
                    ""
                };
                let _ = writeln!(
                    serial,
                    "VANTHEOR kernel: {guard}#PF vector=14 rip={:#018x} error=0x0 cr2={address:#018x} ist={PAGE_FAULT_IST} verified",
                    frame.rip
                );
                frame.rip = &raw const vantheor_x86_probe_page_fault_resume as u64;
                PROBE.store(PAGE_FAULT_OBSERVED, Ordering::SeqCst);
                true
            }
            _ => false,
        }
    }
}
