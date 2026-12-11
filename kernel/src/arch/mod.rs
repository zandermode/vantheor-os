pub mod apic;
pub mod hal;
pub(crate) mod trap;

use core::{
    arch::asm,
    mem::{MaybeUninit, offset_of, size_of},
};

#[cfg(feature = "exception-probe")]
pub use trap::{probe, probe_guard};

const CODE_SELECTOR: u16 = 0x08;
const DATA_SELECTOR: u16 = 0x10;
pub(crate) const USER_DATA_SELECTOR: u16 = 0x18;
pub(crate) const USER_CODE_SELECTOR: u16 = 0x20;
pub(crate) const TSS_SELECTOR: u16 = 0x28;
const DOUBLE_FAULT_IST: u8 = 1;
const PAGE_FAULT_IST: u8 = 2;
const NMI_IST: u8 = 3;
const IST_GUARD_SIZE: usize = 4096;
const IST_STACK_SIZE: usize = 16 * 1024;
const IF: u64 = 1 << 9;
const DF: u64 = 1 << 10;

#[repr(C, packed)]
struct TaskStateSegment {
    reserved_0: u32,
    rsp: [u64; 3],
    reserved_1: u64,
    ist: [u64; 7],
    reserved_2: u64,
    reserved_3: u16,
    io_map_base: u16,
}

impl TaskStateSegment {
    const fn new(boot_stack_top: u64, ist: [u64; 7]) -> Self {
        Self {
            reserved_0: 0,
            rsp: [boot_stack_top, 0, 0],
            reserved_1: 0,
            ist,
            reserved_2: 0,
            reserved_3: 0,
            io_map_base: size_of::<Self>() as u16,
        }
    }
}

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: u64,
}

impl TablePointer {
    fn for_table<T>(table: *const T) -> Self {
        Self {
            limit: (size_of::<T>() - 1) as u16,
            base: table as u64,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.base == other.base && self.limit == other.limit
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    attributes: u8,
    offset_middle: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    const MISSING: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        attributes: 0,
        offset_middle: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn interrupt(target: u64, ist: u8) -> Self {
        Self {
            offset_low: target as u16,
            selector: CODE_SELECTOR,
            ist,
            attributes: 0x8e, // Present, DPL 0, 64-bit interrupt gate.
            offset_middle: (target >> 16) as u16,
            offset_high: (target >> 32) as u32,
            reserved: 0,
        }
    }

    fn user_interrupt(target: u64) -> Self {
        Self {
            offset_low: target as u16,
            selector: CODE_SELECTOR,
            ist: 0,
            attributes: 0xee, // Present, DPL 3, 64-bit interrupt gate.
            offset_middle: (target >> 16) as u16,
            offset_high: (target >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(transparent)]
struct Gdt([u64; 7]);

#[repr(C, align(16))]
struct Idt([IdtEntry; 256]);

#[repr(C, align(4096))]
struct IstStack {
    guard: [u8; IST_GUARD_SIZE],
    body: [u8; IST_STACK_SIZE],
}

impl IstStack {
    const fn new() -> Self {
        Self {
            guard: [0; IST_GUARD_SIZE],
            body: [0; IST_STACK_SIZE],
        }
    }
}

static mut GDT: Gdt = Gdt([0; 7]);
static mut IDT: Idt = Idt([IdtEntry::MISSING; 256]);
static mut TSS: TaskStateSegment = TaskStateSegment::new(0, [0; 7]);
static mut DOUBLE_FAULT_STACK: IstStack = IstStack::new();
static mut PAGE_FAULT_STACK: IstStack = IstStack::new();
static mut NMI_STACK: IstStack = IstStack::new();

/// Kernel stack that the CPU switches to on every trap taken from ring 3.
#[repr(C, align(16))]
struct UserKernelStack([u8; 16 * 1024]);
static mut USER_KERNEL_STACK: UserKernelStack = UserKernelStack([0; 16 * 1024]);

const _: () = {
    assert!(size_of::<TaskStateSegment>() == 104);
    assert!(offset_of!(TaskStateSegment, rsp) == 4);
    assert!(offset_of!(TaskStateSegment, ist) == 36);
    assert!(offset_of!(TaskStateSegment, io_map_base) == 102);
    assert!(size_of::<TablePointer>() == 10);
    assert!(size_of::<Gdt>() == 56);
    assert!(size_of::<IdtEntry>() == 16);
    assert!(size_of::<Idt>() == 4096);
    assert!(offset_of!(IstStack, guard) == 0);
    assert!(offset_of!(IstStack, body) == IST_GUARD_SIZE);
    assert!(size_of::<IstStack>() == IST_GUARD_SIZE + IST_STACK_SIZE);
};

/// Guard page starts in IST order (#DF, #PF, NMI). Their physical pages are
/// reserved by the kernel ELF, and the new page tables omit their mappings.
pub fn guard_pages() -> [u64; 3] {
    [
        &raw const DOUBLE_FAULT_STACK as u64,
        &raw const PAGE_FAULT_STACK as u64,
        &raw const NMI_STACK as u64,
    ]
}

/// Install and verify BSP segmentation, task register, and exception gates.
///
/// # Safety
/// Call once on the ring-0 BSP with IF clear, before starting any AP. The
/// loader's writable mappings, including its boot stack, must remain live.
pub unsafe fn init(boot_stack_top: u64) -> Result<(), &'static str> {
    if boot_stack_top == 0 || boot_stack_top & 15 != 0 || read_flags() & (IF | DF) != 0 {
        return Err("invalid GDT/IDT initialization context");
    }
    let cr4: u64;
    // SAFETY: The caller owns ring-0 descriptor initialization.
    unsafe {
        asm!("mov {value}, cr4", value = out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    if cr4 & (1 << 23) != 0 {
        return Err("CET enabled during early descriptor initialization");
    }

    let tss = &raw mut TSS;
    let mut ist = [0; 7];
    ist[(DOUBLE_FAULT_IST - 1) as usize] = stack_top(&raw const DOUBLE_FAULT_STACK);
    ist[(PAGE_FAULT_IST - 1) as usize] = stack_top(&raw const PAGE_FAULT_STACK);
    ist[(NMI_IST - 1) as usize] = stack_top(&raw const NMI_STACK);
    // Traps from ring 3 land on the user kernel stack, never on the boot stack.
    let user_stack_top = &raw const USER_KERNEL_STACK as u64 + size_of::<UserKernelStack>() as u64;

    let tss_base = tss as u64;
    let tss_limit = (size_of::<TaskStateSegment>() - 1) as u64;
    let tss_low = (tss_limit & 0xffff)
        | ((tss_base & 0x00ff_ffff) << 16)
        | (0x89 << 40) // Present, DPL 0, available 64-bit TSS.
        | (((tss_base >> 24) & 0xff) << 56);
    let gdt = &raw mut GDT;
    let idt = &raw mut IDT;
    // SAFETY: The BSP prepares its private tables before the CPU can access them.
    unsafe {
        tss.write(TaskStateSegment::new(user_stack_top, ist));
        gdt.write(Gdt([
            0,
            0x00af_9b00_0000_ffff, // Present ring-0 code, L=1, D=0, accessed.
            0x00cf_9300_0000_ffff, // Present ring-0 writable data, accessed.
            0x00cf_f300_0000_ffff, // Present ring-3 writable data.
            0x00af_fb00_0000_ffff, // Present ring-3 code, L=1, D=0.
            tss_low,
            tss_base >> 32,
        ]));
        let gates = idt.cast::<IdtEntry>();
        for (vector, &target) in trap::entry_addresses().iter().enumerate() {
            let index = match vector {
                2 => NMI_IST,
                8 => DOUBLE_FAULT_IST,
                14 => PAGE_FAULT_IST,
                _ => 0,
            };
            let gate = if vector as u64 == trap::SYSCALL_VECTOR
                || vector as u64 == trap::WIN32_VECTOR
                || vector as u64 == trap::WIN32_CALLBACK_VECTOR
            {
                IdtEntry::user_interrupt(target)
            } else {
                IdtEntry::interrupt(target, index)
            };
            gates.add(vector).write(gate);
        }
    }

    let gdtr = TablePointer::for_table(gdt);
    let idtr = TablePointer::for_table(idt);
    // SAFETY: These static tables remain mapped. LGDT leaves CS cached, so use
    // a far return to load the new long-mode CS before updating other selectors.
    unsafe {
        asm!(
            "lgdt [{gdtr}]",
            "push {code}",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            "mov ax, {data}",
            "mov ss, ax",
            "mov ds, ax",
            "mov es, ax",
            "mov fs, ax",
            "mov gs, ax",
            "mov ax, {tss}",
            "ltr ax",
            "lidt [{idtr}]",
            gdtr = in(reg) &gdtr,
            idtr = in(reg) &idtr,
            code = const CODE_SELECTOR,
            data = const DATA_SELECTOR,
            tss = const TSS_SELECTOR,
            out("rax") _,
        );
    }
    verify_tables(&gdtr, &idtr)
}

fn verify_tables(gdtr: &TablePointer, idtr: &TablePointer) -> Result<(), &'static str> {
    let mut actual_gdt = MaybeUninit::<TablePointer>::uninit();
    let mut actual_idt = MaybeUninit::<TablePointer>::uninit();
    let cs: u16;
    let ss: u16;
    let tr: u16;
    // SAFETY: The BSP is at ring 0. These instructions write both 10-byte table pointers.
    unsafe {
        asm!(
            "sgdt [{gdt}]",
            "sidt [{idt}]",
            "mov {cs:x}, cs",
            "mov {ss:x}, ss",
            "str {tr:x}",
            gdt = in(reg) actual_gdt.as_mut_ptr(),
            idt = in(reg) actual_idt.as_mut_ptr(),
            cs = out(reg) cs,
            ss = out(reg) ss,
            tr = out(reg) tr,
            options(nostack, preserves_flags),
        );
        if !gdtr.matches(&actual_gdt.assume_init()) || !idtr.matches(&actual_idt.assume_init()) {
            return Err("GDT/IDT register did not load the VANTHEOR table");
        }
    }
    if cs != CODE_SELECTOR || ss != DATA_SELECTOR || tr != TSS_SELECTOR || read_flags() & IF != 0 {
        return Err("unexpected segment selectors, task register, or interrupt state");
    }
    Ok(())
}

fn stack_top(stack: *const IstStack) -> u64 {
    stack as u64 + size_of::<IstStack>() as u64
}

fn read_flags() -> u64 {
    let flags: u64;
    // SAFETY: The push and pop leave RSP unchanged and preserve CPU flags.
    unsafe {
        asm!("pushfq", "pop {flags}", flags = out(reg) flags, options(preserves_flags));
    }
    flags
}

#[cfg(feature = "exception-probe")]
fn page_fault_stack() -> core::ops::Range<u64> {
    let base = &raw const PAGE_FAULT_STACK;
    base as u64 + IST_GUARD_SIZE as u64..stack_top(base)
}
