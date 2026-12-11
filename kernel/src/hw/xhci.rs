//! xHCI host controller and USB HID boot-protocol input.
//!
//! The controller is taken through the sequence a production driver performs:
//! halt and reset through USBCMD, a device context array with a command ring and
//! an event ring in owned memory, one port reset, `ENABLE SLOT`, `ADDRESS
//! DEVICE`, real descriptor reads, `SET_CONFIG`, and the HID boot protocol on
//! the interrupt endpoint. The session loop polls the event ring because this
//! kernel routes no MSI-X or INTx line for the controller, so no interrupt path
//! exists to hide behind: every report is fetched from the device's transfer
//! ring and translated into the same key and pointer events the PS/2 driver
//! produces.

use core::{fmt::Write, hint::spin_loop, ptr};

use vantheor_serial::SerialPort;

use super::pci::Device;
use crate::{input, memory};

const SPIN_LIMIT: u32 = 20_000_000;
const MAX_SLOTS: usize = 64;
const MAX_PORTS: u8 = 16;
/// TRBs per command and transfer ring, including the link TRB at the end.
const RING_TRBS: usize = 16;
const EVENT_TRBS: usize = 64;
const CONTEXT_MAX: usize = 64;
const CONTEXT_BYTES: usize = 2048;

// Operational registers, relative to `op` (BAR + CAPLENGTH).
const OP_USBCMD: u64 = 0x00;
const OP_USBSTS: u64 = 0x04;
const OP_CRCR: u64 = 0x18;
const OP_DCBAAP: u64 = 0x30;
const OP_CONFIG: u64 = 0x38;
const OP_PORTS: u64 = 0x400;

// Interrupter 0 registers, relative to `rt` (BAR + RTSOFF). The runtime base
// starts with MFINDEX; the first interrupter register set begins at 0x20.
const RT_ERSTSZ: u64 = 0x28;
const RT_ERSTBA: u64 = 0x30;
const RT_ERDP: u64 = 0x38;

const USBCMD_RUN: u32 = 1 << 0;
const USBCMD_RESET: u32 = 1 << 1;
const USBSTS_HALTED: u32 = 1 << 0;
const USBSTS_READY: u32 = 1 << 11;

const PORT_CCS: u32 = 1 << 0;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_PLS: u32 = 0xf << 5;
const PORT_PRC: u32 = 1 << 21;
const PORT_CHANGE: u32 = 1 << 17 | 1 << 18 | 1 << 19 | 1 << 20 | 1 << 21 | 1 << 22 | 1 << 23;
const PORT_SPEED_SHIFT: u32 = 10;

// TRB types.
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_TRANSFER_EVENT: u32 = 32;
const TRB_COMMAND_COMPLETION: u32 = 33;
const TRB_PORT_STATUS_CHANGE: u32 = 34;

const TRB_TYPE_SHIFT: u32 = 10;
/// Transfer event/command completion: success and short packet.
const CC_SUCCESS: u32 = 1;
const CC_SHORT_PACKET: u32 = 13;

const EP_CONTROL: u32 = 4;
const EP_INTERRUPT_IN: u32 = 7;
/// Device context index of the first interrupt IN endpoint (EP1 IN).
const DCI_INTERRUPT: u32 = 3;

const HID_KEYBOARD: u8 = 1;
const HID_MOUSE: u8 = 2;

/// One transfer request block: 16 bytes shared by every ring.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Trb {
    parameter: u64,
    status: u32,
    control: u32,
}

impl Trb {
    const ZERO: Self = Self {
        parameter: 0,
        status: 0,
        control: 0,
    };

    fn kind(&self) -> u32 {
        (self.control >> TRB_TYPE_SHIFT) & 0x3f
    }

    fn completion(&self) -> u32 {
        self.status >> 24
    }

    fn residual(&self) -> u32 {
        self.status & 0x00ff_ffff
    }
}

#[repr(C, align(64))]
struct Dcbaa([u64; MAX_SLOTS]);
#[repr(C, align(64))]
struct Ring([Trb; RING_TRBS]);
#[repr(C, align(64))]
struct EventRing([Trb; EVENT_TRBS]);
#[repr(C, align(64))]
struct SegmentTable([u32; 4]);
#[repr(C, align(64))]
struct Context([u8; CONTEXT_BYTES]);
#[repr(C, align(64))]
struct Buffer([u8; 512]);

static mut DCBAA: Dcbaa = Dcbaa([0; MAX_SLOTS]);
static mut COMMANDS: Ring = Ring([Trb::ZERO; RING_TRBS]);
static mut CONTROL: Ring = Ring([Trb::ZERO; RING_TRBS]);
static mut REPORTS_RING: Ring = Ring([Trb::ZERO; RING_TRBS]);
static mut EVENTS: EventRing = EventRing([Trb::ZERO; EVENT_TRBS]);
static mut SEGMENTS: SegmentTable = SegmentTable([0; 4]);
static mut INPUT_CONTEXT: Context = Context([0; CONTEXT_BYTES]);
static mut DEVICE_CONTEXT: Context = Context([0; CONTEXT_BYTES]);
static mut DATA: Buffer = Buffer([0; 512]);

/// Runtime state of the probed controller.
#[derive(Clone, Copy)]
struct Controller {
    rt: u64,
    db: u64,
    context: usize,
    slots: u8,
    ports: u8,
    /// Slot assigned by `ENABLE SLOT`, zero when no device was addressed.
    slot: u8,
    /// HID kind of the configured interface.
    hid: u8,
    packet: u16,
    report: u16,
    cmd_index: usize,
    cmd_cycle: u32,
    ctl_index: usize,
    ctl_cycle: u32,
    ep_index: usize,
    ep_cycle: u32,
    evt_index: usize,
    evt_cycle: u32,
    /// Key codes of the previous boot keyboard report, for edge detection.
    previous: [u8; 6],
    buttons: u8,
    failures: u32,
    /// Identity and interface class of the addressed USB function.
    vendor: u16,
    product: u16,
    class: u32,
}

impl Controller {
    const EMPTY: Self = Self {
        rt: 0,
        db: 0,
        context: 32,
        slots: 0,
        ports: 0,
        slot: 0,
        hid: 0,
        packet: 0,
        report: 0,
        cmd_index: 0,
        cmd_cycle: 1,
        ctl_index: 0,
        ctl_cycle: 1,
        ep_index: 0,
        ep_cycle: 1,
        evt_index: 0,
        evt_cycle: 1,
        previous: [0; 6],
        buttons: 0,
        failures: 0,
        vendor: 0,
        product: 0,
        class: 0,
    };
}

/// The probed controller, once its rings are live.
static CONTROLLER: crate::sync::IrqLock<Option<Controller>> = crate::sync::IrqLock::new(None);
static REPORTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Number of HID reports delivered by the controller.
pub fn reports() -> u64 {
    REPORTS.load(core::sync::atomic::Ordering::SeqCst)
}

/// True when a HID interface was configured and its endpoint is armed.
pub fn ready() -> bool {
    CONTROLLER
        .lock()
        .is_some_and(|controller| controller.slot != 0 && controller.hid != 0)
}

/// Identity and interface class of the configured USB function.
///
/// The class is packed as `base<<16 | subclass<<8 | protocol`, the same shape
/// the driver registry uses for PCI functions.
pub fn attached() -> Option<(u16, u16, u32)> {
    CONTROLLER.lock().as_ref().and_then(|controller| {
        (controller.slot != 0).then_some((controller.vendor, controller.product, controller.class))
    })
}

/// Slot the configured USB function occupies, zero when nothing is addressed.
pub fn slot() -> u8 {
    CONTROLLER.lock().map_or(0, |controller| controller.slot)
}

fn read32(base: u64, offset: u64) -> u32 {
    // SAFETY: The controller register block was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

fn write32(base: u64, offset: u64, value: u32) {
    // SAFETY: The controller register block was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) };
}

fn write64(base: u64, offset: u64, value: u64) {
    write32(base, offset, value as u32);
    write32(base, offset + 4, (value >> 32) as u32);
}

fn read_memory32(address: u64) -> u32 {
    // SAFETY: `address` names a module-owned static the controller also reads.
    unsafe { ptr::read_volatile(address as *const u32) }
}

fn write_memory32(address: u64, value: u32) {
    // SAFETY: `address` names a module-owned static the controller also reads.
    unsafe { ptr::write_volatile(address as *mut u32, value) };
}

fn write_memory64(address: u64, value: u64) {
    write_memory32(address, value as u32);
    write_memory32(address + 4, (value >> 32) as u32);
}

fn zero(address: u64, bytes: usize) {
    // SAFETY: `address` names a module-owned static of at least `bytes` bytes.
    unsafe { ptr::write_bytes(address as *mut u8, 0, bytes) };
}

fn wait_bits(base: u64, offset: u64, mask: u32, set: bool) -> bool {
    let mut spins = 0u32;
    while (read32(base, offset) & mask != 0) != set {
        if spins == SPIN_LIMIT {
            return false;
        }
        spins += 1;
        spin_loop();
    }
    true
}

fn map(base: u64, span: u64) -> Result<(), &'static str> {
    let start = base & !0xfff;
    let end = (base + span + 0xfff) & !0xfff;
    let mut page = start;
    while page < end {
        memory::map_mmio_page(page)?;
        page += 4096;
    }
    Ok(())
}

/// Appends one TRB to a ring and advances it, rewriting the link TRB when the
/// producer wraps so the controller sees the new cycle state.
fn push(base: u64, index: &mut usize, cycle: &mut u32, mut trb: Trb) {
    trb.control = (trb.control & !1) | *cycle;
    // SAFETY: `base` names a module-owned ring of RING_TRBS entries.
    unsafe { ptr::write_volatile((base + (*index * 16) as u64) as *mut Trb, trb) };
    *index += 1;
    if *index == RING_TRBS - 1 {
        let link = Trb {
            parameter: base,
            status: 0,
            control: (TRB_LINK << TRB_TYPE_SHIFT) | (1 << 1) | *cycle,
        };
        // SAFETY: The last entry is reserved for the link TRB.
        unsafe {
            ptr::write_volatile((base + ((RING_TRBS - 1) * 16) as u64) as *mut Trb, link);
        }
        *index = 0;
        *cycle ^= 1;
    }
}

/// Copies a little-endian dword out of a descriptor buffer.
fn word(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

/// Maps one HID keyboard usage onto the scan-code set 1 codes the desktop uses.
fn usage_scancode(usage: u8) -> Option<u8> {
    /// Scan-code set 1 order of the letter row, indexed from HID usage 0x04.
    const LETTERS: [u8; 26] = [
        0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
    ];
    Some(match usage {
        0x04..=0x1d => LETTERS[usize::from(usage - 0x04)],
        0x1e..=0x26 => 0x02 + (usage - 0x1e),
        0x27 => 0x0b,
        0x28 => 0x1c,
        0x29 => 0x01,
        0x2a => 0x0e,
        0x2b => 0x0f,
        0x2c => 0x39,
        0x2d => 0x0c,
        0x2e => 0x0d,
        0x2f => 0x1a,
        0x30 => 0x1b,
        0x31 => 0x2b,
        0x32 => 0x2a,
        0x33 => 0x27,
        0x34 => 0x28,
        0x35 => 0x29,
        0x36 => 0x33,
        0x37 => 0x34,
        0x38 => 0x35,
        0x49 => 0x52,
        0x4a => 0x47,
        0x4b => 0x49,
        0x4c => 0x53,
        0x4d => 0x4f,
        0x4e => 0x4a,
        0x4f => 0x4d,
        0x50 => 0x4b,
        0x51 => 0x50,
        0x52 => 0x48,
        _ => return None,
    })
}

/// One HID interface found in a configuration descriptor.
#[derive(Clone, Copy)]
struct Interface {
    number: u8,
    protocol: u8,
    endpoint: u8,
    packet: u16,
    interval: u8,
}

/// Walks a configuration descriptor for the first boot HID interface.
fn find_hid(data: &[u8], total: usize) -> Option<Interface> {
    let mut offset = 0usize;
    let mut open: Option<Interface> = None;
    let mut found: Option<Interface> = None;
    while offset + 2 <= total && offset + 2 <= data.len() {
        let length = data[offset] as usize;
        let kind = data[offset + 1];
        if length < 2 || offset + length > total || offset + length > data.len() {
            return None;
        }
        match kind {
            4 if length >= 9 => {
                if found.is_none() {
                    // Only a HID boot interface with the right protocol is usable
                    // without a report-descriptor parser.
                    let usable = data[offset + 5] == 3
                        && data[offset + 6] == 1
                        && matches!(data[offset + 7], HID_KEYBOARD | HID_MOUSE);
                    open = usable.then_some(Interface {
                        number: data[offset + 2],
                        protocol: data[offset + 7],
                        endpoint: 0,
                        packet: 0,
                        interval: 0,
                    });
                } else {
                    open = None;
                }
            }
            5 if length >= 7 => {
                if let Some(interface) = open.as_mut() {
                    let address = data[offset + 2];
                    if data[offset + 3] & 3 == 3 && address & 0x80 != 0 {
                        interface.endpoint = address;
                        interface.packet = word(data, offset + 4) & 0x7ff;
                        interface.interval = data[offset + 6];
                    }
                }
            }
            _ => {}
        }
        if let Some(interface) = open {
            if interface.endpoint != 0 && interface.packet != 0 {
                found = Some(interface);
                open = None;
            }
        }
        offset += length;
    }
    found
}

impl Controller {
    fn doorbell(&self, slot: u8, target: u32) {
        write32(self.db, u64::from(slot) * 4, target);
    }

    fn push_command(&mut self, trb: Trb) {
        push(
            (&raw mut COMMANDS) as u64,
            &mut self.cmd_index,
            &mut self.cmd_cycle,
            trb,
        );
    }

    fn next_event(&mut self) -> Option<Trb> {
        let base = (&raw mut EVENTS) as u64;
        // SAFETY: The event ring is a module-owned static the controller writes.
        let trb =
            unsafe { ptr::read_volatile((base + (self.evt_index * 16) as u64) as *const Trb) };
        if trb.control & 1 != self.evt_cycle {
            return None;
        }
        self.evt_index += 1;
        if self.evt_index == EVENT_TRBS {
            self.evt_index = 0;
            self.evt_cycle ^= 1;
        }
        // Hand the consumed segment back to the controller, keeping EHB set.
        write64(
            self.rt,
            RT_ERDP,
            base + (self.evt_index * 16) as u64 | (1 << 3),
        );
        Some(trb)
    }

    fn wait_command(&mut self) -> Result<Trb, &'static str> {
        for _ in 0..SPIN_LIMIT {
            while let Some(event) = self.next_event() {
                if event.kind() != TRB_COMMAND_COMPLETION {
                    continue;
                }
                if event.completion() != CC_SUCCESS {
                    return Err("xHCI command failed");
                }
                return Ok(event);
            }
            spin_loop();
        }
        Err("xHCI command timed out")
    }

    fn wait_transfer(&mut self, endpoint: u32) -> Result<(u32, u32), &'static str> {
        for _ in 0..SPIN_LIMIT {
            while let Some(event) = self.next_event() {
                if event.kind() != TRB_TRANSFER_EVENT {
                    continue;
                }
                let slot = (event.control >> 24) as u8;
                let dci = (event.control >> 16) & 0x1f;
                if slot != self.slot || dci != endpoint {
                    continue;
                }
                return Ok((event.completion(), event.residual()));
            }
            spin_loop();
        }
        Err("xHCI transfer timed out")
    }

    /// Runs one control transfer on the default pipe.
    fn control(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
        direction_in: bool,
    ) -> Result<usize, &'static str> {
        let base = (&raw mut CONTROL) as u64;
        let setup = u64::from(request_type)
            | u64::from(request) << 8
            | u64::from(value) << 16
            | u64::from(index) << 32
            | u64::from(length) << 48;
        let transfer_type: u32 = if length == 0 {
            0
        } else if direction_in {
            3
        } else {
            2
        };
        let setup_trb = Trb {
            parameter: setup,
            status: 8,
            control: (TRB_SETUP << TRB_TYPE_SHIFT) | (1 << 6) | (transfer_type << 16),
        };
        push(base, &mut self.ctl_index, &mut self.ctl_cycle, setup_trb);
        if length > 0 {
            let data = (&raw mut DATA) as u64;
            let data_trb = Trb {
                parameter: data,
                status: u32::from(length),
                // DIR is one for a device-to-host data stage.
                control: (TRB_DATA << TRB_TYPE_SHIFT) | if direction_in { 1 << 16 } else { 0 },
            };
            push(base, &mut self.ctl_index, &mut self.ctl_cycle, data_trb);
        }
        let status_trb = Trb {
            parameter: 0,
            status: 0,
            // The status stage runs in the direction opposite to the data stage.
            control: (TRB_STATUS << TRB_TYPE_SHIFT)
                | (1 << 5)
                | if direction_in { 0 } else { 1 << 16 },
        };
        push(base, &mut self.ctl_index, &mut self.ctl_cycle, status_trb);
        self.doorbell(self.slot, 1);
        let (completion, residual) = self.wait_transfer(1)?;
        if completion != CC_SUCCESS && completion != CC_SHORT_PACKET {
            return Err("USB control transfer stalled");
        }
        Ok(usize::from(length.saturating_sub(residual as u16)))
    }

    fn read_descriptor(
        &mut self,
        kind: u16,
        index: u16,
        length: u16,
    ) -> Result<usize, &'static str> {
        zero((&raw mut DATA) as u64, 512);
        self.control(0x80, 6, kind | index, 0, length, true)
    }

    fn enable_slot(&mut self) -> Result<u8, &'static str> {
        let trb = Trb {
            parameter: 0,
            status: 0,
            control: TRB_ENABLE_SLOT << TRB_TYPE_SHIFT,
        };
        self.push_command(trb);
        self.doorbell(0, 0);
        let event = self.wait_command()?;
        let slot = (event.control >> 24) as u8;
        if slot == 0 || slot > self.slots {
            return Err("xHCI assigned an invalid slot");
        }
        Ok(slot)
    }

    /// Programs the input context and issues `ADDRESS DEVICE` for `slot`.
    fn address_device(&mut self, slot: u8, port: u8, speed: u8) -> Result<u16, &'static str> {
        let input = (&raw mut INPUT_CONTEXT) as u64;
        let context = self.context as u64;
        zero(input, CONTEXT_BYTES);
        // Input control context: add the slot and the default pipe.
        write_memory32(input + 4, 0b11u32);
        let slot_context = input + context;
        write_memory32(slot_context, (1 << 27) | (u32::from(speed) << 20));
        write_memory32(slot_context + 4, u32::from(port) << 16);
        let packet = if speed >= 3 { 64u32 } else { 8 };
        let default_pipe = slot_context + context;
        write_memory32(default_pipe + 4, packet << 16 | EP_CONTROL << 3 | 3 << 1);
        write_memory64(default_pipe + 8, ((&raw mut CONTROL) as u64) | 1);

        let device = (&raw mut DEVICE_CONTEXT) as u64;
        zero(device, CONTEXT_BYTES);
        let dcbaa = (&raw mut DCBAA) as u64;
        write_memory64(dcbaa + u64::from(slot) * 8, device);

        let trb = Trb {
            parameter: input,
            status: 0,
            control: (TRB_ADDRESS_DEVICE << TRB_TYPE_SHIFT) | (u32::from(slot) << 24),
        };
        self.push_command(trb);
        self.doorbell(0, 0);
        self.wait_command()?;

        let negotiated = (read_memory32(device + context + 4) >> 16) & 0x7ff;
        if negotiated == 0 {
            return Err("xHCI did not report a default pipe packet size");
        }
        Ok(negotiated as u16)
    }

    /// Configures the interrupt IN endpoint found in the configuration.
    fn configure_endpoint(
        &mut self,
        slot: u8,
        port: u8,
        speed: u8,
        interface: &Interface,
    ) -> Result<(), &'static str> {
        let input = (&raw mut INPUT_CONTEXT) as u64;
        let context = self.context as u64;
        zero(input, CONTEXT_BYTES);
        // Add the slot and DCI 3 (EP1 IN); EP0 stays as addressed.
        write_memory32(input + 4, 1 << 0 | 1 << DCI_INTERRUPT);
        let slot_context = input + context;
        write_memory32(slot_context, (4 << 27) | (u32::from(speed) << 20));
        write_memory32(slot_context + 4, u32::from(port) << 16);
        let endpoint = input + context * (u64::from(DCI_INTERRUPT) + 1);
        write_memory32(endpoint, u32::from(interface.interval) << 16);
        write_memory32(
            endpoint + 4,
            u32::from(interface.packet) << 16 | EP_INTERRUPT_IN << 3,
        );
        write_memory64(endpoint + 8, ((&raw mut REPORTS_RING) as u64) | 1);

        let trb = Trb {
            parameter: input,
            status: 0,
            control: (TRB_CONFIGURE_ENDPOINT << TRB_TYPE_SHIFT) | (u32::from(slot) << 24),
        };
        self.push_command(trb);
        self.doorbell(0, 0);
        self.wait_command().map(|_| ())
    }

    /// Queues one interrupt IN transfer so the device has somewhere to report.
    fn arm(&mut self) {
        let trb = Trb {
            parameter: (&raw mut DATA) as u64,
            status: u32::from(self.report),
            control: (TRB_NORMAL << TRB_TYPE_SHIFT) | (1 << 5),
        };
        push(
            (&raw mut REPORTS_RING) as u64,
            &mut self.ep_index,
            &mut self.ep_cycle,
            trb,
        );
        self.doorbell(self.slot, DCI_INTERRUPT);
    }

    /// Translates one boot report into the shared input queue.
    fn deliver(&mut self, length: usize, serial: &mut SerialPort) -> usize {
        let data = (&raw mut DATA) as u64;
        let length = length.min(16);
        // SAFETY: The controller filled the module-owned buffer before the event.
        let bytes = unsafe { core::slice::from_raw_parts(data as *const u8, length) };
        if self.hid == HID_KEYBOARD {
            if bytes.len() < 3 {
                return 0;
            }
            let modifiers = bytes[0];
            let shift = modifiers & 0x22 != 0;
            let ctrl = modifiers & 0x11 != 0;
            let mut keys = [0u8; 6];
            let count = (bytes.len() - 2).min(6);
            keys[..count].copy_from_slice(&bytes[2..2 + count]);
            let mut queued = 0usize;
            for usage in keys {
                if usage == 0 || usage == 1 || self.previous.contains(&usage) {
                    continue;
                }
                if let Some(scancode) = usage_scancode(usage) {
                    if input::push(input::Event::Key {
                        scancode,
                        shift,
                        ctrl,
                        alt: false,
                    }) {
                        queued += 1;
                        let _ = writeln!(
                            serial,
                            "VANTHEOR usb: key usage={usage:#04x} scancode={scancode:#04x} shift={} reports={}",
                            shift as u8,
                            reports()
                        );
                    }
                }
            }
            self.previous = keys;
            return queued;
        }
        if self.hid == HID_MOUSE && bytes.len() >= 3 {
            let buttons = bytes[0] & 0x07;
            let changed = buttons != self.buttons;
            self.buttons = buttons;
            let dx = i32::from(bytes[1] as i8);
            let dy = i32::from(bytes[2] as i8);
            if dx == 0 && dy == 0 && !changed {
                return 0;
            }
            let (width, height) = crate::wm::screen().unwrap_or((1024, 768));
            let (x, y) = input::pointer();
            let x = (x + dx).clamp(0, width - 1);
            let y = (y - dy).clamp(0, height - 1);
            input::move_pointer(x, y);
            let _ = writeln!(
                serial,
                "VANTHEOR usb: pointer x={x} y={y} buttons={buttons} reports={}",
                reports()
            );
            let queued = input::push(input::Event::Pointer { x, y }) as usize;
            if changed
                && !input::push(input::Event::Button {
                    pressed: buttons & 1 != 0,
                })
            {
                return queued;
            }
            return queued + usize::from(changed);
        }
        0
    }
}

/// Polls the event ring for completed HID transfers and queues the results.
///
/// Returns the number of input events handed to the session queue.
pub fn poll(serial: &mut SerialPort) -> usize {
    let mut guard = CONTROLLER.lock();
    let Some(controller) = guard.as_mut() else {
        return 0;
    };
    if controller.slot == 0 {
        return 0;
    }
    let mut queued = 0usize;
    for _ in 0..8 {
        let Some(event) = controller.next_event() else {
            break;
        };
        match event.kind() {
            TRB_TRANSFER_EVENT => {
                let slot = (event.control >> 24) as u8;
                let dci = (event.control >> 16) & 0x1f;
                if slot != controller.slot || dci != DCI_INTERRUPT {
                    continue;
                }
                let completion = event.completion();
                let residual = event.residual();
                if completion == CC_SUCCESS || completion == CC_SHORT_PACKET {
                    REPORTS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                    let length = usize::from(controller.report.saturating_sub(residual as u16));
                    queued += controller.deliver(length, serial);
                } else {
                    // A halted endpoint stays halted until a reset; report once
                    // and keep the controller state honest instead of retrying.
                    controller.failures += 1;
                    let _ = writeln!(
                        serial,
                        "VANTHEOR usb: report error cc={completion} failures={}",
                        controller.failures
                    );
                }
                controller.arm();
            }
            TRB_PORT_STATUS_CHANGE => {}
            _ => {}
        }
    }
    queued
}

/// Probes an xHCI controller, enumerates the first port, and arms a HID device.
pub fn init(device: &Device, serial: &mut SerialPort) -> Result<(), &'static str> {
    let bar = device
        .memory_bar(0)
        .ok_or("xHCI controller exposes no memory BAR0")?;
    if bar == 0 {
        return Err("xHCI BAR0 is zero");
    }
    let span = device
        .memory_bar_size(0)
        .filter(|size| *size >= 0x1000)
        .unwrap_or(0x4000);
    map(bar, span.min(1 << 20))?;

    // SAFETY: The BAR is mapped uncached, and CAPLENGTH is the first byte.
    let caplen = unsafe { ptr::read_volatile(bar as *const u8) } as u64;
    let capabilities = read32(bar, 0x00);
    let version = (capabilities >> 16) as u16;
    if !(0x20..=0x80).contains(&caplen) {
        return Err("xHCI CAPLENGTH is outside the architectural range");
    }
    let params1 = read32(bar, 0x04);
    let slots = (params1 & 0xff) as u8;
    let ports = ((params1 >> 24) & 0xff) as u8;
    let hcc = read32(bar, 0x10);
    if hcc & 1 == 0 {
        return Err("xHCI does not support 64-bit addressing");
    }
    if slots == 0 || ports == 0 {
        return Err("xHCI reports no slots or no ports");
    }
    let context = if hcc & (1 << 2) != 0 { CONTEXT_MAX } else { 32 };
    let op = bar + caplen;
    let rt = bar + u64::from(read32(bar, 0x18));
    let db = bar + u64::from(read32(bar, 0x14));

    // Halt and reset so every ring and port starts from a known state.
    write32(op, OP_USBCMD, read32(op, OP_USBCMD) & !USBCMD_RUN);
    if !wait_bits(op, OP_USBSTS, USBSTS_HALTED, true) {
        return Err("xHCI did not halt");
    }
    write32(op, OP_USBCMD, USBCMD_RESET);
    if !wait_bits(op, OP_USBCMD, USBCMD_RESET, false)
        || !wait_bits(op, OP_USBSTS, USBSTS_READY, false)
    {
        return Err("xHCI reset did not complete");
    }

    let dcbaa = (&raw mut DCBAA) as u64;
    let commands = (&raw mut COMMANDS) as u64;
    let events = (&raw mut EVENTS) as u64;
    let segments = (&raw mut SEGMENTS) as u64;
    zero(dcbaa, MAX_SLOTS * 8);
    zero(commands, RING_TRBS * 16);
    zero(events, EVENT_TRBS * 16);
    zero(segments, 16);
    zero((&raw mut REPORTS_RING) as u64, RING_TRBS * 16);
    zero((&raw mut CONTROL) as u64, RING_TRBS * 16);

    write_memory64(dcbaa, 0);
    write64(op, OP_DCBAAP, dcbaa);
    write32(op, OP_CONFIG, u32::from(slots.min(MAX_SLOTS as u8)));
    let link = Trb {
        parameter: commands,
        status: 0,
        control: (TRB_LINK << TRB_TYPE_SHIFT) | (1 << 1) | 1,
    };
    // SAFETY: The last command-ring entry is reserved for the link TRB.
    unsafe {
        ptr::write_volatile((commands + ((RING_TRBS - 1) * 16) as u64) as *mut Trb, link);
    }
    write64(op, OP_CRCR, commands | 1);

    write_memory64(segments, events);
    write_memory32(segments + 8, EVENT_TRBS as u32);
    // Program the segment table before pointing the controller at it: the high
    // half of ERSTBA is what makes the controller latch the table.
    write32(rt, RT_ERSTSZ, 1);
    write64(rt, RT_ERSTBA, segments);
    write64(rt, RT_ERDP, events);
    write32(op, OP_USBSTS, 1 << 3);
    write32(op, OP_USBCMD, read32(op, OP_USBCMD) | USBCMD_RUN);

    let mut controller = Controller {
        rt,
        db,
        context,
        slots,
        ports: ports.min(MAX_PORTS),
        ..Controller::EMPTY
    };

    let _ = writeln!(
        serial,
        "VANTHEOR hw: xhci bar={bar:#x} caplen={caplen:#04x} version={version:#06x} slots={slots} ports={} context={context}",
        controller.ports
    );

    let mut attached = None;
    for port in 1..=controller.ports {
        let offset = OP_PORTS + u64::from(port - 1) * 0x10;
        let mut status = read32(op, offset);
        if status & PORT_PP == 0 {
            write32(op, offset, (status & !PORT_CHANGE) | PORT_PP);
            status = read32(op, offset);
        }
        if status & PORT_CCS == 0 {
            continue;
        }
        // Preserve the powered state, drop the link state (writing PLS would
        // request a transition) and ask for a reset.
        write32(
            op,
            offset,
            (status & !(PORT_CHANGE | PORT_PLS)) | PORT_PR | PORT_PP,
        );
        if !wait_bits(op, offset, PORT_PRC, true) {
            let _ = writeln!(serial, "VANTHEOR usb: port={port} reset=timeout");
            continue;
        }
        let status = read32(op, offset);
        write32(op, offset, (status & !PORT_CHANGE) | PORT_PRC);
        let speed = ((status >> PORT_SPEED_SHIFT) & 0xf) as u8;
        let _ = writeln!(serial, "VANTHEOR usb: port={port} speed={speed} reset=ok");
        attached = Some((port, speed));
        break;
    }

    let Some((port, speed)) = attached else {
        let _ = writeln!(
            serial,
            "VANTHEOR usb: attach ports={} device=none",
            controller.ports
        );
        *CONTROLLER.lock() = Some(controller);
        return Ok(());
    };

    if let Err(error) = enumerate(&mut controller, port, speed, serial) {
        let _ = writeln!(serial, "VANTHEOR usb: enumerate failed reason={error}");
    }
    *CONTROLLER.lock() = Some(controller);
    Ok(())
}

/// Addresses the device on `port`, reads its descriptors, and arms the HID pipe.
fn enumerate(
    controller: &mut Controller,
    port: u8,
    speed: u8,
    serial: &mut SerialPort,
) -> Result<(), &'static str> {
    let slot = controller.enable_slot()?;
    controller.slot = slot;
    let packet = controller.address_device(slot, port, speed)?;
    controller.packet = packet;

    let length = controller.read_descriptor(0x0100, 0, 18)?;
    if length < 18 {
        return Err("device descriptor is short");
    }
    let data = (&raw mut DATA) as u64;
    // SAFETY: The transfer completed, so the descriptor buffer is filled.
    let descriptor = unsafe { core::slice::from_raw_parts(data as *const u8, length) };
    let vendor = word(descriptor, 8);
    let product = word(descriptor, 10);
    let _ = writeln!(
        serial,
        "VANTHEOR usb: device slot={slot} vid={vendor:#06x} pid={product:#06x} mps={packet} class={:#04x}",
        descriptor[4]
    );

    let length = controller.read_descriptor(0x0200, 0, 9)?;
    if length < 9 {
        return Err("configuration descriptor is short");
    }
    // SAFETY: The first nine bytes were just filled by the transfer.
    let header = unsafe { core::slice::from_raw_parts(data as *const u8, 9) };
    let total = usize::from(word(header, 2)).min(512);
    let length = controller.read_descriptor(0x0200, 0, total as u16)?;
    // SAFETY: The transfer completed with at most `total` bytes.
    let configuration = unsafe { core::slice::from_raw_parts(data as *const u8, length) };
    let interface = find_hid(configuration, total).ok_or("device exposes no HID boot interface")?;
    let _ = writeln!(
        serial,
        "VANTHEOR usb: interface={} protocol={} endpoint={:#04x} packet={} interval={}",
        interface.number,
        interface.protocol,
        interface.endpoint,
        interface.packet,
        interface.interval
    );

    controller.control(0x00, 9, 1, 0, 0, false)?;
    controller.control(0x21, 0x0b, 0, u16::from(interface.number), 0, false)?;
    let _ = controller.control(0x21, 0x0a, 0, u16::from(interface.number), 0, false);

    controller.configure_endpoint(slot, port, speed, &interface)?;
    controller.hid = interface.protocol;
    controller.vendor = vendor;
    controller.product = product;
    // The interface descriptor is what the HID class driver binds to, so the
    // registry sees (3, 1, protocol) rather than the device's class word.
    controller.class = (3u32 << 16) | (1 << 8) | u32::from(interface.protocol);
    controller.report = interface.packet.min(8);
    controller.arm();

    let _ = writeln!(
        serial,
        "VANTHEOR usb: hid ready slot={slot} kind={} endpoint={:#04x} report={}",
        if interface.protocol == HID_KEYBOARD {
            "keyboard"
        } else {
            "mouse"
        },
        interface.endpoint,
        controller.report
    );
    Ok(())
}
