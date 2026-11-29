use crate::{Error, FRAME_DELIMITER, HELLO, MAX_ENCODED, MAX_PAYLOAD};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawFrame<'a> {
    pub kind: u8,
    pub sequence: u16,
    pub payload: &'a [u8],
}

/// CRC-16/IBM-3740 (polynomial `0x1021`, init `0xFFFF`, no reflection/final XOR).
///
/// Check value for `"123456789"` is `0x29B1`.
pub const fn crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    let mut i = 0;
    while i < bytes.len() {
        crc ^= (bytes[i] as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            bit += 1;
        }
        i += 1;
    }
    crc
}

/// Encode `input` using Consistent Overhead Byte Stuffing (COBS) into `output`.
pub fn cobs_encode(input: &[u8], output: &mut [u8]) -> Result<usize, Error> {
    let mut read_idx = 0;
    let mut write_idx = 1;
    let mut code_idx = 0;
    let mut code: u8 = 1;

    if output.is_empty() {
        return Err(Error::BufferTooSmall);
    }

    while read_idx < input.len() {
        let byte = input[read_idx];
        if byte == 0 {
            output[code_idx] = code;
            code_idx = write_idx;
            if write_idx >= output.len() {
                return Err(Error::BufferTooSmall);
            }
            write_idx += 1;
            code = 1;
        } else {
            if write_idx >= output.len() {
                return Err(Error::BufferTooSmall);
            }
            output[write_idx] = byte;
            write_idx += 1;
            code += 1;
            if code == 0xFF && read_idx + 1 < input.len() {
                output[code_idx] = code;
                code_idx = write_idx;
                if write_idx >= output.len() {
                    return Err(Error::BufferTooSmall);
                }
                write_idx += 1;
                code = 1;
            }
        }
        read_idx += 1;
    }

    output[code_idx] = code;
    Ok(write_idx)
}

/// Decode a nonempty COBS-encoded slice (without delimiter bytes) into `output`.
pub fn cobs_decode(mut encoded: &[u8], output: &mut [u8]) -> Result<usize, Error> {
    if encoded.is_empty() {
        return Err(Error::InvalidFrame);
    }
    let mut out_len = 0;
    while let Some((&code, rest)) = encoded.split_first() {
        let width = usize::from(code.checked_sub(1).ok_or(Error::InvalidFrame)?);
        if rest.len() < width {
            return Err(Error::InvalidFrame);
        }
        let (block, tail) = rest.split_at(width);
        if block.contains(&0) {
            return Err(Error::InvalidFrame);
        }
        if out_len + block.len() > output.len() {
            return Err(Error::BufferTooSmall);
        }
        output[out_len..out_len + block.len()].copy_from_slice(block);
        out_len += block.len();
        if code != 0xFF && !tail.is_empty() {
            if out_len >= output.len() {
                return Err(Error::BufferTooSmall);
            }
            output[out_len] = 0;
            out_len += 1;
        }
        encoded = tail;
    }
    Ok(out_len)
}

/// Encode a ProtoStar packet (`[0x00] | COBS(kind | sequence | payload | crc16) | 0x00`) into `out`.
pub fn encode_frame(
    kind: u8,
    sequence: u16,
    payload: &[u8],
    out: &mut [u8],
    leading_delimiter: bool,
) -> Result<usize, Error> {
    encode_frame_with_crc_xor(kind, sequence, payload, out, leading_delimiter, 0)
}

/// Same as [`encode_frame`], XORing `crc_xor` onto the CRC-16 trailer (for fault testing).
pub fn encode_frame_with_crc_xor(
    kind: u8,
    sequence: u16,
    payload: &[u8],
    out: &mut [u8],
    leading_delimiter: bool,
    crc_xor: u16,
) -> Result<usize, Error> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Error::PayloadTooLarge);
    }
    let decoded_len = 5 + payload.len();
    let mut raw = [0u8; MAX_PAYLOAD + 5];
    raw[0] = kind;
    raw[1..3].copy_from_slice(&sequence.to_le_bytes());
    raw[3..3 + payload.len()].copy_from_slice(payload);
    let crc = crc16(&raw[..3 + payload.len()]) ^ crc_xor;
    raw[3 + payload.len()..decoded_len].copy_from_slice(&crc.to_le_bytes());

    let mut pos = 0;
    if leading_delimiter {
        if out.is_empty() {
            return Err(Error::BufferTooSmall);
        }
        out[0] = FRAME_DELIMITER;
        pos = 1;
    }
    let cobs_len = cobs_encode(&raw[..decoded_len], &mut out[pos..])?;
    pos += cobs_len;
    if pos >= out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[pos] = FRAME_DELIMITER;
    Ok(pos + 1)
}

/// Decode a delimited, nonempty COBS packet (without delimiter bytes) and verify CRC-16.
pub fn decode_frame<'a>(encoded: &[u8], scratch: &'a mut [u8]) -> Result<RawFrame<'a>, Error> {
    if encoded.is_empty() || encoded.len() > MAX_ENCODED {
        return Err(Error::InvalidFrame);
    }
    let len = cobs_decode(encoded, scratch)?;
    if !(5..=MAX_PAYLOAD + 5).contains(&len) {
        return Err(Error::InvalidFrame);
    }
    let decoded = &scratch[..len];
    let (body, trailer) = decoded.split_at(len - 2);
    let (header, payload) = body.split_at(3);
    let expected_crc = crc16(body);
    let wire_crc = u16::from_le_bytes([trailer[0], trailer[1]]);
    if expected_crc != wire_crc {
        return Err(Error::InvalidCrc);
    }
    Ok(RawFrame {
        kind: header[0],
        sequence: u16::from_le_bytes([header[1], header[2]]),
        payload,
    })
}

/// Zero-allocation byte-stream matcher for host `HELLO` packets on MCU UART/USB RX.
#[derive(Clone, Debug)]
pub struct HelloMatcher {
    buf: [u8; 6],
    len: usize,
    overflow: bool,
}

impl Default for HelloMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl HelloMatcher {
    const INNER_HELLO: [u8; 6] = [HELLO[1], HELLO[2], HELLO[3], HELLO[4], HELLO[5], HELLO[6]];

    pub const fn new() -> Self {
        Self {
            buf: [0; 6],
            len: 0,
            overflow: false,
        }
    }

    pub fn reset(&mut self) {
        self.len = 0;
        self.overflow = false;
    }

    /// Feed one RX byte; returns `true` when a valid `HELLO` packet boundary completes.
    pub fn push_byte(&mut self, byte: u8) -> bool {
        if byte == FRAME_DELIMITER {
            let matched = !self.overflow
                && self.len == Self::INNER_HELLO.len()
                && self.buf == Self::INNER_HELLO;
            self.len = 0;
            self.overflow = false;
            return matched;
        }
        if self.len >= self.buf.len() {
            self.overflow = true;
        } else if !self.overflow {
            self.buf[self.len] = byte;
            self.len += 1;
        }
        false
    }

    /// Feed a slice of RX bytes; returns `true` if at least one `HELLO` completed.
    pub fn push_slice(&mut self, data: &[u8]) -> bool {
        let mut matched = false;
        for &byte in data {
            if self.push_byte(byte) {
                matched = true;
            }
        }
        matched
    }
}
