//! Software window compositor for Vantheor OS.
//!
//! This crate is the browser-side frame consumer on the OS: it reassembles
//! BGRA frame fragments from a [`vantheor_ipc::Ipc`] channel
//! ([`FrameReceiver`]) and composites them into a caller-owned scanout surface
//! ([`Compositor`]). It performs no allocation, so the kernel can back both the
//! frame storage and the scanout buffer with fixed pools.
//!
//! Status: the protocol, unified layer tree and compositor are implemented and
//! host-tested. `kernel/src/compose.rs` drives a ring-3 producer through a real
//! IPC channel into [`Compositor::compose_layers`] during boot self-test, with a
//! native window layer and the browser frame layer in one z-ordered scene.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod compositor;
pub mod protocol;

pub use compositor::{ComposeError, Compositor, Layer, LayerKind, MAX_WINDOWS, Placement};
pub use protocol::{
    CHUNK_HEADER_BYTES, CHUNK_PAYLOAD_BYTES, END_HEADER_BYTES, FNV_OFFSET, FrameMeta,
    FrameReceiver, MAX_FRAME_DIMENSION, ReceiveError, START_HEADER_BYTES, SendError, fnv1a,
    send_frame,
};
