//! Input service: i8042 controller, IRQ handlers and a fixed-size event queue.
//!
//! The controller is driven by real interrupts: IRQ1 delivers scan-code set 1
//! bytes and IRQ12 delivers the three-byte mouse packet. Both handlers only
//! enqueue events; the session loop drains the queue in thread context, so a
//! key press can never block inside an interrupt. The boot self-test still
//! replays a scripted sequence through the same queue so a headless VM without
//! a keyboard still proves the path end to end.

use core::{
    arch::asm,
    sync::atomic::{AtomicBool, Ordering},
};

use vantheor_serial::SerialPort;

use crate::sync::IrqLock;
use crate::wm;

const STATUS_PORT: u16 = 0x64;
const DATA_PORT: u16 = 0x60;
const OUTPUT_FULL: u8 = 1;
const INPUT_FULL: u8 = 2;
/// Status bit 5: the pending output byte came from the aux (mouse) port.
const AUX_DATA: u8 = 0x20;
const QUEUE_CAPACITY: usize = 16;
/// IRQ1 and IRQ12 vectors, matching the exception stubs in `exceptions.S`.
pub const KEYBOARD_VECTOR: u8 = 33;
pub const MOUSE_VECTOR: u8 = 44;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Pointer {
        x: i32,
        y: i32,
    },
    Button {
        pressed: bool,
    },
    /// A make code plus the Shift, Ctrl and Alt modifier state at the time it
    /// was pressed. The scripted session and the i8042 driver both carry
    /// modifiers explicitly so shortcuts such as Shift+Tab or Alt+Tab do not
    /// depend on hidden state.
    Key {
        scancode: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
    },
}

struct Queue {
    events: [Option<Event>; QUEUE_CAPACITY],
    head: usize,
    len: usize,
}

impl Queue {
    const fn new() -> Self {
        Self {
            events: [None; QUEUE_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, event: Event) -> bool {
        if self.len == QUEUE_CAPACITY {
            return false;
        }
        self.events[(self.head + self.len) % QUEUE_CAPACITY] = Some(event);
        self.len += 1;
        true
    }

    /// Queues `event`, freeing a slot by dropping the oldest pointer move when
    /// the queue is full.
    ///
    /// Motion arrives at report rate, so a superseded position is worth nothing,
    /// while a lost press or release leaves the window manager dragging a window
    /// after the button came up. Dropping the oldest move keeps the newest
    /// position and always delivers the event that changes state.
    fn push_keep_state(&mut self, event: Event) -> bool {
        if self.push(event) {
            return true;
        }
        let Some(offset) = (0..self.len).find(|offset| {
            matches!(
                self.events[(self.head + offset) % QUEUE_CAPACITY],
                Some(Event::Pointer { .. })
            )
        }) else {
            return false;
        };
        for step in offset..self.len - 1 {
            let from = (self.head + step + 1) % QUEUE_CAPACITY;
            let to = (self.head + step) % QUEUE_CAPACITY;
            self.events[to] = self.events[from];
        }
        self.len -= 1;
        self.push(event)
    }

    fn pop(&mut self) -> Option<Event> {
        if self.len == 0 {
            return None;
        }
        let event = self.events[self.head].take();
        self.head = (self.head + 1) % QUEUE_CAPACITY;
        self.len -= 1;
        event
    }

    /// Queues a pointer move, replacing an already queued move instead of
    /// appending behind it.
    ///
    /// Motion reports arrive at up to 200 Hz while the session loop may be busy
    /// repainting. Keeping only the newest move means the pointer can never be
    /// rewound to a stale position and then jumped forward again, which is what
    /// made fast clicks land at the wrong spot and the cursor appear to bounce.
    fn push_pointer(&mut self, event: Event) -> bool {
        if self.len > 0 {
            let last = (self.head + self.len - 1) % QUEUE_CAPACITY;
            if matches!(self.events[last], Some(Event::Pointer { .. })) {
                self.events[last] = Some(event);
                return true;
            }
        }
        if self.push(event) {
            return true;
        }
        self.push_keep_state(event)
    }

    /// Removes every queued move so a button transition is processed at the
    /// position that was current when the button changed, never at an older
    /// queued position. Keys keep their order.
    fn drop_pointers(&mut self) {
        let mut kept = [None; QUEUE_CAPACITY];
        let mut len = 0usize;
        for offset in 0..self.len {
            let event = self.events[(self.head + offset) % QUEUE_CAPACITY].take();
            if let Some(event) = event {
                if !matches!(event, Event::Pointer { .. }) {
                    kept[len] = Some(event);
                    len += 1;
                }
            }
        }
        self.events = kept;
        self.head = 0;
        self.len = len;
    }
}

static QUEUE: IrqLock<Queue> = IrqLock::new(Queue::new());
static POINTER: IrqLock<(i32, i32)> = IrqLock::new((0, 0));

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Port I/O is restricted to the legacy i8042 data/status ports.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: Port I/O is restricted to the legacy i8042 data/command ports.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}

fn drain_output() {
    for _ in 0..16 {
        // SAFETY: Reading the status port is always permitted in ring 0.
        let status = unsafe { inb(STATUS_PORT) };
        if status & OUTPUT_FULL == 0 {
            return;
        }
        // SAFETY: The output buffer is full, so this read cannot block.
        let _ = unsafe { inb(DATA_PORT) };
    }
}

fn status() -> u8 {
    // SAFETY: Reading the status port is always permitted in ring 0.
    unsafe { inb(STATUS_PORT) }
}

/// Probes the controller without resetting it, preserving firmware setup.
pub struct Controller {
    pub status: u8,
    pub online: bool,
}

pub fn init() -> Controller {
    drain_output();
    let status = status();
    // 0xff means no controller behind the legacy ports.
    Controller {
        status,
        online: status != 0xff,
    }
}

pub fn push(event: Event) -> bool {
    QUEUE.lock().push(event)
}

pub fn pop() -> Option<Event> {
    QUEUE.lock().pop()
}

pub fn move_pointer(x: i32, y: i32) {
    *POINTER.lock() = (x, y);
}

pub fn pointer() -> (i32, i32) {
    *POINTER.lock()
}

/// Number of events waiting for the session loop.
pub fn pending() -> usize {
    QUEUE.lock().len
}

static SHIFT: AtomicBool = AtomicBool::new(false);
static CTRL: AtomicBool = AtomicBool::new(false);
static ALT: AtomicBool = AtomicBool::new(false);
static EXTENDED: AtomicBool = AtomicBool::new(false);
static IRQ_ENABLED: AtomicBool = AtomicBool::new(false);
/// IRQ-level counters, so the boot log can prove the interrupts really fired.
static KEY_IRQS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static MOUSE_IRQS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DROPPED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn key_irqs() -> u64 {
    KEY_IRQS.load(Ordering::SeqCst)
}

pub fn mouse_irqs() -> u64 {
    MOUSE_IRQS.load(Ordering::SeqCst)
}

pub fn dropped_events() -> u64 {
    DROPPED.load(Ordering::SeqCst)
}

fn wait_input_clear() {
    for _ in 0..10_000 {
        if status() & INPUT_FULL == 0 {
            return;
        }
        core::hint::spin_loop();
    }
}

fn wait_output_full() {
    for _ in 0..10_000 {
        if status() & OUTPUT_FULL != 0 {
            return;
        }
        core::hint::spin_loop();
    }
}

fn command(byte: u8) {
    wait_input_clear();
    // SAFETY: The controller owns the command port and the buffer is drained.
    unsafe { outb(STATUS_PORT, byte) };
}

fn write_data(byte: u8) {
    wait_input_clear();
    // SAFETY: The controller owns the data port and the buffer is drained.
    unsafe { outb(DATA_PORT, byte) };
}

fn read_data() -> u8 {
    wait_output_full();
    // SAFETY: The output buffer holds a byte for us.
    unsafe { inb(DATA_PORT) }
}

/// Enables IRQ1 and IRQ12 and starts mouse reporting.
///
/// Returns the controller configuration byte the firmware left behind so the
/// caller can log the real hardware state.
pub fn enable_interrupts() -> Result<u8, &'static str> {
    drain_output();
    // Enable the auxiliary port, then turn both device interrupts on. Bit 6
    // keeps the controller translating set 2 into the set 1 codes the rest of
    // this module decodes.
    command(0xa8);
    command(0xae);
    command(0x20);
    let mut config = read_data();
    config |= 0x01;
    config |= 0x02;
    config |= 0x40;
    config &= !0x10;
    command(0x60);
    write_data(config);
    // An S3 resume resets the 8042 and its devices, which leaves keyboard
    // scanning off; ask the device to report keys again. The ACK lands in the
    // output buffer and is drained below with the rest.
    write_data(0xf4);
    drain_pending();
    // Mouse: 200 samples/s so a quick flick is not quantised into a handful of
    // reports, data reporting on. Only the value changes: each extra command pair
    // here risks a controller desynchronisation (the ACKs are drained later, not
    // per command), and that showed up as dropped network frames.
    command(0xd4);
    write_data(0xf3);
    command(0xd4);
    write_data(0xc8);
    command(0xd4);
    write_data(0xf4);
    drain_pending();
    IRQ_ENABLED.store(true, Ordering::SeqCst);
    Ok(config)
}

/// True once the controller was configured to raise IRQ1 and IRQ12.
pub fn irq_enabled() -> bool {
    IRQ_ENABLED.load(Ordering::SeqCst)
}

/// Drains bytes the firmware left in the controller before IRQs are unmasked,
/// so the first interrupt carries a fresh scan code.
fn drain_pending() -> usize {
    let mut count = 0usize;
    for _ in 0..32 {
        if status() & OUTPUT_FULL == 0 {
            break;
        }
        // SAFETY: The output buffer is full, so this read cannot block.
        let _ = unsafe { inb(DATA_PORT) };
        count += 1;
    }
    count
}

/// IRQ1: the controller has a byte to deliver.
///
/// The byte is dispatched by the status register's AUX bit instead of by the
/// interrupt line it arrived on. The two lines share one output buffer, so a
/// level-triggered IRQ1 can still be asserted while a mouse byte is pending;
/// reading it as a scan code would shift every later mouse packet by one byte
/// and is exactly how button presses used to be lost.
pub(crate) fn on_keyboard_irq() {
    drain_controller();
}

/// IRQ12: the aux port reported data.
pub(crate) fn on_mouse_irq() {
    drain_controller();
}

fn drain_controller() {
    for _ in 0..16 {
        let status = unsafe { inb(STATUS_PORT) };
        if status & OUTPUT_FULL == 0 {
            break;
        }
        // SAFETY: the status register says the output buffer is full, so this
        // read cannot block.
        let byte = unsafe { inb(DATA_PORT) };
        if status & AUX_DATA != 0 {
            MOUSE_IRQS.fetch_add(1, Ordering::SeqCst);
            mouse_byte(byte);
        } else {
            KEY_IRQS.fetch_add(1, Ordering::SeqCst);
            keyboard_byte(byte);
        }
    }
}

fn keyboard_byte(scancode: u8) {
    if scancode == 0xe0 {
        EXTENDED.store(true, Ordering::SeqCst);
        return;
    }
    let extended = EXTENDED.swap(false, Ordering::SeqCst);
    if scancode == 0xe1 {
        // Pause/Break sends a longer prefix; the bytes that follow are not keys.
        EXTENDED.store(true, Ordering::SeqCst);
        return;
    }
    let released = scancode & 0x80 != 0;
    let code = scancode & 0x7f;
    if !extended && (code == 0x2a || code == 0x36) {
        SHIFT.store(!released, Ordering::SeqCst);
        return;
    }
    // Ctrl is tracked the same way so a shortcut never arrives as a plain
    // letter: the left key is a normal make code, the right one is extended.
    if code == 0x1d {
        CTRL.store(!released, Ordering::SeqCst);
        return;
    }
    // Alt is the third modifier the window manager needs: Alt+Tab is the ring
    // shortcut, and it must not arrive as a plain Tab.
    if code == 0x38 {
        ALT.store(!released, Ordering::SeqCst);
        return;
    }
    // Arrow, Home/End, Delete and keypad-Enter arrive extended; every other
    // release is ignored so a held key repeats at the controller's rate.
    if released && !extended {
        return;
    }
    if released {
        return;
    }
    let shift = SHIFT.load(Ordering::SeqCst);
    let ctrl = CTRL.load(Ordering::SeqCst);
    let alt = ALT.load(Ordering::SeqCst);
    if !QUEUE.lock().push(Event::Key {
        scancode: code,
        shift,
        ctrl,
        alt,
    }) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy)]
struct MouseState {
    packet: [u8; 3],
    index: usize,
    buttons: u8,
}

static MOUSE: IrqLock<MouseState> = IrqLock::new(MouseState {
    packet: [0; 3],
    index: 0,
    buttons: 0,
});

/// Feeds one byte of the three-byte mouse packet.
fn mouse_byte(byte: u8) {
    let mut state = MOUSE.lock();
    if state.index == 0 && byte & 0x08 == 0 {
        // Out of sync: drop until a packet start arrives.
        return;
    }
    let index = state.index;
    state.packet[index] = byte;
    state.index = index + 1;
    if state.index < 3 {
        return;
    }
    state.index = 0;
    let [flags, dx, dy] = state.packet;
    let buttons = flags & 0x07;
    let changed = buttons != state.buttons;
    state.buttons = buttons;
    let dx = if flags & 0x10 != 0 {
        i32::from(dx) - 256
    } else {
        i32::from(dx)
    };
    let dy = if flags & 0x20 != 0 {
        i32::from(dy) - 256
    } else {
        i32::from(dy)
    };
    if dx == 0 && dy == 0 && !changed {
        return;
    }
    let (width, height) = wm::screen().unwrap_or((1024, 768));
    let (x, y) = *POINTER.lock();
    let x = (x + dx).clamp(0, width - 1);
    let y = (y - dy).clamp(0, height - 1);
    *POINTER.lock() = (x, y);
    let mut queue = QUEUE.lock();
    if changed {
        let left = buttons & 0x01 != 0;
        // Buttons are rare enough to log: the line is the evidence that the
        // packet survived the three-byte framing the controller delivers.
        {
            let _guard = crate::sync::SERIAL_LOCK.lock();
            let mut serial = unsafe { SerialPort::com1() };
            let _ = core::fmt::Write::write_fmt(
                &mut serial,
                format_args!(
                    "VANTHEOR input: button pressed={} pointer={},{} buttons={}\n",
                    left as u8, x, y, buttons
                ),
            );
        }
        // The transition decides whether a window is being dragged, so drop any
        // superseded move first, queue the button, then the current position.
        queue.drop_pointers();
        if !queue.push_keep_state(Event::Button { pressed: left }) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
        if !queue.push_pointer(Event::Pointer { x, y }) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
    } else if !queue.push_pointer(Event::Pointer { x, y }) {
        // A dropped move is harmless: the next report carries a newer position.
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

/// Maps a scan-code set 1 make code to its lowercase ASCII character.
pub fn scancode_char(scancode: u8) -> Option<u8> {
    Some(match scancode {
        0x02..=0x0b => b"1234567890"[(scancode - 0x02) as usize],
        0x0c => b'-',
        0x0d => b'=',
        0x10..=0x19 => b"qwertyuiop"[(scancode - 0x10) as usize],
        0x1a => b'[',
        0x1b => b']',
        0x1e..=0x26 => b"asdfghjkl"[(scancode - 0x1e) as usize],
        0x27 => b';',
        0x28 => b'\'',
        0x29 => b'`',
        0x2b => b'\\',
        0x2c..=0x32 => b"zxcvbnm"[(scancode - 0x2c) as usize],
        0x33 => b',',
        0x34 => b'.',
        0x35 => b'/',
        0x39 => b' ',
        _ => return None,
    })
}

/// Maps a scan-code set 1 make code to its shifted ASCII character.
pub fn scancode_shifted_char(scancode: u8) -> Option<u8> {
    Some(match scancode {
        0x02..=0x0b => b"!@#$%^&*()"[(scancode - 0x02) as usize],
        0x0c => b'_',
        0x0d => b'+',
        0x10..=0x19 => b"QWERTYUIOP"[(scancode - 0x10) as usize],
        0x1a => b'{',
        0x1b => b'}',
        0x1e..=0x26 => b"ASDFGHJKL"[(scancode - 0x1e) as usize],
        0x27 => b':',
        0x28 => b'"',
        0x29 => b'~',
        0x2b => b'|',
        0x2c..=0x32 => b"ZXCVBNM"[(scancode - 0x2c) as usize],
        0x33 => b'<',
        0x34 => b'>',
        0x35 => b'?',
        0x39 => b' ',
        _ => return None,
    })
}

/// Resolves a make code to a byte using the live Shift state.
pub fn char_for(scancode: u8, shift: bool) -> Option<u8> {
    if shift {
        scancode_shifted_char(scancode)
    } else {
        scancode_char(scancode)
    }
}

/// Reverse lookup used by the scripted session to type command text.
pub fn ascii_scancode(byte: u8) -> Option<u8> {
    let lower = byte.to_ascii_lowercase();
    (0x02u8..=0x39).find(|code| scancode_char(*code) == Some(lower))
}

/// Reverse lookup that also reports whether Shift must be held, so scripted
/// text can contain quotes, parentheses and comparison operators.
pub fn ascii_key(byte: u8) -> Option<(u8, bool)> {
    if byte.is_ascii_uppercase() {
        return (0x02u8..=0x39)
            .find(|code| scancode_shifted_char(*code) == Some(byte))
            .map(|code| (code, true));
    }
    if let Some(code) = ascii_scancode(byte) {
        return Some((code, false));
    }
    (0x02u8..=0x39)
        .find(|code| scancode_shifted_char(*code) == Some(byte))
        .map(|code| (code, true))
}

/// Scripted pointer path that exercises hit testing and focus changes.
pub struct Demo {
    pub processed: usize,
    pub focus: Option<u8>,
    pub pointer: (i32, i32),
}

pub fn demo(width: i32, height: i32) -> Result<Demo, &'static str> {
    let files = wm::windows()
        .into_iter()
        .flatten()
        .find(|window| window.kind == wm::Kind::Files)
        .ok_or("files window missing")?;
    let target = (files.x + files.width / 2, files.y + wm::TITLE_HEIGHT / 2);
    let mut processed = 0;
    for event in [
        Event::Pointer {
            x: target.0,
            y: target.1,
        },
        Event::Button { pressed: true },
        Event::Button { pressed: false },
        Event::Key {
            scancode: 0x31,
            shift: false,
            ctrl: false,
            alt: false,
        },
    ] {
        if !push(event) {
            return Err("input queue overflow during demo");
        }
    }

    let mut focus = wm::focused_id();
    let mut pointer = (0, 0);
    loop {
        let event = QUEUE.lock().pop();
        let Some(event) = event else { break };
        processed += 1;
        match event {
            Event::Pointer { x, y } => {
                pointer = (x.clamp(0, width - 1), y.clamp(0, height - 1));
            }
            Event::Button { pressed: true } => {
                focus = wm::focus_at(pointer.0, pointer.1).or(focus);
            }
            Event::Button { pressed: false } | Event::Key { .. } => {} // Modifier state is carried in the event itself, so nothing to do.
        }
    }
    *POINTER.lock() = pointer;
    Ok(Demo {
        processed,
        focus,
        pointer,
    })
}

pub fn wait_for_writable() -> bool {
    for _ in 0..100_000 {
        if status() & INPUT_FULL == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

#[allow(dead_code)]
pub fn send_command(command: u8) -> bool {
    if !wait_for_writable() {
        return false;
    }
    // SAFETY: The input buffer drained, so this command byte is accepted.
    unsafe { outb(STATUS_PORT, command) };
    true
}
