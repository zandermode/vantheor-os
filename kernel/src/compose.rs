//! Kernel startup integration for the Vantheor compositor crate.
//!
//! A ring-3 demo program paints an 8x8 browser tile and delivers it through
//! `SYS_PRESENT_FRAME`; the kernel forwards those bytes through a real IPC
//! channel, the compositor crate reassembles and composites them, and the
//! result is blitted to the scanout buffer and read back pixel by pixel. The
//! desktop scene is repainted afterwards so the self-test leaves no stray
//! pixels.
//!
//! This exercises the actual `vantheor-compositor` code on the kernel startup
//! path. The frame producer now runs in ring 3, but it is still a demo image;
//! the full browser engine is not yet an OS user-space process.

use alloc::{vec, vec::Vec};
use core::fmt::Write;

use vantheor_compositor::{Compositor, FrameReceiver, Layer, LayerKind, send_frame};
use vantheor_serial::SerialPort;

use crate::{gfx, ipc, user};

/// Window id the browser tile is addressed to.
const BROWSER_WINDOW: u16 = 0x4242;
/// Window id of the native layer drawn beneath the browser frame.
const NATIVE_WINDOW: u16 = 0x4e01;
/// Tile edge in pixels; 8 × 8 is 256 bytes, seven IPC messages including the
/// start and end fragments, so it fits the channel queue in one send.
const TILE_WIDTH: u16 = 8;
const TILE_HEIGHT: u16 = 8;
/// Transparent margin around the tile inside the composed surface.
const BORDER: i32 = 2;

/// Converts one non-premultiplied BGRA pixel into the display's RGB packing.
fn rgb(bgra: [u8; 4]) -> u32 {
    (u32::from(bgra[2]) << 16) | (u32::from(bgra[1]) << 8) | u32::from(bgra[0])
}

/// A tiny browser window: blue title bar with red/green controls over a page.
fn tile_pixel(x: u16, y: u16) -> [u8; 4] {
    if y < 2 {
        match x {
            1 => [0x40, 0x40, 0xd0, 0xff],
            2 => [0x40, 0xc0, 0x40, 0xff],
            _ => [0x60, 0x2c, 0x18, 0xff],
        }
    } else if y == 2 {
        [0xd0, 0xdd, 0xf5, 0xff]
    } else {
        [0xff, 0xff, 0xff, 0xff]
    }
}

/// Runs the compositor integration and verifies both the composed surface and
/// the scanout read-back. `expected_frame` is the desktop checksum measured
/// just before this call, used to prove the scene was restored.
pub fn verify(serial: &mut SerialPort, expected_frame: u64) -> Result<(), &'static str> {
    let mut model = Vec::with_capacity(usize::from(TILE_WIDTH) * usize::from(TILE_HEIGHT) * 4);
    for y in 0..TILE_HEIGHT {
        for x in 0..TILE_WIDTH {
            model.extend_from_slice(&tile_pixel(x, y));
        }
    }

    // The frame must have been delivered by the ring-3 producer, and it must
    // match the expected tile exactly; the kernel no longer fabricates it.
    let bgra = user::browser_frame().ok_or("no browser frame was produced in ring 3")?;
    if bgra.len() != model.len() {
        return Err("ring-3 browser frame has the wrong size");
    }
    if bgra != model.as_slice() {
        return Err("ring-3 browser frame does not match the tile model");
    }

    let channel = ipc::create_channel()?;
    ipc::with_channel(|bus| {
        send_frame(bus, channel, BROWSER_WINDOW, TILE_WIDTH, TILE_HEIGHT, bgra)
    })
    .map_err(|_| "compositor could not queue the browser frame")?;

    let mut storage = vec![0u8; bgra.len()];
    let mut receiver = FrameReceiver::new(&mut storage);
    let meta = ipc::with_channel(|bus| receiver.poll(bus, channel))
        .map_err(|_| "compositor rejected the frame stream")?
        .ok_or("compositor did not complete the browser frame")?;
    if meta.width != TILE_WIDTH || meta.height != TILE_HEIGHT {
        return Err("compositor reported unexpected frame dimensions");
    }

    let surface_width = TILE_WIDTH + 4;
    let surface_height = TILE_HEIGHT + 4;
    let mut surface = vec![0u8; usize::from(surface_width) * usize::from(surface_height) * 4];
    let mut compositor = Compositor::new(&mut surface, surface_width, surface_height)
        .map_err(|_| "compositor rejected the output surface")?;
    compositor.clear([0x10, 0x10, 0x10, 0xff]);

    // Unified layer tree: a native window surface and the ring-3 browser frame
    // are composited in one back-to-front pass instead of separate paths.
    let native_color = [0x38, 0x40, 0x48, 0xff];
    let mut native = vec![0u8; usize::from(surface_width) * usize::from(surface_height) * 4];
    for pixel in native.chunks_exact_mut(4) {
        pixel.copy_from_slice(&native_color);
    }
    compositor
        .compose_layers(&[
            Layer {
                kind: LayerKind::Native,
                window: NATIVE_WINDOW,
                x: 0,
                y: 0,
                width: surface_width,
                height: surface_height,
                pixels: &native,
            },
            Layer {
                kind: LayerKind::Browser,
                window: BROWSER_WINDOW,
                x: BORDER,
                y: BORDER,
                width: meta.width,
                height: meta.height,
                pixels: receiver.payload(),
            },
        ])
        .map_err(|_| "compositor rejected the unified layer tree")?;

    // The tile is opaque, so every placed pixel must match the source exactly.
    for y in 0..TILE_HEIGHT {
        for x in 0..TILE_WIDTH {
            let offset = (usize::from(y) * usize::from(TILE_WIDTH) + usize::from(x)) * 4;
            let expected = [
                bgra[offset],
                bgra[offset + 1],
                bgra[offset + 2],
                bgra[offset + 3],
            ];
            let actual = compositor
                .pixel(x + BORDER as u16, y + BORDER as u16)
                .ok_or("compositor output surface is smaller than expected")?;
            if actual != expected {
                return Err("compositor wrote an unexpected pixel");
            }
        }
    }

    // The native layer must stay visible outside the browser frame, and the
    // browser frame must be composited above it.
    if compositor.pixel(0, 0) != Some(native_color) {
        return Err("native window layer was not composited");
    }
    if compositor.pixel(BORDER as u16, BORDER as u16) == Some(native_color) {
        return Err("browser layer did not cover the native window layer");
    }

    gfx::blit_bgra(0, 0, surface_width, surface_height, compositor.surface())?;

    let mut verified = 0usize;
    for y in 0..TILE_HEIGHT {
        for x in 0..TILE_WIDTH {
            let offset = (usize::from(y) * usize::from(TILE_WIDTH) + usize::from(x)) * 4;
            let color = [
                bgra[offset],
                bgra[offset + 1],
                bgra[offset + 2],
                bgra[offset + 3],
            ];
            let expected = gfx::pack_rgb(rgb(color)).ok_or("framebuffer not initialised")?;
            let actual = gfx::pixel(i32::from(x) + BORDER, i32::from(y) + BORDER)
                .ok_or("framebuffer read failed")?;
            if actual != expected {
                return Err("scanout pixel does not match the composited frame");
            }
            verified += 1;
        }
    }

    // Repaint the desktop so the startup self-test leaves no stray pixels.
    gfx::render()?;
    if gfx::verify()?.checksum != expected_frame {
        return Err("compositor self-test did not restore the desktop scene");
    }

    let _ = writeln!(
        serial,
        "VANTHEOR compose: window={:#06x} size={}x{} checksum={:#010x} pixels={} verified",
        meta.window, meta.width, meta.height, meta.checksum, verified
    );
    Ok(())
}
