#![no_std]
#![no_main]

mod uefi;

use core::arch::asm;
use core::convert::Infallible;
use core::fmt::Write;
use core::mem::{forget, size_of};
use core::panic::PanicInfo;
use core::ptr::copy_nonoverlapping;

use uefi::{Firmware, Handle, MapError, Pages, Status, SystemTable};
use vantheor_boot_protocol::{
    BOOT_FLAG_INSTALLER, BOOT_MAGIC, BOOT_VERSION, BootInfo, MemoryMap,
};
use vantheor_bootloader::elf::{self, KERNEL_BASE, PAGE_SIZE};
use vantheor_serial::SerialPort;

const KERNEL_PATH: [u16; 21] = widen_path(b"\\VANTHEOR\\KERNEL.ELF\0");
/// Marker that turns a medium into an installer: the kernel installs on boot.
const INSTALLER_PATH: [u16; 16] = widen_path(b"\\VANTHEOR\\SETUP\0");
const MAX_KERNEL_FILE_SIZE: u64 = 16 * 1024 * 1024;
/// Kernel boot stack. Mounting an existing data image peaks above 64 KiB
/// (`Image` decode, metadata commit and the static-store handover all keep a
/// copy live), so the loader reserves 128 KiB; 64 KiB produced a #PF on the
/// stack during the second boot of `boot-volume`.
const STACK_SIZE: usize = 128 * 1024;
const MEMORY_MAP_SLACK: usize = 2 * PAGE_SIZE;
const MAX_MEMORY_MAP_CAPACITY: usize = 4 * 1024 * 1024;
const MAX_MAP_ATTEMPTS: usize = 8;

#[derive(Debug)]
enum BootError {
    Firmware(&'static str, Status),
    Elf(elf::Error),
}

impl BootError {
    fn log(&self, serial: &mut SerialPort) {
        match self {
            Self::Firmware(operation, status) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR loader: error {operation}: EFI status {status:#018x}"
                );
            }
            Self::Elf(error) => {
                let _ = writeln!(serial, "VANTHEOR loader: error invalid ELF: {error:?}");
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "efiapi" fn efi_main(image: Handle, system_table: *const SystemTable) -> Status {
    // Firmware calls the loader at ring 0, with legacy COM1 reserved for this boot target.
    let mut serial = unsafe { SerialPort::com1() };
    serial.init();
    let _ = writeln!(serial, "VANTHEOR loader: UEFI x86_64");

    let mut attempted_exit = false;
    let result = unsafe { Firmware::from_entry(image, system_table) }
        .map_err(|status| BootError::Firmware("access boot services", status))
        .and_then(|firmware| boot(firmware, &mut serial, &mut attempted_exit));
    match result {
        Ok(never) => match never {},
        Err(error) => {
            error.log(&mut serial);
            if attempted_exit {
                // The first attempt can leave firmware partially shut down.
                halt();
            }
            match error {
                BootError::Firmware(_, status) => status,
                BootError::Elf(_) => uefi::LOAD_ERROR,
            }
        }
    }
}

struct LoadedKernel {
    pages: Pages,
    entry: u64,
    end: u64,
}

fn load_kernel(firmware: Firmware) -> Result<LoadedKernel, BootError> {
    let mut root = firmware
        .open_boot_volume()
        .map_err(|status| BootError::Firmware("open boot volume", status))?;
    let mut kernel = root
        .open(&KERNEL_PATH)
        .map_err(|status| BootError::Firmware("open kernel", status))?;
    let byte_len = kernel
        .size_and_rewind()
        .map_err(|status| BootError::Firmware("get kernel file size", status))?;
    if byte_len > MAX_KERNEL_FILE_SIZE {
        return Err(BootError::Firmware(
            "kernel file size exceeds loader limit",
            uefi::LOAD_ERROR,
        ));
    }
    if byte_len == 0 {
        return Err(BootError::Elf(elf::Error::InvalidHeader));
    }
    let mut buffer = firmware
        .allocate_buffer(byte_len as usize)
        .map_err(|status| BootError::Firmware("allocate kernel file buffer", status))?;
    let bytes = kernel
        .read_exact(&mut buffer)
        .map_err(|status| BootError::Firmware("read kernel", status))?;
    let plan = elf::plan(bytes).map_err(BootError::Elf)?;

    let span = (plan.end - KERNEL_BASE) as usize;
    let mut pages = firmware
        .allocate_kernel(KERNEL_BASE, span / PAGE_SIZE)
        .map_err(|status| BootError::Firmware("allocate identity-mapped kernel pages", status))?;
    if pages.address() != KERNEL_BASE {
        return Err(BootError::Firmware(
            "firmware returned the wrong kernel address",
            uefi::LOAD_ERROR,
        ));
    }

    // These pages are exclusively ours. A zeroed span covers the BSS and any gaps.
    pages.zero();
    for segment in plan.segments() {
        let source = &bytes[segment.file_offset..segment.file_offset + segment.file_size];
        // The ELF plan bounds every destination to the reserved, disjoint image span.
        unsafe {
            copy_nonoverlapping(source.as_ptr(), segment.address as *mut u8, source.len());
        }
    }
    Ok(LoadedKernel {
        pages,
        entry: plan.entry,
        end: plan.end,
    })
}

/// True when the medium carries the installer marker next to the kernel.
fn installer_medium(firmware: Firmware) -> bool {
    let Ok(mut root) = firmware.open_boot_volume() else {
        return false;
    };
    root.open(&INSTALLER_PATH).is_ok()
}

fn boot(
    firmware: Firmware,
    serial: &mut SerialPort,
    attempted_exit: &mut bool,
) -> Result<Infallible, BootError> {
    let installer = installer_medium(firmware);
    // File handles and the transient file buffer are released before the exit loop.
    let kernel = load_kernel(firmware)?;
    let _ = writeln!(serial, "VANTHEOR loader: ELF loaded");
    if installer {
        let _ = writeln!(serial, "VANTHEOR loader: medium=installer marker=yes");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR loader: entry={:#018x} image_end={:#018x}",
        kernel.entry, kernel.end
    );

    let display = firmware
        .configure_display()
        .map_err(|status| BootError::Firmware("configure GOP display", status))?;
    let _ = writeln!(
        serial,
        "VANTHEOR loader: GOP {}x{} stride={} format={}",
        display.width, display.height, display.stride, display.pixel_format
    );

    let stack = firmware
        .allocate_data(STACK_SIZE / PAGE_SIZE)
        .map_err(|status| BootError::Firmware("allocate kernel stack", status))?;
    let info_page = firmware
        .allocate_data(1)
        .map_err(|status| BootError::Firmware("allocate boot parameters", status))?;
    let info = info_page.address() as *mut BootInfo;
    let (map_pages, memory_map) = exit_boot_services(firmware, attempted_exit)?;

    // Calls into firmware, including these allocations' Drop implementations, stop here.
    unsafe {
        info.write(BootInfo {
            magic: BOOT_MAGIC,
            version: BOOT_VERSION,
            size: size_of::<BootInfo>() as u32,
            memory_map,
            kernel_start: kernel.pages.address(),
            kernel_end: kernel.end,
            stack_start: stack.address(),
            stack_size: STACK_SIZE as u64,
            framebuffer: display,
            acpi_rsdp: firmware.acpi_rsdp(),
            flags: if installer { BOOT_FLAG_INSTALLER } else { 0 },
        });
    }
    let stack_top = stack.address() + STACK_SIZE as u64;
    forget(kernel.pages);
    forget(stack);
    forget(info_page);
    forget(map_pages);
    let _ = writeln!(serial, "VANTHEOR loader: ExitBootServices OK");
    unsafe {
        enter_kernel(kernel.entry, stack_top, info);
    }
}

fn map_storage(firmware: Firmware, required: usize) -> Result<Pages, BootError> {
    let bytes = required.saturating_add(MEMORY_MAP_SLACK);
    if required == 0 || bytes > MAX_MEMORY_MAP_CAPACITY {
        return Err(BootError::Firmware(
            "memory map exceeds loader limit",
            uefi::OUT_OF_RESOURCES,
        ));
    }
    let mut storage = firmware
        .allocate_data(bytes.div_ceil(PAGE_SIZE))
        .map_err(|status| BootError::Firmware("allocate memory map", status))?;
    // Firmware may leave descriptor padding untouched while reporting the full stride.
    storage.zero();
    Ok(storage)
}

fn exit_boot_services(
    firmware: Firmware,
    attempted_exit: &mut bool,
) -> Result<(Pages, MemoryMap), BootError> {
    let required = firmware
        .memory_map_size()
        .map_err(|status| BootError::Firmware("size memory map", status))?;
    let mut buffer = map_storage(firmware, required)?;
    for _ in 0..MAX_MAP_ATTEMPTS {
        let (map, key) = match firmware.memory_map(&mut buffer) {
            Ok(result) => result,
            Err(MapError::TooSmall(required)) => {
                buffer = map_storage(firmware, required)?;
                continue;
            }
            Err(MapError::Firmware(status)) => {
                return Err(BootError::Firmware("get memory map", status));
            }
        };
        // A successful GetMemoryMap is immediately followed by ExitBootServices.
        // On a stale key only memory allocation services may be used before retrying.
        *attempted_exit = true;
        match unsafe { firmware.exit(key) } {
            Ok(()) => {
                // No VANTHEOR IDT exists yet. Prevent maskable interrupts during handoff.
                unsafe {
                    asm!("cli", options(nomem, nostack));
                }
                return Ok((buffer, map));
            }
            Err(uefi::INVALID_PARAMETER) => continue,
            Err(status) => return Err(BootError::Firmware("ExitBootServices", status)),
        }
    }
    Err(BootError::Firmware(
        "memory map or ExitBootServices retry limit",
        uefi::LOAD_ERROR,
    ))
}

unsafe fn enter_kernel(entry: u64, stack_top: u64, boot_info: *const BootInfo) -> ! {
    // x86-64 System V: RDI holds the boot information and CALL gives RSP % 16 == 8.
    // The kernel keeps ownership of the new stack, and a return is a boot contract violation.
    unsafe {
        asm!(
            "cli",
            "cld",
            "mov rsp, rdx",
            "xor ebp, ebp",
            "call rax",
            "ud2",
            in("rax") entry,
            in("rdx") stack_top,
            in("rdi") boot_info,
            options(noreturn),
        );
    }
}

const fn widen_path<const N: usize>(ascii: &[u8; N]) -> [u16; N] {
    let mut wide = [0; N];
    let mut index = 0;
    while index < N {
        wide[index] = ascii[index] as u16;
        index += 1;
    }
    wide
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    // The UEFI loader only executes in ring 0 on this legacy-UART boot target.
    let mut serial = unsafe { SerialPort::com1() };
    let _ = writeln!(serial, "VANTHEOR loader: panic {info}");
    halt();
}

fn halt() -> ! {
    loop {
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}
