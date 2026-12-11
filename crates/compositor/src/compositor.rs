//! Software window compositor writing BGRA pixels into a scanout surface.
//!
//! Frames received by [`crate::FrameReceiver`] are blitted over the scanout
//! surface at each window's placement, source-over with per-pixel alpha.
//! Everything is bounded and allocation-free: the surface and the frame
//! buffers are supplied by the caller.

/// Maximum number of simultaneously tracked windows.
pub const MAX_WINDOWS: usize = 8;

/// Where a window's frame is drawn, in scanout coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub window: u16,
    pub x: i32,
    pub y: i32,
}

/// Which producer contributed a layer to the unified scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerKind {
    /// A surface painted by a native OS window.
    Native,
    /// A frame produced by the browser process (ring 3 on the OS).
    Browser,
}

/// One entry in the unified layer tree: native windows and browser frames share
/// the same back-to-front list, so the desktop compositor no longer treats them
/// as separate paths.
pub struct Layer<'a> {
    pub kind: LayerKind,
    pub window: u16,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    /// Non-premultiplied BGRA pixels, `width × height × 4` bytes.
    pub pixels: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposeError {
    /// The scanout buffer is not exactly width × height × 4 bytes.
    SurfaceSizeMismatch,
    /// No free window slot is left.
    TooManyWindows,
    /// The frame buffer is not width × height × 4 bytes.
    FrameSizeMismatch,
}

impl core::fmt::Display for ComposeError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ComposeError::SurfaceSizeMismatch => write!(formatter, "scanout buffer size mismatch"),
            ComposeError::TooManyWindows => write!(formatter, "no free window slot"),
            ComposeError::FrameSizeMismatch => write!(formatter, "frame buffer size mismatch"),
        }
    }
}

/// Composes window frames into a caller-owned BGRA scanout buffer.
pub struct Compositor<'a> {
    surface: &'a mut [u8],
    width: u16,
    height: u16,
    windows: [Option<Placement>; MAX_WINDOWS],
}

impl<'a> Compositor<'a> {
    pub fn new(surface: &'a mut [u8], width: u16, height: u16) -> Result<Self, ComposeError> {
        let expected = usize::from(width) * usize::from(height) * 4;
        if surface.len() != expected {
            return Err(ComposeError::SurfaceSizeMismatch);
        }
        Ok(Self {
            surface,
            width,
            height,
            windows: [None; MAX_WINDOWS],
        })
    }

    /// Moves a window, registering it (at `0, 0`) when first seen.
    pub fn place(&mut self, window: u16, x: i32, y: i32) -> Result<(), ComposeError> {
        if let Some(placement) = self
            .windows
            .iter_mut()
            .flatten()
            .find(|placement| placement.window == window)
        {
            placement.x = x;
            placement.y = y;
            return Ok(());
        }
        let slot = self
            .windows
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(ComposeError::TooManyWindows)?;
        *slot = Some(Placement { window, x, y });
        Ok(())
    }

    pub fn placement(&self, window: u16) -> Option<Placement> {
        self.windows
            .iter()
            .flatten()
            .copied()
            .find(|placement| placement.window == window)
    }

    pub fn window_count(&self) -> usize {
        self.windows.iter().flatten().count()
    }

    /// Fills the whole surface with one BGRA colour.
    pub fn clear(&mut self, color: [u8; 4]) {
        for pixel in self.surface.chunks_exact_mut(4) {
            pixel.copy_from_slice(&color);
        }
    }

    /// Blits one received window frame, clipped to the scanout surface.
    pub fn present(
        &mut self,
        window: u16,
        frame_width: u16,
        frame_height: u16,
        frame: &[u8],
    ) -> Result<(), ComposeError> {
        if frame.len() != usize::from(frame_width) * usize::from(frame_height) * 4 {
            return Err(ComposeError::FrameSizeMismatch);
        }
        if self.placement(window).is_none() {
            self.place(window, 0, 0)?;
        }
        let placement = self.placement(window).expect("window was just registered");
        self.draw(placement.x, placement.y, frame_width, frame_height, frame);
        Ok(())
    }

    /// Composites a unified, back-to-front layer tree.
    ///
    /// Native window surfaces ([`LayerKind::Native`]) and browser frames
    /// ([`LayerKind::Browser`]) are blended in slice order, so later entries sit
    /// on top of earlier ones. Each layer is also registered as a placement so
    /// [`Self::placement`] tracks the scene.
    pub fn compose_layers(&mut self, layers: &[Layer<'_>]) -> Result<(), ComposeError> {
        for layer in layers {
            if layer.pixels.len() != usize::from(layer.width) * usize::from(layer.height) * 4 {
                return Err(ComposeError::FrameSizeMismatch);
            }
            self.place(layer.window, layer.x, layer.y)?;
            self.draw(layer.x, layer.y, layer.width, layer.height, layer.pixels);
        }
        Ok(())
    }

    /// Blends one source rectangle at `(x, y)`, clipped to the scanout surface.
    fn draw(&mut self, x: i32, y: i32, frame_width: u16, frame_height: u16, frame: &[u8]) {
        let dst_width = i32::from(self.width);
        let dst_height = i32::from(self.height);
        let src_width = i32::from(frame_width);
        let src_height = i32::from(frame_height);

        // Clip the source rectangle against the destination.
        let start_x = x.max(0);
        let start_y = y.max(0);
        let end_x = (x + src_width).min(dst_width);
        let end_y = (y + src_height).min(dst_height);
        if start_x >= end_x || start_y >= end_y {
            return;
        }
        for dst_y in start_y..end_y {
            let src_y = dst_y - y;
            for dst_x in start_x..end_x {
                let src_x = dst_x - x;
                let src_offset = ((src_y * src_width + src_x) * 4) as usize;
                let dst_offset = ((dst_y * dst_width + dst_x) * 4) as usize;
                blend_pixel(
                    &frame[src_offset..src_offset + 4],
                    &mut self.surface[dst_offset..dst_offset + 4],
                );
            }
        }
    }

    pub fn surface(&self) -> &[u8] {
        self.surface
    }

    /// BGRA pixel at `(x, y)`, or `None` outside the surface.
    pub fn pixel(&self, x: u16, y: u16) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = (usize::from(y) * usize::from(self.width) + usize::from(x)) * 4;
        Some([
            self.surface[offset],
            self.surface[offset + 1],
            self.surface[offset + 2],
            self.surface[offset + 3],
        ])
    }

    /// FNV-1a over the scanout buffer, for change detection in tests.
    pub fn checksum(&self) -> u32 {
        crate::protocol::fnv1a(crate::protocol::FNV_OFFSET, self.surface)
    }
}

/// Source-over blend of one non-premultiplied BGRA pixel.
fn blend_pixel(src: &[u8], dst: &mut [u8]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst.copy_from_slice(src);
        return;
    }
    let da = u32::from(dst[3]);
    let inverse = 255 - sa;
    let out_a = sa + da * inverse / 255;
    if out_a == 0 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let src_c = u32::from(src[channel]);
        let dst_c = u32::from(dst[channel]);
        let value = (src_c * sa + dst_c * da * inverse / 255) / out_a;
        dst[channel] = value.min(255) as u8;
    }
    dst[3] = out_a.min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{FrameReceiver, send_frame};
    use vantheor_ipc::Ipc;

    #[test]
    fn invalid_surface_size_is_rejected() {
        let mut surface = [0u8; 15];
        assert_eq!(
            Compositor::new(&mut surface, 2, 2).err(),
            Some(ComposeError::SurfaceSizeMismatch)
        );
    }

    #[test]
    fn opaque_frame_is_copied_at_the_window_origin() {
        let mut surface = [0u8; 4 * 4 * 4];
        let mut compositor = Compositor::new(&mut surface, 4, 4).unwrap();
        compositor.clear([0, 0, 0, 255]);
        compositor.place(3, 1, 2).unwrap();
        let frame = [
            10, 20, 30, 255, 40, 50, 60, 255, //
            70, 80, 90, 255, 100, 110, 120, 255,
        ];
        compositor.present(3, 2, 2, &frame).unwrap();
        assert_eq!(compositor.pixel(1, 2), Some([10, 20, 30, 255]));
        assert_eq!(compositor.pixel(2, 3), Some([100, 110, 120, 255]));
        assert_eq!(compositor.pixel(0, 0), Some([0, 0, 0, 255]));
    }

    #[test]
    fn negative_origins_are_clipped_not_wrapped() {
        let mut surface = [0u8; 4 * 2 * 4];
        let mut compositor = Compositor::new(&mut surface, 4, 2).unwrap();
        compositor.clear([1, 2, 3, 255]);
        compositor.place(9, -1, 0).unwrap();
        let frame = [
            9, 9, 9, 255, 8, 8, 8, 255, //
            7, 7, 7, 255, 6, 6, 6, 255,
        ];
        compositor.present(9, 2, 2, &frame).unwrap();
        // Source column 0 is off-screen; column 1 lands on x = 0.
        assert_eq!(compositor.pixel(0, 0), Some([8, 8, 8, 255]));
        assert_eq!(compositor.pixel(0, 1), Some([6, 6, 6, 255]));
        assert_eq!(compositor.pixel(3, 1), Some([1, 2, 3, 255]));
    }

    #[test]
    fn translucent_frames_blend_over_the_surface() {
        let mut surface = [0u8; 4];
        let mut compositor = Compositor::new(&mut surface, 1, 1).unwrap();
        compositor.clear([0, 0, 0, 255]);
        compositor.present(1, 1, 1, &[200, 100, 0, 128]).unwrap();
        let pixel = compositor.pixel(0, 0).unwrap();
        assert!(pixel[0] > 90 && pixel[0] < 110, "blended blue: {pixel:?}");
        assert!(pixel[1] > 40 && pixel[1] < 60, "blended green: {pixel:?}");
        assert_eq!(pixel[2], 0);
        assert_eq!(pixel[3], 255);
    }

    #[test]
    fn window_slots_are_bounded() {
        let mut surface = [0u8; 4];
        let mut compositor = Compositor::new(&mut surface, 1, 1).unwrap();
        for window in 0..MAX_WINDOWS as u16 {
            compositor.place(window, 0, 0).unwrap();
        }
        assert_eq!(compositor.window_count(), MAX_WINDOWS);
        assert_eq!(
            compositor.place(MAX_WINDOWS as u16, 0, 0),
            Err(ComposeError::TooManyWindows)
        );
        // Re-placing an existing window is still allowed when full.
        compositor.place(0, 5, 6).unwrap();
        assert_eq!(compositor.placement(0).unwrap().x, 5);
    }

    #[test]
    fn frames_travel_from_ipc_to_the_scanout_surface() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        let frame = [11u8, 22, 33, 255, 44, 55, 66, 255];
        send_frame(&mut ipc, channel, 5, 2, 1, &frame).unwrap();

        let mut storage = [0u8; 8];
        let mut receiver = FrameReceiver::new(&mut storage);
        let mut surface = [0u8; 4 * 2 * 4];
        let mut compositor = Compositor::new(&mut surface, 4, 2).unwrap();
        compositor.place(5, 1, 1).unwrap();

        let meta = receiver.poll(&mut ipc, channel).unwrap().unwrap();
        compositor
            .present(meta.window, meta.width, meta.height, receiver.payload())
            .unwrap();
        assert_eq!(compositor.pixel(1, 1), Some([11, 22, 33, 255]));
        assert_eq!(compositor.pixel(2, 1), Some([44, 55, 66, 255]));
    }

    #[test]
    fn unified_successor_layers_compose_native_below_browser() {
        let mut surface = [0u8; 4 * 3 * 4];
        let mut compositor = Compositor::new(&mut surface, 4, 3).unwrap();
        compositor.clear([0, 0, 0, 255]);
        // 2x2 native window surface: one distinct colour per pixel.
        let native = [
            10, 20, 30, 255, 11, 21, 31, 255, //
            12, 22, 32, 255, 13, 23, 33, 255,
        ];
        let browser = [200, 100, 50, 255];
        compositor
            .compose_layers(&[
                Layer {
                    kind: LayerKind::Native,
                    window: 1,
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 2,
                    pixels: &native,
                },
                Layer {
                    kind: LayerKind::Browser,
                    window: 2,
                    x: 1,
                    y: 1,
                    width: 1,
                    height: 1,
                    pixels: &browser,
                },
            ])
            .unwrap();

        // The browser layer wins where it overlaps the native window.
        assert_eq!(compositor.pixel(1, 1), Some(browser));
        // The native window remains visible elsewhere.
        assert_eq!(compositor.pixel(0, 0), Some([10, 20, 30, 255]));
        assert_eq!(compositor.pixel(0, 1), Some([12, 22, 32, 255]));
        assert_eq!(compositor.placement(2).unwrap().x, 1);
    }

    #[test]
    fn layer_order_controls_z_order() {
        let mut surface = [0u8; 4];
        let native = [1, 2, 3, 255];
        let browser = [4, 5, 6, 255];
        let mut compositor = Compositor::new(&mut surface, 1, 1).unwrap();
        compositor
            .compose_layers(&[
                Layer {
                    kind: LayerKind::Browser,
                    window: 2,
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    pixels: &browser,
                },
                Layer {
                    kind: LayerKind::Native,
                    window: 1,
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    pixels: &native,
                },
            ])
            .unwrap();
        // Later entries are composited on top.
        assert_eq!(compositor.pixel(0, 0), Some(native));
    }

    #[test]
    fn translucent_browser_layer_blends_over_native_window() {
        let mut surface = [0u8; 4];
        let native = [0, 0, 0, 255];
        let browser = [200, 100, 0, 128];
        let mut compositor = Compositor::new(&mut surface, 1, 1).unwrap();
        compositor
            .compose_layers(&[
                Layer {
                    kind: LayerKind::Native,
                    window: 1,
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    pixels: &native,
                },
                Layer {
                    kind: LayerKind::Browser,
                    window: 2,
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    pixels: &browser,
                },
            ])
            .unwrap();
        let pixel = compositor.pixel(0, 0).unwrap();
        assert!(pixel[0] > 90 && pixel[0] < 110, "blended blue: {pixel:?}");
        assert!(pixel[1] > 40 && pixel[1] < 60, "blended green: {pixel:?}");
        assert_eq!(pixel[3], 255);
    }

    #[test]
    fn malformed_layers_are_rejected() {
        let mut surface = [0u8; 4];
        let mut compositor = Compositor::new(&mut surface, 1, 1).unwrap();
        assert_eq!(
            compositor.compose_layers(&[Layer {
                kind: LayerKind::Browser,
                window: 1,
                x: 0,
                y: 0,
                width: 2,
                height: 2,
                pixels: &[0u8; 4],
            }]),
            Err(ComposeError::FrameSizeMismatch)
        );
    }
}
