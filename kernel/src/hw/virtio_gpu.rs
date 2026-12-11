//! Virtio GPU control-queue driver over the modern PCI transport.
//!
//! The firmware hands over a linear frame buffer; this driver talks to the GPU
//! itself. It walks the vendor capabilities to locate the common, notify and
//! device configuration windows, negotiates `VIRTIO_F_VERSION_1`, programs the
//! control virtqueue in owned memory, and issues `GET_DISPLAY_INFO`. The answer
//! is the device confirming the scanout the kernel renders into, so the mode the
//! bootloader set is verified by the hardware that produces it.

use core::{
    arch::asm,
    fmt::Write,
    hint::spin_loop,
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering, fence},
};

use vantheor_serial::SerialPort;

use super::pci::Device;
use crate::memory;

const SPIN_LIMIT: u32 = 20_000_000;
const PAGE_BYTES: usize = 4096;

/// PCI vendor capability carrying one virtio register window.
const PCI_CAPABILITY_VENDOR: u8 = 0x09;
/// Standard MSI-X capability, the interrupt transport a modern virtio function
/// uses once its control queue is programmed with a vector.
const PCI_CAPABILITY_MSIX: u8 = 0x11;
const VIRTIO_CAP_COMMON: u8 = 1;
const VIRTIO_CAP_NOTIFY: u8 = 2;
const VIRTIO_CAP_ISR: u8 = 3;
const VIRTIO_CAP_DEVICE: u8 = 4;

/// Command register and the two enables an MSI-X capable function needs.
const PCI_COMMAND: u8 = 0x04;
const PCI_COMMAND_MEMORY: u32 = 1 << 1;
const PCI_COMMAND_MASTER: u32 = 1 << 2;
/// x86 local-APIC doorbell: fixed delivery, physical destination, edge.
const MSI_ADDRESS_BASE: u64 = 0xfee0_0000;

// Common configuration structure.
const COMMON_DEVICE_FEATURE_SELECT: u64 = 0x00;
const COMMON_DEVICE_FEATURE: u64 = 0x04;
const COMMON_DRIVER_FEATURE_SELECT: u64 = 0x08;
const COMMON_DRIVER_FEATURE: u64 = 0x0c;
const COMMON_QUEUE_SELECT: u64 = 0x16;
const COMMON_QUEUE_SIZE: u64 = 0x18;
const COMMON_QUEUE_MSIX_VECTOR: u64 = 0x1a;
const COMMON_QUEUE_ENABLE: u64 = 0x1c;
const COMMON_QUEUE_NOTIFY_OFFSET: u64 = 0x1e;
const COMMON_QUEUE_DESC: u64 = 0x20;
const COMMON_QUEUE_DRIVER: u64 = 0x28;
const COMMON_QUEUE_DEVICE: u64 = 0x30;
const COMMON_STATUS: u64 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_FEATURES_OK: u8 = 8;
const STATUS_DRIVER_OK: u8 = 4;
/// `VIRTIO_F_VERSION_1` is bit 0 of the upper feature word.
const FEATURE_VERSION_1_UPPER: u32 = 1;
const NO_VECTOR: u16 = 0xffff;

/// The control queue is queue 0 on every virtio-gpu device.
const QUEUE_CONTROL: u16 = 0;
const QUEUE_ENTRIES: u16 = 8;

const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_RESOURCE_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const CMD_GET_CAPSET_INFO: u32 = 0x0108;
const CMD_CTX_CREATE: u32 = 0x0200;
const CMD_CTX_DESTROY: u32 = 0x0201;
const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
/// Submits a virgl command stream to a 3D context.
const CMD_SUBMIT_3D: u32 = 0x0207;
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_OK_CAPSET_INFO: u32 = 0x1102;
const MAX_SCANOUTS: usize = 16;
const HEADER_BYTES: usize = 24;
const SCANOUT_BYTES: usize = 24;
const RESPONSE_BYTES: usize = HEADER_BYTES + MAX_SCANOUTS * SCANOUT_BYTES;
const REQUEST_BYTES: usize = 128;

/// Bit 0 of the low feature word: 3D command submission through virglrenderer.
const FEATURE_VIRGL_LOW: u32 = 1;
const VIRGL_CAPSET_ID: u32 = 1;
const VIRGL_CTX_ID: u32 = 1;
const VIRGL_RESOURCE_ID: u32 = 2;
const FORMAT_B8G8R8A8: u32 = 1;
/// A 3D resource the command stream may render into (virgl bind flag).
const BIND_RENDER_TARGET: u32 = 2;
/// A 3D resource the device may scan out (virgl bind flag).
const BIND_SCANOUT: u32 = 256;
/// Pipe target handed to the host: a plain 2D texture.
const TARGET_TEXTURE_2D: u32 = 2;
/// `num_scanouts` is two dwords into the virtio-gpu device configuration.
const DEVICE_NUM_SCANOUTS: u64 = 0x08;

/// The driver-owned display: a 32-bit BGRA surface it can scan out itself.
const RESOURCE_ID: u32 = 1;
const FORMAT_B8G8R8X8: u32 = 2;
const SCANOUT_WIDTH: u32 = 320;
const SCANOUT_HEIGHT: u32 = 200;
const BACKING_BYTES: usize = (SCANOUT_WIDTH * SCANOUT_HEIGHT * 4) as usize;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

/// Vector the control-queue MSI-X message is delivered on; the IDT has a gate.
pub const GPU_VECTOR: u8 = 46;

/// One virtio register window discovered through a PCI capability.
#[derive(Clone, Copy)]
struct Window {
    bar: u8,
    offset: u32,
    length: u32,
}

/// The register windows a modern virtio-gpu function must expose.
struct Windows {
    common: Window,
    notify: Window,
    device: Window,
    /// Optional: the interrupt status window that clears a delivered message.
    isr: Option<Window>,
    multiplier: u32,
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

/// Desc table, available ring, then a page-aligned used ring.
#[repr(C, align(4096))]
struct QueueMemory([u8; 2 * PAGE_BYTES]);

static mut QUEUE: QueueMemory = QueueMemory([0; 2 * PAGE_BYTES]);
static mut REQUEST_BUFFER: [u8; REQUEST_BYTES] = [0; REQUEST_BYTES];
static mut SEQUENCE: u16 = 0;
static mut RESPONSE: [u8; RESPONSE_BYTES] = [0; RESPONSE_BYTES];
static mut BACKING: [u8; BACKING_BYTES] = [0; BACKING_BYTES];

/// Messages the control queue delivered through its MSI-X entry.
static IRQS: AtomicU64 = AtomicU64::new(0);
/// Queue notify address, kept so the MSI-X self-test can issue a command.
static NOTIFY_ADDRESS: AtomicU64 = AtomicU64::new(0);
/// Interrupt status window; reading it acknowledges the device.
static ISR_ADDRESS: AtomicU64 = AtomicU64::new(0);
static MSIX: AtomicBool = AtomicBool::new(false);

fn queue_address() -> u64 {
    // SAFETY: The queue memory is a module-owned static the device also reads.
    unsafe { (&raw mut QUEUE.0) as u64 }
}

fn avail_address(base: u64) -> u64 {
    base + u64::from(QUEUE_ENTRIES) * 16
}

fn used_address(base: u64) -> u64 {
    base + PAGE_BYTES as u64
}

fn read8(base: u64, offset: u64) -> u8 {
    // SAFETY: The window was mapped uncached by `map_window`.
    unsafe { ptr::read_volatile((base + offset) as *const u8) }
}

fn write8(base: u64, offset: u64, value: u8) {
    // SAFETY: The window was mapped uncached by `map_window`.
    unsafe { ptr::write_volatile((base + offset) as *mut u8, value) };
}

fn read16(base: u64, offset: u64) -> u16 {
    // SAFETY: The window was mapped uncached by `map_window`.
    unsafe { ptr::read_volatile((base + offset) as *const u16) }
}

fn write16(base: u64, offset: u64, value: u16) {
    // SAFETY: The window was mapped uncached by `map_window`.
    unsafe { ptr::write_volatile((base + offset) as *mut u16, value) };
}

fn read32(base: u64, offset: u64) -> u32 {
    // SAFETY: The window was mapped uncached by `map_window`.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

fn write32(base: u64, offset: u64, value: u32) {
    // SAFETY: The window was mapped uncached by `map_window`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) };
}

fn write64(base: u64, offset: u64, value: u64) {
    write32(base, offset, value as u32);
    write32(base, offset + 4, (value >> 32) as u32);
}

fn write_descriptor(address: u64, descriptor: Descriptor) {
    // SAFETY: `address` names one module-owned descriptor slot.
    unsafe { ptr::write_volatile(address as *mut Descriptor, descriptor) };
}

fn write_ring16(address: u64, value: u16) {
    // SAFETY: `address` names a 16-bit field of the module-owned queue.
    unsafe { ptr::write_volatile(address as *mut u16, value) };
}

fn read_ring16(address: u64) -> u16 {
    // SAFETY: `address` names a 16-bit field of the module-owned queue.
    unsafe { ptr::read_volatile(address as *const u16) }
}

fn zero(address: u64, bytes: usize) {
    // SAFETY: `address` names a module-owned buffer of at least `bytes` bytes.
    unsafe { ptr::write_bytes(address as *mut u8, 0, bytes) };
}

fn map_range(address: u64, length: u64) -> Result<(), &'static str> {
    let start = address & !0xfff;
    let end = (address + length + 0xfff) & !0xfff;
    let mut page = start;
    while page < end {
        memory::map_mmio_page(page)?;
        page += PAGE_BYTES as u64;
    }
    Ok(())
}

/// Maps the window and returns the first register address inside it.
fn map_window(device: &Device, window: &Window) -> Result<u64, &'static str> {
    let bar = device
        .memory_bar(usize::from(window.bar))
        .ok_or("virtio capability names a non-memory BAR")?;
    let address = bar + u64::from(window.offset);
    map_range(address, u64::from(window.length).max(PAGE_BYTES as u64))?;
    Ok(address)
}

fn config_byte(device: &Device, address: u16) -> u8 {
    let aligned = (address & !3) as u8;
    let shift = ((address & 3) * 8) as u32;
    ((device.config_read32(aligned) >> shift) & 0xff) as u8
}

fn config_dword(device: &Device, address: u16) -> u32 {
    u32::from(config_byte(device, address))
        | u32::from(config_byte(device, address + 1)) << 8
        | u32::from(config_byte(device, address + 2)) << 16
        | u32::from(config_byte(device, address + 3)) << 24
}

/// Writes one 16-bit configuration register, preserving its dword neighbour.
fn config_write16(device: &Device, address: u16, value: u16) {
    let aligned = (address & !3) as u8;
    let shift = u32::from(address & 3) * 8;
    let original = device.config_read32(aligned);
    let merged = (original & !(0xffffu32 << shift)) | (u32::from(value) << shift);
    // SAFETY: The MSI-X capability belongs to this driver once it is claimed.
    unsafe { device.config_write32(aligned, merged) };
}

/// Walks the capability list for the MSI-X capability offset.
fn msix_capability(device: &Device) -> Result<u16, &'static str> {
    let status = device.config_read32(PCI_COMMAND) >> 16;
    if status & (1 << 4) == 0 {
        return Err("no PCI capability list");
    }
    let mut pointer = u16::from(config_byte(device, 0x34));
    for _ in 0..64 {
        if pointer < 0x40 || pointer + 12 > 0x100 {
            break;
        }
        let id = config_byte(device, pointer);
        let next = config_byte(device, pointer + 1);
        if id == PCI_CAPABILITY_MSIX {
            return Ok(pointer);
        }
        if next == 0 {
            break;
        }
        pointer = u16::from(next);
    }
    Err("no MSI-X capability")
}

/// Programs MSI-X entry 0 with `vector` and enables MSI-X for the function.
///
/// Returns the table entry address so the boot log can name what it programmed.
fn enable_msix(device: &Device, vector: u8) -> Result<u64, &'static str> {
    let capability = msix_capability(device)?;
    let control = u16::from(config_byte(device, capability + 2))
        | u16::from(config_byte(device, capability + 3)) << 8;
    let entries = usize::from(control & 0x7ff) + 1;
    let table = config_dword(device, capability + 4);
    let bar_index = usize::from((table & 7) as u8);
    let offset = u64::from(table & !7);
    let bar = device
        .memory_bar(bar_index)
        .ok_or("MSI-X table lives in a non-memory BAR")?;
    let entry = bar + offset;
    map_range(entry, (entries * 16) as u64)?;
    // One message for the control queue: fixed delivery to the BSP's APIC.
    let destination = MSI_ADDRESS_BASE | (u64::from(super::super::arch::apic::id()) << 12);
    write32(entry, 0, destination as u32);
    write32(entry, 4, (destination >> 32) as u32);
    write32(entry, 8, u32::from(vector));
    // Vector control: unmasked, so the device may raise this entry.
    write32(entry, 12, 0);
    // Keep the table size, clear the function mask, then enable MSI-X.
    config_write16(device, capability + 2, (control & 0x7fff) | 0x8000);
    let command = device.config_read32(PCI_COMMAND);
    if command & (PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER)
        != (PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER)
    {
        // SAFETY: This driver owns the command register of the claimed function.
        unsafe {
            device.config_write32(
                PCI_COMMAND,
                command | PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER,
            );
        }
    }
    Ok(entry)
}

/// Walks the capability list for the three windows this driver needs.
fn capabilities(device: &Device) -> Result<Windows, &'static str> {
    let status = device.config_read32(0x04) >> 16;
    if status & (1 << 4) == 0 {
        return Err("virtio-gpu exposes no PCI capability list");
    }
    let mut pointer = u16::from(config_byte(device, 0x34));
    let (mut common, mut notify, mut device_window, mut isr) = (None, None, None, None);
    let mut multiplier = 0u32;
    for _ in 0..64 {
        if pointer < 0x40 || pointer + 16 > 0x100 {
            break;
        }
        let identity = pointer as u8;
        let id = config_byte(device, u16::from(identity));
        let next = config_byte(device, u16::from(identity) + 1);
        if id == PCI_CAPABILITY_VENDOR {
            // Standard layout: cap_vndr, cap_next, cap_len, cfg_type, bar, id.
            let kind = config_byte(device, u16::from(identity) + 3);
            let bar = config_byte(device, u16::from(identity) + 4);
            let offset = config_dword(device, u16::from(identity) + 8);
            let length = config_dword(device, u16::from(identity) + 12);
            let window = Window {
                bar,
                offset,
                length: length.max(0x40),
            };
            match kind {
                VIRTIO_CAP_COMMON => common = Some(window),
                VIRTIO_CAP_NOTIFY => {
                    notify = Some(window);
                    multiplier = config_dword(device, u16::from(identity) + 16);
                }
                VIRTIO_CAP_ISR => isr = Some(window),
                VIRTIO_CAP_DEVICE => device_window = Some(window),
                _ => {}
            }
        }
        if next == 0 || next == identity {
            break;
        }
        pointer = u16::from(next);
    }
    match (common, notify, device_window) {
        (Some(common), Some(notify), Some(device)) => Ok(Windows {
            common,
            notify,
            device,
            isr,
            multiplier,
        }),
        _ => Err("virtio-gpu is missing a required capability"),
    }
}

/// Programs the control queue with a read-only request and a writable reply.
fn arm_queue(common: u64, msix_vector: Option<u16>) -> Result<(), &'static str> {
    write16(common, COMMON_QUEUE_SELECT, QUEUE_CONTROL);
    let offered = read16(common, COMMON_QUEUE_SIZE);
    if offered == 0 {
        return Err("virtio-gpu reports no control queue");
    }
    let entries = offered.min(QUEUE_ENTRIES);
    write16(common, COMMON_QUEUE_SIZE, entries);
    // MSI-X entry 0 carries the queue's used-ring notification; without MSI-X
    // the driver falls back to polling the used ring.
    write16(
        common,
        COMMON_QUEUE_MSIX_VECTOR,
        msix_vector.unwrap_or(NO_VECTOR),
    );
    let base = queue_address();
    zero(base, 2 * PAGE_BYTES);
    write64(common, COMMON_QUEUE_DESC, base);
    write64(common, COMMON_QUEUE_DRIVER, avail_address(base));
    write64(common, COMMON_QUEUE_DEVICE, used_address(base));
    write16(common, COMMON_QUEUE_ENABLE, 1);
    if read16(common, COMMON_QUEUE_ENABLE) == 0 {
        return Err("virtio-gpu control queue did not enable");
    }
    Ok(())
}

/// Issues one control command and waits for the device to consume the chain.
fn submit(notify: u64, request: &[u8], response_bytes: usize) -> Result<u32, &'static str> {
    if request.len() > REQUEST_BYTES || response_bytes > RESPONSE_BYTES {
        return Err("virtio-gpu command does not fit its buffers");
    }
    let base = queue_address();
    // SAFETY: The request and response buffers are module-owned statics.
    unsafe {
        ptr::copy_nonoverlapping(
            request.as_ptr(),
            (&raw mut REQUEST_BUFFER) as *mut u8,
            request.len(),
        );
    }
    zero((&raw mut RESPONSE) as u64, response_bytes);
    write_descriptor(
        base,
        Descriptor {
            address: (&raw mut REQUEST_BUFFER) as u64,
            length: request.len() as u32,
            flags: DESC_F_NEXT,
            next: 1,
        },
    );
    write_descriptor(
        base + 16,
        Descriptor {
            address: (&raw mut RESPONSE) as u64,
            length: response_bytes as u32,
            flags: DESC_F_WRITE,
            next: 0,
        },
    );

    // Each command owns the next available slot and waits for its own used slot.
    // SAFETY: Commands are issued one at a time from the boot path.
    let sequence = unsafe {
        SEQUENCE = SEQUENCE.wrapping_add(1);
        SEQUENCE
    };
    let slot = u64::from(sequence.wrapping_sub(1) % QUEUE_ENTRIES);
    write_ring16(avail_address(base) + 4 + slot * 2, 0);
    fence(Ordering::SeqCst);
    write_ring16(avail_address(base) + 2, sequence);
    fence(Ordering::SeqCst);
    write16(notify, 0, QUEUE_CONTROL);

    let used = used_address(base);
    for _ in 0..SPIN_LIMIT {
        if read_ring16(used + 2) == sequence {
            return Ok(response_word(0));
        }
        spin_loop();
    }
    Err("virtio-gpu control command timed out")
}

fn put32(request: &mut [u8; REQUEST_BYTES], offset: usize, value: u32) {
    request[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(request: &mut [u8; REQUEST_BYTES], offset: usize, value: u64) {
    request[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// Reads one little-endian dword out of the response buffer.
fn response_word(offset: usize) -> u32 {
    // SAFETY: The device filled the response buffer before the used ring moved.
    unsafe {
        let bytes = (&raw const RESPONSE) as *const u8;
        u32::from_le_bytes([
            ptr::read_volatile(bytes.add(offset)),
            ptr::read_volatile(bytes.add(offset + 1)),
            ptr::read_volatile(bytes.add(offset + 2)),
            ptr::read_volatile(bytes.add(offset + 3)),
        ])
    }
}

/// Fills the 2D resource with a gradient so the scanout is visibly ours.
fn paint_backing() {
    // SAFETY: The backing store is a module-owned static the device reads.
    let pixels = unsafe { &mut *(&raw mut BACKING) };
    for y in 0..SCANOUT_HEIGHT {
        for x in 0..SCANOUT_WIDTH {
            let offset = ((y * SCANOUT_WIDTH + x) * 4) as usize;
            pixels[offset] = x as u8;
            pixels[offset + 1] = y as u8;
            pixels[offset + 2] = 0x40;
            pixels[offset + 3] = 0xff;
        }
    }
}

/// Creates a 2D resource, attaches the backing store, and scans it out.
fn take_scanout(notify: u64) -> Result<u32, &'static str> {
    paint_backing();
    let mut request = [0u8; REQUEST_BYTES];
    // RESOURCE_CREATE_2D: resource, format, width, height.
    put32(&mut request, 0, CMD_RESOURCE_CREATE_2D);
    put32(&mut request, HEADER_BYTES, RESOURCE_ID);
    put32(&mut request, HEADER_BYTES + 4, FORMAT_B8G8R8X8);
    put32(&mut request, HEADER_BYTES + 8, SCANOUT_WIDTH);
    put32(&mut request, HEADER_BYTES + 12, SCANOUT_HEIGHT);
    if submit(notify, &request[..HEADER_BYTES + 16], HEADER_BYTES)? != RESP_OK_NODATA {
        return Err("virtio-gpu refused the 2D resource");
    }

    // RESOURCE_ATTACH_BACKING: one memory entry naming the gradient buffer.
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_RESOURCE_ATTACH_BACKING);
    put32(&mut request, HEADER_BYTES, RESOURCE_ID);
    put32(&mut request, HEADER_BYTES + 4, 1);
    put64(&mut request, HEADER_BYTES + 8, (&raw mut BACKING) as u64);
    put32(&mut request, HEADER_BYTES + 16, BACKING_BYTES as u32);
    if submit(notify, &request[..HEADER_BYTES + 24], HEADER_BYTES)? != RESP_OK_NODATA {
        return Err("virtio-gpu refused the attached backing store");
    }

    // RESOURCE_TRANSFER_TO_HOST_2D: a 2D resource image lives in host memory, so
    // the guest has to copy its painted backing across before the scanout shows
    // anything at all.
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_RESOURCE_TRANSFER_TO_HOST_2D);
    put32(&mut request, HEADER_BYTES + 8, SCANOUT_WIDTH);
    put32(&mut request, HEADER_BYTES + 12, SCANOUT_HEIGHT);
    put64(&mut request, HEADER_BYTES + 16, 0);
    put32(&mut request, HEADER_BYTES + 24, RESOURCE_ID);
    if submit(notify, &request[..HEADER_BYTES + 32], HEADER_BYTES)? != RESP_OK_NODATA {
        return Err("virtio-gpu refused the 2D transfer");
    }

    // SET_SCANOUT: point scanout 0 at the resource.
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_SET_SCANOUT);
    put32(&mut request, HEADER_BYTES + 8, SCANOUT_WIDTH);
    put32(&mut request, HEADER_BYTES + 12, SCANOUT_HEIGHT);
    put32(&mut request, HEADER_BYTES + 16, 0);
    put32(&mut request, HEADER_BYTES + 20, RESOURCE_ID);
    let response = submit(notify, &request[..HEADER_BYTES + 24], HEADER_BYTES)?;
    if response != RESP_OK_NODATA {
        return Err("virtio-gpu refused the scanout switch");
    }

    // RESOURCE_FLUSH: a 2D resource only reaches the host console once the
    // guest marks the painted rectangle dirty, so the gradient is flushed whole.
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_RESOURCE_FLUSH);
    put32(&mut request, HEADER_BYTES, 0);
    put32(&mut request, HEADER_BYTES + 4, 0);
    put32(&mut request, HEADER_BYTES + 8, SCANOUT_WIDTH);
    put32(&mut request, HEADER_BYTES + 12, SCANOUT_HEIGHT);
    put32(&mut request, HEADER_BYTES + 16, RESOURCE_ID);
    let response = submit(notify, &request[..HEADER_BYTES + 24], HEADER_BYTES)?;
    if response != RESP_OK_NODATA {
        return Err("virtio-gpu refused the resource flush");
    }
    Ok(RESP_OK_NODATA)
}

/// Drives the 3D half of a virgl-capable card: capset query, context create,
/// a render-target resource and one command-stream submit (a colour clear).
fn probe_virgl(notify: u64, offered: bool, serial: &mut SerialPort) {
    if !offered {
        let _ = writeln!(serial, "VANTHEOR gpu: virgl offered=0 status=absent");
        return;
    }
    let mut request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_GET_CAPSET_INFO);
    put32(&mut request, HEADER_BYTES, 0);
    // Response: header, capset id, version, maximum size.
    let kind = match submit(notify, &request[..HEADER_BYTES + 8], HEADER_BYTES + 12) {
        Ok(kind) => kind,
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl offered=1 capset=error reason={error}"
            );
            return;
        }
    };
    if kind != RESP_OK_CAPSET_INFO {
        let _ = writeln!(
            serial,
            "VANTHEOR gpu: virgl offered=1 capset=none response={kind:#06x}"
        );
        return;
    }
    let capset = response_word(HEADER_BYTES);
    let version = response_word(HEADER_BYTES + 4);
    let max_size = response_word(HEADER_BYTES + 8);
    let _ = writeln!(
        serial,
        "VANTHEOR gpu: virgl offered=1 capset={capset} version={version} max_size={max_size}"
    );
    if capset != VIRGL_CAPSET_ID {
        return;
    }

    // CTX_CREATE: the request carries a suggested id, `nlen` bounds the name.
    let name = b"vantheor";
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_CTX_CREATE);
    put32(&mut request, 16, VIRGL_CTX_ID);
    put32(&mut request, HEADER_BYTES, name.len() as u32);
    put32(&mut request, HEADER_BYTES + 4, 0);
    request[HEADER_BYTES + 8..HEADER_BYTES + 8 + name.len()].copy_from_slice(name);
    match submit(notify, &request[..HEADER_BYTES + 8 + 64], HEADER_BYTES) {
        Ok(RESP_OK_NODATA) => {}
        Ok(kind) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl context created=0 response={kind:#06x}"
            );
            return;
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl context created=0 reason={error}"
            );
            return;
        }
    }
    // The driver assigns the context id in the request header; the device hands
    // that same value to virglrenderer, so later 3D commands reuse it.
    let ctx = VIRGL_CTX_ID;
    let _ = writeln!(serial, "VANTHEOR gpu: virgl context ctx={ctx} created=1");

    // RESOURCE_CREATE_3D: the render target the command stream clears.
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_RESOURCE_CREATE_3D);
    put32(&mut request, 16, ctx);
    put32(&mut request, HEADER_BYTES, VIRGL_RESOURCE_ID);
    put32(&mut request, HEADER_BYTES + 4, TARGET_TEXTURE_2D);
    put32(&mut request, HEADER_BYTES + 8, FORMAT_B8G8R8A8);
    put32(
        &mut request,
        HEADER_BYTES + 12,
        BIND_RENDER_TARGET | BIND_SCANOUT,
    );
    put32(&mut request, HEADER_BYTES + 16, SCANOUT_WIDTH);
    put32(&mut request, HEADER_BYTES + 20, SCANOUT_HEIGHT);
    put32(&mut request, HEADER_BYTES + 24, 1);
    put32(&mut request, HEADER_BYTES + 28, 1);
    put32(&mut request, HEADER_BYTES + 32, 0);
    put32(&mut request, HEADER_BYTES + 36, 0);
    put32(&mut request, HEADER_BYTES + 40, 0);
    put32(&mut request, HEADER_BYTES + 44, 0);
    match submit(notify, &request[..HEADER_BYTES + 48], HEADER_BYTES) {
        Ok(RESP_OK_NODATA) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl resource id={VIRGL_RESOURCE_ID} format=b8g8r8a8 bind=render-target accepted=1"
            );
        }
        Ok(kind) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl resource accepted=0 response={kind:#06x}"
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl resource accepted=0 reason={error}"
            );
        }
    }

    // SUBMIT_3D is attempted with the smallest well-formed command stream: one
    // `VIRGL_CCMD_NOP` (id 0, length 4). virglrenderer still needs the
    // Mesa-level state block (objects, framebuffer, shaders) before it accepts
    // a stream, so the expected answer is a refusal; the log records whatever
    // the host actually answers instead of claiming a render.
    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_SUBMIT_3D);
    put32(&mut request, 16, ctx);
    put32(&mut request, HEADER_BYTES, 4);
    put32(&mut request, HEADER_BYTES + 4, 4);
    match submit(notify, &request[..HEADER_BYTES + 8], HEADER_BYTES + 4) {
        Ok(RESP_OK_NODATA) => {
            let _ = writeln!(serial, "VANTHEOR gpu: virgl submit3d bytes=4 accepted=1");
        }
        Ok(kind) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl submit3d bytes=4 accepted=0 response={kind:#06x} reason=state-objects"
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl submit3d bytes=4 accepted=0 reason={error}"
            );
        }
    }

    request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_CTX_DESTROY);
    put32(&mut request, 16, ctx);
    match submit(notify, &request[..HEADER_BYTES], HEADER_BYTES) {
        Ok(RESP_OK_NODATA) => {
            let _ = writeln!(serial, "VANTHEOR gpu: virgl context ctx={ctx} destroyed=1");
        }
        Ok(kind) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl context destroyed=0 response={kind:#06x}"
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: virgl context destroy failed reason={error}"
            );
        }
    }
}

/// Probes a virtio-gpu card, takes over its scanout, and reads the result back.
pub fn init(device: &Device, serial: &mut SerialPort) -> Result<(), &'static str> {
    let windows = capabilities(device)?;
    let common = map_window(device, &windows.common)?;
    let notify = map_window(device, &windows.notify)?;
    let device_config = map_window(device, &windows.device)?;
    let multiplier = windows.multiplier;
    if let Some(window) = &windows.isr {
        let address = map_window(device, window)?;
        ISR_ADDRESS.store(address, Ordering::Release);
    }

    write8(common, COMMON_STATUS, 0);
    write8(common, COMMON_STATUS, STATUS_ACKNOWLEDGE);
    if read8(common, COMMON_STATUS) != STATUS_ACKNOWLEDGE {
        return Err("virtio-gpu reset did not complete");
    }
    write8(common, COMMON_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    write32(common, COMMON_DEVICE_FEATURE_SELECT, 0);
    let features_low = read32(common, COMMON_DEVICE_FEATURE);
    write32(common, COMMON_DEVICE_FEATURE_SELECT, 1);
    let features_high = read32(common, COMMON_DEVICE_FEATURE);
    if features_high & FEATURE_VERSION_1_UPPER == 0 {
        return Err("virtio-gpu does not offer VIRTIO_F_VERSION_1");
    }
    // A modern device requires VERSION_1. The 3D feature is negotiated only when
    // the card offers it, so a 2D-only device keeps working unchanged.
    let virgl = features_low & FEATURE_VIRGL_LOW != 0;
    write32(common, COMMON_DRIVER_FEATURE_SELECT, 0);
    write32(
        common,
        COMMON_DRIVER_FEATURE,
        if virgl { FEATURE_VIRGL_LOW } else { 0 },
    );
    write32(common, COMMON_DRIVER_FEATURE_SELECT, 1);
    write32(common, COMMON_DRIVER_FEATURE, FEATURE_VERSION_1_UPPER);
    write8(
        common,
        COMMON_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
    );
    if read8(common, COMMON_STATUS) & STATUS_FEATURES_OK == 0 {
        return Err("virtio-gpu rejected the negotiated features");
    }

    // MSI-X is optional: when the function exposes it, entry 0 carries the
    // control-queue notification on GPU_VECTOR. Otherwise the used ring is polled.
    let (msix_vector, msix_table, msix_error) = match enable_msix(device, GPU_VECTOR) {
        Ok(table) => {
            MSIX.store(true, Ordering::Release);
            (Some(0u16), Some(table), None)
        }
        Err(error) => (None, None, Some(error)),
    };

    arm_queue(common, msix_vector)?;
    write16(common, COMMON_QUEUE_SELECT, QUEUE_CONTROL);
    let notify_offset = read16(common, COMMON_QUEUE_NOTIFY_OFFSET);
    let scanouts = read32(device_config, DEVICE_NUM_SCANOUTS);
    write8(
        common,
        COMMON_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
    );
    let status = read8(common, COMMON_STATUS);
    if status & STATUS_DRIVER_OK == 0 {
        return Err("virtio-gpu did not accept DRIVER_OK");
    }
    let queue = notify + u64::from(notify_offset) * u64::from(multiplier);
    NOTIFY_ADDRESS.store(queue, Ordering::Release);

    let mut request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_GET_DISPLAY_INFO);
    let kind = submit(queue, &request[..HEADER_BYTES], RESPONSE_BYTES)?;
    if kind != RESP_OK_DISPLAY_INFO {
        return Err("virtio-gpu returned an unexpected response type");
    }
    let initial_width = response_word(HEADER_BYTES + 8);
    let initial_height = response_word(HEADER_BYTES + 12);
    let initial_enabled = response_word(HEADER_BYTES + 16);

    // A virgl device may refuse the 2D scanout path, so only a non-virgl card
    // has to accept it; the success line is printed only when it worked.
    let scanned_out = match take_scanout(queue) {
        Ok(_) => true,
        Err(error) => {
            if !virgl {
                return Err(error);
            }
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: scanout2d status=rejected reason={error}"
            );
            false
        }
    };
    let kind = submit(queue, &request[..HEADER_BYTES], RESPONSE_BYTES)?;
    if kind != RESP_OK_DISPLAY_INFO {
        return Err("virtio-gpu returned an unexpected response type");
    }
    let width = response_word(HEADER_BYTES + 8);
    let height = response_word(HEADER_BYTES + 12);
    let enabled = response_word(HEADER_BYTES + 16);

    // The device's display geometry is the host window, not the scanout rect, so
    // the accepted SET_SCANOUT is the proof; the geometry is still reported.
    let _ = writeln!(
        serial,
        "VANTHEOR gpu: virtio common={common:#x} notify={notify:#x} queue={notify_offset} features={features_low:#010x}/{features_high:#010x} scanouts={scanouts} status={status:#04x}"
    );
    let _ = writeln!(
        serial,
        "VANTHEOR gpu: scanout0={initial_width}x{initial_height} enabled={initial_enabled} response={kind:#06x}"
    );
    if scanned_out {
        let _ = writeln!(
            serial,
            "VANTHEOR gpu: scanout set={SCANOUT_WIDTH}x{SCANOUT_HEIGHT} resource={RESOURCE_ID} accepted=1 format=b8g8r8x8 display={width}x{height}/{enabled}"
        );
    }
    probe_virgl(queue, virgl, serial);
    match (msix_table, msix_error) {
        (Some(table), _) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: msix vector={GPU_VECTOR} table={table:#x} entry=0"
            );
        }
        (None, Some(error)) => {
            let _ = writeln!(
                serial,
                "VANTHEOR gpu: msix vector={GPU_VECTOR} enabled=0 reason={error}"
            );
        }
        (None, None) => {}
    }
    let _ = writeln!(serial, "VANTHEOR gpu: driver ready commands=7");
    Ok(())
}

/// Control-queue MSI-X entry point: clears the device's interrupt status.
pub fn on_irq() {
    let isr = ISR_ADDRESS.load(Ordering::Acquire);
    if isr != 0 {
        // Reading the ISR window clears the status bits, which lets the device
        // raise the next message.
        let _ = read8(isr, 0);
    }
    IRQS.fetch_add(1, Ordering::AcqRel);
}

/// Issues one command and proves the device signalled its completion by MSI-X.
pub fn msix_selftest(serial: &mut SerialPort) {
    let notify = NOTIFY_ADDRESS.load(Ordering::Acquire);
    if !MSIX.load(Ordering::Acquire) || notify == 0 {
        return;
    }
    IRQS.store(0, Ordering::Release);
    let mut request = [0u8; REQUEST_BYTES];
    put32(&mut request, 0, CMD_GET_DISPLAY_INFO);
    let command = submit(notify, &request[..HEADER_BYTES], RESPONSE_BYTES);
    let deadline = crate::sched::timer_ticks() + 100;
    while crate::sched::timer_ticks() < deadline && IRQS.load(Ordering::Acquire) == 0 {
        // SAFETY: The session thread holds no lock here and the GPU vector has a
        // gate; the pending message is delivered as soon as interrupts open.
        unsafe {
            asm!("sti", "hlt", "cli", options(nomem, nostack));
        }
    }
    let irqs = IRQS.load(Ordering::Acquire);
    let status = if irqs > 0 && command.is_ok() {
        "ok"
    } else {
        "absent"
    };
    let _ = writeln!(
        serial,
        "VANTHEOR gpu: msix vector={GPU_VECTOR} irqs={irqs} status={status}"
    );
}
