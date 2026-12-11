//! Intel High Definition Audio controller: register window, command and
//! response rings, and codec discovery.
//!
//! QEMU's `intel-hda` model is the same layout as the real ICH9 controller, so
//! this driver brings the controller out of reset, programs the CORB/RIRB rings
//! in owned memory, and asks the attached codec for its identity and audio
//! function group capabilities through codec verbs.
//!
//! It then walks the audio function group's widget list to find a converter and
//! the pin complex it feeds, programs both for 48 kHz/16-bit/stereo PCM on
//! stream tag 1, and plays a fixed square wave through the first output stream
//! descriptor. Playback is proven by the controller's own position and status
//! registers, and by the host inspecting the samples the wave backend wrote.

use core::{
    fmt::Write,
    hint::spin_loop,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

use vantheor_serial::SerialPort;

use super::pci::Device;
use crate::memory;

const SPIN_LIMIT: u32 = 20_000_000;

// Register offsets inside BAR0.
const REG_GCAP: u64 = 0x00;
const REG_GCTL: u64 = 0x08;
const REG_STATESTS: u64 = 0x0e;
const REG_INTCTL: u64 = 0x20;
const REG_CORBLBASE: u64 = 0x40;
const REG_CORBUBASE: u64 = 0x44;
const REG_CORBWP: u64 = 0x48;
const REG_CORBRP: u64 = 0x4a;
const REG_CORBCTL: u64 = 0x4c;
const REG_CORBSIZE: u64 = 0x4e;
const REG_RIRBLBASE: u64 = 0x50;
const REG_RIRBUBASE: u64 = 0x54;
const REG_RIRBWP: u64 = 0x58;
const REG_RINTCNT: u64 = 0x5a;
const REG_RIRBCTL: u64 = 0x5c;
const REG_RIRBSIZE: u64 = 0x5e;

const GCTL_CRST: u32 = 1;
/// Write this to a pointer register to ask the controller to reset it.
const POINTER_RESET: u16 = 0x8000;
/// Ring size index: 256 entries, the largest the specification allows.
const RING_SIZE_INDEX: u8 = 0x07;
/// The rings are always addressed with 256 slots. The size register is
/// advisory on this controller: it reports a smaller current size and ignores
/// writes, while its engine wraps the pointers at 256 entries.
const RING_CAPACITY: usize = 256;

const VERB_GET_PARAMETER: u16 = 0xf00;
const PARAM_VENDOR_ID: u8 = 0x00;
const PARAM_REVISION: u8 = 0x02;
const PARAM_SUBNODES: u8 = 0x04;
const PARAM_FUNCTION_GROUP: u8 = 0x05;
const PARAM_AUDIO_WIDGET_CAP: u8 = 0x09;
const PARAM_PCM_RATES: u8 = 0x0a;
const PARAM_STREAM_FORMATS: u8 = 0x0b;
const PARAM_PIN_CAPABILITIES: u8 = 0x0c;
const PARAM_CONNECTIONS: u8 = 0x0e;

const VERB_SET_STREAM_FORMAT: u16 = 0x200;
const VERB_SET_CHANNEL_STREAMID: u16 = 0x706;
const VERB_SET_PIN_WIDGET_CONTROL: u16 = 0x707;
const VERB_SET_EAPD_BTLENABLE: u16 = 0x70c;
const VERB_GET_CONNECTION_LIST: u16 = 0xf02;

/// Widget types carried in bits 23:20 of the audio widget capability word.
const WIDGET_TYPE_AUDIO_OUTPUT: u32 = 0x0;
const WIDGET_TYPE_AUDIO_INPUT: u32 = 0x1;
const WIDGET_TYPE_PIN_COMPLEX: u32 = 0x4;

/// Stream format word: 48 kHz base rate, 16-bit samples, two channels.
const FORMAT_48K_16BIT_STEREO: u8 = 0x11;
/// Stream tag programmed into both the converter and the stream descriptor.
const STREAM_TAG: u8 = 1;
/// Capture uses a second tag so the codec can run both directions at once.
const CAPTURE_TAG: u8 = 2;
/// Pin widget control: enable the output path.
const PIN_OUTPUT_ENABLE: u8 = 0x40;
/// Pin widget control: enable the input path.
const PIN_INPUT_ENABLE: u8 = 0x20;
/// EAPD bit: power the external amplifier on the pin.
const EAPD_ENABLE: u8 = 0x02;
/// Pin capability bit 4: the pin can capture.
const PIN_CAPABILITY_INPUT: u32 = 1 << 4;

// Stream descriptor registers, repeated every 0x20 bytes from the descriptor
// window's base. The window holds eight descriptors: indices 0-3 are the input
// streams and 4-7 are the output streams, so the first output descriptor sits
// at 0x80 + 4 * 0x20.
const OUTPUT_STREAM_BASE: u64 = 0x100;
/// Input stream descriptors start at 0x80, four descriptors of 0x20 bytes.
const INPUT_STREAM_BASE: u64 = 0x80;
const REG_SD_CTL: u64 = 0x00;
const REG_SD_STS: u64 = 0x03;
const REG_SD_LPIB: u64 = 0x04;
const REG_SD_CBL: u64 = 0x08;
const REG_SD_LVI: u64 = 0x0c;
const REG_SD_BDPL: u64 = 0x18;
const REG_SD_BDPU: u64 = 0x1c;
const SD_CTL_SRST: u32 = 1;
const SD_CTL_RUN: u32 = 1 << 1;
const SD_CTL_TAG_SHIFT: u32 = 20;
/// Buffer completion interrupt status, write-one-to-clear.
const SD_STS_CLEAR: u8 = 0x1c;
const SD_STS_BCIS: u8 = 0x04;

/// 4000 frames of a square wave: 0.083 s at 48 kHz, stereo, 16-bit.
const FRAMES: usize = 4000;
const TONE_PERIOD: usize = 109;
const TONE_AMPLITUDE: i16 = 8000;
const BUFFER_BYTES: usize = FRAMES * 4;

/// Command output ring: one dword per verb.
#[repr(C, align(128))]
struct Corb([u32; RING_CAPACITY]);
/// Response input ring: each entry is a response plus a response extension.
#[repr(C, align(128))]
struct Rirb([u64; RING_CAPACITY]);

static mut CORB: Corb = Corb([0; RING_CAPACITY]);
static mut RIRB: Rirb = Rirb([0; RING_CAPACITY]);

/// Mapped register window once the controller has been claimed.
static BAR: AtomicU64 = AtomicU64::new(0);

fn read8(base: u64, offset: u64) -> u8 {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u8) }
}

fn read16(base: u64, offset: u64) -> u16 {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u16) }
}

fn read32(base: u64, offset: u64) -> u32 {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

fn write8(base: u64, offset: u64, value: u8) {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u8, value) };
}

fn write16(base: u64, offset: u64, value: u16) {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u16, value) };
}

fn write32(base: u64, offset: u64, value: u32) {
    // SAFETY: The register window was mapped uncached by `map`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) };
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

/// Issues one codec verb and returns the codec's response.
fn verb(
    base: u64,
    serial: &mut SerialPort,
    codec: u8,
    node: u8,
    verb: u16,
    payload: u8,
) -> Result<u32, &'static str> {
    let command = (u32::from(codec) << 28)
        | (u32::from(node) << 20)
        | ((u32::from(verb) & 0xfff) << 8)
        | u32::from(payload);
    let write_pointer = usize::from(read16(base, REG_CORBWP) & 0xff);
    let next = (write_pointer + 1) % RING_CAPACITY;
    // The answer pointer is sampled before the command is posted: the device
    // may answer inside the write-pointer store.
    let before = read16(base, REG_RIRBWP) & 0xff;
    // SAFETY: `next` is inside the ring and the ring is module-owned memory.
    unsafe {
        let ring = (&raw mut CORB) as *mut u32;
        ptr::write_volatile(ring.add(next), command);
    }
    fence_cpu();
    write16(base, REG_CORBWP, next as u16);

    // The controller advances the response write pointer once per answer.
    let mut answered = false;
    for _ in 0..SPIN_LIMIT {
        if read16(base, REG_RIRBWP) & 0xff != before {
            answered = true;
            break;
        }
        spin_loop();
    }
    if !answered {
        let _ = writeln!(
            serial,
            "VANTHEOR hda: no-answer verb={verb:#05x} node={node} corbwp={:#06x} corbrp={:#06x} corbctl={:#04x} corbsts={:#04x} rirbwp={:#06x} rirbctl={:#04x} rirbsts={:#04x} rintcnt={:#06x} intsts={:#010x}",
            read16(base, REG_CORBWP),
            read16(base, REG_CORBRP),
            read8(base, REG_CORBCTL),
            read8(base, 0x4d),
            read16(base, REG_RIRBWP),
            read8(base, REG_RIRBCTL),
            read8(base, 0x5d),
            read16(base, REG_RINTCNT),
            read32(base, 0x24)
        );
        return Err("hda: the codec did not answer");
    }
    // The controller stores each answer at the slot its write pointer names.
    let slot = usize::from(read16(base, REG_RIRBWP) & 0xff);
    // SAFETY: The controller wrote this entry before the write pointer moved.
    let answer = unsafe {
        let ring = (&raw mut RIRB) as *mut u64;
        ptr::read_volatile(ring.add(slot))
    };
    Ok(answer as u32)
}

fn fence_cpu() {
    core::sync::atomic::fence(Ordering::SeqCst);
}

/// Brings the controller out of reset and programs both rings.
fn reset(base: u64) -> Result<(), &'static str> {
    // Codec reset: drop CRST, then raise it again and wait for the bit to read back.
    write32(base, REG_GCTL, read32(base, REG_GCTL) & !GCTL_CRST);
    for _ in 0..SPIN_LIMIT {
        if read32(base, REG_GCTL) & GCTL_CRST == 0 {
            break;
        }
        spin_loop();
    }
    write32(base, REG_GCTL, read32(base, REG_GCTL) | GCTL_CRST);
    if !wait32(base, REG_GCTL, GCTL_CRST, true) {
        return Err("hda: the controller did not leave codec reset");
    }

    write32(base, REG_INTCTL, 0);
    write8(base, REG_CORBCTL, 0);
    write8(base, REG_RIRBCTL, 0);

    // Reset both ring pointers. Some controllers keep the reset bit latched
    // until software writes the register back, so clear it explicitly.
    write16(base, REG_CORBRP, POINTER_RESET);
    if read16(base, REG_CORBRP) & POINTER_RESET != 0 {
        write16(base, REG_CORBRP, 0);
    }
    // Ask for the largest ring; whether the controller honours this is checked
    // by the driver's own 256-slot arithmetic, not by the read-back.
    write8(base, REG_CORBSIZE, RING_SIZE_INDEX);
    write8(base, REG_RIRBSIZE, RING_SIZE_INDEX);

    let corb = (&raw mut CORB) as u64;
    let rirb = (&raw mut RIRB) as u64;
    write32(base, REG_CORBLBASE, corb as u32);
    write32(base, REG_CORBUBASE, (corb >> 32) as u32);
    write32(base, REG_RIRBLBASE, rirb as u32);
    write32(base, REG_RIRBUBASE, (rirb >> 32) as u32);
    write16(base, REG_RIRBWP, POINTER_RESET);
    if read16(base, REG_RIRBWP) & POINTER_RESET != 0 {
        write16(base, REG_RIRBWP, 0);
    }
    // The response count gate stops the command engine once it is reached, and
    // it starts at zero, so it has to be lifted before the first verb.
    write16(base, REG_RINTCNT, 0x40);
    // Start the DMA engines; interrupts stay masked and the rings are polled.
    write8(base, REG_RIRBCTL, 0x02);
    write8(base, REG_CORBCTL, 0x02);
    Ok(())
}

fn wait32(base: u64, offset: u64, mask: u32, set: bool) -> bool {
    for _ in 0..SPIN_LIMIT {
        if (read32(base, offset) & mask != 0) == set {
            return true;
        }
        spin_loop();
    }
    false
}

/// One buffer descriptor list entry: 64-bit buffer address, byte length, flags.
#[repr(C)]
#[derive(Clone, Copy)]
struct BdlEntry {
    address: u64,
    length: u32,
    flags: u32,
}

/// Interrupt-on-completion flag in a descriptor's flags word.
const BDL_IOC: u32 = 1;

#[repr(C, align(128))]
struct ToneBuffer([u8; BUFFER_BYTES]);
/// Two descriptors so the list spans more than one buffer and the completion
/// status only reads after the controller has actually consumed the whole run.
#[repr(C, align(128))]
struct DescriptorList([BdlEntry; 2]);

static mut TONE: ToneBuffer = ToneBuffer([0; BUFFER_BYTES]);
static mut DESCRIPTORS: DescriptorList = DescriptorList(
    [BdlEntry {
        address: 0,
        length: 0,
        flags: 0,
    }; 2],
);

fn cycles() -> u64 {
    // SAFETY: `_rdtsc` is unconditionally available on x86_64 and has no effects.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Fills the tone buffer and programs the descriptor list over it.
/// Returns the list's physical address and the byte length it covers.
fn prepare_stream() -> (u64, u32) {
    // SAFETY: Both buffers are module-owned; the controller only reads them.
    unsafe {
        let tone = &mut *(&raw mut TONE);
        for frame in 0..FRAMES {
            let value = if frame % TONE_PERIOD < TONE_PERIOD / 2 {
                TONE_AMPLITUDE
            } else {
                -TONE_AMPLITUDE
            };
            let sample = value.to_le_bytes();
            let offset = frame * 4;
            tone.0[offset] = sample[0];
            tone.0[offset + 1] = sample[1];
            tone.0[offset + 2] = sample[0];
            tone.0[offset + 3] = sample[1];
        }
        let base = (&raw mut TONE) as u64;
        let half = (BUFFER_BYTES / 2) as u32;
        let entries = &mut *(&raw mut DESCRIPTORS);
        entries.0[0] = BdlEntry {
            address: base,
            length: half,
            flags: BDL_IOC,
        };
        entries.0[1] = BdlEntry {
            address: base + u64::from(half),
            length: half,
            flags: BDL_IOC,
        };
    }
    let list = (&raw mut DESCRIPTORS) as u64;
    (list, BUFFER_BYTES as u32)
}

/// What one playback run left behind, kept for the boot log.
struct StreamPlayback {
    lpib: u32,
    status: u8,
}

/// Programs the first output stream descriptor and waits for the list to drain.
fn play_stream(base: u64, list: u64, bytes: u32) -> Result<StreamPlayback, &'static str> {
    let sd = base + OUTPUT_STREAM_BASE;
    // The reset bit latches: raise it, wait for the controller to report it, then
    // clear it by hand and wait for the bit to fall before touching the list.
    write32(sd, REG_SD_CTL, SD_CTL_SRST);
    if !wait32(sd, REG_SD_CTL, SD_CTL_SRST, true) {
        return Err("hda: the stream descriptor did not enter reset");
    }
    write32(sd, REG_SD_CTL, 0);
    if !wait32(sd, REG_SD_CTL, SD_CTL_SRST, false) {
        return Err("hda: the stream descriptor did not leave reset");
    }
    write8(sd, REG_SD_STS, SD_STS_CLEAR);
    write32(sd, REG_SD_BDPL, list as u32);
    write32(sd, REG_SD_BDPU, (list >> 32) as u32);
    write32(sd, REG_SD_CBL, bytes);
    write16(sd, REG_SD_LVI, 1);
    // The buffer length register counts bytes and the last valid index is 1, so
    // the controller has two descriptors to fetch before it can report done.

    let start = cycles();
    write32(
        sd,
        REG_SD_CTL,
        SD_CTL_RUN | (u32::from(STREAM_TAG) << SD_CTL_TAG_SHIFT),
    );
    let mut lpib: u32;
    let mut status: u8;
    let mut consumed = false;
    // Success is device state, not elapsed wall time: the completion status or a
    // position at the end of the list means every descriptor was fetched. The
    // deadline only bounds the boot, because the wave backend consumes samples
    // at the real sample rate.
    let deadline = start + 6_000_000_000;
    loop {
        status = read8(sd, REG_SD_STS);
        lpib = read32(sd, REG_SD_LPIB);
        if status & SD_STS_BCIS != 0 || lpib >= bytes {
            consumed = true;
            break;
        }
        if cycles() >= deadline {
            break;
        }
        spin_loop();
    }
    // Stop by clearing only the run bit: the stream tag stays programmed, so the
    // codec is told to stop the stream that was actually running.
    write32(sd, REG_SD_CTL, u32::from(STREAM_TAG) << SD_CTL_TAG_SHIFT);
    write8(sd, REG_SD_STS, SD_STS_CLEAR);
    if !consumed {
        return Err("hda: the output stream did not consume its buffer list");
    }
    Ok(StreamPlayback { lpib, status })
}

/// Finds the converter and pin complex inside an audio function group.
fn find_widgets(
    base: u64,
    serial: &mut SerialPort,
    codec: u8,
    group: u8,
) -> Result<(u8, u8), &'static str> {
    let subnodes = verb(
        base,
        serial,
        codec,
        group,
        VERB_GET_PARAMETER,
        PARAM_SUBNODES,
    )?;
    let first = (subnodes >> 16) as u8;
    let count = subnodes as u8;
    let mut converter = 0u8;
    let mut pin = 0u8;
    for offset in 0..count {
        let nid = first.wrapping_add(offset);
        // A widget that does not answer simply has no capability word; the
        // controller is polled, so a missing answer costs one timeout only.
        let Ok(capability) = verb(
            base,
            serial,
            codec,
            nid,
            VERB_GET_PARAMETER,
            PARAM_AUDIO_WIDGET_CAP,
        ) else {
            continue;
        };
        match (capability >> 20) & 0xf {
            WIDGET_TYPE_AUDIO_OUTPUT if converter == 0 => converter = nid,
            WIDGET_TYPE_PIN_COMPLEX if pin == 0 => pin = nid,
            _ => {}
        }
    }
    if converter == 0 {
        return Err("hda: the function group has no audio output converter");
    }
    // The converter's connection list names the widget it feeds; prefer that pin
    // over the first pin found so the path follows the codec's own graph. A codec
    // without a connection list keeps the pin discovered above.
    if let Ok(connections) = verb(
        base,
        serial,
        codec,
        converter,
        VERB_GET_PARAMETER,
        PARAM_CONNECTIONS,
    ) {
        if connections & 0x7f != 0 && connections & 0x80 == 0 {
            if let Ok(entry) = verb(base, serial, codec, converter, VERB_GET_CONNECTION_LIST, 0) {
                let connected = entry as u8;
                if let Ok(capability) = verb(
                    base,
                    serial,
                    codec,
                    connected,
                    VERB_GET_PARAMETER,
                    PARAM_AUDIO_WIDGET_CAP,
                ) {
                    if (capability >> 20) & 0xf == WIDGET_TYPE_PIN_COMPLEX {
                        pin = connected;
                    }
                }
            }
        }
    }
    Ok((converter, pin))
}

/// Programs the converter and its pin for 48 kHz/16-bit/stereo PCM on one tag.
fn configure_codec(
    base: u64,
    serial: &mut SerialPort,
    codec: u8,
    converter: u8,
    pin: u8,
) -> Result<(), &'static str> {
    let stream = STREAM_TAG << 4;
    verb(
        base,
        serial,
        codec,
        converter,
        VERB_SET_STREAM_FORMAT,
        FORMAT_48K_16BIT_STEREO,
    )?;
    verb(
        base,
        serial,
        codec,
        converter,
        VERB_SET_CHANNEL_STREAMID,
        stream,
    )?;
    if pin == 0 {
        return Ok(());
    }
    verb(
        base,
        serial,
        codec,
        pin,
        VERB_SET_STREAM_FORMAT,
        FORMAT_48K_16BIT_STEREO,
    )?;
    verb(base, serial, codec, pin, VERB_SET_CHANNEL_STREAMID, stream)?;
    verb(
        base,
        serial,
        codec,
        pin,
        VERB_SET_PIN_WIDGET_CONTROL,
        PIN_OUTPUT_ENABLE,
    )?;
    verb(
        base,
        serial,
        codec,
        pin,
        VERB_SET_EAPD_BTLENABLE,
        EAPD_ENABLE,
    )?;
    Ok(())
}

/// Finds the capture converter and the input-capable pin its graph reaches.
fn find_input_widgets(
    base: u64,
    serial: &mut SerialPort,
    codec: u8,
    group: u8,
) -> Result<(u8, u8), &'static str> {
    let subnodes = verb(
        base,
        serial,
        codec,
        group,
        VERB_GET_PARAMETER,
        PARAM_SUBNODES,
    )?;
    let first = (subnodes >> 16) as u8;
    let count = subnodes as u8;
    let mut converter = 0u8;
    let mut pin = 0u8;
    for offset in 0..count {
        let nid = first.wrapping_add(offset);
        let Ok(capability) = verb(
            base,
            serial,
            codec,
            nid,
            VERB_GET_PARAMETER,
            PARAM_AUDIO_WIDGET_CAP,
        ) else {
            continue;
        };
        match (capability >> 20) & 0xf {
            WIDGET_TYPE_AUDIO_INPUT if converter == 0 => converter = nid,
            WIDGET_TYPE_PIN_COMPLEX if pin == 0 => {
                if let Ok(capabilities) = verb(
                    base,
                    serial,
                    codec,
                    nid,
                    VERB_GET_PARAMETER,
                    PARAM_PIN_CAPABILITIES,
                ) {
                    if capabilities & PIN_CAPABILITY_INPUT != 0 {
                        pin = nid;
                    }
                }
            }
            _ => {}
        }
    }
    if converter == 0 {
        return Err("no-adc");
    }
    // Prefer the pin the converter's connection list names, when that node is a
    // pin; otherwise the input-capable pin found above is the capture source.
    if let Ok(connections) = verb(
        base,
        serial,
        codec,
        converter,
        VERB_GET_PARAMETER,
        PARAM_CONNECTIONS,
    ) {
        if connections & 0x7f != 0 && connections & 0x80 == 0 {
            if let Ok(entry) = verb(base, serial, codec, converter, VERB_GET_CONNECTION_LIST, 0) {
                let connected = entry as u8;
                if let Ok(capability) = verb(
                    base,
                    serial,
                    codec,
                    connected,
                    VERB_GET_PARAMETER,
                    PARAM_AUDIO_WIDGET_CAP,
                ) {
                    if (capability >> 20) & 0xf == WIDGET_TYPE_PIN_COMPLEX {
                        pin = connected;
                    }
                }
            }
        }
    }
    Ok((converter, pin))
}

/// Programs the capture converter and its pin for 48 kHz/16-bit/stereo PCM.
fn configure_input_codec(
    base: u64,
    serial: &mut SerialPort,
    codec: u8,
    converter: u8,
    pin: u8,
) -> Result<(), &'static str> {
    let stream = CAPTURE_TAG << 4;
    verb(
        base,
        serial,
        codec,
        converter,
        VERB_SET_STREAM_FORMAT,
        FORMAT_48K_16BIT_STEREO,
    )?;
    verb(
        base,
        serial,
        codec,
        converter,
        VERB_SET_CHANNEL_STREAMID,
        stream,
    )?;
    if pin == 0 {
        return Ok(());
    }
    verb(
        base,
        serial,
        codec,
        pin,
        VERB_SET_STREAM_FORMAT,
        FORMAT_48K_16BIT_STEREO,
    )?;
    verb(base, serial, codec, pin, VERB_SET_CHANNEL_STREAMID, stream)?;
    verb(
        base,
        serial,
        codec,
        pin,
        VERB_SET_PIN_WIDGET_CONTROL,
        PIN_INPUT_ENABLE,
    )?;
    Ok(())
}

#[repr(C, align(128))]
struct CaptureBuffer([u8; BUFFER_BYTES]);

static mut CAPTURE: CaptureBuffer = CaptureBuffer([0; BUFFER_BYTES]);
static mut CAPTURE_DESCRIPTORS: DescriptorList = DescriptorList(
    [BdlEntry {
        address: 0,
        length: 0,
        flags: 0,
    }; 2],
);

/// Clears the capture buffer and programs the descriptor list that fills it.
fn prepare_capture() -> (u64, u32) {
    // SAFETY: Both buffers are module-owned; the controller only writes them.
    unsafe {
        let capture = &mut *(&raw mut CAPTURE);
        capture.0 = [0; BUFFER_BYTES];
        let base = (&raw mut CAPTURE) as u64;
        let half = (BUFFER_BYTES / 2) as u32;
        let entries = &mut *(&raw mut CAPTURE_DESCRIPTORS);
        entries.0[0] = BdlEntry {
            address: base,
            length: half,
            flags: BDL_IOC,
        };
        entries.0[1] = BdlEntry {
            address: base + u64::from(half),
            length: half,
            flags: BDL_IOC,
        };
    }
    let list = (&raw mut CAPTURE_DESCRIPTORS) as u64;
    (list, BUFFER_BYTES as u32)
}

/// What one capture run left behind.
struct StreamCapture {
    lpib: u32,
    status: u8,
    nonzero: usize,
}

/// Runs the first input stream descriptor until its list drains.
fn capture_stream(base: u64, list: u64, bytes: u32) -> Result<StreamCapture, &'static str> {
    let sd = base + INPUT_STREAM_BASE;
    write32(sd, REG_SD_CTL, SD_CTL_SRST);
    if !wait32(sd, REG_SD_CTL, SD_CTL_SRST, true) {
        return Err("the input descriptor did not enter reset");
    }
    write32(sd, REG_SD_CTL, 0);
    if !wait32(sd, REG_SD_CTL, SD_CTL_SRST, false) {
        return Err("the input descriptor did not leave reset");
    }
    write8(sd, REG_SD_STS, SD_STS_CLEAR);
    write32(sd, REG_SD_BDPL, list as u32);
    write32(sd, REG_SD_BDPU, (list >> 32) as u32);
    write32(sd, REG_SD_CBL, bytes);
    write16(sd, REG_SD_LVI, 1);
    let start = cycles();
    write32(
        sd,
        REG_SD_CTL,
        SD_CTL_RUN | (u32::from(CAPTURE_TAG) << SD_CTL_TAG_SHIFT),
    );
    let mut lpib: u32;
    let mut status: u8;
    let mut consumed = false;
    let deadline = start + 6_000_000_000;
    loop {
        status = read8(sd, REG_SD_STS);
        lpib = read32(sd, REG_SD_LPIB);
        if status & SD_STS_BCIS != 0 || lpib >= bytes {
            consumed = true;
            break;
        }
        if cycles() >= deadline {
            break;
        }
        spin_loop();
    }
    write32(sd, REG_SD_CTL, u32::from(CAPTURE_TAG) << SD_CTL_TAG_SHIFT);
    write8(sd, REG_SD_STS, SD_STS_CLEAR);
    if !consumed {
        return Err("the input stream did not consume its buffer list");
    }
    // Count what the codec actually delivered. A silent run is reported as
    // silence rather than as captured audio: QEMU's wav backend has no input.
    // SAFETY: The controller wrote the buffer before the stream stopped.
    let nonzero = unsafe {
        let capture = &*(&raw const CAPTURE);
        capture.0.iter().filter(|byte| **byte != 0).count()
    };
    Ok(StreamCapture {
        lpib,
        status,
        nonzero,
    })
}

/// Probes an HDA controller, enumerates its codecs, reads their capability
/// words, and exercises one PCM output stream.
pub fn init(device: &Device, serial: &mut SerialPort) -> Result<(), &'static str> {
    let raw = device.bars[0] & !0xfu32;
    if raw == 0 || raw == !0u32 {
        return Err("hda: BAR0 is not a memory window");
    }
    let base = u64::from(raw);
    map(base, 0x4000)?;
    BAR.store(base, Ordering::Release);

    reset(base)?;
    let gcap = read16(base, REG_GCAP);
    let state = read16(base, REG_STATESTS);
    // Acknowledge the state change bits so the controller can report new ones.
    write16(base, REG_STATESTS, state);
    let out_streams = (gcap >> 12) & 0x000f;
    let in_streams = (gcap >> 8) & 0x000f;
    let _ = writeln!(
        serial,
        "VANTHEOR hda: controller gcap={gcap:#06x} out={out_streams} in={in_streams} codecs={state:#06x} bar0={base:#x}"
    );
    if state & 0x000f == 0 {
        return Err("hda: no codec reported after reset");
    }

    let mut codecs = 0usize;
    let mut target: Option<(u8, u8)> = None;
    for address in 0..4u8 {
        if state & (1 << address) == 0 {
            continue;
        }
        codecs += 1;
        let identity = verb(
            base,
            serial,
            address,
            0,
            VERB_GET_PARAMETER,
            PARAM_VENDOR_ID,
        )?;
        if identity == 0 || identity == u32::MAX {
            return Err("hda: the codec did not answer the vendor query");
        }
        let revision = verb(base, serial, address, 0, VERB_GET_PARAMETER, PARAM_REVISION)?;
        let nodes = verb(base, serial, address, 0, VERB_GET_PARAMETER, PARAM_SUBNODES)?;
        let group = (nodes >> 16) as u8 & 0xff;
        let _ = writeln!(
            serial,
            "VANTHEOR hda: codec addr={address} vendor={:#06x}:{:#06x} revision={revision:#010x} nodes={} start={group}",
            identity >> 16,
            identity & 0xffff,
            nodes & 0x7f
        );
        // The audio function group is the codec's first subnode; its parameters
        // describe the audio capability, while the root node has none.
        let function = verb(
            base,
            serial,
            address,
            group,
            VERB_GET_PARAMETER,
            PARAM_FUNCTION_GROUP,
        )?;
        let rates = verb(
            base,
            serial,
            address,
            group,
            VERB_GET_PARAMETER,
            PARAM_PCM_RATES,
        )?;
        let formats = verb(
            base,
            serial,
            address,
            group,
            VERB_GET_PARAMETER,
            PARAM_STREAM_FORMATS,
        )?;
        let _ = writeln!(
            serial,
            "VANTHEOR hda: codec addr={address} function={function:#010x} rates={rates:#010x} formats={formats:#010x}"
        );
        if target.is_none() && group != 0 {
            target = Some((address, group));
        }
    }
    if out_streams == 0 {
        let _ = writeln!(
            serial,
            "VANTHEOR hda: stream status=unavailable reason=no-output-stream"
        );
        let _ = writeln!(serial, "VANTHEOR hda: driver ready codecs={codecs}");
        return Ok(());
    }
    let (codec, group) = target.ok_or("hda: no codec exposed an audio function group")?;
    let (converter, pin) = find_widgets(base, serial, codec, group)?;
    configure_codec(base, serial, codec, converter, pin)?;
    let (list, bytes) = prepare_stream();
    let playback = play_stream(base, list, bytes)?;
    let _ = writeln!(
        serial,
        "VANTHEOR hda: stream dac={converter} pin={pin} format={FORMAT_48K_16BIT_STEREO:#04x} tag={STREAM_TAG} bytes={bytes} lpib={} status={:#04x} status_text=played",
        playback.lpib, playback.status
    );
    // Capture runs only when the controller advertises input streams and the
    // codec exposes an ADC. The host audio backend decides whether real samples
    // arrive; a silent run is reported as `host_input=silence`, never as audio.
    if in_streams == 0 {
        let _ = writeln!(
            serial,
            "VANTHEOR hda: capture status=unavailable reason=no-input-stream"
        );
    } else {
        match find_input_widgets(base, serial, codec, group) {
            Ok((adc, input_pin)) => {
                match configure_input_codec(base, serial, codec, adc, input_pin) {
                    Ok(()) => {
                        let (capture_list, capture_bytes) = prepare_capture();
                        match capture_stream(base, capture_list, capture_bytes) {
                            Ok(capture) => {
                                let host_input = if capture.nonzero > 0 {
                                    "samples"
                                } else {
                                    "silence"
                                };
                                let _ = writeln!(
                                    serial,
                                    "VANTHEOR hda: capture adc={adc} pin={input_pin} format={FORMAT_48K_16BIT_STEREO:#04x} tag={CAPTURE_TAG} bytes={capture_bytes} lpib={} status={:#04x} nonzero={} host_input={host_input}",
                                    capture.lpib, capture.status, capture.nonzero
                                );
                            }
                            Err(error) => {
                                let _ = writeln!(
                                    serial,
                                    "VANTHEOR hda: capture adc={adc} pin={input_pin} status=unavailable reason={error}"
                                );
                            }
                        }
                    }
                    Err(error) => {
                        let _ = writeln!(
                            serial,
                            "VANTHEOR hda: capture adc={adc} pin={input_pin} status=unavailable reason={error}"
                        );
                    }
                }
            }
            Err(error) => {
                let _ = writeln!(
                    serial,
                    "VANTHEOR hda: capture status=unavailable reason={error}"
                );
            }
        }
    }
    let _ = writeln!(serial, "VANTHEOR hda: driver ready codecs={codecs}");
    Ok(())
}
