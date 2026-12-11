//! Fragmented frame transport over [`vantheor_ipc`] channels.
//!
//! The browser process produces BGRA frames; a single IPC message is only 64
//! bytes, so one frame arrives as a start message, any number of chunk
//! messages, and an end message. The start header reuses the `VHR1` response
//! framing from the renderer protocol (`magic | status | width | height | len`)
//! and appends the target window id. All integers are little-endian.
//!
//! Start: `VHR1` | status(1, 0 = frame) | width(4) | height(4) | len(4) | window(2)
//! Chunk: `VHC1` | offset(4) | len(1) | payload(len)
//! End:   `VHE1` | window(2) | checksum(4)
//!
//! Chunks must arrive in order; the channel is FIFO, and the receiver rejects
//! gaps instead of trying to reorder.

use vantheor_ipc::{Ipc, MAX_MESSAGE_BYTES};

pub const START_MAGIC: [u8; 4] = *b"VHR1";
pub const CHUNK_MAGIC: [u8; 4] = *b"VHC1";
pub const END_MAGIC: [u8; 4] = *b"VHE1";
pub const STATUS_FRAME: u8 = 0;

pub const START_HEADER_BYTES: usize = 19;
pub const CHUNK_HEADER_BYTES: usize = 9;
pub const END_HEADER_BYTES: usize = 10;
pub const CHUNK_PAYLOAD_BYTES: usize = MAX_MESSAGE_BYTES - CHUNK_HEADER_BYTES;

/// Largest frame edge accepted, matching the browser renderer.
pub const MAX_FRAME_DIMENSION: u32 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveError {
    /// A message did not match the framing.
    Malformed,
    /// The announced frame does not fit the caller-provided buffer.
    FrameTooLarge,
    /// A chunk skipped bytes or overlapped a previous chunk.
    OutOfOrder,
    /// The end checksum did not match the assembled payload.
    ChecksumMismatch,
    /// A fragment arrived before its frame started.
    NoFrameInProgress,
    /// A new frame started before the previous one was consumed.
    FramePending,
    /// The IPC channel rejected the receive.
    Ipc(vantheor_ipc::Error),
}

impl core::fmt::Display for ReceiveError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ReceiveError::Malformed => write!(formatter, "malformed frame fragment"),
            ReceiveError::FrameTooLarge => write!(formatter, "frame exceeds the receive buffer"),
            ReceiveError::OutOfOrder => write!(formatter, "out-of-order frame chunk"),
            ReceiveError::ChecksumMismatch => write!(formatter, "frame checksum mismatch"),
            ReceiveError::NoFrameInProgress => write!(formatter, "chunk without a frame header"),
            ReceiveError::FramePending => write!(formatter, "previous frame was not consumed"),
            ReceiveError::Ipc(error) => write!(formatter, "ipc receive failed: {error:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Frame bytes do not match width × height × 4.
    BadLength,
    /// Dimensions are zero or exceed [`MAX_FRAME_DIMENSION`].
    BadDimensions,
    /// The IPC channel rejected the message.
    Ipc(vantheor_ipc::Error),
}

impl core::fmt::Display for SendError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SendError::BadLength => write!(formatter, "frame length does not match dimensions"),
            SendError::BadDimensions => write!(formatter, "frame dimensions are out of range"),
            SendError::Ipc(error) => write!(formatter, "ipc send failed: {error:?}"),
        }
    }
}

/// One fully received frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameMeta {
    pub window: u16,
    pub width: u16,
    pub height: u16,
    /// Payload bytes (width × height × 4).
    pub len: usize,
    pub checksum: u32,
}

#[derive(Clone, Copy)]
enum State {
    Idle,
    Receiving {
        meta: FrameMeta,
        cursor: usize,
        checksum: u32,
    },
}

/// Reassembles frames from an IPC channel into a caller-owned buffer.
///
/// The buffer bounds the largest accepted frame; there is no hidden
/// allocation, so the kernel can place it in a fixed frame pool.
pub struct FrameReceiver<'a> {
    storage: &'a mut [u8],
    state: State,
    completed: Option<FrameMeta>,
    /// Length of the most recently completed frame, kept after [`poll`] hands
    /// the metadata to the caller so [`payload`] stays readable.
    frame_len: usize,
}

impl<'a> FrameReceiver<'a> {
    pub fn new(storage: &'a mut [u8]) -> Self {
        Self {
            storage,
            state: State::Idle,
            completed: None,
            frame_len: 0,
        }
    }

    /// True while a frame has started but not ended.
    pub fn is_receiving(&self) -> bool {
        matches!(self.state, State::Receiving { .. })
    }

    /// Bytes of the last completed frame.
    pub fn payload(&self) -> &[u8] {
        &self.storage[..self.frame_len]
    }

    /// Drains the channel until a frame completes or the queue is empty.
    pub fn poll(
        &mut self,
        ipc: &mut Ipc,
        channel: usize,
    ) -> Result<Option<FrameMeta>, ReceiveError> {
        if let Some(meta) = self.completed.take() {
            return Ok(Some(meta));
        }
        let mut scratch = [0u8; MAX_MESSAGE_BYTES];
        loop {
            let len = match ipc.try_receive(channel, &mut scratch) {
                Ok(len) => len,
                Err(vantheor_ipc::Error::QueueEmpty) => return Ok(None),
                Err(error) => return Err(ReceiveError::Ipc(error)),
            };
            self.push(&scratch[..len])?;
            if let Some(meta) = self.completed.take() {
                return Ok(Some(meta));
            }
        }
    }

    /// Feeds one fragment. Sequence violations reset the receiver.
    pub fn push(&mut self, message: &[u8]) -> Result<(), ReceiveError> {
        if message.len() < 4 {
            return self.fail(ReceiveError::Malformed);
        }
        if self.completed.is_some() {
            return self.fail(ReceiveError::FramePending);
        }
        match &message[..4] {
            magic if magic == START_MAGIC => self.start(message),
            magic if magic == CHUNK_MAGIC => self.chunk(message),
            magic if magic == END_MAGIC => self.end(message),
            _ => self.fail(ReceiveError::Malformed),
        }
    }

    fn start(&mut self, message: &[u8]) -> Result<(), ReceiveError> {
        if message.len() != START_HEADER_BYTES || !matches!(self.state, State::Idle) {
            return self.fail(ReceiveError::Malformed);
        }
        if message[4] != STATUS_FRAME {
            return self.fail(ReceiveError::Malformed);
        }
        let width = u32::from_le_bytes([message[5], message[6], message[7], message[8]]);
        let height = u32::from_le_bytes([message[9], message[10], message[11], message[12]]);
        let announced =
            u32::from_le_bytes([message[13], message[14], message[15], message[16]]) as usize;
        let window = u16::from_le_bytes([message[17], message[18]]);
        if width == 0 || height == 0 || width > MAX_FRAME_DIMENSION || height > MAX_FRAME_DIMENSION
        {
            return self.fail(ReceiveError::Malformed);
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(ReceiveError::Malformed)?;
        if expected != announced {
            return self.fail(ReceiveError::Malformed);
        }
        if announced > self.storage.len() {
            return self.fail(ReceiveError::FrameTooLarge);
        }
        self.frame_len = 0;
        self.state = State::Receiving {
            meta: FrameMeta {
                window,
                width: width as u16,
                height: height as u16,
                len: announced,
                checksum: 0,
            },
            cursor: 0,
            checksum: FNV_OFFSET,
        };
        Ok(())
    }

    fn chunk(&mut self, message: &[u8]) -> Result<(), ReceiveError> {
        let State::Receiving {
            meta,
            cursor,
            checksum,
        } = self.state
        else {
            return self.fail(ReceiveError::NoFrameInProgress);
        };
        if message.len() < CHUNK_HEADER_BYTES {
            return self.fail(ReceiveError::Malformed);
        }
        let offset = u32::from_le_bytes([message[4], message[5], message[6], message[7]]) as usize;
        let len = message[8] as usize;
        if message.len() != CHUNK_HEADER_BYTES + len {
            return self.fail(ReceiveError::Malformed);
        }
        if offset != cursor {
            return self.fail(ReceiveError::OutOfOrder);
        }
        let end = offset + len;
        if end > meta.len {
            return self.fail(ReceiveError::Malformed);
        }
        self.storage[offset..end].copy_from_slice(&message[CHUNK_HEADER_BYTES..]);
        let checksum = fnv1a(checksum, &message[CHUNK_HEADER_BYTES..]);
        self.state = State::Receiving {
            meta,
            cursor: end,
            checksum,
        };
        Ok(())
    }

    fn end(&mut self, message: &[u8]) -> Result<(), ReceiveError> {
        let State::Receiving {
            mut meta,
            cursor,
            checksum,
        } = self.state
        else {
            return self.fail(ReceiveError::NoFrameInProgress);
        };
        self.state = State::Idle;
        if message.len() != END_HEADER_BYTES {
            return self.fail(ReceiveError::Malformed);
        }
        let window = u16::from_le_bytes([message[4], message[5]]);
        let announced = u32::from_le_bytes([message[6], message[7], message[8], message[9]]);
        if window != meta.window || cursor != meta.len {
            return self.fail(ReceiveError::Malformed);
        }
        if announced != checksum {
            return self.fail(ReceiveError::ChecksumMismatch);
        }
        meta.checksum = checksum;
        self.frame_len = meta.len;
        self.completed = Some(meta);
        Ok(())
    }

    fn fail<T>(&mut self, error: ReceiveError) -> Result<T, ReceiveError> {
        self.state = State::Idle;
        Err(error)
    }
}

/// Sends one BGRA frame as start, chunks and end messages.
pub fn send_frame(
    ipc: &mut Ipc,
    channel: usize,
    window: u16,
    width: u16,
    height: u16,
    bgra: &[u8],
) -> Result<(), SendError> {
    if width == 0 || height == 0 {
        return Err(SendError::BadDimensions);
    }
    let expected = usize::from(width) * usize::from(height) * 4;
    if bgra.len() != expected {
        return Err(SendError::BadLength);
    }
    let mut message = [0u8; MAX_MESSAGE_BYTES];

    message[..4].copy_from_slice(&START_MAGIC);
    message[4] = STATUS_FRAME;
    message[5..9].copy_from_slice(&u32::from(width).to_le_bytes());
    message[9..13].copy_from_slice(&u32::from(height).to_le_bytes());
    message[13..17].copy_from_slice(&(bgra.len() as u32).to_le_bytes());
    message[17..19].copy_from_slice(&window.to_le_bytes());
    ipc.send(channel, &message[..START_HEADER_BYTES])
        .map_err(SendError::Ipc)?;

    let mut offset = 0usize;
    let mut checksum = FNV_OFFSET;
    while offset < bgra.len() {
        let len = (bgra.len() - offset).min(CHUNK_PAYLOAD_BYTES);
        message[..4].copy_from_slice(&CHUNK_MAGIC);
        message[4..8].copy_from_slice(&(offset as u32).to_le_bytes());
        message[8] = len as u8;
        message[CHUNK_HEADER_BYTES..CHUNK_HEADER_BYTES + len]
            .copy_from_slice(&bgra[offset..offset + len]);
        checksum = fnv1a(checksum, &bgra[offset..offset + len]);
        ipc.send(channel, &message[..CHUNK_HEADER_BYTES + len])
            .map_err(SendError::Ipc)?;
        offset += len;
    }

    message[..4].copy_from_slice(&END_MAGIC);
    message[4..6].copy_from_slice(&window.to_le_bytes());
    message[6..10].copy_from_slice(&checksum.to_le_bytes());
    ipc.send(channel, &message[..END_HEADER_BYTES])
        .map_err(SendError::Ipc)?;
    Ok(())
}

pub const FNV_OFFSET: u32 = 0x811c_9dc5;

/// FNV-1a over `bytes`, continuing from `seed`.
pub fn fnv1a(seed: u32, bytes: &[u8]) -> u32 {
    let mut hash = seed;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u16 = 4;
    const HEIGHT: u16 = 3;

    fn frame_bytes() -> [u8; WIDTH as usize * HEIGHT as usize * 4] {
        let mut bytes = [0u8; WIDTH as usize * HEIGHT as usize * 4];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        bytes
    }

    #[test]
    fn fragments_round_trip_through_ipc() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        let frame = frame_bytes();
        send_frame(&mut ipc, channel, 7, WIDTH, HEIGHT, &frame).unwrap();
        // 48 bytes fit in one chunk, so start + chunk + end.
        assert_eq!(ipc.pending(channel), Ok(3));

        let mut storage = [0u8; WIDTH as usize * HEIGHT as usize * 4];
        let mut receiver = FrameReceiver::new(&mut storage);
        let meta = receiver.poll(&mut ipc, channel).unwrap().unwrap();
        assert_eq!(meta.window, 7);
        assert_eq!(meta.width, WIDTH);
        assert_eq!(meta.height, HEIGHT);
        assert_eq!(receiver.payload(), &frame);
    }

    #[test]
    fn out_of_order_chunks_reset_the_receiver() {
        // 8 × 3 × 4 = 96 bytes, larger than one chunk.
        let width = 8u16;
        let height = 3u16;
        let frame = [7u8; 8 * 3 * 4];
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        send_frame(&mut ipc, channel, 1, width, height, &frame).unwrap();
        assert_eq!(ipc.pending(channel), Ok(4));

        let mut storage = [0u8; 8 * 3 * 4];
        let mut receiver = FrameReceiver::new(&mut storage);
        let mut scratch = [0u8; MAX_MESSAGE_BYTES];
        // Start.
        let len = ipc.try_receive(channel, &mut scratch).unwrap();
        receiver.push(&scratch[..len]).unwrap();
        // Skip the first chunk and feed the second one.
        ipc.try_receive(channel, &mut scratch).unwrap();
        let len = ipc.try_receive(channel, &mut scratch).unwrap();
        assert_eq!(
            receiver.push(&scratch[..len]),
            Err(ReceiveError::OutOfOrder)
        );
        assert!(!receiver.is_receiving());
    }

    #[test]
    fn mismatched_checksum_is_rejected() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        let frame = frame_bytes();
        send_frame(&mut ipc, channel, 1, WIDTH, HEIGHT, &frame).unwrap();

        let mut storage = [0u8; 64];
        let mut receiver = FrameReceiver::new(&mut storage);
        let mut scratch = [0u8; MAX_MESSAGE_BYTES];
        let len = ipc.try_receive(channel, &mut scratch).unwrap();
        receiver.push(&scratch[..len]).unwrap();
        let len = ipc.try_receive(channel, &mut scratch).unwrap();
        scratch[CHUNK_HEADER_BYTES] ^= 0xff;
        receiver.push(&scratch[..len]).unwrap();
        loop {
            let len = ipc.try_receive(channel, &mut scratch).unwrap();
            match receiver.push(&scratch[..len]) {
                Err(ReceiveError::ChecksumMismatch) => break,
                Err(error) => panic!("unexpected error {error:?}"),
                Ok(()) => {}
            }
        }
        assert!(receiver.payload().is_empty());
    }

    #[test]
    fn oversized_frames_are_rejected_before_writing() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        let frame = frame_bytes();
        send_frame(&mut ipc, channel, 1, WIDTH, HEIGHT, &frame).unwrap();
        let mut small = [0u8; 8];
        let mut receiver = FrameReceiver::new(&mut small);
        let mut scratch = [0u8; MAX_MESSAGE_BYTES];
        let len = ipc.try_receive(channel, &mut scratch).unwrap();
        assert_eq!(
            receiver.push(&scratch[..len]),
            Err(ReceiveError::FrameTooLarge)
        );
    }

    #[test]
    fn sender_validates_dimensions_and_length() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        assert_eq!(
            send_frame(&mut ipc, channel, 1, 0, 3, &[]),
            Err(SendError::BadDimensions)
        );
        assert_eq!(
            send_frame(&mut ipc, channel, 1, 2, 2, &[0u8; 3]),
            Err(SendError::BadLength)
        );
    }
}
