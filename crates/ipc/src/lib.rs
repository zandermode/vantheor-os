#![no_std]

//! Synchronous-style message channels for VANTHEOR.
//!
//! This is the first IPC service: fixed-size, non-blocking queues that kernel
//! threads share after creating a channel. Blocking send/receive and
//! capability-based channel ownership belong to a later iteration; callers
//! currently poll and decide their own back-off strategy.

pub const MAX_CHANNELS: usize = 8;
pub const MAX_MESSAGES: usize = 8;
pub const MAX_MESSAGE_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NoChannel,
    OutOfChannels,
    QueueFull,
    QueueEmpty,
    MessageTooLarge,
}

#[derive(Clone, Copy)]
struct Message {
    len: usize,
    bytes: [u8; MAX_MESSAGE_BYTES],
}

const EMPTY_MESSAGE: Message = Message {
    len: 0,
    bytes: [0; MAX_MESSAGE_BYTES],
};

struct Channel {
    used: bool,
    head: usize,
    tail: usize,
    count: usize,
    sent: u64,
    received: u64,
    messages: [Message; MAX_MESSAGES],
}

const EMPTY_CHANNEL: Channel = Channel {
    used: false,
    head: 0,
    tail: 0,
    count: 0,
    sent: 0,
    received: 0,
    messages: [EMPTY_MESSAGE; MAX_MESSAGES],
};

pub struct Ipc {
    channels: [Channel; MAX_CHANNELS],
}

impl Default for Ipc {
    fn default() -> Self {
        Self::new()
    }
}

impl Ipc {
    pub const fn new() -> Self {
        Self {
            channels: [EMPTY_CHANNEL; MAX_CHANNELS],
        }
    }

    pub fn create(&mut self) -> Result<usize, Error> {
        let slot = self
            .channels
            .iter()
            .position(|channel| !channel.used)
            .ok_or(Error::OutOfChannels)?;
        self.channels[slot] = EMPTY_CHANNEL;
        self.channels[slot].used = true;
        Ok(slot)
    }

    pub fn destroy(&mut self, channel: usize) -> Result<(), Error> {
        let channel = self.channels.get_mut(channel).ok_or(Error::NoChannel)?;
        if !channel.used {
            return Err(Error::NoChannel);
        }
        *channel = EMPTY_CHANNEL;
        Ok(())
    }

    pub fn send(&mut self, channel: usize, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(Error::MessageTooLarge);
        }
        let channel = self.channels.get_mut(channel).ok_or(Error::NoChannel)?;
        if !channel.used {
            return Err(Error::NoChannel);
        }
        if channel.count == MAX_MESSAGES {
            return Err(Error::QueueFull);
        }
        let slot = channel.tail;
        channel.messages[slot].len = bytes.len();
        channel.messages[slot].bytes[..bytes.len()].copy_from_slice(bytes);
        channel.tail = (channel.tail + 1) % MAX_MESSAGES;
        channel.count += 1;
        channel.sent += 1;
        Ok(())
    }

    pub fn try_receive(&mut self, channel: usize, out: &mut [u8]) -> Result<usize, Error> {
        let channel = self.channels.get_mut(channel).ok_or(Error::NoChannel)?;
        if !channel.used {
            return Err(Error::NoChannel);
        }
        if channel.count == 0 {
            return Err(Error::QueueEmpty);
        }
        let slot = channel.head;
        let len = channel.messages[slot].len;
        if out.len() < len {
            // Refuse without consuming so the caller can retry with a bigger buffer.
            return Err(Error::MessageTooLarge);
        }
        out[..len].copy_from_slice(&channel.messages[slot].bytes[..len]);
        channel.head = (channel.head + 1) % MAX_MESSAGES;
        channel.count -= 1;
        channel.received += 1;
        Ok(len)
    }

    pub fn stats(&self, channel: usize) -> Result<(u64, u64), Error> {
        let channel = self.channels.get(channel).ok_or(Error::NoChannel)?;
        if !channel.used {
            return Err(Error::NoChannel);
        }
        Ok((channel.sent, channel.received))
    }

    pub fn pending(&self, channel: usize) -> Result<usize, Error> {
        let channel = self.channels.get(channel).ok_or(Error::NoChannel)?;
        if !channel.used {
            return Err(Error::NoChannel);
        }
        Ok(channel.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_fifo_order_and_counts() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        ipc.send(channel, b"first").unwrap();
        ipc.send(channel, b"second").unwrap();
        let mut buffer = [0u8; MAX_MESSAGE_BYTES];
        let len = ipc.try_receive(channel, &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"first");
        let len = ipc.try_receive(channel, &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"second");
        assert_eq!(ipc.stats(channel), Ok((2, 2)));
        assert_eq!(
            ipc.try_receive(channel, &mut buffer),
            Err(Error::QueueEmpty)
        );
    }

    #[test]
    fn enforces_capacity_without_losing_messages() {
        let mut ipc = Ipc::new();
        let channel = ipc.create().unwrap();
        for index in 0..MAX_MESSAGES {
            ipc.send(channel, &[index as u8]).unwrap();
        }
        assert_eq!(ipc.send(channel, b"overflow"), Err(Error::QueueFull));
        let mut buffer = [0u8; MAX_MESSAGE_BYTES];
        for index in 0..MAX_MESSAGES {
            let len = ipc.try_receive(channel, &mut buffer).unwrap();
            assert_eq!(&buffer[..len], &[index as u8]);
        }
        assert_eq!(ipc.send(channel, b"reused"), Ok(()));
    }

    #[test]
    fn rejects_unknown_destroyed_and_oversized_use() {
        let mut ipc = Ipc::new();
        assert_eq!(ipc.send(MAX_CHANNELS, b"x"), Err(Error::NoChannel));
        let channel = ipc.create().unwrap();
        ipc.destroy(channel).unwrap();
        assert_eq!(ipc.send(channel, b"x"), Err(Error::NoChannel));
        let channel = ipc.create().unwrap();
        let oversized = [0u8; MAX_MESSAGE_BYTES + 1];
        assert_eq!(ipc.send(channel, &oversized), Err(Error::MessageTooLarge));
        ipc.send(channel, b"fits").unwrap();
        let mut small = [0u8; 2];
        assert_eq!(
            ipc.try_receive(channel, &mut small),
            Err(Error::MessageTooLarge)
        );
        assert_eq!(ipc.pending(channel), Ok(1));
    }
}
