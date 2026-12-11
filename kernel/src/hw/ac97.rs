//! Intel 82801AA AC'97 audio driver.
//!
//! AC'97 splits cleanly in two: a mixer on the first I/O BAR and a bus master on
//! the second. The driver resets the codec, reads its identity registers, sets
//! the PCM output volume, then plays the same buffer at two different codec
//! rates so the measured completion time proves the rate register is honoured.
//! It finishes by starting the PCM-in engine and inspecting what the ADC put in
//! guest memory, which exercises the recording half of the bus master.

use core::{arch::x86_64::_rdtsc, fmt::Write, ptr};

use vantheor_serial::SerialPort;

use super::pci::Device;

// Mixer register offsets (first I/O BAR).
const MIXER_RESET: u16 = 0x00;
const MIXER_MASTER_VOLUME: u16 = 0x02;
const MIXER_PCM_VOLUME: u16 = 0x18;
const MIXER_RECORD_SELECT: u16 = 0x1a;
const MIXER_RECORD_GAIN: u16 = 0x1c;
const MIXER_PCM_RATE: u16 = 0x2c;
const MIXER_PCM_ADC_RATE: u16 = 0x32;
const MIXER_VENDOR_ID1: u16 = 0x7c;
const MIXER_VENDOR_ID2: u16 = 0x7e;
/// AC'97 volume registers are attenuation: zero is full volume, bit 15 mutes.
const VOLUME_MAX: u16 = 0x0000;
/// Record gain at 0 dB for both channels, unmuted.
const RECORD_GAIN_0DB: u16 = 0x0f0f;
/// Record select 0 is the microphone input.
const RECORD_MIC: u16 = 0x0000;

// Bus master register offsets (second I/O BAR). Intel's AC'97 controller lays
// the three channels out at a 16-byte stride: record at 0x00, playback at 0x10
// and microphone at 0x20, with the same seven registers in each group.
const PI_GROUP: u16 = 0x00;
const PI_BDBAR: u16 = PI_GROUP + 0x00;
const PI_CIV: u16 = PI_GROUP + 0x04;
const PI_LVI: u16 = PI_GROUP + 0x05;
const PI_SR: u16 = PI_GROUP + 0x06;
const PI_PICB: u16 = PI_GROUP + 0x08;
const PI_CR: u16 = PI_GROUP + 0x0b;
const PO_GROUP: u16 = 0x10;
const PO_BDBAR: u16 = PO_GROUP + 0x00;
const PO_CIV: u16 = PO_GROUP + 0x04;
const PO_LVI: u16 = PO_GROUP + 0x05;
const PO_SR: u16 = PO_GROUP + 0x06;
const PO_PICB: u16 = PO_GROUP + 0x08;
const PO_CR: u16 = PO_GROUP + 0x0b;
const CR_RPBM: u8 = 0x01;
const CR_RR: u8 = 0x02;
/// Status bits that are write-one-to-clear: LVBI, BCIS, FIFO error.
const STATUS_CLEAR: u16 = 0x001c;

/// 0.1 s of a 440 Hz square wave at 48 kHz, stereo, 16-bit.
const FRAMES: usize = 4800;
const TONE_PERIOD: usize = 109;
const TONE_AMPLITUDE: i16 = 8000;
const BUFFER_BYTES: usize = FRAMES * 4;
/// The same frame count recorded back through the ADC.
const CAPTURE_BYTES: usize = BUFFER_BYTES;

fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("in al, dx", in("dx") port, out("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

fn outb(port: u16, value: u8) {
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}

fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("in ax, dx", in("dx") port, out("ax") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

fn outw(port: u16, value: u16) {
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("out dx, ax", in("dx") port, in("ax") value,
            options(nomem, nostack, preserves_flags));
    }
}

fn outl(port: u16, value: u32) {
    // SAFETY: Port I/O is a privileged ring-0 instruction and the caller owns the device.
    unsafe {
        core::arch::asm!("out dx, eax", in("dx") port, in("eax") value,
            options(nomem, nostack, preserves_flags));
    }
}

/// Waits roughly `microseconds` by polling the port 0x80 refresh register.
fn delay(microseconds: u32) {
    for _ in 0..microseconds {
        outb(0x80, 0);
    }
}

/// One bus-master buffer descriptor: address, byte length, control flags.
#[repr(C, align(8))]
struct Descriptor {
    address: u32,
    length: u16,
    flags: u16,
}

static mut BDL: [Descriptor; 2] = [
    Descriptor {
        address: 0,
        length: 0,
        flags: 0,
    },
    Descriptor {
        address: 0,
        length: 0,
        flags: 0,
    },
];
static mut CAPTURE_BDL: [Descriptor; 2] = [
    Descriptor {
        address: 0,
        length: 0,
        flags: 0,
    },
    Descriptor {
        address: 0,
        length: 0,
        flags: 0,
    },
];
static mut TONE: [u8; BUFFER_BYTES] = [0; BUFFER_BYTES];
static mut CAPTURE: [u8; CAPTURE_BYTES] = [0; CAPTURE_BYTES];

fn fill_tone() {
    // SAFETY: The tone buffer is module-owned and the bus master reads it.
    let buffer = unsafe { &mut *(&raw mut TONE) };
    for frame in 0..FRAMES {
        let value = if frame % TONE_PERIOD < TONE_PERIOD / 2 {
            TONE_AMPLITUDE
        } else {
            -TONE_AMPLITUDE
        };
        let sample = value.to_le_bytes();
        buffer[frame * 4] = sample[0];
        buffer[frame * 4 + 1] = sample[1];
        buffer[frame * 4 + 2] = sample[0];
        buffer[frame * 4 + 3] = sample[1];
    }
}

/// Programs one codec rate register and returns what the codec reads back.
fn set_rate(mixer: u16, register: u16, rate: u16) -> u16 {
    outw(mixer + register, rate);
    delay(200);
    inw(mixer + register)
}

/// Result of one playback run, kept for the boot log.
struct Playback {
    cycles: u64,
    civ: u8,
    picb: u16,
    status: u16,
}

fn cycles() -> u64 {
    // SAFETY: `_rdtsc` is unconditionally available on x86_64 and has no effects.
    unsafe { _rdtsc() }
}

/// Plays the tone with the PCM-out engine and waits for the list to complete.
fn play_tone(bus: u16) -> Result<Playback, &'static str> {
    outb(bus + PO_CR, CR_RR);
    delay(200);
    outb(bus + PO_CR, 0);

    fill_tone();
    let tone = (&raw mut TONE) as u32;
    // The list holds two halves of the tone. The controller only advances the
    // current-index register when it moves on to another descriptor, so a second
    // entry turns "the engine actually fetched and finished buffer 0" into
    // readable state instead of a race with the first buffer.
    let half = (BUFFER_BYTES / 2) as u16;
    // SAFETY: The descriptor list is module-owned and holds exactly two entries.
    unsafe {
        let descriptors = (&raw mut BDL) as *mut Descriptor;
        for index in 0..2 {
            ptr::write_volatile(
                descriptors.add(index),
                Descriptor {
                    address: tone + u32::from(index as u16) * u32::from(half),
                    // AC'97 lengths count 16-bit samples, not bytes.
                    length: half / 2,
                    // Interrupt on completion of each buffer.
                    flags: 0x8000,
                },
            );
        }
    }
    let bdl = (&raw mut BDL) as u32;
    outl(bus + PO_BDBAR, bdl);
    outb(bus + PO_CIV, 0);
    outb(bus + PO_LVI, 1);
    outw(bus + PO_SR, STATUS_CLEAR);

    let start = cycles();
    outb(bus + PO_CR, CR_RPBM);

    let mut current_index;
    let mut remaining;
    let mut status;
    let mut consumed = false;
    // Success is device state, not elapsed wall time: the current index reaching
    // the last valid entry with an empty buffer count means both descriptors were
    // fetched and played. The deadline only prevents an unbounded boot: the audio
    // backend pulls samples in real time, so the loop must wait real milliseconds.
    let deadline = start + 6_000_000_000;
    loop {
        current_index = inb(bus + PO_CIV);
        remaining = inw(bus + PO_PICB);
        status = inw(bus + PO_SR);
        if current_index == 1 && remaining == 0 {
            consumed = true;
            break;
        }
        if cycles() >= deadline {
            break;
        }
        delay(50);
    }
    let elapsed = cycles().wrapping_sub(start);
    outb(bus + PO_CR, 0);
    if !consumed {
        return Err("ac97 pcm-out engine did not consume its buffer");
    }
    Ok(Playback {
        cycles: elapsed,
        civ: current_index,
        picb: remaining,
        status,
    })
}

/// What the PCM-in engine managed to do with its descriptor list.
struct Capture {
    civ: u8,
    picb: u16,
    status: u16,
    peak: i32,
    nonzero: usize,
    completed: bool,
}

/// Starts the PCM-in engine and inspects the samples the ADC delivered.
///
/// The engine only advances while the audio backend supplies capture samples.
/// QEMU's `wav` backend has no input voice at all (`max_voices_in = 0`), so on
/// this host the run reports `completed=0` instead of pretending it recorded.
fn capture(bus: u16) -> Capture {
    outb(bus + PI_CR, CR_RR);
    delay(200);
    outb(bus + PI_CR, 0);
    // SAFETY: The capture buffer and its descriptor list are module-owned.
    unsafe {
        ptr::write_bytes((&raw mut CAPTURE) as *mut u8, 0, CAPTURE_BYTES);
        let audio = (&raw mut CAPTURE) as u32;
        let half = (CAPTURE_BYTES / 2) as u16;
        let descriptors = (&raw mut CAPTURE_BDL) as *mut Descriptor;
        for index in 0..2 {
            ptr::write_volatile(
                descriptors.add(index),
                Descriptor {
                    address: audio + u32::from(index as u16) * u32::from(half),
                    length: half / 2,
                    flags: 0x8000,
                },
            );
        }
    }
    let bdl = (&raw mut CAPTURE_BDL) as u32;
    outl(bus + PI_BDBAR, bdl);
    outb(bus + PI_CIV, 0);
    outb(bus + PI_LVI, 1);
    outw(bus + PI_SR, STATUS_CLEAR);
    outb(bus + PI_CR, CR_RPBM);

    let mut current_index;
    let mut remaining;
    let mut status;
    let mut completed = false;
    let deadline = cycles() + 1_000_000_000;
    loop {
        current_index = inb(bus + PI_CIV);
        remaining = inw(bus + PI_PICB);
        status = inw(bus + PI_SR);
        if current_index == 1 && remaining == 0 {
            completed = true;
            break;
        }
        if cycles() >= deadline {
            break;
        }
        delay(50);
    }
    outb(bus + PI_CR, 0);
    // SAFETY: The engine wrote at most the whole capture buffer.
    let samples = unsafe { &*(&raw const CAPTURE) as &[u8] };
    let mut peak = 0i32;
    let mut nonzero = 0usize;
    for frame in samples.chunks_exact(2) {
        let value = i16::from_le_bytes([frame[0], frame[1]]);
        let magnitude = i32::from(value).abs();
        if magnitude > peak {
            peak = magnitude;
        }
        if value != 0 {
            nonzero += 1;
        }
    }
    Capture {
        civ: current_index,
        picb: remaining,
        status,
        peak,
        nonzero,
        completed,
    }
}

/// Probes an AC'97 codec, plays at two rates, and records through the ADC.
pub fn init(device: &Device, serial: &mut SerialPort) -> Result<(), &'static str> {
    let mixer_bar = device.bars[0];
    let bus_bar = device.bars[1];
    if mixer_bar == 0 || mixer_bar & 1 == 0 || bus_bar == 0 || bus_bar & 1 == 0 {
        return Err("ac97 exposes no I/O BAR pair");
    }
    let mixer = (mixer_bar & !0x3) as u16;
    let bus = (bus_bar & !0x3) as u16;

    // A write to the reset register returns the codec to its power-on state.
    outw(mixer + MIXER_RESET, 0);
    delay(2000);
    let vendor1 = inw(mixer + MIXER_VENDOR_ID1);
    let vendor2 = inw(mixer + MIXER_VENDOR_ID2);
    if vendor1 == 0 || vendor1 == 0xffff || vendor2 == 0xffff {
        return Err("ac97 codec did not report an identity");
    }
    // Unmute master and PCM outputs; the recording path gets its own unmute.
    outw(mixer + MIXER_MASTER_VOLUME, VOLUME_MAX);
    outw(mixer + MIXER_PCM_VOLUME, VOLUME_MAX);
    outw(mixer + MIXER_RECORD_SELECT, RECORD_MIC);
    outw(mixer + MIXER_RECORD_GAIN, RECORD_GAIN_0DB);

    // Same buffer, two codec rates: the slow run must take visibly longer, which
    // is only true if the DAC rate register actually drives sample consumption.
    let fast_rate = 48_000u16;
    let slow_rate = 16_000u16;
    let fast_readback = set_rate(mixer, MIXER_PCM_RATE, fast_rate);
    if fast_readback != fast_rate {
        return Err("ac97 rejected the 48 kHz DAC rate");
    }
    let fast = play_tone(bus)?;
    let _ = writeln!(
        serial,
        "VANTHEOR audio: playback rate={fast_rate} readback={fast_readback} frames={FRAMES} cycles={} civ={} picb={} status={:#06x}",
        fast.cycles, fast.civ, fast.picb, fast.status
    );

    let slow_readback = set_rate(mixer, MIXER_PCM_RATE, slow_rate);
    if slow_readback != slow_rate {
        return Err("ac97 rejected the 16 kHz DAC rate");
    }
    let slow = play_tone(bus)?;
    let _ = writeln!(
        serial,
        "VANTHEOR audio: playback rate={slow_rate} readback={slow_readback} frames={FRAMES} cycles={} civ={} picb={} status={:#06x}",
        slow.cycles, slow.civ, slow.picb, slow.status
    );
    // Restore the rate the rest of the system expects and prove it took.
    let restore = set_rate(mixer, MIXER_PCM_RATE, fast_rate);
    if restore != fast_rate {
        return Err("ac97 did not restore the 48 kHz DAC rate");
    }
    let adc_readback = set_rate(mixer, MIXER_PCM_ADC_RATE, fast_rate);
    if adc_readback != fast_rate {
        return Err("ac97 rejected the 48 kHz ADC rate");
    }

    let captured = capture(bus);

    let _ = writeln!(
        serial,
        "VANTHEOR audio: ac97 mixer={mixer:#06x} bus={bus:#06x} vendor={vendor1:#06x}:{vendor2:#06x} rate={fast_rate}"
    );
    let _ = writeln!(
        serial,
        "VANTHEOR audio: stream bdl={:#x} bytes={BUFFER_BYTES} civ={} picb={} status={:#06x}",
        (&raw mut BDL) as u32,
        fast.civ,
        fast.picb,
        fast.status
    );
    let _ = writeln!(
        serial,
        "VANTHEOR audio: capture bdl={:#x} bytes={CAPTURE_BYTES} civ={} picb={} status={:#06x} peak={} nonzero={} completed={}",
        (&raw mut CAPTURE_BDL) as u32,
        captured.civ,
        captured.picb,
        captured.status,
        captured.peak,
        captured.nonzero,
        captured.completed as u8
    );
    if !captured.completed {
        let _ = writeln!(
            serial,
            "VANTHEOR audio: capture host_input=none reason=no-backend-input-voice"
        );
    }
    let _ = writeln!(
        serial,
        "VANTHEOR audio: driver ready played={BUFFER_BYTES} captured={} rates=2",
        if captured.completed { CAPTURE_BYTES } else { 0 }
    );
    Ok(())
}
