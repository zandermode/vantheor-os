//! Minimal stacking window manager for the VANTHEOR desktop.
//!
//! The manager owns window geometry, z-order and focus. It has no knowledge of
//! pixels; the compositor renders whatever this state describes.

use core::fmt::Write;

use vantheor_serial::SerialPort;

use crate::sync::IrqLock;

pub const MAX_WINDOWS: usize = 7;
pub const PANEL_HEIGHT: i32 = 32;
pub const DOCK_HEIGHT: i32 = 64;
pub const TITLE_HEIGHT: i32 = 26;
/// Dock tiles: one per application kind, so every native application can be
/// started from the desktop instead of only from the terminal.
pub const DOCK_ICONS: usize = 7;
pub const DOCK_ICON_SIZE: i32 = 40;
/// macOS-style traffic lights centred in the title bar.
pub const CONTROL_RADIUS: i32 = 6;
pub const CONTROL_LEFT: i32 = 18;
pub const CONTROL_SPACING: i32 = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Close,
    Minimize,
    Maximize,
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Geometry {
    const fn empty() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }
    }

    /// Smallest rectangle covering both operands, used to fold the rectangles a
    /// drag or a resize invalidates into one.
    fn union(self, other: Geometry) -> Geometry {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Geometry {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }

    /// Grows the rectangle on every side, so the decorations the compositor
    /// draws outside a window frame are part of the damage as well.
    fn grow(self, margin: i32) -> Geometry {
        Geometry {
            x: self.x - margin,
            y: self.y - margin,
            width: self.width + margin * 2,
            height: self.height + margin * 2,
        }
    }
}

/// Widest decoration the compositor paints outside a window frame: the ambient
/// shadow reaches fourteen pixels past the bottom-right corner.
const SHADOW_MARGIN: i32 = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Terminal,
    Files,
    Monitor,
    Settings,
    Installer,
    Editor,
    Browser,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Kind::Terminal => "VANTHEOR TERMINAL",
            Kind::Files => "VANTHEOR FILES",
            Kind::Monitor => "VANTHEOR MONITOR",
            Kind::Settings => "VANTHEOR SETTINGS",
            Kind::Installer => "VANTHEOR INSTALLER",
            Kind::Editor => "VANTHEOR YAOYAN EDITOR",
            Kind::Browser => "VANTHEOR BROWSER",
        }
    }
}

/// Longest window title, in bytes. Titles are ASCII application names or the
/// first `TITLE_MAX` bytes of a document `<title>`.
pub const TITLE_MAX: usize = 48;

/// A window title: fixed storage, so a document can rename its window without
/// the kernel needing an allocator.
#[derive(Clone, Copy)]
pub struct Title {
    bytes: [u8; TITLE_MAX],
    len: u8,
}

impl Title {
    pub const fn new(text: &str) -> Self {
        let mut bytes = [0u8; TITLE_MAX];
        let source = text.as_bytes();
        let mut index = 0;
        while index < source.len() && index < TITLE_MAX {
            bytes[index] = source[index];
            index += 1;
        }
        let len = if source.len() > TITLE_MAX {
            TITLE_MAX as u8
        } else {
            source.len() as u8
        };
        Self { bytes, len }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    pub fn set(&mut self, text: &str) {
        *self = Title::new(text);
    }
}

#[derive(Clone, Copy)]
pub struct Window {
    pub id: u8,
    pub kind: Kind,
    pub title: Title,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub layer: u8,
    pub focused: bool,
}

impl Window {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

#[derive(Clone, Copy)]
pub struct DockRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Renames the window of `kind`, if it is open.
///
/// The browser uses this to follow the page's `<title>`; every other window
/// keeps its application name.
pub fn set_title(kind: Kind, text: &str) {
    let mut state = STATE.lock();
    for window in state.windows.iter_mut().flatten() {
        if window.kind == kind {
            window.title.set(text);
        }
    }
}

/// Pointer offset inside a title bar while the user drags that window.
#[derive(Clone, Copy)]
struct Drag {
    id: u8,
    offset_x: i32,
    offset_y: i32,
    /// Edge zone the pointer was in on the last move, applied on release.
    snap: Option<Snap>,
}

/// Where a released drag parks the window.
///
/// Real desktops treat the screen edges as tiling targets: pulling a title bar
/// to a side makes the window take that half, and to the top makes it fill the
/// work area. The zones are deliberately narrow so an ordinary reposition never
/// turns into a tile.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Snap {
    Left,
    Right,
    Max,
}

impl Snap {
    pub fn name(self) -> &'static str {
        match self {
            Snap::Left => "left",
            Snap::Right => "right",
            Snap::Max => "max",
        }
    }
}

/// Width of the edge band, in pixels from the screen border, that tiles a
/// dragged window when the button comes up.
pub const SNAP_MARGIN: i32 = 8;

/// Snap target for a pointer at `(x, y)`, or `None` when it is not on an edge.
fn snap_at(x: i32, y: i32, screen_width: i32, screen_height: i32) -> Option<Snap> {
    if y <= SNAP_MARGIN {
        return Some(Snap::Max);
    }
    if y >= screen_height - 1 - SNAP_MARGIN {
        return None;
    }
    if x <= SNAP_MARGIN {
        Some(Snap::Left)
    } else if x >= screen_width - 1 - SNAP_MARGIN {
        Some(Snap::Right)
    } else {
        None
    }
}

struct State {
    windows: [Option<Window>; MAX_WINDOWS],
    count: usize,
    top_layer: u8,
    screen_width: i32,
    screen_height: i32,
    drag: Option<Drag>,
    resize: Option<Resize>,
    /// Windows closed or minimised are still open applications, but the
    /// compositor and pointer hit testing skip them.
    visible: [bool; MAX_WINDOWS],
    maximized: [bool; MAX_WINDOWS],
    restore: [Geometry; MAX_WINDOWS],
}

#[derive(Clone, Copy)]
struct Resize {
    id: u8,
    left: bool,
    top: bool,
    right: bool,
    bottom: bool,
    start: Geometry,
    origin_x: i32,
    origin_y: i32,
}

/// Width of the band, in pixels inside the frame, where a press resizes instead
/// of dragging or clicking.
pub const RESIZE_MARGIN: i32 = 5;
/// Smallest window a resize may produce; below this the controls overlap.
pub const MIN_WIDTH: i32 = 240;
pub const MIN_HEIGHT: i32 = 160;

static STATE: IrqLock<State> = IrqLock::new(State {
    windows: [None; MAX_WINDOWS],
    count: 0,
    top_layer: 0,
    screen_width: 0,
    screen_height: 0,
    drag: None,
    resize: None,
    visible: [false; MAX_WINDOWS],
    maximized: [false; MAX_WINDOWS],
    restore: [Geometry::empty(); MAX_WINDOWS],
});

/// Rectangles the pointer batches invalidated since the last frame.
///
/// The compositor has no cursor layer and no vertical sync, so composing a full
/// frame for every mouse report makes the desktop tear. Recording exactly which
/// pixels a drag, a resize or a page scroll moved lets the session loop repaint
/// those pixels instead of the whole screen.
static DAMAGE: IrqLock<Option<Geometry>> = IrqLock::new(None);

/// Adds `area` to the pending damage, growing it by the window decorations.
fn add_window_damage(area: Geometry) {
    add_damage(area.grow(SHADOW_MARGIN));
}

/// Adds an already-exact rectangle to the pending damage.
pub fn add_damage(area: Geometry) {
    let mut damage = DAMAGE.lock();
    *damage = Some(match *damage {
        Some(current) => current.union(area),
        None => area,
    });
}

/// Damage of a whole window, used when its content changed without a geometry
/// change, such as a browser page scrolling under a held thumb.
pub fn damage_window(id: u8) {
    if let Some(window) = window(id) {
        add_window_damage(Geometry {
            x: window.x,
            y: window.y,
            width: window.width,
            height: window.height,
        });
    }
}

/// Hands the accumulated damage to the compositor and clears it, so a rectangle
/// is repainted once.
pub fn take_damage() -> Option<Geometry> {
    DAMAGE.lock().take()
}

pub fn init(screen_width: i32, screen_height: i32) -> usize {
    let mut state = STATE.lock();
    state.screen_width = screen_width;
    state.screen_height = screen_height;
    state.top_layer = 0;
    state.drag = None;
    state.resize = None;

    let terminal_width = (screen_width * 48 / 100).min(640);
    let terminal_height = (screen_height * 40 / 100).min(360);
    let terminal = Window {
        id: 0,
        kind: Kind::Terminal,
        title: Title::new(Kind::Terminal.title()),
        x: screen_width / 12,
        y: screen_height / 6,
        width: terminal_width,
        height: terminal_height,
        layer: 1,
        focused: true,
    };
    let files_width = (screen_width * 42 / 100).min(600);
    let files_height = (screen_height * 42 / 100).min(380);
    let files = Window {
        id: 1,
        kind: Kind::Files,
        title: Title::new(Kind::Files.title()),
        x: (screen_width * 46 / 100).max(terminal.x + 96),
        y: screen_height / 3,
        width: files_width,
        height: files_height,
        layer: 2,
        focused: false,
    };
    state.top_layer = 2;
    state.windows = [Some(terminal), Some(files), None, None, None, None, None];
    state.count = 2;
    state.visible = [true, true, false, false, false, false, false];
    state.maximized = [false; MAX_WINDOWS];
    state.restore[0] = Geometry {
        x: terminal.x,
        y: terminal.y,
        width: terminal.width,
        height: terminal.height,
    };
    state.restore[1] = Geometry {
        x: files.x,
        y: files.y,
        width: files.width,
        height: files.height,
    };
    2
}

fn visible(state: &State, id: u8) -> bool {
    state.visible.get(id as usize).copied().unwrap_or(false)
}

fn work_area(state: &State) -> Geometry {
    Geometry {
        x: 8,
        y: PANEL_HEIGHT + 8,
        width: (state.screen_width - 16).max(240),
        height: (state.screen_height - PANEL_HEIGHT - DOCK_HEIGHT - 24).max(160),
    }
}

/// Returns the centre of a title-bar control for a window snapshot.
pub fn control_center(window: &Window, control: Control) -> (i32, i32) {
    let index = match control {
        Control::Close => 0,
        Control::Minimize => 1,
        Control::Maximize => 2,
    };
    (
        window.x + CONTROL_LEFT + index * CONTROL_SPACING,
        window.y + TITLE_HEIGHT / 2,
    )
}

fn control_at(window: &Window, x: i32, y: i32) -> Option<Control> {
    for control in [Control::Close, Control::Minimize, Control::Maximize] {
        let (cx, cy) = control_center(window, control);
        let dx = x - cx;
        let dy = y - cy;
        if dx * dx + dy * dy <= (CONTROL_RADIUS + 1) * (CONTROL_RADIUS + 1) {
            return Some(control);
        }
    }
    None
}

/// Hit tests the traffic lights of the top-most visible window.
pub fn window_control_at(x: i32, y: i32) -> Option<(u8, Control)> {
    let state = STATE.lock();
    let window = state
        .windows
        .iter()
        .flatten()
        .filter(|window| visible(&state, window.id))
        .filter(|window| {
            x >= window.x
                && x < window.x + window.width
                && y >= window.y
                && y < window.y + TITLE_HEIGHT
        })
        .max_by_key(|window| window.layer)
        .copied()?;
    let control = control_at(&window, x, y)?;
    Some((window.id, control))
}

pub fn is_visible(id: u8) -> bool {
    let state = STATE.lock();
    visible(&state, id)
}

pub fn is_maximized(id: u8) -> bool {
    STATE
        .lock()
        .maximized
        .get(id as usize)
        .copied()
        .unwrap_or(false)
}

pub fn work_area_geometry() -> Option<Geometry> {
    let state = STATE.lock();
    if state.screen_width == 0 {
        None
    } else {
        Some(work_area(&state))
    }
}

/// Toggles between the saved floating geometry and the full work area.
pub fn toggle_maximize(id: u8) -> Result<bool, &'static str> {
    let mut state = STATE.lock();
    let slot = state
        .windows
        .iter()
        .position(|window| window.as_ref().map(|w| w.id) == Some(id))
        .ok_or("unknown window id")?;
    let area = work_area(&state);
    let was_maximized = state.maximized[slot];
    let saved = state.restore[slot];
    let screen_width = state.screen_width;
    let screen_height = state.screen_height;
    let now_maximized;
    let floating;
    {
        let window = state.windows[slot].as_mut().ok_or("unknown window id")?;
        if was_maximized {
            window.x = saved.x;
            window.y = saved.y;
            window.width = saved.width;
            window.height = saved.height;
            clamp_window(screen_width, screen_height, window);
            now_maximized = false;
            floating = None;
        } else {
            floating = Some(Geometry {
                x: window.x,
                y: window.y,
                width: window.width,
                height: window.height,
            });
            window.x = area.x;
            window.y = area.y;
            window.width = area.width;
            window.height = area.height;
            now_maximized = true;
        }
    }
    if let Some(floating) = floating {
        state.restore[slot] = floating;
    }
    state.maximized[slot] = now_maximized;
    Ok(now_maximized)
}

/// Hides a window and moves focus to the top-most remaining visible window.
pub fn hide(id: u8) -> Result<(), &'static str> {
    let mut state = STATE.lock();
    let slot = state
        .windows
        .iter()
        .position(|window| window.as_ref().map(|w| w.id) == Some(id))
        .ok_or("unknown window id")?;
    state.visible[slot] = false;
    if state.drag.map(|drag| drag.id) == Some(id) {
        state.drag = None;
    }
    let remaining = state
        .windows
        .iter()
        .flatten()
        .filter(|window| visible(&state, window.id))
        .max_by_key(|window| window.layer)
        .map(|window| window.id);
    for window in state.windows.iter_mut().flatten() {
        window.focused = Some(window.id) == remaining;
    }
    if let Some(id) = remaining {
        state.top_layer = state.top_layer.saturating_add(1).max(1);
        let layer = state.top_layer;
        for window in state.windows.iter_mut().flatten() {
            if window.id == id {
                window.layer = layer;
            }
        }
    }
    Ok(())
}

fn clamp_window(screen_width: i32, screen_height: i32, window: &mut Window) {
    let min_x = 8;
    let min_y = PANEL_HEIGHT + 8;
    let max_x = (screen_width - window.width - 8).max(min_x);
    let max_y = (screen_height - DOCK_HEIGHT - window.height - 8).max(min_y);
    window.x = window.x.clamp(min_x, max_x);
    window.y = window.y.clamp(min_y, max_y);
}

pub fn windows() -> [Option<Window>; MAX_WINDOWS] {
    STATE.lock().windows
}

pub fn count() -> usize {
    STATE.lock().count
}

pub fn screen() -> Option<(i32, i32)> {
    let state = STATE.lock();
    if state.screen_width == 0 {
        None
    } else {
        Some((state.screen_width, state.screen_height))
    }
}

pub fn window(id: u8) -> Option<Window> {
    STATE
        .lock()
        .windows
        .iter()
        .flatten()
        .find(|window| window.id == id)
        .copied()
}

pub fn find(kind: Kind) -> Option<Window> {
    STATE
        .lock()
        .windows
        .iter()
        .flatten()
        .find(|window| window.kind == kind)
        .copied()
}

pub fn focused_id() -> Option<u8> {
    let state = STATE.lock();
    state
        .windows
        .iter()
        .flatten()
        .find(|window| window.focused && visible(&state, window.id))
        .map(|window| window.id)
}

/// Kind of the focused window, for the Alt+Tab evidence line.
pub fn focused_kind() -> Option<Kind> {
    let state = STATE.lock();
    state
        .windows
        .iter()
        .flatten()
        .find(|window| window.focused && visible(&state, window.id))
        .map(|window| window.kind)
}

pub fn focus(id: u8) -> Result<u8, &'static str> {
    let mut state = STATE.lock();
    state.top_layer = state.top_layer.saturating_add(1).max(1);
    let layer = state.top_layer;
    let mut found = false;
    for slot in state.windows.iter_mut().flatten() {
        if slot.id == id {
            slot.focused = true;
            slot.layer = layer;
            found = true;
        } else {
            slot.focused = false;
        }
    }
    if found {
        Ok(layer)
    } else {
        Err("unknown window id")
    }
}

/// Focuses the next open window in ascending id order, wrapping past the last
/// one. This gives keyboard-only users a way to switch windows without a
/// pointer. Returns the newly focused id, or `None` when no window is open.
pub fn cycle_focus() -> Option<u8> {
    cycle_focus_by(1)
}

/// Same walk as [`cycle_focus`] but in descending order, used by Shift+Tab so
/// keyboard users can move backwards as well as forwards.
pub fn cycle_focus_back() -> Option<u8> {
    cycle_focus_by(-1)
}

fn cycle_focus_by(delta: i32) -> Option<u8> {
    let next = {
        let state = STATE.lock();
        let mut ids = [0u8; MAX_WINDOWS];
        let mut count = 0;
        for window in state.windows.iter().flatten() {
            if visible(&state, window.id) {
                ids[count] = window.id;
                count += 1;
            }
        }
        if count == 0 {
            return None;
        }
        for index in 1..count {
            let mut cursor = index;
            while cursor > 0 && ids[cursor - 1] > ids[cursor] {
                ids.swap(cursor - 1, cursor);
                cursor -= 1;
            }
        }
        let current = state
            .windows
            .iter()
            .flatten()
            .find(|window| window.focused && visible(&state, window.id))
            .map(|window| window.id);
        match current {
            Some(id) => {
                let position = ids[..count]
                    .iter()
                    .position(|candidate| *candidate == id)
                    .unwrap_or(0) as i32;
                let shifted = (position + delta).rem_euclid(count as i32);
                ids[shifted as usize]
            }
            None if delta < 0 => ids[count - 1],
            None => ids[0],
        }
    };
    // The state lock is released before re-entering `focus`, which takes it again.
    focus(next).ok()?;
    Some(next)
}

/// Opens a window of `kind`, reusing and focusing an existing instance.
pub fn open(kind: Kind) -> Result<u8, &'static str> {
    let existing = STATE
        .lock()
        .windows
        .iter()
        .flatten()
        .find(|window| window.kind == kind)
        .map(|window| window.id);
    if let Some(id) = existing {
        STATE.lock().visible[id as usize] = true;
        focus(id)?;
        return Ok(id);
    }

    let mut state = STATE.lock();
    let slot = state
        .windows
        .iter()
        .position(|window| window.is_none())
        .ok_or("no free window slot")?;
    let id = slot as u8;
    state.top_layer = state.top_layer.saturating_add(1).max(1);
    let layer = state.top_layer;
    for window in state.windows.iter_mut().flatten() {
        window.focused = false;
    }
    let width = (state.screen_width * 40 / 100).clamp(340, 520);
    let height = (state.screen_height * 32 / 100).clamp(210, 320);
    let mut window = Window {
        id,
        kind,
        title: Title::new(kind.title()),
        x: 72 + id as i32 * 30,
        y: 88 + id as i32 * 26,
        width,
        height,
        layer,
        focused: true,
    };
    clamp_window(state.screen_width, state.screen_height, &mut window);
    state.visible[slot] = true;
    state.maximized[slot] = false;
    state.restore[slot] = Geometry {
        x: window.x,
        y: window.y,
        width: window.width,
        height: window.height,
    };
    state.windows[slot] = Some(window);
    state.count += 1;
    Ok(id)
}

pub fn move_by(id: u8, dx: i32, dy: i32) -> Result<(i32, i32), &'static str> {
    let mut state = STATE.lock();
    let screen_width = state.screen_width;
    let screen_height = state.screen_height;
    let mut position = None;
    for slot in state.windows.iter_mut().flatten() {
        if slot.id == id {
            slot.x += dx;
            slot.y += dy;
            clamp_window(screen_width, screen_height, slot);
            position = Some((slot.x, slot.y));
        }
    }
    position.ok_or("unknown window id")
}

/// Starts dragging the top-most window whose title bar contains the pointer.
/// The press also raises and focuses that window, mirroring real desktops.
pub fn begin_drag(x: i32, y: i32) -> Option<u8> {
    let mut state = STATE.lock();
    let target = state
        .windows
        .iter()
        .flatten()
        .filter(|window| visible(&state, window.id))
        .filter(|window| {
            x >= window.x
                && x < window.x + window.width
                && y >= window.y
                && y < window.y + TITLE_HEIGHT
        })
        .max_by_key(|window| window.layer)
        .copied()?;
    state.top_layer = state.top_layer.saturating_add(1).max(1);
    let layer = state.top_layer;
    for slot in state.windows.iter_mut().flatten() {
        slot.focused = slot.id == target.id;
        if slot.id == target.id {
            slot.layer = layer;
        }
    }
    state.drag = Some(Drag {
        id: target.id,
        offset_x: x - target.x,
        offset_y: y - target.y,
        snap: None,
    });
    Some(target.id)
}

/// Moves the dragged window so its grabbed title-bar point follows the pointer.
/// Returns the window id and its clamped top-left corner.
pub fn drag_to(x: i32, y: i32) -> Option<(u8, i32, i32)> {
    let mut state = STATE.lock();
    let drag = state.drag?;
    let screen_width = state.screen_width;
    let screen_height = state.screen_height;
    let mut result = None;
    let mut moved: Option<Geometry> = None;
    for window in state.windows.iter_mut().flatten() {
        if window.id == drag.id {
            let before = Geometry {
                x: window.x,
                y: window.y,
                width: window.width,
                height: window.height,
            };
            window.x = x - drag.offset_x;
            window.y = y - drag.offset_y;
            clamp_window(screen_width, screen_height, window);
            let after = Geometry {
                x: window.x,
                y: window.y,
                width: window.width,
                height: window.height,
            };
            moved = Some(match moved {
                Some(area) => area.union(before).union(after),
                None => before.union(after),
            });
            result = Some((window.id, window.x, window.y));
        }
    }
    // Remember the edge zone of this move; the button release decides whether it
    // becomes a tile, so a drag that passes through an edge and leaves again
    // still ends up floating.
    if let Some(mut drag) = state.drag {
        drag.snap = snap_at(x, y, screen_width, screen_height);
        state.drag = Some(drag);
    }
    drop(state);
    if let Some(area) = moved {
        add_window_damage(area);
    }
    result
}

pub fn dragging() -> Option<u8> {
    STATE.lock().drag.map(|drag| drag.id)
}

/// Starts resizing the top-most floating window whose frame band holds the
/// pointer. A maximised window has no floating geometry to resize, so it is
/// skipped; restore it first if a resize is wanted.
pub fn begin_resize(x: i32, y: i32) -> Option<u8> {
    let mut state = STATE.lock();
    let mut chosen: Option<(Window, bool, bool, bool, bool)> = None;
    for slot in 0..state.windows.len() {
        let Some(window) = state.windows[slot] else {
            continue;
        };
        if !visible(&state, window.id) || state.maximized[slot] {
            continue;
        }
        let left = x >= window.x && x < window.x + RESIZE_MARGIN;
        let right = x < window.x + window.width && x >= window.x + window.width - RESIZE_MARGIN;
        let top = y >= window.y && y < window.y + RESIZE_MARGIN;
        let bottom = y < window.y + window.height
            && y >= window.y + window.height - RESIZE_MARGIN;
        if !(left || right || top || bottom) {
            continue;
        }
        if chosen.map(|(best, _, _, _, _)| window.layer > best.layer).unwrap_or(true) {
            chosen = Some((window, left, top, right, bottom));
        }
    }
    let (target, left, top, right, bottom) = chosen?;
    state.top_layer = state.top_layer.saturating_add(1).max(1);
    let layer = state.top_layer;
    for slot in state.windows.iter_mut().flatten() {
        slot.focused = slot.id == target.id;
        if slot.id == target.id {
            slot.layer = layer;
        }
    }
    state.resize = Some(Resize {
        id: target.id,
        left,
        top,
        right,
        bottom,
        start: Geometry {
            x: target.x,
            y: target.y,
            width: target.width,
            height: target.height,
        },
        origin_x: x,
        origin_y: y,
    });
    Some(target.id)
}

/// Resizes the grabbed window so the pressed edge follows the pointer, keeping
/// the opposite edge fixed and the size above the minimum.
pub fn resize_to(x: i32, y: i32) -> Option<(u8, i32, i32)> {
    let mut state = STATE.lock();
    let resize = state.resize?;
    let right_edge = resize.start.x + resize.start.width;
    let bottom_edge = resize.start.y + resize.start.height;
    let dx = x - resize.origin_x;
    let dy = y - resize.origin_y;
    let screen_width = state.screen_width;
    let screen_height = state.screen_height;
    let mut result = None;
    let mut moved: Option<Geometry> = None;
    for window in state.windows.iter_mut().flatten() {
        if window.id != resize.id {
            continue;
        }
        let before = Geometry {
            x: window.x,
            y: window.y,
            width: window.width,
            height: window.height,
        };
        let mut geometry = resize.start;
        if resize.left {
            geometry.x = (resize.start.x + dx)
                .min(right_edge - MIN_WIDTH)
                .max(0);
            geometry.width = right_edge - geometry.x;
        }
        if resize.right {
            geometry.width = (resize.start.width + dx).max(MIN_WIDTH);
        }
        if resize.top {
            geometry.y = (resize.start.y + dy)
                .min(bottom_edge - MIN_HEIGHT)
                .max(0);
            geometry.height = bottom_edge - geometry.y;
        }
        if resize.bottom {
            geometry.height = (resize.start.height + dy).max(MIN_HEIGHT);
        }
        window.x = geometry.x;
        window.y = geometry.y;
        window.width = geometry.width.max(MIN_WIDTH);
        window.height = geometry.height.max(MIN_HEIGHT);
        clamp_window(screen_width, screen_height, window);
        let after = Geometry {
            x: window.x,
            y: window.y,
            width: window.width,
            height: window.height,
        };
        moved = Some(match moved {
            Some(area) => area.union(before).union(after),
            None => before.union(after),
        });
        result = Some((window.id, window.width, window.height));
    }
    drop(state);
    if let Some(area) = moved {
        add_window_damage(area);
    }
    result
}

pub fn resizing() -> Option<u8> {
    STATE.lock().resize.map(|resize| resize.id)
}

pub fn end_resize() -> Option<u8> {
    let mut state = STATE.lock();
    state.resize.take().map(|resize| resize.id)
}

/// Ends the drag, applying the snap the pointer was last over.
///
/// A tiled window keeps the geometry it had while floating, so the traffic-light
/// controls (and [`toggle_maximize`]) still restore something sensible instead
/// of the half-screen rectangle the tile produced.
pub fn end_drag() -> Option<u8> {
    let mut state = STATE.lock();
    let drag = state.drag.take()?;
    let Some(snap) = drag.snap else {
        return Some(drag.id);
    };
    let area = work_area(&state);
    let target = match snap {
        Snap::Left => Geometry {
            x: area.x,
            y: area.y,
            width: area.width / 2,
            height: area.height,
        },
        Snap::Right => Geometry {
            x: area.x + area.width / 2,
            y: area.y,
            width: area.width - area.width / 2,
            height: area.height,
        },
        Snap::Max => area,
    };
    let slot = state
        .windows
        .iter()
        .position(|window| window.as_ref().map(|w| w.id) == Some(drag.id));
    let (screen_width, screen_height) = (state.screen_width, state.screen_height);
    let mut applied = None;
    if let Some(slot) = slot {
        if !state.maximized[slot] {
            if let Some(window) = state.windows[slot] {
                state.restore[slot] = Geometry {
                    x: window.x,
                    y: window.y,
                    width: window.width,
                    height: window.height,
                };
            }
        }
        // Tiled windows are flagged as maximised so one click on the green
        // control brings the floating rectangle back.
        state.maximized[slot] = true;
        if let Some(window) = state.windows[slot].as_mut() {
            window.x = target.x;
            window.y = target.y;
            window.width = target.width;
            window.height = target.height;
            clamp_window(screen_width, screen_height, window);
            applied = Some((window.x, window.y, window.width, window.height));
        }
    }
    drop(state);
    if let Some((x, y, width, height)) = applied {
        let _guard = crate::sync::SERIAL_LOCK.lock();
        let mut serial = unsafe { SerialPort::com1() };
        let _ = writeln!(
            serial,
            "VANTHEOR wm: snap window={} kind={} x={x} y={y} width={width} height={height}",
            drag.id,
            snap.name()
        );
    }
    Some(drag.id)
}

/// Focuses the top-most window containing the pointer, if any.
pub fn focus_at(x: i32, y: i32) -> Option<u8> {
    let mut state = STATE.lock();
    let target = state
        .windows
        .iter()
        .flatten()
        .filter(|window| visible(&state, window.id))
        .filter(|window| window.contains(x, y))
        .max_by_key(|window| window.layer)
        .map(|window| window.id)?;
    state.top_layer = state.top_layer.saturating_add(1).max(1);
    let layer = state.top_layer;
    for slot in state.windows.iter_mut().flatten() {
        slot.focused = slot.id == target;
        if slot.id == target {
            slot.layer = layer;
        }
    }
    Some(target)
}

/// Dock icon rectangles shared by the compositor and hit testing.
pub fn dock_rects() -> [DockRect; DOCK_ICONS] {
    let state = STATE.lock();
    dock_rects_for(state.screen_width, state.screen_height)
}

fn dock_rects_for(screen_width: i32, screen_height: i32) -> [DockRect; DOCK_ICONS] {
    // Eight pixels of air around each tile, which keeps six icons on the original
    // 344 px dock and widens it by one tile per extra application.
    let dock_width = (DOCK_ICONS as i32 * DOCK_ICON_SIZE + 56).min(screen_width - 80);
    let x = (screen_width - dock_width) / 2;
    let y = screen_height - DOCK_HEIGHT - 18;
    let gap = (dock_width - DOCK_ICONS as i32 * DOCK_ICON_SIZE) / (DOCK_ICONS as i32 + 1);
    let mut rects = [DockRect {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    }; DOCK_ICONS];
    for (index, rect) in rects.iter_mut().enumerate() {
        *rect = DockRect {
            x: x + gap + index as i32 * (DOCK_ICON_SIZE + gap),
            y: y + (DOCK_HEIGHT - DOCK_ICON_SIZE) / 2,
            width: DOCK_ICON_SIZE,
            height: DOCK_ICON_SIZE,
        };
    }
    rects
}

pub fn dock_icon_at(x: i32, y: i32) -> Option<usize> {
    dock_rects().iter().position(|rect| {
        x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
    })
}

/// Returns layer values ordered from bottom to top, proving the z-order.
pub fn z_order() -> ([u8; MAX_WINDOWS], usize) {
    let state = STATE.lock();
    let mut ordered = [(0u8, 0u8); MAX_WINDOWS];
    let mut count = 0;
    for window in state.windows.iter().flatten() {
        ordered[count] = (window.layer, window.id);
        count += 1;
    }
    for index in 1..count {
        let mut cursor = index;
        while cursor > 0 && ordered[cursor - 1].0 > ordered[cursor].0 {
            ordered.swap(cursor - 1, cursor);
            cursor -= 1;
        }
    }
    let mut ids = [0u8; MAX_WINDOWS];
    for (index, entry) in ordered[..count].iter().enumerate() {
        ids[index] = entry.1;
    }
    (ids, count)
}
