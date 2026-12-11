#![no_std]

//! Minimal DNS wire format for A-record lookups.
//!
//! [`encode_query`] writes a recursive query with one question and
//! [`parse_response`] walks a reply, skipping compressed names and ignoring
//! records of other types, then reports the IPv4 addresses it found. Both sides
//! are bounded by the caller's buffers and never allocate, so the kernel can use
//! them on the boot path and host tests can check the exact bytes.
//!
//! Scope: A records over UDP with no EDNS, no retry policy and no cache. The
//! caller owns the transport, the timeout and the decision to trust an answer,
//! and a missing address is reported as an empty answer rather than an error.

/// Largest DNS message this crate accepts.
pub const MAX_MESSAGE: usize = 512;
/// Type code for an IPv4 host address.
pub const TYPE_A: u16 = 1;
/// Class code for internet data.
pub const CLASS_IN: u16 = 1;
/// Answers kept from one response.
pub const MAX_ADDRESSES: usize = 8;
/// `QR` bit in the flags word.
const FLAG_RESPONSE: u16 = 0x8000;
/// `TC` bit in the flags word.
const FLAG_TRUNCATED: u16 = 0x0200;

/// Why encoding or parsing failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The caller's buffer cannot hold the message.
    BufferTooSmall,
    /// The name was empty.
    EmptyName,
    /// The name contained an empty label, such as `a..b`.
    EmptyLabel,
    /// One label exceeded 63 bytes.
    LabelTooLong,
    /// The encoded name exceeded 255 bytes.
    NameTooLong,
    /// The name carried a byte that is not a letter, digit, `-` or `_`.
    InvalidChar,
    /// The message ended before a field was complete.
    Truncated,
    /// The message does not have the response bit set.
    NotResponse,
    /// The transaction id differs from the one that was asked for.
    IdMismatch,
    /// A record carries a length that runs past the end of the message.
    BadRecord,
}

/// Decoded reply. `answers` holds at most [`MAX_ADDRESSES`] addresses; extra A
/// records in the message are ignored rather than rejected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Answer {
    pub id: u16,
    /// Response code from the flags word; 0 is success, 3 is "no such name".
    pub rcode: u8,
    pub truncated: bool,
    /// A records that were kept.
    pub count: usize,
    answers: [[u8; 4]; MAX_ADDRESSES],
}

impl Answer {
    /// First address in the reply, if any.
    pub fn first(&self) -> Option<[u8; 4]> {
        if self.count == 0 {
            None
        } else {
            Some(self.answers[0])
        }
    }

    /// Address at `index`, or `None` past the kept count.
    pub fn address(&self, index: usize) -> Option<[u8; 4]> {
        if index < self.count {
            Some(self.answers[index])
        } else {
            None
        }
    }
}

fn write_u16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

fn read_u16(message: &[u8], at: usize) -> Option<u16> {
    let bytes = message.get(at..at + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Writes a dotted name as length-prefixed labels, terminating with zero.
fn encode_name(name: &str, out: &mut [u8], mut at: usize) -> Result<usize, Error> {
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    if trimmed.is_empty() {
        return Err(Error::EmptyName);
    }
    let mut total = 0;
    for label in trimmed.split('.') {
        if label.is_empty() {
            return Err(Error::EmptyLabel);
        }
        if label.len() > 63 {
            return Err(Error::LabelTooLong);
        }
        for byte in label.bytes() {
            let allowed =
                byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
            if !allowed {
                return Err(Error::InvalidChar);
            }
        }
        total += label.len() + 1;
        if total > 255 {
            return Err(Error::NameTooLong);
        }
        if at + label.len() + 1 > out.len() {
            return Err(Error::BufferTooSmall);
        }
        out[at] = label.len() as u8;
        at += 1;
        out[at..at + label.len()].copy_from_slice(label.as_bytes());
        at += label.len();
    }
    if at + 1 > out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[at] = 0;
    Ok(at + 1)
}

/// Writes a recursive A-record query and returns its length.
pub fn encode_query(id: u16, name: &str, out: &mut [u8]) -> Result<usize, Error> {
    if out.len() < 12 {
        return Err(Error::BufferTooSmall);
    }
    out[..12].fill(0);
    write_u16(out, 0, id);
    write_u16(out, 2, 0x0100); // standard query, recursion desired
    write_u16(out, 4, 1); // one question
    let at = encode_name(name, out, 12)?;
    if at + 4 > out.len() {
        return Err(Error::BufferTooSmall);
    }
    write_u16(out, at, TYPE_A);
    write_u16(out, at + 2, CLASS_IN);
    Ok(at + 4)
}

/// Length of the name that starts at `at`, following a compression pointer as a
/// two-byte terminator because only skipping is needed here.
fn skip_name(message: &[u8], mut at: usize) -> Result<usize, Error> {
    let mut labels = 0;
    loop {
        let length = *message.get(at).ok_or(Error::Truncated)? as usize;
        if length == 0 {
            return Ok(at + 1);
        }
        if length & 0xc0 == 0xc0 {
            let low = *message.get(at + 1).ok_or(Error::Truncated)? as usize;
            let pointer = ((length & 0x3f) << 8) | low;
            if pointer >= message.len() {
                return Err(Error::BadRecord);
            }
            return Ok(at + 2);
        }
        if length & 0xc0 != 0 {
            return Err(Error::BadRecord);
        }
        at += 1 + length;
        if at > message.len() {
            return Err(Error::Truncated);
        }
        labels += 1;
        if labels > 127 {
            return Err(Error::BadRecord);
        }
    }
}

/// Parses a reply that must carry `expected_id` and the response bit.
pub fn parse_response(message: &[u8], expected_id: u16) -> Result<Answer, Error> {
    if message.len() < 12 {
        return Err(Error::Truncated);
    }
    let id = read_u16(message, 0).ok_or(Error::Truncated)?;
    if id != expected_id {
        return Err(Error::IdMismatch);
    }
    let flags = read_u16(message, 2).ok_or(Error::Truncated)?;
    if flags & FLAG_RESPONSE == 0 {
        return Err(Error::NotResponse);
    }
    let questions = read_u16(message, 4).ok_or(Error::Truncated)? as usize;
    let records = read_u16(message, 6).ok_or(Error::Truncated)? as usize;
    let mut answer = Answer {
        id,
        rcode: (flags & 0x000f) as u8,
        truncated: flags & FLAG_TRUNCATED != 0,
        count: 0,
        answers: [[0; 4]; MAX_ADDRESSES],
    };
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(message, at)?;
        if at + 4 > message.len() {
            return Err(Error::Truncated);
        }
        at += 4;
    }
    for _ in 0..records {
        at = skip_name(message, at)?;
        if at + 10 > message.len() {
            return Err(Error::Truncated);
        }
        let kind = read_u16(message, at).ok_or(Error::Truncated)?;
        let class = read_u16(message, at + 2).ok_or(Error::Truncated)?;
        let length = read_u16(message, at + 8).ok_or(Error::Truncated)? as usize;
        let data = at + 10;
        if data + length > message.len() {
            return Err(Error::BadRecord);
        }
        if kind == TYPE_A && class == CLASS_IN && length == 4 && answer.count < MAX_ADDRESSES {
            answer.answers[answer.count] = [
                message[data],
                message[data + 1],
                message[data + 2],
                message[data + 3],
            ];
            answer.count += 1;
        }
        at = data + length;
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a reply with the question echo and one answer per entry; `cname`
    /// prepends a CNAME and `aaaa` prepends an AAAA record to prove they are
    /// skipped instead of misread as addresses.
    fn build_reply(id: u16, rcode: u8, addresses: &[[u8; 4]], cname: bool, aaaa: bool) -> ([u8; 160], usize) {
        let mut message = [0u8; 160];
        let name = b"\x07example\x03com\x00";
        let question = 12 + name.len();
        // The header is written after the echo so both copies stay in sync.
        message[0..2].copy_from_slice(&id.to_be_bytes());
        message[2..4].copy_from_slice(&(0x8180u16 | u16::from(rcode)).to_be_bytes());
        message[4..6].copy_from_slice(&1u16.to_be_bytes());
        let records = addresses.len() as u16 + u16::from(cname) + u16::from(aaaa);
        message[6..8].copy_from_slice(&records.to_be_bytes());
        message[12..12 + name.len()].copy_from_slice(name);
        message[question..question + 2].copy_from_slice(&TYPE_A.to_be_bytes());
        message[question + 2..question + 4].copy_from_slice(&CLASS_IN.to_be_bytes());
        let mut at = question + 4;
        if cname {
            message[at..at + 2].copy_from_slice(&[0xc0, 0x0c]);
            message[at + 2..at + 4].copy_from_slice(&5u16.to_be_bytes());
            message[at + 4..at + 6].copy_from_slice(&CLASS_IN.to_be_bytes());
            message[at + 6..at + 10].copy_from_slice(&60u32.to_be_bytes());
            message[at + 10..at + 12].copy_from_slice(&2u16.to_be_bytes());
            message[at + 12..at + 14].copy_from_slice(&[0xc0, 0x0c]);
            at += 14;
        }
        if aaaa {
            message[at..at + 2].copy_from_slice(&[0xc0, 0x0c]);
            message[at + 2..at + 4].copy_from_slice(&28u16.to_be_bytes());
            message[at + 4..at + 6].copy_from_slice(&CLASS_IN.to_be_bytes());
            message[at + 6..at + 10].copy_from_slice(&60u32.to_be_bytes());
            message[at + 10..at + 12].copy_from_slice(&16u16.to_be_bytes());
            at += 12;
            message[at..at + 16].copy_from_slice(&[0u8; 16]);
            at += 16;
        }
        for address in addresses {
            message[at..at + 2].copy_from_slice(&[0xc0, 0x0c]);
            message[at + 2..at + 4].copy_from_slice(&TYPE_A.to_be_bytes());
            message[at + 4..at + 6].copy_from_slice(&CLASS_IN.to_be_bytes());
            message[at + 6..at + 10].copy_from_slice(&60u32.to_be_bytes());
            message[at + 10..at + 12].copy_from_slice(&4u16.to_be_bytes());
            message[at + 12..at + 16].copy_from_slice(address);
            at += 16;
        }
        (message, at)
    }

    #[test]
    fn query_has_the_wire_layout_from_the_rfc() {
        let mut out = [0u8; 64];
        let length = encode_query(0x1234, "example.com", &mut out).expect("encode");
        assert_eq!(length, 12 + 13 + 4);
        assert_eq!(&out[..length], &[
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x07, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0x03, b'c', b'o', b'm', 0x00,
            0x00, 0x01, 0x00, 0x01,
        ]);
    }

    #[test]
    fn trailing_dot_is_accepted_and_equivalent() {
        let mut bare = [0u8; 64];
        let mut dotted = [0u8; 64];
        let length = encode_query(7, "a.example", &mut bare).expect("encode");
        let dotted_length = encode_query(7, "a.example.", &mut dotted).expect("encode");
        assert_eq!(length, dotted_length);
        assert_eq!(bare[..length], dotted[..dotted_length]);
    }

    /// A 64-byte label and a 32-label name, spelled out because the tests run
    /// without an allocator.
    const LONG_LABEL: &str = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    const HUGE_NAME: &str = concat!(
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
        "abcdefgh.abcdefgh.abcdefgh.abcdefgh.",
    );

    #[test]
    fn bad_names_are_refused_before_any_bytes_are_written() {
        let mut out = [0u8; 512];
        assert_eq!(encode_query(1, "", &mut out).err(), Some(Error::EmptyName));
        assert_eq!(encode_query(1, "a..b", &mut out).err(), Some(Error::EmptyLabel));
        assert_eq!(encode_query(1, ".", &mut out).err(), Some(Error::EmptyName));
        assert_eq!(
            encode_query(1, LONG_LABEL, &mut out).err(),
            Some(Error::LabelTooLong)
        );
        assert_eq!(encode_query(1, "a b.com", &mut out).err(), Some(Error::InvalidChar));
        assert_eq!(encode_query(1, HUGE_NAME, &mut out).err(), Some(Error::NameTooLong));
    }

    #[test]
    fn small_buffer_is_refused() {
        let mut out = [0u8; 20];
        assert_eq!(
            encode_query(1, "example.com", &mut out).err(),
            Some(Error::BufferTooSmall)
        );
    }

    #[test]
    fn reply_with_one_a_record_yields_the_address() {
        let (message, length) = build_reply(0x4455, 0, &[[93, 184, 216, 34]], false, false);
        let answer = parse_response(&message[..length], 0x4455).expect("parse");
        assert_eq!(answer.id, 0x4455);
        assert_eq!(answer.rcode, 0);
        assert!(!answer.truncated);
        assert_eq!(answer.count, 1);
        assert_eq!(answer.first(), Some([93, 184, 216, 34]));
    }

    #[test]
    fn cname_and_aaaa_records_are_skipped_not_misread() {
        let (message, length) = build_reply(9, 0, &[[10, 0, 2, 3]], true, true);
        let answer = parse_response(&message[..length], 9).expect("parse");
        assert_eq!(answer.count, 1);
        assert_eq!(answer.first(), Some([10, 0, 2, 3]));
    }

    #[test]
    fn no_such_name_is_reported_as_an_empty_answer() {
        let (message, length) = build_reply(11, 3, &[], false, false);
        let answer = parse_response(&message[..length], 11).expect("parse");
        assert_eq!(answer.rcode, 3);
        assert_eq!(answer.count, 0);
        assert_eq!(answer.first(), None);
    }

    #[test]
    fn mismatched_id_and_queries_are_refused() {
        let (message, length) = build_reply(0x2222, 0, &[[1, 2, 3, 4]], false, false);
        assert_eq!(
            parse_response(&message[..length], 0x2223).err(),
            Some(Error::IdMismatch)
        );
        let mut query = [0u8; 64];
        let query_length = encode_query(0x2222, "example.com", &mut query).expect("encode");
        assert_eq!(
            parse_response(&query[..query_length], 0x2222).err(),
            Some(Error::NotResponse)
        );
    }

    #[test]
    fn truncated_messages_are_refused() {
        assert_eq!(parse_response(&[0u8; 11], 0).err(), Some(Error::Truncated));
        let (message, length) = build_reply(5, 0, &[[1, 2, 3, 4]], false, false);
        assert_eq!(
            parse_response(&message[..length - 9], 5).err(),
            Some(Error::Truncated)
        );
        assert_eq!(
            parse_response(&message[..length - 1], 5).err(),
            Some(Error::BadRecord)
        );
    }
}
