//! Intel 82540EM (e1000) Ethernet driver and the kernel's IPv4 and IPv6 stacks.
//!
//! QEMU's `e1000` model is a real PCI function with its own descriptor rings,
//! so this driver follows the path a production driver takes: reset through
//! CTRL, read the MAC the EEPROM programmed, program a receive and a transmit
//! ring in owned memory, then run a small IPv4 stack on top of those rings.
//! The stack resolves the gateway with ARP, leases an address through DHCP, and
//! proves the round trip with an ICMP echo. The boot path polls the rings while
//! interrupts are still masked; once the I/O APIC route exists the receive
//! interrupt is enabled and the handler drains the ring in interrupt context.
//!
//! IPv6 is a separate, smaller control plane: a link-local EUI-64 address, route
//! discovery, neighbor discovery and ICMPv6. It shares the rings and the
//! transmit helper with IPv4 and has no extension headers, no fragmentation and
//! no address autoconfiguration beyond the single advertised `/64`.

use core::{
    arch::asm,
    fmt::{self, Write},
    hint::spin_loop,
    ptr, slice,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use vantheor_hw_abi::Madt;
use vantheor_serial::SerialPort;

use super::ioapic::IoApic;
use super::pci::Device;
use crate::{memory, sync::IrqLock};

const SPIN_LIMIT: u32 = 20_000_000;
const MAX_FRAME: usize = 1600;

// Register offsets inside BAR0.
const REG_CTRL: u64 = 0x0000;
const REG_STATUS: u64 = 0x0008;
const REG_ICR: u64 = 0x00c0;
const REG_IMS: u64 = 0x00d0;
const REG_IMC: u64 = 0x00d8;
const REG_RCTL: u64 = 0x0100;
const REG_TCTL: u64 = 0x0400;
const REG_RDBAL: u64 = 0x2800;
const REG_RDBAH: u64 = 0x2804;
const REG_RDLEN: u64 = 0x2808;
const REG_RDH: u64 = 0x2810;
const REG_RDT: u64 = 0x2818;
const REG_TDBAL: u64 = 0x3800;
const REG_TDBAH: u64 = 0x3804;
const REG_TDLEN: u64 = 0x3808;
const REG_TDH: u64 = 0x3810;
const REG_TDT: u64 = 0x3818;
const REG_RAL0: u64 = 0x5400;
const REG_RAH0: u64 = 0x5404;

const CTRL_RST: u32 = 1 << 26;
const CTRL_SLU: u32 = 1 << 6;
const STATUS_FD: u32 = 1 << 0;
const STATUS_LU: u32 = 1 << 1;
const STATUS_SPEED_100: u32 = 1 << 6;
const STATUS_SPEED_1000: u32 = 1 << 7;

/// Interrupt causes the receive path cares about.
const ICR_LSC: u32 = 1 << 2;
const ICR_RXSEQ: u32 = 1 << 3;
const ICR_RXDMT0: u32 = 1 << 4;
const ICR_RXO: u32 = 1 << 6;
const ICR_RXT0: u32 = 1 << 7;
const IMS_RECEIVE: u32 = ICR_RXT0 | ICR_RXDMT0 | ICR_RXO | ICR_RXSEQ | ICR_LSC;

/// Enable, broadcast accept, 2048-byte buffers, strip the Ethernet CRC.
/// Receive control: enable the ring, accept broadcast frames and strip the CRC.
///
/// Bit 4 additionally accepts every multicast address. IPv6 neighbor discovery
/// answers arrive on solicited-node multicast groups (`33:33:..`), and the
/// controller's multicast table is empty here, so without this bit the frames
/// never reach the ring. IPv4 traffic is unaffected.
const RCTL_VALUE: u32 = (1 << 1) | (1 << 4) | (1 << 15) | (1 << 26);
/// Enable, pad short frames, standard collision threshold and distance.
const TCTL_VALUE: u32 = (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12);

const TXD_CMD_EOP: u8 = 1 << 0;
const TXD_CMD_IFCS: u8 = 1 << 1;
const TXD_CMD_RS: u8 = 1 << 3;
const TXD_STATUS_DD: u8 = 1 << 0;
const RXD_STATUS_DD: u8 = 1 << 0;

const RX_COUNT: usize = 16;
const TX_COUNT: usize = 8;
const BUFFER_BYTES: usize = 2048;

const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
const DNS_IP: [u8; 4] = [10, 0, 2, 3];

/// Vector the receive interrupt is delivered on; the IDT has a gate for it.
pub const NET_VECTOR: u8 = 45;

const ETH_IPV4: u16 = 0x0800;
const ETH_ARP: u16 = 0x0806;
const ETH_IPV6: u16 = 0x86dd;
const IP_ICMP: u8 = 1;
const IP_TCP: u8 = 6;
const IP_UDP: u8 = 17;
const IPV6_ICMP: u8 = 58;
const IPV6_UDP: u8 = 17;
const ICMPV6_RS: u8 = 133;
const ICMPV6_RA: u8 = 134;
const ICMPV6_NS: u8 = 135;
const ICMPV6_NA: u8 = 136;
const ICMPV6_ECHO_REQUEST: u8 = 128;
const ICMPV6_ECHO_REPLY: u8 = 129;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;
const TCP_MSS: u16 = 1460;
const TCP_WINDOW: u16 = 4096;
const TCP_ECHO_MAX: usize = 64;
/// Retransmission timeout expressed in scheduler ticks (100 Hz timer).
const RETRANSMIT_TICKS: u64 = 10;
const FRAME_QUEUE: usize = 4;
/// Neighbours the ARP cache keeps before replacing the oldest one.
const ARP_LIMIT: usize = 8;
/// Fragment reassembly slots and the largest datagram they hold.
const REASSEMBLY_SLOTS: usize = 2;
const REASSEMBLY_BYTES: usize = 1400;

/// Local port the passive demo listens on.
const SERVER_PORT: u16 = 2323;
/// Host port the active-client demo connects to. QEMU's user-mode network maps
/// the guest's 10.0.2.2 alias back to the host loopback, so a plain TCP server
/// on 127.0.0.1:2324 receives the guest's SYN.
const CLIENT_TARGET_PORT: u16 = 2324;
const CLIENT_REQUEST: &[u8] = b"GET / HTTP/1.0\r\n\r\n";
/// SYN attempts before an outbound connection is reported as failed.
const CONNECT_ATTEMPTS: u32 = 3;

const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ID: u16 = 0x5641;

const DHCP_MAGIC: [u8; 4] = [0x63, 0x82, 0x53, 0x63];
const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_ACK: u8 = 5;

/// One receive descriptor: where the controller may store a frame.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct RxDescriptor {
    address: u64,
    length: u16,
    checksum: u16,
    status: u8,
    errors: u8,
    special: u16,
}

/// One transmit descriptor: a frame the controller must send.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct TxDescriptor {
    address: u64,
    length: u16,
    checksum_offset: u8,
    command: u8,
    status: u8,
    checksum_start: u8,
    special: u16,
}

const RX_ZERO: RxDescriptor = RxDescriptor {
    address: 0,
    length: 0,
    checksum: 0,
    status: 0,
    errors: 0,
    special: 0,
};

const TX_ZERO: TxDescriptor = TxDescriptor {
    address: 0,
    length: 0,
    checksum_offset: 0,
    command: 0,
    status: 0,
    checksum_start: 0,
    special: 0,
};

#[repr(C, align(16))]
struct RxRing([RxDescriptor; RX_COUNT]);
#[repr(C, align(16))]
struct TxRing([TxDescriptor; TX_COUNT]);
#[repr(C, align(2048))]
#[derive(Clone, Copy)]
struct Buffer([u8; BUFFER_BYTES]);

static mut RX_DESCRIPTORS: RxRing = RxRing([RX_ZERO; RX_COUNT]);
static mut TX_DESCRIPTORS: TxRing = TxRing([TX_ZERO; TX_COUNT]);
static mut RX_BUFFERS: [Buffer; RX_COUNT] = [Buffer([0; BUFFER_BYTES]); RX_COUNT];
static mut TX_BUFFERS: [Buffer; TX_COUNT] = [Buffer([0; BUFFER_BYTES]); TX_COUNT];
/// One frame copied out of the receive ring, so a consumed descriptor can be
/// handed back to the controller before the caller parses it.
static mut RX_SCRATCH: [u8; MAX_FRAME] = [0; MAX_FRAME];

/// Address of BAR0 once the controller has been probed.
static BAR: AtomicU64 = AtomicU64::new(0);

/// Interface configuration the stack uses for every outgoing frame.
#[derive(Clone, Copy)]
struct Config {
    mac: [u8; 6],
    ip: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    gateway_mac: [u8; 6],
}

const CONFIG_EMPTY: Config = Config {
    mac: [0; 6],
    ip: GUEST_IP,
    mask: [255, 255, 255, 0],
    gateway: GATEWAY_IP,
    dns: DNS_IP,
    gateway_mac: [0; 6],
};

static CONFIG: IrqLock<Config> = IrqLock::new(CONFIG_EMPTY);
static DEVICE: IrqLock<Option<Device>> = IrqLock::new(None);
static ROUTE: IrqLock<Option<RouteInfo>> = IrqLock::new(None);

/// Frame kinds recorded by the receive interrupt for the boot evidence.
const KIND_NONE: u8 = 0;
const KIND_ARP: u8 = 1;
const KIND_ICMP: u8 = 2;
const KIND_UDP: u8 = 3;
const KIND_OTHER: u8 = 4;

#[derive(Clone, Copy)]
struct Counters {
    tx_frames: u64,
    rx_frames: u64,
    irqs: u64,
    rx_cursor: usize,
    tx_cursor: usize,
    last_kind: u8,
    last_icmp_type: u8,
    last_icmp_id: u16,
    last_icmp_seq: u16,
    last_cause: u32,
    dropped_frames: u64,
}

const COUNTERS_EMPTY: Counters = Counters {
    tx_frames: 0,
    rx_frames: 0,
    irqs: 0,
    rx_cursor: 0,
    tx_cursor: 0,
    last_kind: KIND_NONE,
    last_icmp_type: 0,
    last_icmp_id: 0,
    last_icmp_seq: 0,
    last_cause: 0,
    dropped_frames: 0,
};

static STATE: IrqLock<Counters> = IrqLock::new(COUNTERS_EMPTY);

/// One programmed PCI interrupt route, reported in the boot log.
#[derive(Clone, Copy)]
pub struct RouteInfo {
    pub line: u8,
    pub pin: u8,
    pub gsi: u32,
}

fn read32(base: u64, offset: u64) -> u32 {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

fn write32(base: u64, offset: u64, value: u32) {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) };
}

fn wait_bits(base: u64, offset: u64, mask: u32, set: bool) -> bool {
    for _ in 0..SPIN_LIMIT {
        if (read32(base, offset) & mask != 0) == set {
            return true;
        }
        spin_loop();
    }
    false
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

fn rx_descriptor(index: usize) -> *mut RxDescriptor {
    // SAFETY: `index` is below RX_COUNT.
    unsafe { ((&raw mut RX_DESCRIPTORS.0) as *mut RxDescriptor).add(index) }
}

fn tx_descriptor(index: usize) -> *mut TxDescriptor {
    // SAFETY: `index` is below TX_COUNT.
    unsafe { ((&raw mut TX_DESCRIPTORS.0) as *mut TxDescriptor).add(index) }
}

fn rx_buffer(index: usize) -> u64 {
    // SAFETY: `index` is below RX_COUNT.
    unsafe {
        let buffers = (&raw mut RX_BUFFERS) as *mut Buffer;
        (*buffers.add(index)).0.as_ptr() as u64
    }
}

fn tx_buffer(index: usize) -> u64 {
    // SAFETY: `index` is below TX_COUNT.
    unsafe {
        let buffers = (&raw mut TX_BUFFERS) as *mut Buffer;
        (*buffers.add(index)).0.as_ptr() as u64
    }
}

/// Renders an IPv4 address for the boot log.
struct Ip([u8; 4]);

impl fmt::Display for Ip {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}.{}.{}.{}",
            self.0[0], self.0[1], self.0[2], self.0[3]
        )
    }
}

/// Renders a MAC address for the boot log.
struct Mac([u8; 6]);

impl fmt::Display for Mac {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }
}

/// Programs both descriptor rings and hands the receive ring to the device.
fn init_rings(bar: u64, mac: &[u8; 6]) -> Result<(), &'static str> {
    for index in 0..RX_COUNT {
        let descriptor = RxDescriptor {
            address: rx_buffer(index),
            ..RX_ZERO
        };
        // SAFETY: `index` is below RX_COUNT and the ring is module-owned.
        unsafe { ptr::write_volatile(rx_descriptor(index), descriptor) };
    }
    for index in 0..TX_COUNT {
        // A set DD bit marks the descriptor as free: the controller clears it
        // when it starts a transfer and sets it again when the frame is sent.
        let descriptor = TxDescriptor {
            address: tx_buffer(index),
            status: TXD_STATUS_DD,
            ..TX_ZERO
        };
        // SAFETY: `index` is below TX_COUNT and the ring is module-owned.
        unsafe { ptr::write_volatile(tx_descriptor(index), descriptor) };
    }
    // Program the receive address filter with the controller's own MAC so it
    // accepts unicast frames addressed to us.
    let low = u32::from(mac[0])
        | u32::from(mac[1]) << 8
        | u32::from(mac[2]) << 16
        | u32::from(mac[3]) << 24;
    write32(bar, REG_RAL0, low);
    write32(
        bar,
        REG_RAH0,
        u32::from(mac[4]) | u32::from(mac[5]) << 8 | 1 << 31,
    );

    let rx_base = (&raw mut RX_DESCRIPTORS) as u64;
    write32(bar, REG_RDBAL, rx_base as u32);
    write32(bar, REG_RDBAH, (rx_base >> 32) as u32);
    write32(bar, REG_RDLEN, (RX_COUNT * 16) as u32);
    write32(bar, REG_RDH, 0);
    // The tail marks the last descriptor the controller may still fill.
    write32(bar, REG_RDT, (RX_COUNT - 1) as u32);

    let tx_base = (&raw mut TX_DESCRIPTORS) as u64;
    write32(bar, REG_TDBAL, tx_base as u32);
    write32(bar, REG_TDBAH, (tx_base >> 32) as u32);
    write32(bar, REG_TDLEN, (TX_COUNT * 16) as u32);
    write32(bar, REG_TDH, 0);
    write32(bar, REG_TDT, 0);

    write32(bar, REG_TCTL, TCTL_VALUE);
    write32(bar, REG_RCTL, RCTL_VALUE);
    Ok(())
}

/// Copies one Ethernet frame into a free transmit descriptor and waits for the
/// controller to report it was sent.
fn transmit(
    bar: u64,
    destination: &[u8; 6],
    ethertype: u16,
    body: &[u8],
) -> Result<(), &'static str> {
    if body.len() + 14 > BUFFER_BYTES {
        return Err("frame exceeds the transmit buffer");
    }
    let mac = CONFIG.lock().mac;
    let index = {
        let mut state = STATE.lock();
        let index = state.tx_cursor;
        state.tx_cursor = (index + 1) % TX_COUNT;
        index
    };
    // A descriptor is reusable once the controller marked it done.
    let mut free = false;
    for _ in 0..SPIN_LIMIT {
        // SAFETY: The controller updates this descriptor's status in place.
        let status = unsafe { ptr::read_volatile(&raw const (*tx_descriptor(index)).status) };
        if status & TXD_STATUS_DD != 0 {
            free = true;
            break;
        }
        spin_loop();
    }
    if !free {
        return Err("e1000 transmit ring is full");
    }
    let buffer = tx_buffer(index);
    // SAFETY: The chosen descriptor is free and its buffer is module-owned.
    unsafe {
        let destination_pointer = buffer as *mut u8;
        ptr::copy_nonoverlapping(destination.as_ptr(), destination_pointer, 6);
        ptr::copy_nonoverlapping(mac.as_ptr(), destination_pointer.add(6), 6);
        ptr::copy_nonoverlapping(
            ethertype.to_be_bytes().as_ptr(),
            destination_pointer.add(12),
            2,
        );
        ptr::copy_nonoverlapping(body.as_ptr(), destination_pointer.add(14), body.len());
    }
    let descriptor = TxDescriptor {
        address: buffer,
        length: (body.len() + 14) as u16,
        command: TXD_CMD_EOP | TXD_CMD_IFCS | TXD_CMD_RS,
        ..TX_ZERO
    };
    // SAFETY: `index` names a module-owned descriptor the controller does not hold.
    unsafe { ptr::write_volatile(tx_descriptor(index), descriptor) };
    // The tail always points one entry past the last queued descriptor.
    write32(bar, REG_TDT, ((index + 1) % TX_COUNT) as u32);
    for _ in 0..SPIN_LIMIT {
        // SAFETY: The controller updates this descriptor's status in place.
        let status = unsafe { ptr::read_volatile(&raw const (*tx_descriptor(index)).status) };
        if status & TXD_STATUS_DD != 0 {
            STATE.lock().tx_frames += 1;
            return Ok(());
        }
        spin_loop();
    }
    Err("e1000 transmit did not complete")
}

/// Pops one frame from the receive ring into the module scratch buffer.
///
/// The borrow is only valid until the next call: the caller parses the frame
/// before asking for another one.
fn receive(bar: u64) -> Option<&'static [u8]> {
    let mut state = STATE.lock();
    let index = state.rx_cursor;
    // SAFETY: The controller updates these descriptors in place.
    let descriptor = unsafe { ptr::read_volatile(rx_descriptor(index)) };
    if descriptor.status & RXD_STATUS_DD == 0 {
        return None;
    }
    let length = usize::from(descriptor.length);
    let valid = descriptor.errors == 0 && (14..=MAX_FRAME).contains(&length);
    let take = length.min(MAX_FRAME);
    // SAFETY: The controller filled this buffer; the copy is bounded by both
    // the reported length and the scratch buffer.
    let scratch = unsafe {
        let scratch = (&raw mut RX_SCRATCH) as *mut u8;
        ptr::copy_nonoverlapping(rx_buffer(index) as *const u8, scratch, take);
        scratch
    };
    // SAFETY: A consumed descriptor goes back to the controller.
    unsafe {
        let mut cleared = descriptor;
        cleared.status = 0;
        ptr::write_volatile(rx_descriptor(index), cleared);
    }
    write32(bar, REG_RDT, index as u32);
    state.rx_cursor = (index + 1) % RX_COUNT;
    if !valid {
        return None;
    }
    state.rx_frames += 1;
    // SAFETY: `RX_SCRATCH` is module-owned and outlives every borrow returned
    // here; a new receive call overwrites it only after parsing has finished.
    Some(unsafe { core::slice::from_raw_parts(scratch, length) })
}

/// One's-complement sum over 16-bit words, folded to a checksum.
fn ones_complement(data: &[u8], mut sum: u32) -> u16 {
    let mut words = data.chunks_exact(2);
    for word in &mut words {
        sum += u32::from(u16::from_be_bytes([word[0], word[1]]));
    }
    if let [last] = words.remainder() {
        sum += u32::from(u16::from_be_bytes([*last, 0]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// One resolved neighbour.
#[derive(Clone, Copy)]
struct ArpEntry {
    ip: [u8; 4],
    mac: [u8; 6],
    used: bool,
}

impl ArpEntry {
    const EMPTY: Self = Self {
        ip: [0; 4],
        mac: [0; 6],
        used: false,
    };
}

/// Neighbour cache: the answers `arp_resolve` already paid a round trip for.
static ARP_CACHE: IrqLock<[ArpEntry; ARP_LIMIT]> = IrqLock::new([ArpEntry::EMPTY; ARP_LIMIT]);
static ARP_CURSOR: AtomicU64 = AtomicU64::new(0);
static ARP_HITS: AtomicU64 = AtomicU64::new(0);
static ARP_MISSES: AtomicU64 = AtomicU64::new(0);

/// Returns the cached MAC for `ip`.
fn arp_cache_lookup(ip: [u8; 4]) -> Option<[u8; 6]> {
    ARP_CACHE
        .lock()
        .iter()
        .find(|entry| entry.used && entry.ip == ip)
        .map(|entry| entry.mac)
}

/// Inserts or refreshes one neighbour, replacing the oldest slot when full.
fn arp_cache_store(ip: [u8; 4], mac: [u8; 6]) {
    let mut table = ARP_CACHE.lock();
    if let Some(entry) = table.iter_mut().find(|entry| entry.used && entry.ip == ip) {
        entry.mac = mac;
        return;
    }
    if let Some(entry) = table.iter_mut().find(|entry| !entry.used) {
        *entry = ArpEntry {
            ip,
            mac,
            used: true,
        };
        return;
    }
    let index = (ARP_CURSOR.fetch_add(1, Ordering::SeqCst) as usize) % ARP_LIMIT;
    table[index] = ArpEntry {
        ip,
        mac,
        used: true,
    };
}

/// Number of neighbours the cache currently holds.
fn arp_cache_len() -> usize {
    ARP_CACHE.lock().iter().filter(|entry| entry.used).count()
}

/// Resolves `target` from the neighbour cache, asking the wire only on a miss.
fn arp_resolve(bar: u64, target: [u8; 4]) -> Result<[u8; 6], &'static str> {
    if let Some(mac) = arp_cache_lookup(target) {
        ARP_HITS.fetch_add(1, Ordering::SeqCst);
        return Ok(mac);
    }
    ARP_MISSES.fetch_add(1, Ordering::SeqCst);
    let config = *CONFIG.lock();
    let mut body = [0u8; 28];
    body[0..2].copy_from_slice(&1u16.to_be_bytes());
    body[2..4].copy_from_slice(&ETH_IPV4.to_be_bytes());
    body[4] = 6;
    body[5] = 4;
    body[6..8].copy_from_slice(&1u16.to_be_bytes());
    body[8..14].copy_from_slice(&config.mac);
    body[14..18].copy_from_slice(&config.ip);
    body[24..28].copy_from_slice(&target);
    transmit(bar, &[0xff; 6], ETH_ARP, &body)?;
    for _ in 0..SPIN_LIMIT {
        let Some(frame) = receive(bar) else {
            spin_loop();
            continue;
        };
        if frame.len() < 42 || frame[12..14] != ETH_ARP.to_be_bytes() {
            continue;
        }
        if u16::from_be_bytes([frame[20], frame[21]]) != 2 || frame[28..32] != target {
            continue;
        }
        let mut sender = [0u8; 6];
        sender.copy_from_slice(&frame[22..28]);
        arp_cache_store(target, sender);
        return Ok(sender);
    }
    Err("e1000 received no ARP reply")
}

/// Answers one ARP request that asks for this interface's address.
///
/// The boot path only ever asks for neighbours. Nothing answered a request for
/// our own address, so a peer could resolve every other station but never us and
/// therefore could not open a connection into the VM. This is that other half:
/// the request is answered with our MAC and the sender is remembered so the
/// reply path needs no extra round trip.
fn answer_arp(bar: u64, frame: &[u8], serial: &mut SerialPort) -> bool {
    if frame.len() < 42 || frame[12..14] != ETH_ARP.to_be_bytes() {
        return false;
    }
    let request = &frame[14..42];
    let hardware = u16::from_be_bytes([request[0], request[1]]);
    let protocol = u16::from_be_bytes([request[2], request[3]]);
    let operation = u16::from_be_bytes([request[6], request[7]]);
    if hardware != 1 || protocol != ETH_IPV4 || request[4] != 6 || request[5] != 4 || operation != 1 {
        return false;
    }
    let config = *CONFIG.lock();
    let target = [request[24], request[25], request[26], request[27]];
    if config.mac == [0; 6] || target != config.ip {
        return false;
    }
    let mut sender_mac = [0u8; 6];
    sender_mac.copy_from_slice(&request[8..14]);
    let sender_ip = [request[14], request[15], request[16], request[17]];
    let mut body = [0u8; 28];
    body[0..2].copy_from_slice(&1u16.to_be_bytes());
    body[2..4].copy_from_slice(&ETH_IPV4.to_be_bytes());
    body[4] = 6;
    body[5] = 4;
    body[6..8].copy_from_slice(&2u16.to_be_bytes());
    body[8..14].copy_from_slice(&config.mac);
    body[14..18].copy_from_slice(&config.ip);
    body[18..24].copy_from_slice(&sender_mac);
    body[24..28].copy_from_slice(&sender_ip);
    if transmit(bar, &sender_mac, ETH_ARP, &body).is_err() {
        return false;
    }
    arp_cache_store(sender_ip, sender_mac);
    ARP_REQUESTS.fetch_add(1, Ordering::SeqCst);
    let _ = writeln!(
        serial,
        "VANTHEOR net: arp request from={} target={} reply=sent",
        Ip(sender_ip),
        Ip(target)
    );
    true
}

/// Number of neighbour requests this interface answered.
static ARP_REQUESTS: AtomicU64 = AtomicU64::new(0);

/// One parsed IPv4 datagram.
struct Ipv4<'a> {
    source: [u8; 4],
    destination: [u8; 4],
    protocol: u8,
    ttl: u8,
    /// Low header flags: bit 0 is more-fragments, bit 1 is do-not-fragment.
    flags: u8,
    /// Fragment offset in eight-byte units.
    offset: u16,
    payload: &'a [u8],
}

fn ipv4_parse(frame: &[u8]) -> Option<Ipv4<'_>> {
    if frame.len() < 34 || frame[12..14] != ETH_IPV4.to_be_bytes() {
        return None;
    }
    let datagram = &frame[14..];
    if datagram[0] >> 4 != 4 {
        return None;
    }
    let header = usize::from(datagram[0] & 0xf) * 4;
    if header < 20 || datagram.len() < header {
        return None;
    }
    let total = usize::from(u16::from_be_bytes([datagram[2], datagram[3]]));
    if total < header || total > datagram.len() {
        return None;
    }
    if ones_complement(&datagram[..header], 0) != 0 {
        return None;
    }
    let field = u16::from_be_bytes([datagram[6], datagram[7]]);
    Some(Ipv4 {
        source: [datagram[12], datagram[13], datagram[14], datagram[15]],
        destination: [datagram[16], datagram[17], datagram[18], datagram[19]],
        protocol: datagram[9],
        ttl: datagram[8],
        flags: ((field >> 13) & 0x7) as u8,
        offset: field & 0x1fff,
        payload: &datagram[header..total],
    })
}

/// One partially received datagram, keyed by source, identifier and protocol.
struct Reassembly {
    active: bool,
    source: [u8; 4],
    id: u16,
    protocol: u8,
    total: usize,
    written: usize,
    buffer: [u8; REASSEMBLY_BYTES],
}

impl Reassembly {
    const EMPTY: Self = Self {
        active: false,
        source: [0; 4],
        id: 0,
        protocol: 0,
        total: 0,
        written: 0,
        buffer: [0; REASSEMBLY_BYTES],
    };
}

static REASSEMBLY: IrqLock<[Reassembly; REASSEMBLY_SLOTS]> =
    IrqLock::new([Reassembly::EMPTY; REASSEMBLY_SLOTS]);
static mut REASSEMBLED: [u8; 14 + 20 + REASSEMBLY_BYTES] = [0; 14 + 20 + REASSEMBLY_BYTES];
static FRAGMENT_PARTS: AtomicU64 = AtomicU64::new(0);
static FRAGMENT_DATAGRAMS: AtomicU64 = AtomicU64::new(0);
static FRAGMENT_DROPS: AtomicU64 = AtomicU64::new(0);

/// Reassembles an IPv4 datagram split into fragments.
///
/// A complete frame is returned unchanged. A fragment is copied into its
/// datagram slot and `None` is returned until the last piece arrives, at which
/// point one rebuilt frame (headers plus the joined payload) is returned so the
/// protocol parsers only ever see whole datagrams.
fn reassemble<'a>(frame: &'a [u8], serial: &mut SerialPort) -> Option<&'a [u8]> {
    let ip = ipv4_parse(frame)?;
    // `df` only asks routers not to fragment the datagram; it does not make the
    // frame a fragment. Peers that set it for path-MTU discovery (Windows does
    // for every TCP segment) send complete datagrams, so they pass through here
    // like any other.
    if ip.flags & 0x1 == 0 && ip.offset == 0 {
        return Some(frame);
    }
    let identifier = u16::from_be_bytes([frame[18], frame[19]]);
    let offset = usize::from(ip.offset) * 8;
    let more = ip.flags & 0x1 != 0;
    let mut slots = REASSEMBLY.lock();
    let index = slots
        .iter()
        .position(|slot| {
            slot.active
                && slot.source == ip.source
                && slot.id == identifier
                && slot.protocol == ip.protocol
        })
        .or_else(|| slots.iter().position(|slot| !slot.active))?;
    let slot = &mut slots[index];
    if !slot.active {
        *slot = Reassembly {
            active: true,
            source: ip.source,
            id: identifier,
            protocol: ip.protocol,
            total: 0,
            written: 0,
            buffer: [0; REASSEMBLY_BYTES],
        };
    }
    if offset + ip.payload.len() > REASSEMBLY_BYTES {
        FRAGMENT_DROPS.fetch_add(1, Ordering::SeqCst);
        slot.active = false;
        return None;
    }
    slot.buffer[offset..offset + ip.payload.len()].copy_from_slice(ip.payload);
    slot.written = slot.written.max(offset + ip.payload.len());
    if !more {
        slot.total = offset + ip.payload.len();
    }
    FRAGMENT_PARTS.fetch_add(1, Ordering::SeqCst);
    let (written, total, protocol, source, id) = (
        slot.written,
        slot.total,
        slot.protocol,
        slot.source,
        slot.id,
    );
    let _ = writeln!(
        serial,
        "VANTHEOR net: fragment id={id} offset={offset} bytes={} mf={} total={total} written={written} state={}",
        ip.payload.len(),
        u8::from(more),
        if total != 0 && written >= total {
            "complete"
        } else {
            "partial"
        }
    );
    if total == 0 || written < total {
        return None;
    }
    let source_buffer = slot.buffer.as_ptr();
    // SAFETY: `REASSEMBLED` is module-owned and only written while the slot lock
    // is held, and the returned slice is consumed before the next fragment.
    let rebuilt = unsafe {
        let output = (&raw mut REASSEMBLED) as *mut u8;
        ptr::copy_nonoverlapping(frame.as_ptr(), output, 14);
        let header = output.add(14);
        ptr::copy_nonoverlapping(frame[14..34].as_ptr(), header, 20);
        // Clear the fragment bits and fix the total length header.
        *header.add(6) = 0;
        *header.add(7) = 0;
        let total_ip = 20 + total;
        *header.add(2) = (total_ip >> 8) as u8;
        *header.add(3) = total_ip as u8;
        *header.add(10) = 0;
        *header.add(11) = 0;
        let sum = ones_complement(slice::from_raw_parts(header, 20), 0);
        *header.add(10) = (sum >> 8) as u8;
        *header.add(11) = sum as u8;
        ptr::copy_nonoverlapping(source_buffer, header.add(20), total);
        core::slice::from_raw_parts(output, 14 + total_ip)
    };
    slots[index].active = false;
    FRAGMENT_DATAGRAMS.fetch_add(1, Ordering::SeqCst);
    let parts = FRAGMENT_PARTS.load(Ordering::SeqCst);
    let datagrams = FRAGMENT_DATAGRAMS.load(Ordering::SeqCst);
    let _ = writeln!(
        serial,
        "VANTHEOR net: fragment reassembled id={id} source={} protocol={} bytes={total} parts={parts} datagrams={datagrams}",
        Ip(source),
        protocol_label(protocol)
    );
    Some(rebuilt)
}

/// Names one IP protocol for the fragment log.
fn protocol_label(protocol: u8) -> &'static str {
    match protocol {
        IP_ICMP => "icmp",
        IP_UDP => "udp",
        IP_TCP => "tcp",
        _ => "other",
    }
}

/// Feeds two fragments through the reassembler and checks the joined payload.
///
/// This is a self-test rather than a wire test: QEMU's user-mode network never
/// fragments the traffic it generates, so the reassembly path is driven with
/// frames built in memory.
fn fragment_selftest(serial: &mut SerialPort) -> Result<(), &'static str> {
    let config = *CONFIG.lock();
    let mut datagram = [0u8; 40];
    for (index, byte) in datagram.iter_mut().enumerate() {
        *byte = index as u8;
    }
    // Two fragments of 16 and 24 bytes: the first carries more-fragments.
    let mut frames = [[0u8; 34 + 24]; 2];
    for (index, frame) in frames.iter_mut().enumerate() {
        let offset_bytes = if index == 0 { 0 } else { 16 };
        let length = if index == 0 { 16 } else { 24 };
        let mac = config.gateway_mac;
        frame[0..6].copy_from_slice(&mac);
        frame[6..12].copy_from_slice(&config.mac);
        frame[12..14].copy_from_slice(&ETH_IPV4.to_be_bytes());
        frame[14] = 0x45;
        let total = 20 + length;
        frame[16..18].copy_from_slice(&(total as u16).to_be_bytes());
        // Identifier 0x5a5a, and the fragment bits: first carries MF.
        frame[18..20].copy_from_slice(&0x5a5au16.to_be_bytes());
        let field = ((offset_bytes / 8) as u16) | if index == 0 { 0x2000 } else { 0 };
        frame[20..22].copy_from_slice(&field.to_be_bytes());
        frame[22] = 64;
        frame[23] = IP_UDP;
        frame[26..30].copy_from_slice(&config.ip);
        frame[30..34].copy_from_slice(&config.gateway);
        let checksum = ones_complement(&frame[14..34], 0);
        frame[24..26].copy_from_slice(&checksum.to_be_bytes());
        frame[34..34 + length].copy_from_slice(&datagram[offset_bytes..offset_bytes + length]);
        let length = 34 + length;
        let parsed =
            ipv4_parse(&frame[..length]).ok_or("fragment self-test frame did not parse")?;
        if parsed.protocol != IP_UDP {
            return Err("fragment self-test protocol mismatch");
        }
    }
    let mut joined = [0u8; REASSEMBLY_BYTES];
    let mut joined_len = 0usize;
    for frame in &frames {
        let length = 34 + if frame[20] & 0x20 != 0 { 16 } else { 24 };
        let Some(whole) = reassemble(&frame[..length], serial) else {
            continue;
        };
        let ip = ipv4_parse(whole).ok_or("reassembled datagram did not parse")?;
        joined[joined_len..joined_len + ip.payload.len()].copy_from_slice(ip.payload);
        joined_len += ip.payload.len();
    }
    if joined_len != datagram.len() || joined[..joined_len] != datagram {
        return Err("reassembled payload does not match the original datagram");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR net: fragment selftest parts={} bytes={joined_len} datagrams={} ok=1",
        FRAGMENT_PARTS.load(Ordering::SeqCst),
        FRAGMENT_DATAGRAMS.load(Ordering::SeqCst)
    );
    Ok(())
}

/// Wraps `payload` in an IPv4 header and hands the frame to the controller.
fn ipv4_send(
    bar: u64,
    destination_mac: &[u8; 6],
    source: [u8; 4],
    destination: [u8; 4],
    protocol: u8,
    payload: &[u8],
) -> Result<(), &'static str> {
    const PAYLOAD_MAX: usize = 576;
    if payload.len() > PAYLOAD_MAX {
        return Err("payload exceeds the IPv4 packet buffer");
    }
    let mut packet = [0u8; 20 + PAYLOAD_MAX];
    let total = 20 + payload.len();
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    let identifier = STATE.lock().tx_frames as u16 ^ 0x5641;
    packet[4..6].copy_from_slice(&identifier.to_be_bytes());
    packet[8] = 64;
    packet[9] = protocol;
    packet[12..16].copy_from_slice(&source);
    packet[16..20].copy_from_slice(&destination);
    let checksum = ones_complement(&packet[..20], 0);
    packet[10..12].copy_from_slice(&checksum.to_be_bytes());
    packet[20..total].copy_from_slice(payload);
    transmit(bar, destination_mac, ETH_IPV4, &packet[..total])
}

/// One parsed UDP datagram.
struct Datagram<'a> {
    source: [u8; 4],
    source_port: u16,
    destination_port: u16,
    payload: &'a [u8],
}

fn udp_parse(frame: &[u8]) -> Option<Datagram<'_>> {
    let ip = ipv4_parse(frame)?;
    if ip.protocol != IP_UDP {
        return None;
    }
    let datagram = ip.payload;
    if datagram.len() < 8 {
        return None;
    }
    let length = usize::from(u16::from_be_bytes([datagram[4], datagram[5]]));
    if length < 8 || length > datagram.len() {
        return None;
    }
    Some(Datagram {
        source: ip.source,
        source_port: u16::from_be_bytes([datagram[0], datagram[1]]),
        destination_port: u16::from_be_bytes([datagram[2], datagram[3]]),
        payload: &datagram[8..length],
    })
}

/// Sends one UDP datagram with a checksum over the IPv4 pseudo-header.
fn udp_send(
    bar: u64,
    source: [u8; 4],
    destination: [u8; 4],
    destination_mac: &[u8; 6],
    source_port: u16,
    destination_port: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    if 8 + payload.len() > 576 {
        return Err("datagram exceeds the UDP buffer");
    }
    let mut datagram = [0u8; 8 + 576];
    let length = 8 + payload.len();
    datagram[0..2].copy_from_slice(&source_port.to_be_bytes());
    datagram[2..4].copy_from_slice(&destination_port.to_be_bytes());
    datagram[4..6].copy_from_slice(&(length as u16).to_be_bytes());
    datagram[8..length].copy_from_slice(payload);
    // The pseudo-header is 16-bit aligned, so its words seed the same sum.
    let mut sum = 0u32;
    for pair in source.chunks_exact(2).chain(destination.chunks_exact(2)) {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    sum += u32::from(IP_UDP) + length as u32;
    let mut checksum = ones_complement(&datagram[..length], sum);
    if checksum == 0 {
        checksum = 0xffff;
    }
    datagram[6..8].copy_from_slice(&checksum.to_be_bytes());
    ipv4_send(
        bar,
        destination_mac,
        source,
        destination,
        IP_UDP,
        &datagram[..length],
    )
}

/// Builds one DHCP client message with the options the server needs.
fn dhcp_build(
    mac: &[u8; 6],
    transaction: u32,
    kind: u8,
    requested: Option<[u8; 4]>,
    server: Option<[u8; 4]>,
) -> ([u8; 300], usize) {
    let mut packet = [0u8; 300];
    packet[0] = 1; // BOOTREQUEST
    packet[1] = 1; // Ethernet
    packet[2] = 6; // hardware address length
    packet[4..8].copy_from_slice(&transaction.to_be_bytes());
    packet[10..12].copy_from_slice(&0x8000u16.to_be_bytes()); // broadcast reply
    packet[28..34].copy_from_slice(mac);
    packet[236..240].copy_from_slice(&DHCP_MAGIC);
    let mut offset = 240;
    packet[offset] = 53;
    packet[offset + 1] = 1;
    packet[offset + 2] = kind;
    offset += 3;
    if let Some(address) = requested {
        packet[offset] = 50;
        packet[offset + 1] = 4;
        packet[offset + 2..offset + 6].copy_from_slice(&address);
        offset += 6;
    }
    if let Some(address) = server {
        packet[offset] = 54;
        packet[offset + 1] = 4;
        packet[offset + 2..offset + 6].copy_from_slice(&address);
        offset += 6;
    }
    // Parameter request list: subnet mask, router, DNS and lease time.
    packet[offset] = 55;
    packet[offset + 1] = 4;
    packet[offset + 2..offset + 6].copy_from_slice(&[1, 3, 6, 51]);
    offset += 6;
    packet[offset] = 255;
    (packet, 300)
}

/// Finds one option inside a BOOTP payload.
fn dhcp_option(payload: &[u8], code: u8) -> Option<&[u8]> {
    let mut offset = 240;
    while offset < payload.len() {
        let option = payload[offset];
        if option == 255 {
            return None;
        }
        if option == 0 {
            offset += 1;
            continue;
        }
        if offset + 1 >= payload.len() {
            return None;
        }
        let length = usize::from(payload[offset + 1]);
        let end = offset + 2 + length;
        if end > payload.len() {
            return None;
        }
        if option == code {
            return Some(&payload[offset + 2..end]);
        }
        offset = end;
    }
    None
}

#[derive(Clone, Copy)]
struct Lease {
    address: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    server: [u8; 4],
    duration: u32,
}

/// Address the interface keeps when no DHCP server answers.
const LEASE_FALLBACK: Lease = Lease {
    address: GUEST_IP,
    mask: [255, 255, 255, 0],
    gateway: GATEWAY_IP,
    dns: DNS_IP,
    server: GATEWAY_IP,
    duration: 0,
};

/// Extracts the address and options of one DHCP server reply.
fn dhcp_reply(frame: &[u8], transaction: u32, kind: u8) -> Option<Lease> {
    let datagram = udp_parse(frame)?;
    // The server address is not pinned to the user-mode gateway: a real DHCP
    // server (VMware's own, or a LAN server) answers from its own address, so
    // the reply is accepted from any source and the transaction id below is
    // what ties it to our request.
    if datagram.source_port != 67 || datagram.destination_port != 68 {
        return None;
    }
    let payload = datagram.payload;
    if payload.len() < 240 || payload[0] != 2 {
        return None;
    }
    if u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]) != transaction {
        return None;
    }
    if payload[236..240] != DHCP_MAGIC {
        return None;
    }
    let reply_kind = dhcp_option(payload, 53)?;
    if reply_kind.len() != 1 || reply_kind[0] != kind {
        return None;
    }
    let mut lease = Lease {
        address: [payload[16], payload[17], payload[18], payload[19]],
        mask: [255, 255, 255, 0],
        // Without option 3 the server itself is the next hop, which is what a
        // single-subnet answer means in practice.
        gateway: datagram.source,
        dns: datagram.source,
        server: datagram.source,
        duration: 0,
    };
    if let Some(bytes) = dhcp_option(payload, 1) {
        if bytes.len() >= 4 {
            lease.mask.copy_from_slice(&bytes[..4]);
        }
    }
    if let Some(bytes) = dhcp_option(payload, 3) {
        if bytes.len() >= 4 {
            lease.gateway.copy_from_slice(&bytes[..4]);
        }
    }
    if let Some(bytes) = dhcp_option(payload, 6) {
        if bytes.len() >= 4 {
            lease.dns.copy_from_slice(&bytes[..4]);
        }
    }
    if let Some(bytes) = dhcp_option(payload, 54) {
        if bytes.len() >= 4 {
            lease.server.copy_from_slice(&bytes[..4]);
        }
    }
    if let Some(bytes) = dhcp_option(payload, 51) {
        if bytes.len() >= 4 {
            lease.duration = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
    }
    Some(lease)
}

/// Cycles the DHCP exchange may take, roughly four seconds on a 3 GHz core and
/// proportionally longer on a slower one.
const DHCP_WAIT_CYCLES: u64 = 12_000_000_000;

/// Waits for one DHCP reply of `kind` carrying our transaction identifier.
///
/// The budget is wall-clock through the time-stamp counter, not a spin count: a
/// real server checks the address it is about to offer for conflicts first, and
/// that check takes seconds, while the user-mode network answers at once.
fn dhcp_wait(bar: u64, transaction: u32, kind: u8) -> Result<Lease, &'static str> {
    // SAFETY: `_rdtsc` is available on x86_64 and has no side effects.
    let started = unsafe { core::arch::x86_64::_rdtsc() };
    let deadline = started.saturating_add(DHCP_WAIT_CYCLES);
    loop {
        match receive(bar) {
            Some(frame) => {
                if let Some(lease) = dhcp_reply(frame, transaction, kind) {
                    return Ok(lease);
                }
            }
            None => spin_loop(),
        }
        // SAFETY: as above.
        if unsafe { core::arch::x86_64::_rdtsc() } > deadline {
            return Err("no DHCP reply");
        }
    }
}

/// Runs a full DISCOVER/OFFER/REQUEST/ACK exchange with the user-mode gateway.
fn dhcp_lease(bar: u64, mac: &[u8; 6], serial: &mut SerialPort) -> Result<Lease, &'static str> {
    let transaction = 0x5641_4e31 ^ (u32::from(mac[5]) << 16) ^ u32::from(mac[4]);
    let (discover, length) = dhcp_build(mac, transaction, DHCP_DISCOVER, None, None);
    udp_send(
        bar,
        [0, 0, 0, 0],
        [255, 255, 255, 255],
        &[0xff; 6],
        68,
        67,
        &discover[..length],
    )?;
    let _ = writeln!(
        serial,
        "VANTHEOR net: dhcp discover transaction={transaction:#010x} udp=68->67"
    );
    let offer = dhcp_wait(bar, transaction, DHCP_OFFER)?;
    let _ = writeln!(
        serial,
        "VANTHEOR net: dhcp offer address={} server={}",
        Ip(offer.address),
        Ip(offer.server)
    );
    let (request, length) = dhcp_build(
        mac,
        transaction,
        DHCP_REQUEST,
        Some(offer.address),
        Some(offer.server),
    );
    udp_send(
        bar,
        [0, 0, 0, 0],
        [255, 255, 255, 255],
        &[0xff; 6],
        68,
        67,
        &request[..length],
    )?;
    let _ = writeln!(
        serial,
        "VANTHEOR net: dhcp request address={}",
        Ip(offer.address)
    );
    dhcp_wait(bar, transaction, DHCP_ACK)
}

/// Sends one ICMP echo request; the reply is not awaited here.
fn icmp_send(
    bar: u64,
    source: [u8; 4],
    destination: [u8; 4],
    destination_mac: &[u8; 6],
    sequence: u16,
) -> Result<(), &'static str> {
    let mut packet = [0u8; 8 + 32];
    packet[0] = ICMP_ECHO_REQUEST;
    packet[4..6].copy_from_slice(&ICMP_ID.to_be_bytes());
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    for (index, byte) in packet[8..].iter_mut().enumerate() {
        *byte = index as u8;
    }
    let checksum = ones_complement(&packet, 0);
    packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    ipv4_send(bar, destination_mac, source, destination, IP_ICMP, &packet)
}

/// Sends one ICMP echo request and validates the echo reply.
fn icmp_echo(
    bar: u64,
    source: [u8; 4],
    destination: [u8; 4],
    destination_mac: &[u8; 6],
    sequence: u16,
) -> Result<(u8, usize), &'static str> {
    icmp_send(bar, source, destination, destination_mac, sequence)?;
    for _ in 0..SPIN_LIMIT {
        let Some(frame) = receive(bar) else {
            spin_loop();
            continue;
        };
        let Some(ip) = ipv4_parse(frame) else {
            continue;
        };
        if ip.protocol != IP_ICMP || ip.source != destination {
            continue;
        }
        let reply = ip.payload;
        if reply.len() < 8 || reply[0] != ICMP_ECHO_REPLY {
            continue;
        }
        if u16::from_be_bytes([reply[4], reply[5]]) != ICMP_ID
            || u16::from_be_bytes([reply[6], reply[7]]) != sequence
        {
            continue;
        }
        if ones_complement(reply, 0) != 0 {
            return Err("icmp reply checksum is invalid");
        }
        return Ok((ip.ttl, reply.len()));
    }
    Err("e1000 received no ICMP echo reply")
}

// IPv6, neighbour discovery and ICMPv6.
//
// The stack is deliberately small: fixed headers, no extension-header chain, no
// fragmentation and a single router. What it does implement is the real control
// plane a host needs before it can use IPv6 at all: a link-local address derived
// from the MAC (EUI-64), route discovery through a Router Solicitation and the
// advertised prefix, Neighbor Solicitation/Advertisement for the next hop, and
// ICMPv6 echo plus UDP over the resulting address.

/// One IPv6 address, printed as eight lowercase hexadecimal groups.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Ipv6([u8; 16]);

impl fmt::Display for Ipv6 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, pair) in self.0.chunks_exact(2).enumerate() {
            if index > 0 {
                formatter.write_str(":")?;
            }
            write!(formatter, "{:x}", u16::from_be_bytes([pair[0], pair[1]]))?;
        }
        Ok(())
    }
}

const IPV6_ALL_ROUTERS: Ipv6 = Ipv6([0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x02]);
/// The user-mode network answers for `fec0::2`, the same host alias as 10.0.2.2.
const IPV6_ROUTER: Ipv6 = Ipv6([0xfe, 0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x02]);
const ICMPV6_ECHO_ID: u16 = 0x5642;
const NDP_LIMIT: usize = 8;

/// One resolved IPv6 neighbour.
#[derive(Clone, Copy)]
struct NdpEntry {
    address: [u8; 16],
    mac: [u8; 6],
}

impl NdpEntry {
    const EMPTY: Self = Self {
        address: [0u8; 16],
        mac: [0u8; 6],
    };

    fn matches(&self, address: &[u8; 16]) -> bool {
        self.mac != [0u8; 6] && self.address == *address
    }
}

static NDP_CACHE: IrqLock<[NdpEntry; NDP_LIMIT]> = IrqLock::new([NdpEntry::EMPTY; NDP_LIMIT]);
static NDP_CURSOR: AtomicU64 = AtomicU64::new(0);
static NDP_HITS: AtomicU64 = AtomicU64::new(0);
static NDP_MISSES: AtomicU64 = AtomicU64::new(0);
/// Neighbor Solicitations this interface answered.
static NDP_SOLICITATIONS: AtomicU64 = AtomicU64::new(0);

fn ndp_lookup(address: &[u8; 16]) -> Option<[u8; 6]> {
    let cache = NDP_CACHE.lock();
    for entry in cache.iter() {
        if entry.matches(address) {
            return Some(entry.mac);
        }
    }
    None
}

fn ndp_store(address: [u8; 16], mac: [u8; 6]) {
    let mut cache = NDP_CACHE.lock();
    if let Some(entry) = cache.iter_mut().find(|entry| entry.matches(&address)) {
        entry.mac = mac;
        return;
    }
    let index = (NDP_CURSOR.fetch_add(1, Ordering::SeqCst) as usize) % NDP_LIMIT;
    cache[index] = NdpEntry { address, mac };
}

fn ndp_len() -> usize {
    NDP_CACHE
        .lock()
        .iter()
        .filter(|entry| entry.mac != [0u8; 6])
        .count()
}

/// Turns a MAC into the 64-bit modified EUI-64 interface identifier.
fn eui64(mac: &[u8; 6]) -> [u8; 8] {
    [
        mac[0] ^ 0x02,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ]
}

/// `fe80::/64` address for this interface.
fn link_local(mac: &[u8; 6]) -> Ipv6 {
    let mut address = [0u8; 16];
    address[0] = 0xfe;
    address[1] = 0x80;
    address[8..].copy_from_slice(&eui64(mac));
    Ipv6(address)
}

/// Appends the interface identifier to an advertised `/64` prefix.
fn global_address(prefix: &[u8; 16], mac: &[u8; 6]) -> Ipv6 {
    let mut address = *prefix;
    address[8..].copy_from_slice(&eui64(mac));
    Ipv6(address)
}

/// Multicast MAC for a solicited-node group.
fn solicited_node_mac(target: &[u8; 16]) -> [u8; 6] {
    [0x33, 0x33, 0xff, target[13], target[14], target[15]]
}

/// IPv6 pseudo-header sum, used by both ICMPv6 and UDP over IPv6.
fn ipv6_pseudo_sum(source: &[u8; 16], destination: &[u8; 16], length: u16, next: u8) -> u32 {
    let mut sum = 0u32;
    for pair in source.chunks_exact(2).chain(destination.chunks_exact(2)) {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    // The upper half of the 32-bit length is zero, so only `length` and the
    // zero-padded next-header word remain.
    sum + u32::from(length) + u32::from(next)
}

/// Wraps `payload` in a fixed IPv6 header and hands the frame to the controller.
fn ipv6_send(
    bar: u64,
    destination_mac: &[u8; 6],
    source: Ipv6,
    destination: Ipv6,
    next: u8,
    payload: &[u8],
) -> Result<(), &'static str> {
    const PAYLOAD_MAX: usize = 576;
    if payload.len() > PAYLOAD_MAX {
        return Err("payload exceeds the IPv6 packet buffer");
    }
    let mut packet = [0u8; 40 + PAYLOAD_MAX];
    let total = 40 + payload.len();
    packet[0] = 0x60;
    packet[4..6].copy_from_slice(&(payload.len() as u16).to_be_bytes());
    packet[6] = next;
    packet[7] = 64;
    packet[8..24].copy_from_slice(&source.0);
    packet[24..40].copy_from_slice(&destination.0);
    packet[40..total].copy_from_slice(payload);
    transmit(bar, destination_mac, ETH_IPV6, &packet[..total])
}

/// One parsed IPv6 datagram.
struct Ipv6Datagram<'a> {
    source: Ipv6,
    destination: Ipv6,
    next: u8,
    hop_limit: u8,
    payload: &'a [u8],
}

fn ipv6_parse(frame: &[u8]) -> Option<Ipv6Datagram<'_>> {
    if frame.len() < 14 + 40 || frame[12..14] != ETH_IPV6.to_be_bytes() {
        return None;
    }
    let packet = &frame[14..];
    if packet[0] >> 4 != 6 {
        return None;
    }
    // Extension headers are not parsed: the field is used as the next-header
    // value directly, which is what every message this stack sends or expects
    // uses.
    let length = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
    if 40 + length > packet.len() {
        return None;
    }
    let mut source = [0u8; 16];
    let mut destination = [0u8; 16];
    source.copy_from_slice(&packet[8..24]);
    destination.copy_from_slice(&packet[24..40]);
    Some(Ipv6Datagram {
        source: Ipv6(source),
        destination: Ipv6(destination),
        next: packet[6],
        hop_limit: packet[7],
        payload: &packet[40..40 + length],
    })
}

/// Sends one ICMPv6 message after filling in its checksum.
fn icmpv6_send(
    bar: u64,
    source: Ipv6,
    destination: Ipv6,
    destination_mac: &[u8; 6],
    message: &mut [u8],
) -> Result<(), &'static str> {
    if message.len() > 576 {
        return Err("icmpv6 message exceeds the packet buffer");
    }
    message[2] = 0;
    message[3] = 0;
    let sum = ipv6_pseudo_sum(&source.0, &destination.0, message.len() as u16, IPV6_ICMP);
    let checksum = ones_complement(message, sum);
    message[2..4].copy_from_slice(&checksum.to_be_bytes());
    ipv6_send(
        bar,
        destination_mac,
        source,
        destination,
        IPV6_ICMP,
        message,
    )
}

/// Sends a Neighbor Solicitation or Advertisement.
fn ndp_send(
    bar: u64,
    source: Ipv6,
    destination: Ipv6,
    destination_mac: &[u8; 6],
    kind: u8,
    target: &[u8; 16],
    link_layer_mac: &[u8; 6],
) -> Result<(), &'static str> {
    let mut message = [0u8; 32];
    message[0] = kind;
    message[8..24].copy_from_slice(target);
    // Source/target link-layer address option: type, length in 8-byte units.
    message[24] = if kind == ICMPV6_NS { 1 } else { 2 };
    message[25] = 1;
    message[26..32].copy_from_slice(link_layer_mac);
    icmpv6_send(bar, source, destination, destination_mac, &mut message)
}

/// Sends a Router Solicitation with the source link-layer option.
fn router_solicit(bar: u64, source: Ipv6, mac: &[u8; 6]) -> Result<(), &'static str> {
    let mut message = [0u8; 16];
    message[0] = ICMPV6_RS;
    message[8] = 1;
    message[9] = 1;
    message[10..16].copy_from_slice(mac);
    icmpv6_send(
        bar,
        source,
        IPV6_ALL_ROUTERS,
        &[0x33, 0x33, 0, 0, 0, 2],
        &mut message,
    )
}

/// Sends one ICMPv6 echo request.
fn icmpv6_echo_send(
    bar: u64,
    source: Ipv6,
    destination: Ipv6,
    destination_mac: &[u8; 6],
    sequence: u16,
) -> Result<(), &'static str> {
    let mut message = [0u8; 8 + 32];
    message[0] = ICMPV6_ECHO_REQUEST;
    message[4..6].copy_from_slice(&ICMPV6_ECHO_ID.to_be_bytes());
    message[6..8].copy_from_slice(&sequence.to_be_bytes());
    for (index, byte) in message[8..].iter_mut().enumerate() {
        *byte = index as u8;
    }
    icmpv6_send(bar, source, destination, destination_mac, &mut message)
}

/// Answers an incoming Neighbor Solicitation that asks for one of our
/// addresses.
///
/// This direction matters as much as resolving the next hop: the peer cannot
/// deliver a packet until it has learned our link-layer address, so a stack that
/// only sends solicitations never receives anything.
fn answer_solicitation(bar: u64, datagram: &Ipv6Datagram<'_>, ours: &[Ipv6]) -> bool {
    let message = datagram.payload;
    if datagram.next != IPV6_ICMP || message.len() < 32 || message[0] != ICMPV6_NS {
        return false;
    }
    let mut target = [0u8; 16];
    target.copy_from_slice(&message[8..24]);
    if !ours.iter().any(|address| address.0 == target) {
        return false;
    }
    if message[24] != 1 || message[25] != 1 {
        return false;
    }
    let mut requester = [0u8; 6];
    requester.copy_from_slice(&message[26..32]);
    let mut advertisement = [0u8; 32];
    advertisement[0] = ICMPV6_NA;
    // Solicited and override flags.
    advertisement[7] = 0x60;
    advertisement[8..24].copy_from_slice(&target);
    advertisement[24] = 2;
    advertisement[25] = 1;
    advertisement[26..32].copy_from_slice(&source_mac());
    let sent = icmpv6_send(
        bar,
        Ipv6(target),
        datagram.source,
        &requester,
        &mut advertisement,
    )
    .is_ok();
    if sent {
        NDP_SOLICITATIONS.fetch_add(1, Ordering::SeqCst);
    }
    sent
}

/// Resolves one IPv6 neighbour: cache first, then a solicitation on the
/// solicited-node multicast group, then one more solicitation addressed to the
/// next hop the IPv4 ARP exchange already discovered.
///
/// The user-mode network runs both families on one virtual interface, so the
/// ARP answer is a valid hint for the IPv6 next hop. The hint is only used as a
/// destination for the solicitation; the address that is cached still comes
/// from a real advertisement.
fn ndp_resolve(
    bar: u64,
    source: Ipv6,
    target: Ipv6,
    hint: &[u8; 6],
    ours: &[Ipv6],
) -> Result<[u8; 6], &'static str> {
    if let Some(mac) = ndp_lookup(&target.0) {
        NDP_HITS.fetch_add(1, Ordering::SeqCst);
        return Ok(mac);
    }
    NDP_MISSES.fetch_add(1, Ordering::SeqCst);
    let local = source_mac();
    for destination_mac in [solicited_node_mac(&target.0), *hint] {
        ndp_send(
            bar,
            source,
            target,
            &destination_mac,
            ICMPV6_NS,
            &target.0,
            &local,
        )?;
        for _ in 0..SPIN_LIMIT {
            let Some(frame) = receive(bar) else {
                spin_loop();
                continue;
            };
            let Some(datagram) = ipv6_parse(frame) else {
                continue;
            };
            if answer_solicitation(bar, &datagram, ours) {
                continue;
            }
            if datagram.next != IPV6_ICMP {
                continue;
            }
            let Some(mac) = parse_neighbour_advertisement(datagram.payload, &target.0) else {
                continue;
            };
            ndp_store(target.0, mac);
            return Ok(mac);
        }
    }
    Err("e1000 received no neighbour advertisement")
}

/// The MAC address of this controller, kept in the configuration block.
fn source_mac() -> [u8; 6] {
    CONFIG.lock().mac
}

/// Route discovery result: the advertised prefix, its length, the MTU and the
/// router's link-layer address when it included one.
struct Advertisement {
    prefix: [u8; 16],
    prefix_length: u8,
    mtu: u16,
    router_mac: Option<[u8; 6]>,
}

/// Parses the options of one Router Advertisement.
fn parse_advertisement(message: &[u8]) -> Option<Advertisement> {
    if message.len() < 16 || message[0] != ICMPV6_RA {
        return None;
    }
    let mut advertisement = Advertisement {
        prefix: [0u8; 16],
        prefix_length: 0,
        mtu: 0,
        router_mac: None,
    };
    let mut offset = 16;
    while offset + 2 <= message.len() {
        let kind = message[offset];
        let units = usize::from(message[offset + 1]);
        if units == 0 {
            break;
        }
        let length = units * 8;
        if offset + length > message.len() {
            break;
        }
        match kind {
            1 if length >= 8 => {
                let mut router = [0u8; 6];
                router.copy_from_slice(&message[offset + 2..offset + 8]);
                advertisement.router_mac = Some(router);
            }
            3 if length >= 32 => {
                advertisement.prefix_length = message[offset + 2];
                advertisement
                    .prefix
                    .copy_from_slice(&message[offset + 14..offset + 30]);
            }
            5 if length >= 8 => {
                advertisement.mtu = u16::from_be_bytes([message[offset + 4], message[offset + 5]]);
            }
            _ => {}
        }
        offset += length;
    }
    Some(advertisement)
}

/// Extracts the link-layer address from a Neighbor Advertisement for `target`.
fn parse_neighbour_advertisement(message: &[u8], target: &[u8; 16]) -> Option<[u8; 6]> {
    if message.len() < 32 || message[0] != ICMPV6_NA || message[8..24] != *target {
        return None;
    }
    if message[24] != 2 || message[25] != 1 {
        return None;
    }
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&message[26..32]);
    Some(mac)
}

/// Sends a Router Solicitation and parses the first Router Advertisement.
fn router_advertisement(bar: u64, source: Ipv6, mac: &[u8; 6]) -> Option<Advertisement> {
    router_solicit(bar, source, mac).ok()?;
    for _ in 0..SPIN_LIMIT {
        let Some(frame) = receive(bar) else {
            spin_loop();
            continue;
        };
        let Some(datagram) = ipv6_parse(frame) else {
            continue;
        };
        if datagram.next != IPV6_ICMP {
            continue;
        }
        return parse_advertisement(datagram.payload);
    }
    None
}

/// Sends one ICMPv6 echo request and validates the echo reply.
fn icmpv6_echo(
    bar: u64,
    source: Ipv6,
    destination: Ipv6,
    destination_mac: &[u8; 6],
    sequence: u16,
    ours: &[Ipv6],
) -> Result<(u8, usize), &'static str> {
    icmpv6_echo_send(bar, source, destination, destination_mac, sequence)?;
    let mut resent = false;
    for _ in 0..SPIN_LIMIT {
        let Some(frame) = receive(bar) else {
            spin_loop();
            continue;
        };
        let Some(datagram) = ipv6_parse(frame) else {
            continue;
        };
        if answer_solicitation(bar, &datagram, ours) {
            // The peer cannot deliver its answer until it has learned our
            // link-layer address. The request may have arrived before that
            // resolution finished, so it is repeated exactly once.
            if !resent {
                resent = true;
                let _ = icmpv6_echo_send(bar, source, destination, destination_mac, sequence);
            }
            continue;
        }
        if datagram.next != IPV6_ICMP || datagram.payload.len() < 8 {
            continue;
        }
        let reply = datagram.payload;
        if reply[0] != ICMPV6_ECHO_REPLY || datagram.source != destination {
            continue;
        }
        if u16::from_be_bytes([reply[4], reply[5]]) != ICMPV6_ECHO_ID
            || u16::from_be_bytes([reply[6], reply[7]]) != sequence
        {
            continue;
        }
        let sum = ipv6_pseudo_sum(
            &datagram.source.0,
            &datagram.destination.0,
            reply.len() as u16,
            IPV6_ICMP,
        );
        if ones_complement(reply, sum) != 0 {
            return Err("icmpv6 reply checksum is invalid");
        }
        return Ok((datagram.hop_limit, reply.len()));
    }
    Err("e1000 received no ICMPv6 echo reply")
}

/// Sends one UDP datagram over IPv6 with the pseudo-header checksum.
fn udp6_send(
    bar: u64,
    source: Ipv6,
    destination: Ipv6,
    destination_mac: &[u8; 6],
    source_port: u16,
    destination_port: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    if 8 + payload.len() > 576 {
        return Err("datagram exceeds the UDP buffer");
    }
    let mut datagram = [0u8; 8 + 576];
    let length = 8 + payload.len();
    datagram[0..2].copy_from_slice(&source_port.to_be_bytes());
    datagram[2..4].copy_from_slice(&destination_port.to_be_bytes());
    datagram[4..6].copy_from_slice(&(length as u16).to_be_bytes());
    datagram[8..length].copy_from_slice(payload);
    let sum = ipv6_pseudo_sum(&source.0, &destination.0, length as u16, IPV6_UDP);
    let mut checksum = ones_complement(&datagram[..length], sum);
    if checksum == 0 {
        checksum = 0xffff;
    }
    datagram[6..8].copy_from_slice(&checksum.to_be_bytes());
    ipv6_send(
        bar,
        destination_mac,
        source,
        destination,
        IPV6_UDP,
        &datagram[..length],
    )
}

/// Sends a UDP payload to `destination` and waits for one datagram back.
fn udp6_echo(
    bar: u64,
    source: Ipv6,
    destination: Ipv6,
    destination_mac: &[u8; 6],
    port: u16,
    payload: &[u8],
    out: &mut [u8],
    ours: &[Ipv6],
) -> Result<usize, &'static str> {
    udp6_send(
        bar,
        source,
        destination,
        destination_mac,
        port,
        port,
        payload,
    )?;
    for _ in 0..SPIN_LIMIT {
        let Some(frame) = receive(bar) else {
            spin_loop();
            continue;
        };
        let Some(datagram) = ipv6_parse(frame) else {
            continue;
        };
        if answer_solicitation(bar, &datagram, ours) {
            continue;
        }
        if datagram.next != IPV6_UDP || datagram.payload.len() < 8 || datagram.source != destination
        {
            continue;
        }
        let body = datagram.payload;
        if u16::from_be_bytes([body[2], body[3]]) != port {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([body[4], body[5]]));
        if length < 8 || length > body.len() {
            continue;
        }
        let data = &body[8..length];
        let take = data.len().min(out.len());
        out[..take].copy_from_slice(&data[..take]);
        return Ok(take);
    }
    Err("e1000 received no IPv6 UDP reply")
}

/// Frame-level IPv6 selftest: header round trip, Router Advertisement parsing,
/// Neighbor Advertisement parsing and both pseudo-header checksums.
///
/// The user-mode network does not answer neighbor discovery, so the control
/// plane's parsers are also exercised on frames built in memory. This proves the
/// decode paths and the checksums; the live exchange is reported separately.
fn ipv6_frame_selftest(serial: &mut SerialPort, mac: &[u8; 6]) -> bool {
    let source = link_local(mac);
    let mut frame = [0u8; 14 + 40 + 32];
    frame[12] = 0x86;
    frame[13] = 0xdd;
    frame[14] = 0x60;
    frame[18..20].copy_from_slice(&32u16.to_be_bytes());
    frame[20] = IPV6_ICMP;
    frame[21] = 64;
    frame[22..38].copy_from_slice(&source.0);
    frame[38..54].copy_from_slice(&IPV6_ROUTER.0);
    frame[54] = ICMPV6_ECHO_REQUEST;
    let parsed = ipv6_parse(&frame);
    let header_ok = matches!(
        &parsed,
        Some(datagram) if datagram.next == IPV6_ICMP
            && datagram.hop_limit == 64
            && datagram.source == source
            && datagram.destination == IPV6_ROUTER
            && datagram.payload.len() == 32
    );

    // Router Advertisement: prefix fec0::/64, MTU 1500, router MAC option.
    let mut advertisement = [0u8; 16 + 32 + 8 + 8];
    advertisement[0] = ICMPV6_RA;
    let mut option = 16;
    advertisement[option] = 3;
    advertisement[option + 1] = 4;
    advertisement[option + 2] = 64;
    advertisement[option + 14] = 0xfe;
    advertisement[option + 15] = 0xc0;
    option += 32;
    advertisement[option] = 5;
    advertisement[option + 1] = 1;
    advertisement[option + 4..option + 6].copy_from_slice(&1500u16.to_be_bytes());
    option += 8;
    advertisement[option] = 1;
    advertisement[option + 1] = 1;
    advertisement[option + 2..option + 8].copy_from_slice(&[0x52, 0x55, 0x0a, 0x00, 0x02, 0x02]);
    let ra_ok = matches!(
        parse_advertisement(&advertisement),
        Some(parsed) if parsed.prefix_length == 64
            && parsed.mtu == 1500
            && parsed.prefix[0] == 0xfe
            && parsed.prefix[1] == 0xc0
            && parsed.router_mac == Some([0x52, 0x55, 0x0a, 0x00, 0x02, 0x02])
    );

    // Neighbor Advertisement with a target link-layer address option.
    let mut neighbour = [0u8; 32];
    neighbour[0] = ICMPV6_NA;
    neighbour[8..24].copy_from_slice(&IPV6_ROUTER.0);
    neighbour[24] = 2;
    neighbour[25] = 1;
    neighbour[26..32].copy_from_slice(&[0x52, 0x55, 0x0a, 0x00, 0x02, 0x02]);
    let na_ok = parse_neighbour_advertisement(&neighbour, &IPV6_ROUTER.0)
        == Some([0x52, 0x55, 0x0a, 0x00, 0x02, 0x02]);

    // A message whose checksum field was filled in must sum to zero.
    let mut message = [0u8; 40];
    message[0] = ICMPV6_ECHO_REQUEST;
    let sum = ipv6_pseudo_sum(&source.0, &IPV6_ROUTER.0, message.len() as u16, IPV6_ICMP);
    let checksum = ones_complement(&message, sum);
    message[2..4].copy_from_slice(&checksum.to_be_bytes());
    let icmp_ok = ones_complement(&message, sum) == 0;
    let udp_ok = {
        let mut datagram = [0u8; 16];
        datagram[4..6].copy_from_slice(&16u16.to_be_bytes());
        let sum = ipv6_pseudo_sum(&source.0, &IPV6_ROUTER.0, 16, IPV6_UDP);
        let mut checksum = ones_complement(&datagram, sum);
        if checksum == 0 {
            checksum = 0xffff;
        }
        datagram[6..8].copy_from_slice(&checksum.to_be_bytes());
        ones_complement(&datagram, sum) == 0
    };

    let checks = header_ok as u32 + ra_ok as u32 + na_ok as u32 + icmp_ok as u32 + udp_ok as u32;
    let _ = writeln!(
        serial,
        "VANTHEOR net: ipv6 selftest checks={checks}/5 header={} ra={} na={} icmp-checksum={} udp-checksum={}",
        header_ok as u8, ra_ok as u8, na_ok as u8, icmp_ok as u8, udp_ok as u8
    );
    checks == 5
}

/// Exercises the IPv6 control plane: link-local address, route discovery,
/// neighbour resolution, ICMPv6 echo and one UDP round trip.
///
/// Every stage reports what actually happened. A stage that the user-mode
/// network does not answer prints `status=unavailable` and the selftest keeps
/// going, so the boot log never claims a capability the host did not provide.
pub fn ipv6_selftest(serial: &mut SerialPort, bar: u64, mac: &[u8; 6], hint: &[u8; 6]) {
    let local = link_local(mac);
    let interface = eui64(mac);
    let _ = writeln!(
        serial,
        "VANTHEOR net: ipv6 link-local {} eui64={:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x} type=link-local",
        local,
        interface[0],
        interface[1],
        interface[2],
        interface[3],
        interface[4],
        interface[5],
        interface[6],
        interface[7]
    );

    let advertisement = router_advertisement(bar, local, mac);
    ipv6_frame_selftest(serial, mac);
    let router = IPV6_ROUTER;
    let global = match &advertisement {
        Some(advertisement) if advertisement.prefix_length == 64 => {
            let address = global_address(&advertisement.prefix, mac);
            let _ = writeln!(
                serial,
                "VANTHEOR net: ipv6 router advertisement prefix={}/{} mtu={} source=router status=ok",
                Ipv6(advertisement.prefix),
                advertisement.prefix_length,
                advertisement.mtu
            );
            let _ = writeln!(
                serial,
                "VANTHEOR net: ipv6 global {} prefix={}/{} source=advertisement status=ok",
                address,
                Ipv6(advertisement.prefix),
                advertisement.prefix_length
            );
            address
        }
        _ => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: ipv6 router advertisement status=unavailable fallback=static-prefix"
            );
            let mut prefix = [0u8; 16];
            prefix[0] = 0xfe;
            prefix[1] = 0xc0;
            let address = global_address(&prefix, mac);
            let _ = writeln!(
                serial,
                "VANTHEOR net: ipv6 global {} prefix=fec0::/64 source=static status=ok",
                address
            );
            address
        }
    };

    let destination_mac = match ndp_resolve(bar, local, router, hint, &[local, global]) {
        Ok(mac) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: ipv6 ndp target={} mac={} entries={} hits={} misses={} state=reachable",
                router,
                Mac(mac),
                ndp_len(),
                NDP_HITS.load(Ordering::SeqCst),
                NDP_MISSES.load(Ordering::SeqCst)
            );
            mac
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: ipv6 ndp target={} status=unavailable reason={error} next_hop=arp-hint",
                router
            );
            *hint
        }
    };

    let source = global;
    match icmpv6_echo(bar, source, router, &destination_mac, 1, &[local, source]) {
        Ok((hop_limit, bytes)) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: icmpv6 echo id={ICMPV6_ECHO_ID:#06x} seq=1 source={} target={} reply=ok hop={hop_limit} bytes={bytes}",
                source, router
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: icmpv6 echo source={} target={} reply=absent reason={error}",
                source, router
            );
        }
    }

    // The user-mode network maps the host loopback to `fec0::2`; port 2325 is
    // the UDP echo service the regression test starts on the host.
    let mut reply = [0u8; 32];
    match udp6_echo(
        bar,
        source,
        router,
        &destination_mac,
        2325,
        b"VANTHEOR-UDP6",
        &mut reply,
        &[local, source],
    ) {
        Ok(bytes) => {
            let text = core::str::from_utf8(&reply[..bytes]).unwrap_or("?");
            let _ = writeln!(
                serial,
                "VANTHEOR net: udp6 echo source={} target={}:2325 bytes={bytes} payload=\"{text}\" status=ok",
                source, router
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: udp6 echo source={} target={}:2325 status=unavailable reason={error}",
                source, router
            );
        }
    }

    let state = *STATE.lock();
    let _ = writeln!(
        serial,
        "VANTHEOR net: ipv6 summary link_local=1 global=1 solicitations_answered={} ndp_entries={} tx_total={}",
        NDP_SOLICITATIONS.load(Ordering::SeqCst),
        ndp_len(),
        state.tx_frames
    );
}

/// Records what one received frame carried, for the interrupt evidence.
fn classify(frame: &[u8], state: &mut Counters) {
    if frame.len() < 14 {
        state.last_kind = KIND_OTHER;
        return;
    }
    if frame[12..14] == ETH_ARP.to_be_bytes() {
        state.last_kind = KIND_ARP;
        return;
    }
    if frame[12..14] == ETH_IPV6.to_be_bytes() {
        return;
    }
    if frame[12..14] != ETH_IPV4.to_be_bytes() || frame.len() < 34 {
        state.last_kind = KIND_OTHER;
        return;
    }
    state.last_kind = match frame[23] {
        IP_ICMP => {
            if frame.len() >= 42 {
                state.last_icmp_type = frame[34];
                state.last_icmp_id = u16::from_be_bytes([frame[38], frame[39]]);
                state.last_icmp_seq = u16::from_be_bytes([frame[40], frame[41]]);
            }
            KIND_ICMP
        }
        IP_UDP => KIND_UDP,
        _ => KIND_OTHER,
    };
}

/// Receive interrupt entry point: acknowledge the controller and empty the ring.
pub fn on_irq() {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return;
    }
    // Reading ICR clears the causes, which also deasserts the level-triggered
    // PCI interrupt line before the local APIC is acknowledged.
    let cause = read32(bar, REG_ICR);
    let receive = cause & (ICR_RXT0 | ICR_RXDMT0 | ICR_RXO | ICR_RXSEQ);
    let mut state = STATE.lock();
    state.irqs += 1;
    state.last_cause = cause;
    if receive == 0 {
        return;
    }
    // The blocking HTTP client owns the receive ring while a request is in
    // flight; draining here would take frames out of the ring before the poller
    // can read them, so the interrupt only acknowledges the controller.
    if POLLING.load(Ordering::SeqCst) {
        return;
    }
    for _ in 0..RX_COUNT {
        let index = state.rx_cursor;
        // SAFETY: The controller updates these descriptors in place.
        let descriptor = unsafe { ptr::read_volatile(rx_descriptor(index)) };
        if descriptor.status & RXD_STATUS_DD == 0 {
            break;
        }
        let length = usize::from(descriptor.length);
        let valid = descriptor.errors == 0 && (14..=BUFFER_BYTES).contains(&length);
        if valid {
            // SAFETY: The controller filled this buffer and `length` is in range.
            let frame =
                unsafe { core::slice::from_raw_parts(rx_buffer(index) as *const u8, length) };
            classify(frame, &mut state);
            if frame.len() >= 14 && frame[12..14] == ETH_IPV6.to_be_bytes() {
                // IPv6 is polled by its own selftest; it never enters the IPv4
                // frame queue or the IPv4 receive counter.
            } else {
                queue_push(frame, &mut state);
                state.rx_frames += 1;
            }
        }
        // SAFETY: A consumed descriptor goes back to the controller.
        unsafe {
            let mut cleared = descriptor;
            cleared.status = 0;
            ptr::write_volatile(rx_descriptor(index), cleared);
        }
        write32(bar, REG_RDT, index as u32);
        state.rx_cursor = (index + 1) % RX_COUNT;
    }
}

/// Drains the receive ring from thread context.
///
/// The receive interrupt normally does this work. A controller whose interrupt
/// line is never delivered (VMware's e1000 behind NAT, for instance) would
/// leave every frame sitting in the ring instead, so the session loop collects
/// them here as well: the queue is what the TCP endpoints and the socket layer
/// actually read from.
fn drain_ring(bar: u64) {
    let mut state = STATE.lock();
    for _ in 0..RX_COUNT {
        let index = state.rx_cursor;
        // SAFETY: The controller updates these descriptors in place.
        let descriptor = unsafe { ptr::read_volatile(rx_descriptor(index)) };
        if descriptor.status & RXD_STATUS_DD == 0 {
            break;
        }
        let length = usize::from(descriptor.length);
        let valid = descriptor.errors == 0 && (14..=BUFFER_BYTES).contains(&length);
        if valid {
            // SAFETY: The controller filled this buffer and `length` is in range.
            let frame =
                unsafe { core::slice::from_raw_parts(rx_buffer(index) as *const u8, length) };
            classify(frame, &mut state);
            if frame.len() >= 14 && frame[12..14] == ETH_IPV6.to_be_bytes() {
                // IPv6 is polled by its own selftest; it never enters the IPv4
                // frame queue.
            } else {
                queue_push(frame, &mut state);
                state.rx_frames += 1;
            }
        }
        // SAFETY: A consumed descriptor goes back to the controller.
        unsafe {
            let mut cleared = descriptor;
            cleared.status = 0;
            ptr::write_volatile(rx_descriptor(index), cleared);
        }
        write32(bar, REG_RDT, index as u32);
        state.rx_cursor = (index + 1) % RX_COUNT;
    }
}

fn kind_name(kind: u8) -> &'static str {
    match kind {
        KIND_ARP => "arp",
        KIND_ICMP => "icmp",
        KIND_UDP => "udp",
        KIND_OTHER => "other",
        _ => "none",
    }
}

/// One frame waiting for the network service in thread context.
#[derive(Clone, Copy)]
struct FrameSlot {
    length: u16,
    data: [u8; MAX_FRAME],
}

const FRAME_SLOT_EMPTY: FrameSlot = FrameSlot {
    length: 0,
    data: [0; MAX_FRAME],
};

struct FrameQueue {
    slots: [FrameSlot; FRAME_QUEUE],
    head: usize,
    len: usize,
}

impl FrameQueue {
    const fn new() -> Self {
        Self {
            slots: [FRAME_SLOT_EMPTY; FRAME_QUEUE],
            head: 0,
            len: 0,
        }
    }
}

static FRAMES: IrqLock<FrameQueue> = IrqLock::new(FrameQueue::new());

/// Copies one received frame into the queue the session drains.
fn queue_push(frame: &[u8], state: &mut Counters) {
    let mut queue = FRAMES.lock();
    if queue.len == FRAME_QUEUE {
        state.dropped_frames += 1;
        return;
    }
    let index = (queue.head + queue.len) % FRAME_QUEUE;
    let length = frame.len().min(MAX_FRAME);
    queue.slots[index].length = length as u16;
    queue.slots[index].data[..length].copy_from_slice(&frame[..length]);
    queue.len += 1;
}

/// Pops one queued frame into the scratch buffer for thread-context parsing.
fn next_frame() -> Option<&'static [u8]> {
    let mut queue = FRAMES.lock();
    if queue.len == 0 {
        return None;
    }
    let index = queue.head;
    let length = usize::from(queue.slots[index].length);
    // SAFETY: The slot is module-owned and `length` was clamped on insertion.
    let scratch = unsafe {
        let scratch = (&raw mut RX_SCRATCH) as *mut u8;
        ptr::copy_nonoverlapping(queue.slots[index].data.as_ptr(), scratch, length);
        scratch
    };
    queue.head = (index + 1) % FRAME_QUEUE;
    queue.len -= 1;
    // SAFETY: `RX_SCRATCH` outlives the borrow; the next pop overwrites it
    // only after the caller has finished parsing this frame.
    Some(unsafe { core::slice::from_raw_parts(scratch, length) })
}

/// Moves every queued frame the socket layer owns into its inbox.
///
/// The session loop normally delivers socket frames through [`service`], but a
/// blocking socket call runs on the same thread and cannot rely on the loop
/// having run since the interrupt queued the frame. Frames that do not belong
/// to a socket are pushed back in their original order.
fn socket_drain_queue() {
    let mut kept = [FRAME_SLOT_EMPTY; FRAME_QUEUE];
    let mut kept_len = 0usize;
    for _ in 0..FRAME_QUEUE {
        let mut queue = FRAMES.lock();
        if queue.len == 0 {
            break;
        }
        let index = queue.head;
        let slot = queue.slots[index];
        queue.head = (index + 1) % FRAME_QUEUE;
        queue.len -= 1;
        drop(queue);
        let length = usize::from(slot.length);
        let frame = &slot.data[..length];
        let owned = match tcp_parse(frame) {
            Some(segment) => crate::socket::owns(segment.destination_port),
            None => false,
        };
        if owned {
            crate::socket::deliver(frame);
        } else if kept_len < FRAME_QUEUE {
            kept[kept_len] = slot;
            kept_len += 1;
        }
    }
    if kept_len > 0 {
        let mut queue = FRAMES.lock();
        for slot in &kept[..kept_len] {
            if queue.len == FRAME_QUEUE {
                break;
            }
            let index = (queue.head + queue.len) % FRAME_QUEUE;
            queue.slots[index] = *slot;
            queue.len += 1;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TcpState {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    LastAck,
}

/// One TCP endpoint: a single connection at a time.
#[derive(Clone, Copy)]
struct Tcp {
    state: TcpState,
    port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    irs: u32,
    iss: u32,
    snd_una: u32,
    snd_nxt: u32,
    rcv_nxt: u32,
    snd_wnd: u16,
    retransmit_at: u64,
    pending: [u8; TCP_ECHO_MAX],
    pending_len: usize,
    received: usize,
    echoed: usize,
    injected_drop: bool,
    retransmissions: u32,
    syn_retransmits: u32,
    connect_attempts: u32,
    responses: usize,
    client_bytes: usize,
}

const TCP_EMPTY: Tcp = Tcp {
    state: TcpState::Closed,
    port: 0,
    remote_ip: [0; 4],
    remote_port: 0,
    irs: 0,
    iss: 0x5641_0000,
    snd_una: 0,
    snd_nxt: 0,
    rcv_nxt: 0,
    snd_wnd: 0,
    retransmit_at: 0,
    pending: [0; TCP_ECHO_MAX],
    pending_len: 0,
    received: 0,
    echoed: 0,
    injected_drop: false,
    retransmissions: 0,
    syn_retransmits: 0,
    connect_attempts: 0,
    responses: 0,
    client_bytes: 0,
};

static TCP: IrqLock<Tcp> = IrqLock::new(TCP_EMPTY);
/// The outbound connection.
///
/// It is a second endpoint instead of a mode of the listener, so an active open
/// never displaces the passive one: both can be in a handshake, established or
/// closing at the same time, and `service` advances the two independently.
static CLIENT: IrqLock<Tcp> = IrqLock::new(TCP_EMPTY);
/// Set while a blocking client polls the receive ring itself.
///
/// The receive interrupt normally empties the ring into the frame queue, but a
/// synchronous request has to see the peer's segments in order, so the handler
/// steps aside for its duration and only acknowledges the controller.
static POLLING: AtomicBool = AtomicBool::new(false);

/// Names a connection state for the boot log.
fn state_name(state: TcpState) -> &'static str {
    match state {
        TcpState::Closed => "closed",
        TcpState::Listen => "listen",
        TcpState::SynSent => "syn-sent",
        TcpState::SynReceived => "syn-received",
        TcpState::Established => "established",
        TcpState::LastAck => "last-ack",
    }
}

/// One outbound connection the session loop has still to start.
#[derive(Clone, Copy)]
struct ConnectPlan {
    ip: [u8; 4],
    port: u16,
}

static PLAN: IrqLock<Option<ConnectPlan>> = IrqLock::new(None);

/// Starts listening on `port`; the connection is served by `service`.
pub fn tcp_listen(port: u16, serial: &mut SerialPort) {
    let mut tcp = *TCP.lock();
    tcp.state = TcpState::Listen;
    tcp.port = port;
    *TCP.lock() = tcp;
    let _ = writeln!(
        serial,
        "VANTHEOR net: tcp listen port={port} mss={TCP_MSS} window={TCP_WINDOW}"
    );
}

/// Queues one outbound connection. It is started by `service` as soon as the
/// client endpoint is free, independently of what the listener is doing.
pub fn tcp_connect(ip: [u8; 4], port: u16) {
    *PLAN.lock() = Some(ConnectPlan { ip, port });
}

/// One parsed TCP segment.
struct Segment<'a> {
    source: [u8; 4],
    source_port: u16,
    destination_port: u16,
    sequence: u32,
    acknowledgement: u32,
    flags: u8,
    window: u16,
    payload: &'a [u8],
}

fn tcp_parse(frame: &[u8]) -> Option<Segment<'_>> {
    let ip = ipv4_parse(frame)?;
    if ip.protocol != IP_TCP {
        return None;
    }
    let bytes = ip.payload;
    if bytes.len() < 20 {
        return None;
    }
    let header = usize::from(bytes[12] >> 4) * 4;
    if header < 20 || header > bytes.len() {
        return None;
    }
    // The pseudo-header carries the IPv4 addresses, so a corrupt address can
    // never be hidden behind a valid TCP checksum.
    let mut sum = 0u32;
    for pair in ip
        .source
        .chunks_exact(2)
        .chain(ip.destination.chunks_exact(2))
    {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    sum += u32::from(IP_TCP) + bytes.len() as u32;
    if ones_complement(bytes, sum) != 0 {
        return None;
    }
    Some(Segment {
        source: ip.source,
        source_port: u16::from_be_bytes([bytes[0], bytes[1]]),
        destination_port: u16::from_be_bytes([bytes[2], bytes[3]]),
        sequence: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        acknowledgement: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        flags: bytes[13],
        window: u16::from_be_bytes([bytes[14], bytes[15]]),
        payload: &bytes[header..],
    })
}

/// Emits one TCP segment with a checksum over the IPv4 pseudo-header.
fn tcp_send(
    bar: u64,
    tcp: &Tcp,
    flags: u8,
    sequence: u32,
    acknowledgement: u32,
    payload: &[u8],
) -> Result<(), &'static str> {
    if payload.len() > TCP_ECHO_MAX {
        return Err("tcp payload exceeds the segment buffer");
    }
    let options = if flags & TCP_SYN != 0 { 4 } else { 0 };
    let header = 20 + options;
    let mut datagram = [0u8; 20 + 4 + TCP_ECHO_MAX];
    datagram[0..2].copy_from_slice(&tcp.port.to_be_bytes());
    datagram[2..4].copy_from_slice(&tcp.remote_port.to_be_bytes());
    datagram[4..8].copy_from_slice(&sequence.to_be_bytes());
    datagram[8..12].copy_from_slice(&acknowledgement.to_be_bytes());
    datagram[12] = ((header / 4) as u8) << 4;
    datagram[13] = flags;
    datagram[14..16].copy_from_slice(&TCP_WINDOW.to_be_bytes());
    if options == 4 {
        datagram[20] = 2;
        datagram[21] = 4;
        datagram[22..24].copy_from_slice(&TCP_MSS.to_be_bytes());
    }
    let length = header + payload.len();
    datagram[header..length].copy_from_slice(payload);
    let config = *CONFIG.lock();
    let mut sum = 0u32;
    for pair in config
        .ip
        .chunks_exact(2)
        .chain(tcp.remote_ip.chunks_exact(2))
    {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    sum += u32::from(IP_TCP) + length as u32;
    let checksum = ones_complement(&datagram[..length], sum);
    datagram[16..18].copy_from_slice(&checksum.to_be_bytes());
    // A peer on this subnet is addressed directly: its link-layer address is
    // what the ARP cache learned (for a connection the other side opened, that
    // is the entry `answer_arp` stored). Only an off-subnet peer goes through
    // the gateway, and addressing everything to the gateway would send a reply
    // to a station the peer never sees.
    let local = (0..4).all(|index| {
        config.ip[index] & config.mask[index] == tcp.remote_ip[index] & config.mask[index]
    });
    let destination_mac = if local {
        arp_cache_lookup(tcp.remote_ip).unwrap_or(config.gateway_mac)
    } else {
        config.gateway_mac
    };
    ipv4_send(
        bar,
        &destination_mac,
        config.ip,
        tcp.remote_ip,
        IP_TCP,
        &datagram[..length],
    )
}

/// Renders the first bytes of a payload for the boot log.
fn payload_text(payload: &[u8]) -> ([u8; TCP_ECHO_MAX], usize) {
    let take = payload.len().min(TCP_ECHO_MAX);
    let mut text = [b'.'; TCP_ECHO_MAX];
    for (index, byte) in payload[..take].iter().enumerate() {
        text[index] = if byte.is_ascii_graphic() || *byte == b' ' {
            *byte
        } else {
            b'.'
        };
    }
    (text, take)
}

/// Emits the first SYN of a queued outbound connection.
fn start_client(bar: u64, serial: &mut SerialPort) {
    let Some(plan) = *PLAN.lock() else {
        return;
    };
    *PLAN.lock() = None;
    let mut tcp = *CLIENT.lock();
    tcp.remote_ip = plan.ip;
    tcp.remote_port = plan.port;
    // An ephemeral local port keeps the client distinct from the listener.
    tcp.port = 40_000u16.wrapping_add((crate::sched::timer_ticks() as u16) & 0x3fff);
    tcp.iss = 0x434c_0000 ^ (crate::sched::timer_ticks() as u32 & 0xffff);
    tcp.snd_una = tcp.iss;
    tcp.snd_nxt = tcp.iss.wrapping_add(1);
    tcp.rcv_nxt = 0;
    tcp.irs = 0;
    tcp.snd_wnd = 0;
    tcp.pending_len = 0;
    tcp.received = 0;
    tcp.echoed = 0;
    tcp.responses = 0;
    tcp.client_bytes = 0;
    tcp.retransmissions = 0;
    tcp.syn_retransmits = 0;
    tcp.connect_attempts = 1;
    tcp.state = TcpState::SynSent;
    tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
    match tcp_send(bar, &tcp, TCP_SYN, tcp.iss, 0, &[]) {
        Ok(()) => {
            *CLIENT.lock() = tcp;
            let listener = TCP.lock().state;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp connect target={}:{} local_port={} iss={} state=syn-sent",
                Ip(tcp.remote_ip),
                tcp.remote_port,
                tcp.port,
                tcp.iss
            );
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp concurrent server={} client={}",
                state_name(listener),
                state_name(tcp.state)
            );
        }
        Err(error) => {
            tcp.state = TcpState::Closed;
            *CLIENT.lock() = tcp;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp connect status=failed reason={error}"
            );
        }
    }
}

/// Feeds one segment into the client half of the connection.
fn handle_client_segment(bar: u64, tcp: &mut Tcp, segment: &Segment<'_>, serial: &mut SerialPort) {
    if segment.flags & TCP_RST != 0 {
        tcp.state = TcpState::Closed;
        tcp.retransmit_at = 0;
        let _ = writeln!(serial, "VANTHEOR net: tcp client closed state=reset");
        return;
    }
    if !segment.payload.is_empty() && segment.sequence == tcp.rcv_nxt {
        let length = segment.payload.len();
        tcp.rcv_nxt = tcp.rcv_nxt.wrapping_add(length as u32);
        tcp.responses += 1;
        tcp.client_bytes += length;
        let _ = tcp_send(bar, tcp, TCP_ACK, tcp.snd_nxt, tcp.rcv_nxt, &[]);
        let (text, used) = payload_text(segment.payload);
        let _ = writeln!(
            serial,
            "VANTHEOR net: tcp client response bytes={length} total={} payload=\"{}\"",
            tcp.client_bytes,
            core::str::from_utf8(&text[..used]).unwrap_or("?")
        );
        // The request has been answered, so this side closes first.
        let sequence = tcp.snd_nxt;
        let _ = tcp_send(bar, tcp, TCP_FIN | TCP_ACK, sequence, tcp.rcv_nxt, &[]);
        tcp.snd_nxt = sequence.wrapping_add(1);
        tcp.state = TcpState::LastAck;
        tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
        let _ = writeln!(serial, "VANTHEOR net: tcp client fin state=fin-wait");
        return;
    }
    if segment.flags & TCP_FIN != 0 {
        tcp.rcv_nxt = tcp.rcv_nxt.wrapping_add(1);
        let sequence = tcp.snd_nxt;
        let _ = tcp_send(bar, tcp, TCP_ACK, sequence, tcp.rcv_nxt, &[]);
        if tcp.state == TcpState::Established {
            let _ = tcp_send(bar, tcp, TCP_FIN | TCP_ACK, sequence, tcp.rcv_nxt, &[]);
            tcp.snd_nxt = sequence.wrapping_add(1);
            tcp.state = TcpState::LastAck;
            tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
            let _ = writeln!(serial, "VANTHEOR net: tcp client fin state=closing");
        }
        return;
    }
    if segment.flags & TCP_ACK != 0 {
        tcp.snd_una = segment.acknowledgement;
        tcp.snd_wnd = segment.window;
    }
}

/// Advances the outbound connection by one received segment.
fn handle_client_state(bar: u64, tcp: &mut Tcp, segment: &Segment<'_>, serial: &mut SerialPort) {
    match tcp.state {
        TcpState::SynSent => {
            if segment.flags & TCP_RST != 0 {
                tcp.state = TcpState::Closed;
                tcp.retransmit_at = 0;
                let _ = writeln!(serial, "VANTHEOR net: tcp connect status=refused");
                return;
            }
            if (segment.flags & (TCP_SYN | TCP_ACK)) != (TCP_SYN | TCP_ACK)
                || segment.acknowledgement != tcp.snd_nxt
            {
                return;
            }
            tcp.irs = segment.sequence;
            tcp.rcv_nxt = segment.sequence.wrapping_add(1);
            tcp.snd_una = segment.acknowledgement;
            tcp.snd_wnd = segment.window;
            tcp.state = TcpState::Established;
            tcp.retransmit_at = 0;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp connected peer={}:{} role=client snd_wnd={} rcv_wnd={} irs={}",
                Ip(tcp.remote_ip),
                tcp.remote_port,
                tcp.snd_wnd,
                TCP_WINDOW,
                tcp.irs
            );
            // Complete the handshake, then send the queued request in the same
            // poll so the peer sees one pass of the stack.
            let _ = tcp_send(bar, tcp, TCP_ACK, tcp.snd_nxt, tcp.rcv_nxt, &[]);
            let sequence = tcp.snd_nxt;
            match tcp_send(
                bar,
                tcp,
                TCP_PSH | TCP_ACK,
                sequence,
                tcp.rcv_nxt,
                CLIENT_REQUEST,
            ) {
                Ok(()) => {
                    tcp.snd_nxt = sequence.wrapping_add(CLIENT_REQUEST.len() as u32);
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: tcp client request bytes={} sent=yes",
                        CLIENT_REQUEST.len()
                    );
                    let listener = TCP.lock().state;
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: tcp concurrent server={} client={}",
                        state_name(listener),
                        state_name(tcp.state)
                    );
                }
                Err(error) => {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: tcp client request sent=no reason={error}"
                    );
                }
            }
        }
        TcpState::Established => handle_client_segment(bar, tcp, segment, serial),
        TcpState::LastAck => {
            if segment.flags & TCP_RST != 0 {
                tcp.state = TcpState::Closed;
                tcp.retransmit_at = 0;
                let _ = writeln!(serial, "VANTHEOR net: tcp client closed state=reset");
                return;
            }
            if segment.flags & TCP_ACK == 0 || segment.acknowledgement != tcp.snd_nxt {
                return;
            }
            tcp.state = TcpState::Closed;
            tcp.retransmit_at = 0;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp client closed state=closed responses={} bytes={} retransmits={}",
                tcp.responses, tcp.client_bytes, tcp.retransmissions
            );
            let listener = TCP.lock().state;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp concurrent server={} client={}",
                state_name(listener),
                state_name(tcp.state)
            );
        }
        _ => {}
    }
}

/// Feeds one segment into the state machine.
fn handle_segment(bar: u64, segment: &Segment<'_>, serial: &mut SerialPort) {
    // The outbound connection is matched by its whole 4-tuple, so neither
    // endpoint can ever steal the other's segments.
    {
        let mut client = CLIENT.lock();
        if matches!(
            client.state,
            TcpState::SynSent | TcpState::Established | TcpState::LastAck
        ) && segment.destination_port == client.port
            && segment.source == client.remote_ip
            && segment.source_port == client.remote_port
        {
            handle_client_state(bar, &mut client, segment, serial);
            return;
        }
    }
    let mut tcp = TCP.lock();
    if segment.destination_port != tcp.port {
        return;
    }
    match tcp.state {
        TcpState::Listen => {
            if segment.flags & TCP_SYN == 0 || segment.flags & TCP_ACK != 0 {
                return;
            }
            tcp.remote_ip = segment.source;
            tcp.remote_port = segment.source_port;
            tcp.irs = segment.sequence;
            tcp.rcv_nxt = segment.sequence.wrapping_add(1);
            tcp.iss = 0x5641_0000 ^ (crate::sched::timer_ticks() as u32 & 0xffff);
            tcp.snd_una = tcp.iss;
            tcp.snd_nxt = tcp.iss.wrapping_add(1);
            tcp.snd_wnd = segment.window;
            tcp.state = TcpState::SynReceived;
            tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
            tcp.injected_drop = false;
            tcp.pending_len = 0;
            tcp.received = 0;
            tcp.echoed = 0;
            let syn = tcp.snd_una;
            let acknowledgement = tcp.rcv_nxt;
            match tcp_send(bar, &tcp, TCP_SYN | TCP_ACK, syn, acknowledgement, &[]) {
                Ok(()) => {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: tcp syn peer={}:{} irs={} iss={} state=syn-received",
                        Ip(tcp.remote_ip),
                        tcp.remote_port,
                        tcp.irs,
                        tcp.iss
                    );
                }
                Err(error) => {
                    let _ = writeln!(serial, "VANTHEOR net: tcp syn failed reason={error}");
                }
            }
        }
        TcpState::SynSent => {}
        TcpState::SynReceived => {
            if segment.flags & TCP_RST != 0 {
                tcp.state = TcpState::Listen;
                tcp.retransmit_at = 0;
                let _ = writeln!(serial, "VANTHEOR net: tcp reset peer=down state=listen");
                return;
            }
            if segment.flags & TCP_ACK == 0 || segment.acknowledgement != tcp.snd_nxt {
                return;
            }
            tcp.state = TcpState::Established;
            tcp.snd_una = segment.acknowledgement;
            tcp.snd_wnd = segment.window;
            tcp.retransmit_at = 0;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp established peer={}:{} snd_wnd={} rcv_wnd={}",
                Ip(tcp.remote_ip),
                tcp.remote_port,
                tcp.snd_wnd,
                TCP_WINDOW
            );
            // An inbound connection is the trigger for the outbound demo, so
            // both endpoints are provably busy at the same time.
            let client = CLIENT.lock().state;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp concurrent server={} client={}",
                state_name(tcp.state),
                state_name(client)
            );
            if CLIENT.lock().state == TcpState::Closed {
                // The leased next hop, not the built-in fallback: on a network
                // whose gateway is a different address the demo still targets
                // the station that can actually answer.
                let gateway = CONFIG.lock().gateway;
                tcp_connect(gateway, CLIENT_TARGET_PORT);
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp connect scheduled reason=inbound-established target={}:{CLIENT_TARGET_PORT}",
                    Ip(gateway)
                );
            }
        }
        TcpState::Established => {
            if !segment.payload.is_empty() && segment.sequence == tcp.rcv_nxt {
                let length = segment.payload.len();
                tcp.rcv_nxt = tcp.rcv_nxt.wrapping_add(length as u32);
                tcp.received += length;
                let acknowledgement = tcp.rcv_nxt;
                let sequence = tcp.snd_nxt;
                let _ = tcp_send(bar, &tcp, TCP_ACK, sequence, acknowledgement, &[]);
                let (text, used) = payload_text(segment.payload);
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp received bytes={length} total={} payload=\"{}\"",
                    tcp.received,
                    core::str::from_utf8(&text[..used]).unwrap_or("?")
                );
                // Keep the bytes so a timed-out segment can be resent verbatim.
                let take = length.min(TCP_ECHO_MAX);
                tcp.pending[..take].copy_from_slice(&segment.payload[..take]);
                tcp.pending_len = take;
                if !tcp.injected_drop {
                    // Controlled loss: the first copy never reaches the wire, so
                    // the retransmission timer is what makes the echo happen.
                    tcp.injected_drop = true;
                    tcp.snd_nxt = tcp.snd_nxt.wrapping_add(take as u32);
                    tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: tcp retransmit segment=data attempt=1 reason=injected-drop bytes={take}"
                    );
                } else if take <= usize::from(tcp.snd_wnd) {
                    let mut echo = [0u8; TCP_ECHO_MAX];
                    echo[..take].copy_from_slice(&tcp.pending[..take]);
                    if tcp_send(
                        bar,
                        &tcp,
                        TCP_PSH | TCP_ACK,
                        tcp.snd_nxt,
                        tcp.rcv_nxt,
                        &echo[..take],
                    )
                    .is_ok()
                    {
                        tcp.snd_nxt = tcp.snd_nxt.wrapping_add(take as u32);
                        tcp.echoed += take;
                        tcp.pending_len = 0;
                        tcp.retransmit_at = 0;
                        let _ = writeln!(serial, "VANTHEOR net: tcp echo bytes={take}");
                    }
                }
            } else if segment.payload.is_empty() && segment.flags & TCP_ACK != 0 {
                tcp.snd_una = segment.acknowledgement;
                tcp.snd_wnd = segment.window;
                if segment.acknowledgement == tcp.snd_nxt {
                    tcp.pending_len = 0;
                    tcp.retransmit_at = 0;
                }
            }
            if segment.flags & TCP_FIN != 0 {
                tcp.rcv_nxt = tcp.rcv_nxt.wrapping_add(1);
                let sequence = tcp.snd_nxt;
                let acknowledgement = tcp.rcv_nxt;
                let _ = tcp_send(bar, &tcp, TCP_ACK | TCP_FIN, sequence, acknowledgement, &[]);
                tcp.snd_nxt = tcp.snd_nxt.wrapping_add(1);
                tcp.state = TcpState::LastAck;
                tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp fin peer={}:{} received={} echoed={} state=last-ack",
                    Ip(tcp.remote_ip),
                    tcp.remote_port,
                    tcp.received,
                    tcp.echoed
                );
            }
        }
        TcpState::LastAck => {
            if segment.flags & TCP_ACK == 0 || segment.acknowledgement != tcp.snd_nxt {
                return;
            }
            tcp.state = TcpState::Closed;
            tcp.retransmit_at = 0;
            {
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp closed state=closed received={} echoed={} retransmits={}",
                    tcp.received, tcp.echoed, tcp.retransmissions
                );
            }
        }
        TcpState::Closed => {}
    }
}

/// Resends the segment whose first transmission the test held back.
fn check_retransmit(bar: u64, serial: &mut SerialPort) {
    retransmit_server(bar, serial);
    retransmit_client(bar, serial);
}

/// Retransmits the listener's pending echo or its closing FIN.
fn retransmit_server(bar: u64, serial: &mut SerialPort) {
    let mut tcp = TCP.lock();
    if !matches!(tcp.state, TcpState::Established | TcpState::LastAck) {
        return;
    }
    if tcp.pending_len == 0 && tcp.state == TcpState::Established {
        return;
    }
    if tcp.retransmit_at == 0 || crate::sched::timer_ticks() < tcp.retransmit_at {
        return;
    }
    tcp.retransmit_at = 0;
    if tcp.state == TcpState::Established {
        let length = tcp.pending_len;
        let mut payload = [0u8; TCP_ECHO_MAX];
        payload[..length].copy_from_slice(&tcp.pending[..length]);
        let sequence = tcp.snd_una;
        let acknowledgement = tcp.rcv_nxt;
        match tcp_send(
            bar,
            &tcp,
            TCP_PSH | TCP_ACK,
            sequence,
            acknowledgement,
            &payload[..length],
        ) {
            Ok(()) => {
                tcp.retransmissions += 1;
                tcp.echoed += length;
                tcp.pending_len = 0;
                tcp.snd_nxt = sequence.wrapping_add(length as u32);
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp retransmit segment=data attempt=2 sent=yes bytes={length} seq={sequence} window={}",
                    tcp.snd_wnd
                );
            }
            Err(error) => {
                let _ = writeln!(serial, "VANTHEOR net: tcp retransmit failed reason={error}");
            }
        }
    } else {
        let sequence = tcp.snd_una;
        let acknowledgement = tcp.rcv_nxt;
        match tcp_send(bar, &tcp, TCP_ACK | TCP_FIN, sequence, acknowledgement, &[]) {
            Ok(()) => {
                tcp.syn_retransmits += 1;
                tcp.snd_nxt = sequence.wrapping_add(1);
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp retransmit segment=fin attempt={} sent=yes",
                    tcp.syn_retransmits + 1
                );
            }
            Err(error) => {
                let _ = writeln!(serial, "VANTHEOR net: tcp retransmit failed reason={error}");
            }
        }
    }
}

/// Retransmits the outbound connection's SYN or its closing FIN.
fn retransmit_client(bar: u64, serial: &mut SerialPort) {
    let mut tcp = CLIENT.lock();
    if !matches!(tcp.state, TcpState::SynSent | TcpState::LastAck) {
        return;
    }
    if tcp.retransmit_at == 0 || crate::sched::timer_ticks() < tcp.retransmit_at {
        return;
    }
    if tcp.state == TcpState::SynSent {
        if tcp.connect_attempts >= CONNECT_ATTEMPTS {
            tcp.state = TcpState::Closed;
            tcp.retransmit_at = 0;
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp connect status=failed attempts={CONNECT_ATTEMPTS}"
            );
            return;
        }
        tcp.connect_attempts += 1;
        tcp.retransmit_at = crate::sched::timer_ticks() + RETRANSMIT_TICKS;
        let attempt = tcp.connect_attempts;
        let sequence = tcp.snd_una;
        match tcp_send(bar, &tcp, TCP_SYN, sequence, 0, &[]) {
            Ok(()) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp connect syn retry attempt={attempt} sent=yes"
                );
            }
            Err(error) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: tcp connect syn retry attempt={attempt} sent=no reason={error}"
                );
            }
        }
        return;
    }
    tcp.retransmit_at = 0;
    let sequence = tcp.snd_una;
    let acknowledgement = tcp.rcv_nxt;
    match tcp_send(bar, &tcp, TCP_ACK | TCP_FIN, sequence, acknowledgement, &[]) {
        Ok(()) => {
            tcp.syn_retransmits += 1;
            tcp.snd_nxt = sequence.wrapping_add(1);
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp client retransmit segment=fin attempt={} sent=yes",
                tcp.syn_retransmits + 1
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: tcp client retransmit failed reason={error}"
            );
        }
    }
}

// Blocking client for the TLS demo ------------------------------------------

/// Port the host TLS server listens on through the 10.0.2.2 alias.
const TLS_TARGET_PORT: u16 = 4443;
/// Source port of the blocking connection.
const TLS_LOCAL_PORT: u16 = 45001;
/// Largest payload one stream segment carries; `ipv4_send` caps the datagram.
const STREAM_MSS: usize = 536;
/// Empty ring polls before a connect or acknowledgement is reported as timed
/// out; short so a boot self-test with no peer falls back quickly.
const STREAM_POLLS: u32 = 2_000_000;
/// Empty ring polls before a blocking read gives up. Longer than the connect
/// budget so a host peer scheduled a few hundred milliseconds late still
/// answers instead of tripping the timeout; the bound stays finite for a dead
/// peer.
const RECV_POLLS: u32 = 20_000_000;
/// Bytes one refill keeps.
const STREAM_BUFFER: usize = 2048;

static mut TLS_BUFFERS: vantheor_tls::Buffers = vantheor_tls::Buffers::new();

// The Ed25519 root the TLS client trusts, written by kernel/build.rs from
// `tools/keys/dev_tls_ca.seed`. The private half never enters the image.
include!(env!("VANTHEOR_TLS_TRUST"));

/// A synchronous TCP connection.
///
/// The TLS client needs a byte stream, while the two endpoints above are event
/// driven. This one owns the receive ring for the duration of the demo, which
/// runs on the boot path before the controller's interrupt is routed.
pub(crate) struct StreamTcp {
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    closed: bool,
    buffer: [u8; STREAM_BUFFER],
    start: usize,
    end: usize,
    sent: usize,
    received: usize,
}

impl StreamTcp {
    /// Peer address of this connection.
    pub(crate) fn peer(&self) -> ([u8; 4], u16) {
        (self.remote_ip, self.remote_port)
    }

    /// Bytes handed to the controller and bytes read from the peer.
    pub(crate) fn totals(&self) -> (usize, usize) {
        (self.sent, self.received)
    }

    /// Sends `bytes` as consecutive full-size segments.
    pub(crate) fn send_bytes(&mut self, bytes: &[u8]) -> Result<usize, &'static str> {
        let bar = BAR.load(Ordering::Acquire);
        let mut at = 0usize;
        while at < bytes.len() {
            let take = (bytes.len() - at).min(STREAM_MSS);
            self.emit(bar, TCP_PSH | TCP_ACK, &bytes[at..at + take])?;
            self.snd_nxt = self.snd_nxt.wrapping_add(take as u32);
            self.sent += take;
            at += take;
        }
        Ok(at)
    }

    /// Reads the next bytes of the stream; `Ok(0)` means the peer closed.
    pub(crate) fn recv_bytes(&mut self, out: &mut [u8]) -> Result<usize, &'static str> {
        self.read(out)
    }

    /// Sends the FIN that starts the closing handshake.
    pub(crate) fn shutdown(&mut self) -> Result<(), &'static str> {
        let bar = BAR.load(Ordering::Acquire);
        self.emit(bar, TCP_FIN | TCP_ACK, &[])?;
        self.snd_nxt = self.snd_nxt.wrapping_add(1);
        Ok(())
    }

    /// Sends one segment carrying at most `STREAM_MSS` bytes.
    fn emit(&self, bar: u64, flags: u8, payload: &[u8]) -> Result<(), &'static str> {
        stream_segment(
            bar,
            self.local_port,
            self.remote_ip,
            self.remote_port,
            flags,
            self.snd_nxt,
            self.rcv_nxt,
            payload,
        )
    }

    /// Polls the ring until a segment for this connection arrives.
    ///
    /// Frames the receive interrupt already moved into the session queue, and
    /// frames the socket layer owns, are consulted first: a blocking caller may
    /// run while the interrupt is routed, so the ring alone is not the only
    /// place a peer's segment can wait.
    fn wait(&self, bar: u64, required: u8, polls: u32) -> Option<Segment<'static>> {
        for _ in 0..polls {
            let frame = match crate::socket::take_frame(
                self.local_port,
                self.remote_ip,
                self.remote_port,
            ) {
                Some(frame) => frame,
                None => {
                    socket_drain_queue();
                    match crate::socket::take_frame(
                        self.local_port,
                        self.remote_ip,
                        self.remote_port,
                    ) {
                        Some(frame) => frame,
                        None => match receive(bar) {
                            Some(frame) => frame,
                            None => {
                                spin_loop();
                                continue;
                            }
                        },
                    }
                }
            };
            let Some(segment) = tcp_parse(frame) else {
                continue;
            };
            if segment.source != self.remote_ip
                || segment.source_port != self.remote_port
                || segment.destination_port != self.local_port
            {
                continue;
            }
            if segment.flags & required == required || segment.flags & TCP_RST != 0 {
                // A reset is returned even when it does not carry the flag that
                // was asked for, so a refused connection fails at once instead
                // of waiting out the poll budget.
                return Some(segment);
            }
        }
        None
    }

    /// Copies the next in-order payload into the buffer and acknowledges it.
    fn fill(&mut self) -> Result<(), &'static str> {
        let bar = BAR.load(Ordering::Acquire);
        loop {
            let Some(segment) = self.wait(bar, 0, RECV_POLLS) else {
                return Err("read timed out");
            };
            if segment.flags & TCP_RST != 0 {
                return Err("connection reset");
            }
            if segment.flags & TCP_FIN != 0 {
                // A closing peer may put its last bytes and the FIN in one
                // segment; the payload belongs to the stream and the FIN only
                // marks the end of it.
                let payload = segment.payload;
                if !payload.is_empty() && segment.sequence == self.rcv_nxt {
                    if payload.len() > STREAM_BUFFER {
                        return Err("stream segment exceeds the receive buffer");
                    }
                    self.buffer[..payload.len()].copy_from_slice(payload);
                    self.start = 0;
                    self.end = payload.len();
                    self.received += payload.len();
                    self.rcv_nxt = self.rcv_nxt.wrapping_add(payload.len() as u32);
                }
                self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                self.closed = true;
                self.emit(bar, TCP_ACK, &[])?;
                return Ok(());
            }
            let payload = segment.payload;
            if payload.is_empty() {
                continue;
            }
            if segment.sequence != self.rcv_nxt {
                // A duplicate or an out-of-order segment: acknowledge what is
                // still missing instead of accepting bytes twice.
                self.emit(bar, TCP_ACK, &[])?;
                continue;
            }
            if payload.len() > STREAM_BUFFER {
                return Err("stream segment exceeds the receive buffer");
            }
            self.buffer[..payload.len()].copy_from_slice(payload);
            self.start = 0;
            self.end = payload.len();
            self.received += payload.len();
            self.rcv_nxt = self.rcv_nxt.wrapping_add(payload.len() as u32);
            self.emit(bar, TCP_ACK, &[])?;
            return Ok(());
        }
    }

    /// Reads the next bytes of the stream; `Ok(0)` means the peer closed.
    ///
    /// Unlike [`vantheor_tls::Stream::recv`], a failure keeps its reason, so a
    /// caller that has to report why a request failed can name it.
    fn read(&mut self, out: &mut [u8]) -> Result<usize, &'static str> {
        if self.start == self.end {
            self.fill()?;
            if self.start == self.end {
                // Only a FIN can leave the buffer empty here.
                return Ok(0);
            }
        }
        let take = (self.end - self.start).min(out.len());
        out[..take].copy_from_slice(&self.buffer[self.start..self.start + take]);
        self.start += take;
        Ok(take)
    }
}

impl vantheor_tls::Stream for StreamTcp {
    fn send(&mut self, bytes: &[u8]) -> bool {
        let bar = BAR.load(Ordering::Acquire);
        let mut at = 0usize;
        while at < bytes.len() {
            let take = (bytes.len() - at).min(STREAM_MSS);
            if self
                .emit(bar, TCP_PSH | TCP_ACK, &bytes[at..at + take])
                .is_err()
            {
                return false;
            }
            self.snd_nxt = self.snd_nxt.wrapping_add(take as u32);
            self.sent += take;
            at += take;
        }
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.start == self.end {
            if self.fill().is_err() {
                return None;
            }
            if self.start == self.end {
                // Only a FIN can leave the buffer empty here.
                return if self.closed { Some(0) } else { None };
            }
        }
        let take = (self.end - self.start).min(out.len());
        out[..take].copy_from_slice(&self.buffer[self.start..self.start + take]);
        self.start += take;
        Some(take)
    }
}

/// Emits one TCP segment for the blocking stream.
fn stream_segment(
    bar: u64,
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    flags: u8,
    sequence: u32,
    acknowledgement: u32,
    payload: &[u8],
) -> Result<(), &'static str> {
    if payload.len() > STREAM_MSS {
        return Err("stream payload exceeds the segment size");
    }
    let header = 20 + if flags & TCP_SYN != 0 { 4 } else { 0 };
    let mut datagram = [0u8; 24 + STREAM_MSS];
    datagram[0..2].copy_from_slice(&local_port.to_be_bytes());
    datagram[2..4].copy_from_slice(&remote_port.to_be_bytes());
    datagram[4..8].copy_from_slice(&sequence.to_be_bytes());
    datagram[8..12].copy_from_slice(&acknowledgement.to_be_bytes());
    datagram[12] = ((header / 4) as u8) << 4;
    datagram[13] = flags;
    datagram[14..16].copy_from_slice(&TCP_WINDOW.to_be_bytes());
    if header == 24 {
        datagram[20] = 2;
        datagram[21] = 4;
        datagram[22..24].copy_from_slice(&TCP_MSS.to_be_bytes());
    }
    let length = header + payload.len();
    datagram[header..length].copy_from_slice(payload);
    let config = *CONFIG.lock();
    let mut sum = 0u32;
    for pair in config.ip.chunks_exact(2).chain(remote_ip.chunks_exact(2)) {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    sum += u32::from(IP_TCP) + length as u32;
    let checksum = ones_complement(&datagram[..length], sum);
    datagram[16..18].copy_from_slice(&checksum.to_be_bytes());
    ipv4_send(
        bar,
        &config.gateway_mac,
        config.ip,
        remote_ip,
        IP_TCP,
        &datagram[..length],
    )
}

/// Opens the blocking connection with a SYN/SYN-ACK/ACK exchange.
///
/// `local_port` is passed by the caller so the TLS demo and the browser's HTTP
/// client never share a five-tuple. A reset ends the attempt at once and is
/// reported as a refusal; a silent peer is retried and reported as a timeout.
fn stream_connect_to(
    bar: u64,
    ip: [u8; 4],
    port: u16,
    local_port: u16,
) -> Result<StreamTcp, &'static str> {
    let mut connection = StreamTcp {
        local_port,
        remote_ip: ip,
        remote_port: port,
        snd_nxt: 0x5642_2000,
        rcv_nxt: 0,
        closed: false,
        buffer: [0u8; STREAM_BUFFER],
        start: 0,
        end: 0,
        sent: 0,
        received: 0,
    };
    let mut refused = false;
    // A retransmitted SYN keeps the sequence number of the first attempt: a new
    // one makes the peer open a second connection, the host answers the first
    // while the data follows the second, and both ends wait on different streams.
    let syn = connection.snd_nxt;
    for _ in 0..CONNECT_ATTEMPTS {
        connection.emit(bar, TCP_SYN, &[])?;
        let Some(segment) = connection.wait(bar, TCP_SYN | TCP_ACK, STREAM_POLLS) else {
            continue;
        };
        if segment.flags & TCP_RST != 0 {
            refused = true;
            continue;
        }
        if segment.acknowledgement != syn.wrapping_add(1) {
            continue;
        }
        connection.rcv_nxt = segment.sequence.wrapping_add(1);
        connection.snd_nxt = syn.wrapping_add(1);
        connection.emit(bar, TCP_ACK, &[])?;
        return Ok(connection);
    }
    Err(if refused {
        "connect-refused"
    } else {
        "connect-timeout"
    })
}

/// Opens the connection the TLS demo uses.
fn stream_connect(bar: u64) -> Result<StreamTcp, &'static str> {
    stream_connect_to(bar, GATEWAY_IP, TLS_TARGET_PORT, TLS_LOCAL_PORT)
}

// Socket API support --------------------------------------------------------

/// Pops the next frame addressed to `port` from the socket inbox or the ring.
fn next_accept_frame(bar: u64, port: u16) -> Option<&'static [u8]> {
    if let Some(frame) = crate::socket::take_frame_port(port) {
        return Some(frame);
    }
    socket_drain_queue();
    if let Some(frame) = crate::socket::take_frame_port(port) {
        return Some(frame);
    }
    receive(bar)
}

/// Completes a passive open on `port` and returns the established stream.
///
/// The SYN may already be waiting in the socket inbox; otherwise the ring and
/// the session queue are polled. The SYN-ACK is retried, and only the ACK that
/// names this side's sequence number completes the handshake, so a forged or
/// stale segment cannot establish the connection.
pub(crate) fn socket_accept(port: u16) -> Result<StreamTcp, &'static str> {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return Err("network-not-initialised");
    }
    for _ in 0..STREAM_POLLS {
        let Some(frame) = next_accept_frame(bar, port) else {
            spin_loop();
            continue;
        };
        let Some(segment) = tcp_parse(frame) else {
            continue;
        };
        if segment.destination_port != port
            || segment.flags & TCP_SYN == 0
            || segment.flags & TCP_ACK != 0
        {
            continue;
        }
        let iss = 0x534f_0000 ^ (crate::sched::timer_ticks() as u32 & 0xffff);
        let mut connection = StreamTcp {
            local_port: port,
            remote_ip: segment.source,
            remote_port: segment.source_port,
            snd_nxt: iss,
            rcv_nxt: segment.sequence.wrapping_add(1),
            closed: false,
            buffer: [0u8; STREAM_BUFFER],
            start: 0,
            end: 0,
            sent: 0,
            received: 0,
        };
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            stream_segment(
                bar,
                port,
                connection.remote_ip,
                connection.remote_port,
                TCP_SYN | TCP_ACK,
                iss,
                connection.rcv_nxt,
                &[],
            )?;
            let Some(reply) = connection.wait(bar, TCP_ACK, STREAM_POLLS) else {
                if attempts >= CONNECT_ATTEMPTS {
                    return Err("accept-timeout");
                }
                continue;
            };
            if reply.flags & TCP_RST != 0 {
                return Err("accept-refused");
            }
            if reply.acknowledgement != iss.wrapping_add(1) {
                if attempts >= CONNECT_ATTEMPTS {
                    return Err("accept-ack-mismatch");
                }
                continue;
            }
            connection.snd_nxt = iss.wrapping_add(1);
            // A segment may carry the client's first bytes together with the
            // final ACK; they belong to the stream and must not be dropped.
            if !reply.payload.is_empty()
                && reply.sequence == connection.rcv_nxt
                && reply.payload.len() <= STREAM_BUFFER
            {
                connection.buffer[..reply.payload.len()].copy_from_slice(reply.payload);
                connection.start = 0;
                connection.end = reply.payload.len();
                connection.received = reply.payload.len();
                connection.rcv_nxt = connection.rcv_nxt.wrapping_add(reply.payload.len() as u32);
                let _ = connection.emit(bar, TCP_ACK, &[]);
            }
            return Ok(connection);
        }
    }
    Err("accept-no-syn")
}

/// Opens an active connection for a socket descriptor.
pub(crate) fn socket_connect(
    ip: [u8; 4],
    port: u16,
    local_port: u16,
) -> Result<StreamTcp, &'static str> {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return Err("network-not-initialised");
    }
    stream_connect_to(bar, ip, port, local_port)
}

/// Local port of the browser's blocking HTTP client.
const HTTP_LOCAL_PORT: u16 = 45002;
/// Source ports rotate per fetch so a repeated GET to the same peer does not
/// reuse a 4-tuple the host still holds in TIME_WAIT.
static NEXT_FETCH_PORT: core::sync::atomic::AtomicU16 =
    core::sync::atomic::AtomicU16::new(HTTP_LOCAL_PORT);

fn next_fetch_port() -> u16 {
    let port = NEXT_FETCH_PORT.fetch_add(1, Ordering::Relaxed);
    if port > 60000 {
        NEXT_FETCH_PORT.store(HTTP_LOCAL_PORT, Ordering::Relaxed);
        HTTP_LOCAL_PORT
    } else {
        port
    }
}
/// Local port of the browser's blocking HTTPS client, distinct from the plain
/// one so the two never share a five-tuple.
const HTTPS_LOCAL_PORT: u16 = 45003;
/// Transaction ids for resolver queries; the resolver echoes the id it was
/// asked for, and a reply with any other id is ignored.
static NEXT_QUERY_ID: AtomicU64 = AtomicU64::new(1);

/// Keeps the receive interrupt out of the ring for the lifetime of a request.
struct PollGuard;

impl PollGuard {
    fn take() -> Self {
        POLLING.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for PollGuard {
    fn drop(&mut self) {
        POLLING.store(false, Ordering::SeqCst);
    }
}

/// Performs one blocking `GET` and returns the bytes the peer sent.
///
/// The request and the response share the caller's buffer only for the body;
/// `out` receives the response head and body verbatim, and the caller parses
/// the head so the HTTP crate decides where the body starts. The receive
/// interrupt steps aside for the duration (see [`PollGuard`]) because the ring
/// is polled directly here.
pub fn http_get(
    ip: [u8; 4],
    port: u16,
    request: &[u8],
    out: &mut [u8],
) -> Result<usize, &'static str> {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return Err("network-not-initialised");
    }
    if request.len() > 4 * STREAM_MSS {
        return Err("request-too-large");
    }
    // The guard is taken before the handshake: the SYN-ACK is an inbound frame
    // like any other, and the interrupt handler must not move it out of the
    // ring before the connect loop polls it.
    let _guard = PollGuard::take();
    let mut connection = stream_connect_to(bar, ip, port, next_fetch_port())?;
    let mut sent = 0usize;
    while sent < request.len() {
        let take = (request.len() - sent).min(STREAM_MSS);
        connection.emit(bar, TCP_PSH | TCP_ACK, &request[sent..sent + take])?;
        connection.snd_nxt = connection.snd_nxt.wrapping_add(take as u32);
        sent += take;
    }
    let mut total = 0usize;
    while total < out.len() {
        let read = connection.read(&mut out[total..]).map_err(read_reason)?;
        if read == 0 {
            break;
        }
        total += read;
    }
    // The body already arrived, so a missing acknowledgement for the close is
    // not a failure; the request is complete either way.
    let _ = connection.emit(bar, TCP_FIN | TCP_ACK, &[]);
    Ok(total)
}

/// Shortens the stream's failure text to one token for the boot log.
fn read_reason(error: &'static str) -> &'static str {
    match error {
        "read timed out" => "read-timeout",
        "connection reset" => "connection-reset",
        "stream segment exceeds the receive buffer" => "segment-too-large",
        _ => "read-failed",
    }
}

/// One stage of a failed fetch: where it stopped and why.
pub struct Failure {
    /// `dns`, `connect`, `tls`, `certificate`, `request` or `response`.
    pub stage: &'static str,
    pub reason: &'static str,
}

/// Resolves `name` to an IPv4 address with the resolver DHCP configured.
///
/// The query is synchronous for the same reason the HTTP client is: the browser
/// needs an address before it can open a connection, and it runs on the session
/// thread. Answers are used as they arrive and nothing is cached, so a wrong
/// address shows up in the log of the lookup that produced it.
pub fn resolve(name: &str) -> Result<[u8; 4], &'static str> {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return Err("network-not-initialised");
    }
    let config = *CONFIG.lock();
    if config.dns == [0, 0, 0, 0] {
        return Err("no-resolver");
    }
    let id = NEXT_QUERY_ID.fetch_add(1, Ordering::Relaxed) as u16;
    let mut query = [0u8; 512];
    let length = vantheor_dns::encode_query(id, name, &mut query).map_err(|_| "bad-name")?;
    let destination_mac = arp_resolve(bar, config.dns).unwrap_or(config.gateway_mac);
    // The reply is an inbound frame like any other, so the receive interrupt
    // must not move it out of the ring before this loop polls it.
    let _guard = PollGuard::take();
    for _ in 0..3 {
        if udp_send(
            bar,
            config.ip,
            config.dns,
            &destination_mac,
            DNS_SOURCE_PORT,
            DNS_PORT,
            &query[..length],
        )
        .is_err()
        {
            return Err("send-failed");
        }
        for _ in 0..SPIN_LIMIT / 4 {
            let Some(frame) = receive(bar) else {
                spin_loop();
                continue;
            };
            let Some(answer) = dns_reply(frame, id) else {
                continue;
            };
            return answer.first().ok_or("no-address");
        }
    }
    Err("no-response")
}

/// Performs one blocking HTTPS `GET` through TLS 1.3 and returns the response.
///
/// The peer is authenticated against the certificate authorities compiled into
/// the image: `Peer::roots` is [`vantheor_x509::roots::ROOTS`], so a chain that
/// does not reach a Mozilla anchor ends the fetch with a `certificate` failure
/// instead of producing a page. `out` receives the decrypted response head and
/// body verbatim, and the HTTP crate decides where the body starts.
pub fn https_get(
    host: &str,
    ip: [u8; 4],
    port: u16,
    request: &[u8],
    out: &mut [u8],
) -> Result<(usize, vantheor_tls::Summary), Failure> {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return Err(Failure {
            stage: "connect",
            reason: "network-not-initialised",
        });
    }
    // The guard covers the handshake as well: the SYN-ACK and the server's
    // records are inbound frames, and the interrupt handler must not move them
    // out of the ring while this loop polls it.
    let _guard = PollGuard::take();
    let mut connection = stream_connect_to(bar, ip, port, next_fetch_port()).map_err(|reason| {
        Failure {
            stage: "connect",
            reason,
        }
    })?;
    // SAFETY: the session thread runs one fetch at a time, so nothing else
    // refers to the TLS scratch buffers while this fetch is in flight.
    let buffers = unsafe { &mut *(&raw mut TLS_BUFFERS) };
    let mut random = [0u8; 32];
    crate::entropy::fill(&mut random);
    let mut client = vantheor_tls::Client::new();
    let peer = vantheor_tls::Peer {
        host,
        anchors: &TLS_TRUST_ANCHORS,
        roots: vantheor_x509::roots::ROOTS,
        now_unix: crate::hw::rtc::unix_now(),
    };
    let summary = client
        .handshake(&mut connection, &peer, &random, buffers)
        .map_err(|error| match client.certificate_error() {
            Some(cause) => Failure {
                stage: "certificate",
                reason: cause.as_str(),
            },
            None => Failure {
                stage: "tls",
                reason: error.as_str(),
            },
        })?;
    client.send(&mut connection, request, buffers).map_err(|error| Failure {
        stage: "request",
        reason: error.as_str(),
    })?;
    let mut total = 0usize;
    while total < out.len() {
        match client.receive(&mut connection, &mut out[total..], buffers) {
            Ok(0) => break,
            Ok(count) => total += count,
            // The server ends the stream after the body, so a transport end is
            // normal once bytes have arrived; before that it is a failure.
            Err(_) if total > 0 => break,
            Err(error) => {
                return Err(Failure {
                    stage: "response",
                    reason: error.as_str(),
                });
            }
        }
    }
    // The body already arrived, so a missing acknowledgement for the close is
    // not a failure; the fetch is complete either way.
    let _ = connection.emit(bar, TCP_FIN | TCP_ACK, &[]);
    Ok((total, summary))
}

/// Renders a response for the boot log, with control bytes shown as dots.
fn stream_text(bytes: &[u8]) -> ([u8; 96], usize) {
    let take = bytes.len().min(96);
    let mut text = [b'.'; 96];
    for (index, byte) in bytes[..take].iter().enumerate() {
        text[index] = if byte.is_ascii_graphic() || *byte == b' ' {
            *byte
        } else {
            b'.'
        };
    }
    (text, take)
}

/// TLS 1.3 client demo: a real handshake and a decrypted HTTP response.
///
/// The server is authenticated against the embedded Ed25519 root: the chain's
/// signatures, CA flags, names and validity window are validated and the
/// `CertificateVerify` signature is checked with the leaf key. The log states
/// `server_auth=chain` with the chain depth and whether a clock was available,
/// so the boundary is visible where the evidence is.
pub fn tls_demo(serial: &mut SerialPort) {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return;
    }
    let mut connection = match stream_connect(bar) {
        Ok(connection) => connection,
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR tls: connect target={}:{TLS_TARGET_PORT} status=failed reason={error}",
                Ip(GATEWAY_IP)
            );
            return;
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR tls: connect target={}:{TLS_TARGET_PORT} local_port={TLS_LOCAL_PORT} status=ok",
        Ip(GATEWAY_IP)
    );

    // The ClientHello random comes from the kernel entropy pool (RDRAND, cycle
    // counter jitter, the boot clock and a stack address, hashed into a
    // SHA-256 counter-mode generator), not from the raw cycle counter.
    let mut random = [0u8; 32];
    crate::entropy::fill(&mut random);

    // SAFETY: the demo runs once on the boot path and nothing else refers to
    // these scratch buffers.
    let buffers = unsafe { &mut *(&raw mut TLS_BUFFERS) };
    let mut client = vantheor_tls::Client::new();
    // The CMOS reading taken at boot is the clock the validity window is
    // checked against; `clock=absent` is logged when the platform has none.
    let now_unix = crate::hw::rtc::unix_now();
    let clock = if now_unix == 0 { "absent" } else { "cmos" };
    let peer = vantheor_tls::Peer {
        host: "vantheor.local",
        anchors: &TLS_TRUST_ANCHORS,
        // The demo validates the chain against the development CA the build
        // script derives; the public root store belongs to the browser's fetches.
        roots: &[],
        now_unix,
    };
    let summary = match client.handshake(&mut connection, &peer, &random, buffers) {
        Ok(summary) => summary,
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR tls: handshake status=failed reason={} certificate={}",
                error.as_str(),
                client
                    .certificate_error()
                    .map(|cause| cause.as_str())
                    .unwrap_or("none")
            );
            return;
        }
    };
    let _ = writeln!(
        serial,
        "VANTHEOR tls: handshake cipher={:#06x} group=x25519 key_share={} server_finished={} client_finished={} records={} handshake_bytes={} random=csprng server_auth=chain peer_verified={} chain_depth={} cert_bytes={} anchors=1 anchor=dev-ca clock={} now={} status=ok",
        summary.cipher,
        summary.key_share_bytes,
        summary.server_finished as u8,
        summary.client_finished as u8,
        summary.records,
        summary.handshake_bytes,
        summary.peer_verified as u8,
        summary.chain_depth,
        summary.certificate_bytes,
        clock,
        now_unix
    );

    const REQUEST: &[u8] = b"GET / HTTP/1.0\r\nHost: vantheor.local\r\n\r\n";
    if let Err(error) = client.send(&mut connection, REQUEST, buffers) {
        let _ = writeln!(
            serial,
            "VANTHEOR tls: request bytes={} status=failed reason={}",
            REQUEST.len(),
            error.as_str()
        );
        return;
    }
    let _ = writeln!(
        serial,
        "VANTHEOR tls: request bytes={} sent=yes",
        REQUEST.len()
    );

    let mut response = [0u8; 512];
    let mut total = 0usize;
    while total < response.len() {
        match client.receive(&mut connection, &mut response[total..], buffers) {
            Ok(0) => break,
            Ok(count) => total += count,
            // The server closes after the body, so a transport end is normal
            // once bytes have arrived; before that it is a failure.
            Err(error) => {
                if total == 0 {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR tls: response status=failed reason={}",
                        error.as_str()
                    );
                    return;
                }
                break;
            }
        }
    }
    let (text, used) = stream_text(&response[..total]);
    let _ = writeln!(
        serial,
        "VANTHEOR tls: response bytes={total} text=\"{}\" status={}",
        core::str::from_utf8(&text[..used]).unwrap_or("?"),
        if total > 0 { "ok" } else { "empty" }
    );

    if connection.emit(bar, TCP_FIN | TCP_ACK, &[]).is_ok() {
        connection.snd_nxt = connection.snd_nxt.wrapping_add(1);
    }
    // A missing acknowledgement is not a failure: the body already arrived.
    let acknowledged = connection.wait(bar, TCP_ACK, STREAM_POLLS).is_some();
    let _ = writeln!(
        serial,
        "VANTHEOR tls: close sent=yes acknowledged={} sent_bytes={} received={} status=ok",
        acknowledged as u8, connection.sent, connection.received
    );
}

/// Drains queued frames and advances both TCP endpoints. Called from the session
/// loop, so all parsing and sending happen in thread context.
pub fn service(serial: &mut SerialPort) {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return;
    }
    // An outbound connection only waits for its own endpoint to be free; the
    // listener is never consulted, which is what lets both run at once.
    if PLAN.lock().is_some() && CLIENT.lock().state == TcpState::Closed {
        start_client(bar, serial);
    }
    // A controller whose receive interrupt is not delivered leaves frames in
    // the ring. Collecting them here keeps the queue fed either way; a blocking
    // socket call owns the ring while it polls, so it is left alone.
    if !POLLING.load(Ordering::SeqCst) {
        drain_ring(bar);
    }
    let idle = TCP.lock().state == TcpState::Closed
        && CLIENT.lock().state == TcpState::Closed
        && !crate::socket::active();
    // Neighbour requests are answered even with nothing connected: the host
    // resolves this address before it can open a connection into the VM, and
    // that request arrives while every endpoint is still closed.
    let limit = if idle { RX_COUNT } else { 8 };
    for _ in 0..limit {
        let Some(frame) = next_frame() else {
            break;
        };
        if answer_arp(bar, frame, serial) {
            continue;
        }
        if idle {
            continue;
        }
        let Some(whole) = reassemble(frame, serial) else {
            continue;
        };
        let Some(segment) = tcp_parse(whole) else {
            continue;
        };
        // A frame addressed to a socket descriptor is handed to the socket
        // layer instead of the two demonstration endpoints, which only answer
        // their own ports.
        if crate::socket::owns(segment.destination_port) {
            crate::socket::deliver(whole);
            continue;
        }
        handle_segment(bar, &segment, serial);
    }
    if !idle {
        check_retransmit(bar, serial);
    }
}

/// DNS server port.
const DNS_PORT: u16 = 53;
/// Local port the demonstration query uses.
const DNS_SOURCE_PORT: u16 = 53053;
/// Name the demonstration resolves.
const DNS_NAME: &str = "example.com";
/// Transaction id used by the demonstration query.
const DNS_ID: u16 = 0x5644;
/// Address the canned reply carries.
const DNS_SELFTEST_ADDRESS: [u8; 4] = [93, 184, 216, 34];

/// Builds a reply from the encoded query, then decodes it back.
///
/// The wire format is verified by the boot itself, so the result does not
/// depend on whether the user-mode network can reach a real resolver.
fn dns_selftest(serial: &mut SerialPort) -> Result<(), &'static str> {
    let mut query = [0u8; 64];
    let query_bytes = vantheor_dns::encode_query(DNS_ID, DNS_NAME, &mut query)
        .map_err(|_| "dns: cannot encode the query")?;
    let mut reply = [0u8; 128];
    reply[..query_bytes].copy_from_slice(&query[..query_bytes]);
    reply[2..4].copy_from_slice(&0x8180u16.to_be_bytes()); // response, recursion available
    reply[6..8].copy_from_slice(&1u16.to_be_bytes()); // one answer
    let at = query_bytes;
    reply[at..at + 2].copy_from_slice(&[0xc0, 0x0c]); // pointer to the question name
    reply[at + 2..at + 4].copy_from_slice(&vantheor_dns::TYPE_A.to_be_bytes());
    reply[at + 4..at + 6].copy_from_slice(&vantheor_dns::CLASS_IN.to_be_bytes());
    reply[at + 6..at + 10].copy_from_slice(&300u32.to_be_bytes());
    reply[at + 10..at + 12].copy_from_slice(&4u16.to_be_bytes());
    reply[at + 12..at + 16].copy_from_slice(&DNS_SELFTEST_ADDRESS);
    let total = at + 16;
    let answer = vantheor_dns::parse_response(&reply[..total], DNS_ID)
        .map_err(|_| "dns: cannot parse the reply built from the query")?;
    if answer.rcode != 0 || answer.first() != Some(DNS_SELFTEST_ADDRESS) {
        return Err("dns: selftest reply decoded to the wrong address");
    }
    let _ = writeln!(
        serial,
        "VANTHEOR net: dns selftest name=\"{DNS_NAME}\" query_bytes={query_bytes} reply_bytes={total} answers={} address={} rcode=0 status=ok",
        answer.count,
        Ip(DNS_SELFTEST_ADDRESS)
    );
    Ok(())
}

/// Matches one reply from the resolver and decodes it.
fn dns_reply(frame: &[u8], id: u16) -> Option<vantheor_dns::Answer> {
    let datagram = udp_parse(frame)?;
    if datagram.source_port != DNS_PORT || datagram.destination_port != DNS_SOURCE_PORT {
        return None;
    }
    vantheor_dns::parse_response(datagram.payload, id).ok()
}

/// Sends one A-record query to the resolver and reports what came back.
///
/// An unanswered query is reported as unavailable: the user-mode network may
/// have no resolver behind it, and the log must not claim a lookup that did not
/// happen.
fn dns_query(
    bar: u64,
    source: [u8; 4],
    server: [u8; 4],
    gateway_mac: &[u8; 6],
    serial: &mut SerialPort,
) {
    let mut query = [0u8; 64];
    let Ok(query_bytes) = vantheor_dns::encode_query(DNS_ID, DNS_NAME, &mut query) else {
        let _ = writeln!(
            serial,
            "VANTHEOR net: dns query name=\"{DNS_NAME}\" status=unavailable reason=encode"
        );
        return;
    };
    // The resolver is on-link in the user-mode network, but a real segment may
    // need its own ARP entry; fall back to the gateway's address if it is silent.
    let destination_mac = arp_resolve(bar, server).unwrap_or(*gateway_mac);
    let mut attempts = 0u32;
    for _ in 0..3 {
        attempts += 1;
        if udp_send(
            bar,
            source,
            server,
            &destination_mac,
            DNS_SOURCE_PORT,
            DNS_PORT,
            &query[..query_bytes],
        )
        .is_err()
        {
            break;
        }
        for _ in 0..SPIN_LIMIT / 4 {
            let Some(frame) = receive(bar) else {
                spin_loop();
                continue;
            };
            let Some(answer) = dns_reply(frame, DNS_ID) else {
                continue;
            };
            match answer.first() {
                Some(address) => {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: dns query name=\"{DNS_NAME}\" server={} id={DNS_ID:#06x} attempts={attempts} answers={} address={} status=ok",
                        Ip(server),
                        answer.count,
                        Ip(address)
                    );
                }
                None => {
                    let _ = writeln!(
                        serial,
                        "VANTHEOR net: dns query name=\"{DNS_NAME}\" server={} id={DNS_ID:#06x} attempts={attempts} answers=0 rcode={} status=unavailable reason=empty",
                        Ip(server),
                        answer.rcode
                    );
                }
            }
            return;
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR net: dns query name=\"{DNS_NAME}\" server={} id={DNS_ID:#06x} attempts={attempts} answers=0 status=unavailable reason=no-response",
        Ip(server)
    );
}

/// Probes the controller, brings the link up, and exercises the IPv4 stack.
pub fn init(device: &Device, serial: &mut SerialPort) -> Result<(), &'static str> {
    let bar = device.memory_bar(0).ok_or("e1000 exposes no memory BAR0")?;
    if bar == 0 {
        return Err("e1000 BAR0 is zero");
    }
    let span = device
        .memory_bar_size(0)
        .filter(|size| *size >= 0x4000)
        .unwrap_or(0x20000);
    map(bar, span.min(1 << 20))?;

    write32(bar, REG_IMC, u32::MAX);
    let control = read32(bar, REG_CTRL);
    write32(bar, REG_CTRL, control | CTRL_RST);
    if !wait_bits(bar, REG_CTRL, CTRL_RST, false) {
        return Err("e1000 reset did not complete");
    }
    // A reset leaves interrupts enabled; mask every cause and clear the pending
    // bits so the polled rings remain the only event source until the I/O APIC
    // route is installed.
    write32(bar, REG_IMC, u32::MAX);
    write32(bar, REG_ICR, u32::MAX);
    write32(bar, REG_CTRL, read32(bar, REG_CTRL) | CTRL_SLU);

    let ral = read32(bar, REG_RAL0);
    let rah = read32(bar, REG_RAH0);
    let mac = [
        ral as u8,
        (ral >> 8) as u8,
        (ral >> 16) as u8,
        (ral >> 24) as u8,
        rah as u8,
        (rah >> 8) as u8,
    ];
    if mac == [0u8; 6] || mac == [0xff; 6] {
        return Err("e1000 reported no MAC address");
    }
    if !wait_bits(bar, REG_STATUS, STATUS_LU, true) {
        return Err("e1000 link did not come up");
    }
    let status = read32(bar, REG_STATUS);
    let speed = if status & STATUS_SPEED_1000 != 0 {
        1000
    } else if status & STATUS_SPEED_100 != 0 {
        100
    } else {
        10
    };
    let duplex = if status & STATUS_FD != 0 {
        "full"
    } else {
        "half"
    };
    let _ = writeln!(
        serial,
        "VANTHEOR net: e1000 bar={bar:#x} mac={} link=up speed={speed} duplex={duplex}",
        Mac(mac)
    );

    init_rings(bar, &mac)?;
    *DEVICE.lock() = Some(*device);
    BAR.store(bar, Ordering::Release);
    {
        let mut config = *CONFIG.lock();
        config.mac = mac;
        *CONFIG.lock() = config;
    }

    let _ = writeln!(
        serial,
        "VANTHEOR net: arp request target={} tx=1",
        Ip(GATEWAY_IP)
    );
    // The user-mode network always answers for its gateway. A real network may
    // not own that address at all, so a miss is recorded instead of aborting the
    // boot: the neighbour that actually matters is the one the lease names, and
    // it is resolved after the DHCP exchange below.
    let mut gateway = [0u8; 6];
    match arp_resolve(bar, GATEWAY_IP) {
        Ok(mac) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: arp reply from={} mac={} status=ok",
                Ip(GATEWAY_IP),
                Mac(mac)
            );
            // A second resolution of the same neighbour must come back from the
            // table instead of putting another request on the wire.
            let cached = arp_resolve(bar, GATEWAY_IP)?;
            let _ = writeln!(
                serial,
                "VANTHEOR net: arp cache target={} mac={} hit=yes entries={} hits={} misses={} status=ok",
                Ip(GATEWAY_IP),
                Mac(cached),
                arp_cache_len(),
                ARP_HITS.load(Ordering::SeqCst),
                ARP_MISSES.load(Ordering::SeqCst)
            );
            gateway = cached;
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: arp reply from={} status=unavailable reason={error}",
                Ip(GATEWAY_IP)
            );
        }
    }
    {
        let mut config = *CONFIG.lock();
        config.gateway_mac = gateway;
        *CONFIG.lock() = config;
    }

    let mut source = "dhcp";
    let lease = match dhcp_lease(bar, &mac, serial) {
        Ok(lease) => lease,
        Err(error) => {
            let _ = writeln!(serial, "VANTHEOR net: dhcp state=failed reason={error}");
            source = "static";
            LEASE_FALLBACK
        }
    };
    if source == "dhcp" {
        let _ = writeln!(
            serial,
            "VANTHEOR net: dhcp ack address={} mask={} gateway={} dns={} server={} lease={} state=bound",
            Ip(lease.address),
            Ip(lease.mask),
            Ip(lease.gateway),
            Ip(lease.dns),
            Ip(lease.server),
            lease.duration
        );
    }
    {
        let mut config = *CONFIG.lock();
        config.ip = lease.address;
        config.mask = lease.mask;
        config.gateway = lease.gateway;
        config.dns = lease.dns;
        *CONFIG.lock() = config;
    }
    // A lease can name a next hop other than the one resolved before the
    // exchange, and the first probe may have failed outright on a network that
    // does not own the fallback gateway, so the link-layer address is settled
    // against whatever the lease says the gateway is. A neighbour that does not
    // answer is reported, not fatal: the interface is still configured and the
    // browser can still reach a peer by address.
    let mut gateway_mac = gateway;
    if lease.gateway != GATEWAY_IP || gateway_mac == [0u8; 6] {
        match arp_resolve(bar, lease.gateway) {
            Ok(resolved) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: arp lease gateway={} mac={} status=ok",
                    Ip(lease.gateway),
                    Mac(resolved)
                );
                let mut config = *CONFIG.lock();
                config.gateway_mac = resolved;
                *CONFIG.lock() = config;
                gateway_mac = resolved;
            }
            Err(error) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR net: arp lease gateway={} status=unavailable reason={error}",
                    Ip(lease.gateway)
                );
            }
        }
    }
    let _ = writeln!(
        serial,
        "VANTHEOR net: ipv4 configured address={} mask={} gateway={} dns={} source={source}",
        Ip(lease.address),
        Ip(lease.mask),
        Ip(lease.gateway),
        Ip(lease.dns)
    );

    // The echo is evidence when it comes back. A gateway that filters ICMP is
    // reported rather than treated as a boot failure: the stack above it still
    // works, and the browser proves that on its own.
    match icmp_echo(bar, lease.address, lease.gateway, &gateway_mac, 1) {
        Ok((ttl, bytes)) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: icmp echo id={ICMP_ID:#06x} seq=1 target={} reply=ok ttl={ttl} bytes={bytes}",
                Ip(lease.gateway)
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial,
                "VANTHEOR net: icmp echo id={ICMP_ID:#06x} seq=1 target={} status=unavailable reason={error}",
                Ip(lease.gateway)
            );
        }
    }

    // DNS is proven in two steps: the codec is checked against a reply built
    // from the query itself, then one real query goes to the DHCP-provided
    // resolver. A silent or empty answer is reported as unavailable.
    dns_selftest(serial)?;
    dns_query(bar, lease.address, lease.dns, &gateway_mac, serial);

    let (tx, rx) = {
        let state = *STATE.lock();
        (state.tx_frames, state.rx_frames)
    };
    let _ = writeln!(
        serial,
        "VANTHEOR net: driver ready tx={tx} rx={rx} source={source}"
    );
    // Fragment reassembly is proven with frames built in memory: the user-mode
    // network never fragments the traffic it generates.
    fragment_selftest(serial)?;
    // IPv6 runs on the same rings; every stage reports whether the user-mode
    // network answered it instead of assuming the host provides the service.
    ipv6_selftest(serial, bar, &mac, &gateway_mac);
    // The session loop serves this listener; the host reaches it through the
    // user-mode network's host forwarding rule. The outbound connection is
    // queued when a client is accepted, never before, so the two endpoints are
    // busy at the same time.
    tcp_listen(SERVER_PORT, serial);
    let _ = writeln!(
        serial,
        "VANTHEOR net: tcp endpoints server=listening client=idle concurrent=yes"
    );
    // The TLS client is synchronous, so it runs here on the boot path with its
    // own blocking connection instead of through the event-driven endpoints.
    tls_demo(serial);
    Ok(())
}

/// Routes the controller's PCI interrupt line and enables receive interrupts.
pub fn route_interrupt(chip: &IoApic, madt: &Madt) -> Result<Option<RouteInfo>, &'static str> {
    let Some(device) = *DEVICE.lock() else {
        return Ok(None);
    };
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return Err("e1000 BAR0 is not mapped");
    }
    // Configuration space names the interrupt line the firmware assigned and
    // the PCI interrupt pin the function answers on.
    let route = chip.route_pci(madt, &device, NET_VECTOR)?;
    write32(bar, REG_ICR, u32::MAX);
    // Only the receive causes are enabled; the transmit path stays synchronous.
    write32(bar, REG_IMS, IMS_RECEIVE);
    let info = RouteInfo {
        line: route.line,
        pin: route.pin,
        gsi: route.gsi,
    };
    *ROUTE.lock() = Some(info);
    Ok(Some(info))
}

/// Verifies that a received frame is delivered by the interrupt handler.
///
/// Runs after the session has taken over, with the timer live, so the wait is
/// bounded by scheduler ticks instead of a raw spin.
pub fn irq_selftest(serial: &mut SerialPort) {
    let Some(route) = *ROUTE.lock() else {
        return;
    };
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return;
    }
    let config = *CONFIG.lock();
    {
        let mut state = STATE.lock();
        state.irqs = 0;
        state.rx_frames = 0;
        state.last_kind = KIND_NONE;
        state.last_icmp_type = 0;
        state.last_icmp_seq = 0;
    }
    if let Err(error) = icmp_send(bar, config.ip, config.gateway, &config.gateway_mac, 2) {
        let _ = writeln!(
            serial,
            "VANTHEOR net: irq selftest status=skipped reason={error}"
        );
        return;
    }
    let deadline = crate::sched::timer_ticks() + 100;
    while crate::sched::timer_ticks() < deadline {
        let frames = STATE.lock().rx_frames;
        if frames > 0 {
            break;
        }
        // SAFETY: The session thread holds no lock here and the receive route is
        // installed; the timer wakes the halt if no frame arrives first.
        unsafe {
            asm!("sti", "hlt", "cli", options(nomem, nostack));
        }
    }
    let state = *STATE.lock();
    let status = if state.rx_frames > 0 { "ok" } else { "absent" };
    let _ = writeln!(
        serial,
        "VANTHEOR net: irq line={} pin={} gsi={} vector={} rx_irqs={} frames={} last={} icmp_type={} icmp_seq={} cause={:#x} status={status}",
        route.line,
        route.pin,
        route.gsi,
        NET_VECTOR,
        state.irqs,
        state.rx_frames,
        kind_name(state.last_kind),
        state.last_icmp_type,
        state.last_icmp_seq,
        state.last_cause
    );
}
