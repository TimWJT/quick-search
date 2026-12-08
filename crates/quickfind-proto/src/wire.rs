//! Framing and the little-endian encoder/decoder the messages are built from.

use std::fmt;
use std::io::{self, Read, Write};

use crate::limits::MAX_FRAME;

/// Why a frame body couldn't be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// The body ended in the middle of a field.
    Truncated,
    /// A length field is larger than its limit.
    TooLarge { field: &'static str, len: usize, max: usize },
    /// An unknown message, enum or flag value.
    BadValue { field: &'static str, value: u32 },
    /// Text that isn't UTF-8, or a path that isn't WTF-8.
    BadText { field: &'static str },
    /// Bytes left over after the message.
    TrailingBytes(usize),
    /// The request was written for another protocol version.
    VersionMismatch { got: u16, want: u16 },
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "message is truncated"),
            Self::TooLarge { field, len, max } => write!(f, "{field} is {len} bytes, limit {max}"),
            Self::BadValue { field, value } => write!(f, "unknown {field} value {value}"),
            Self::BadText { field } => write!(f, "{field} is not valid text"),
            Self::TrailingBytes(n) => write!(f, "{n} unexpected bytes after the message"),
            Self::VersionMismatch { got, want } => {
                write!(f, "protocol version {got}, expected {want}")
            }
        }
    }
}

impl std::error::Error for WireError {}

/// Builds a frame body.
#[derive(Debug, Default)]
pub struct Enc {
    buf: Vec<u8>,
}

impl Enc {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_capacity(n: usize) -> Self {
        Self { buf: Vec::with_capacity(n) }
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// A `u32` length, then the bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        self.u32(u32::try_from(b.len()).expect("field over 4 GiB"));
        self.buf.extend_from_slice(b);
    }
    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// Reads a frame body. Every read is bounds-checked; nothing here panics on bad input.
#[derive(Debug)]
pub struct Dec<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Dec<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(n).ok_or(WireError::Truncated)?;
        let s = self.b.get(self.pos..end).ok_or(WireError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    pub fn remaining(&self) -> usize {
        self.b.len() - self.pos
    }
    pub fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, WireError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self, field: &'static str, max: usize) -> Result<&'a [u8], WireError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(WireError::TooLarge { field, len, max });
        }
        self.take(len)
    }
    pub fn str(&mut self, field: &'static str, max: usize) -> Result<&'a str, WireError> {
        std::str::from_utf8(self.bytes(field, max)?).map_err(|_| WireError::BadText { field })
    }
    /// Errors if anything is left.
    pub fn end(self) -> Result<(), WireError> {
        match self.remaining() {
            0 => Ok(()),
            n => Err(WireError::TrailingBytes(n)),
        }
    }
}

/// Writes one frame (length + body) with a single `write_all`, so a pipe gets one message.
pub fn write_frame<W: Write>(w: &mut W, body: &[u8]) -> io::Result<()> {
    if body.len() > MAX_FRAME as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame over MAX_FRAME"));
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body);
    w.write_all(&buf)?;
    w.flush()
}

/// Reads one frame body into `buf` (replacing its contents). Returns `Ok(false)` if the other
/// side closed the connection cleanly before a new frame started.
pub fn read_frame<R: Read>(r: &mut R, buf: &mut Vec<u8>) -> io::Result<bool> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Ok(false),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(len);
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes is over MAX_FRAME")));
    }
    buf.clear();
    buf.resize(len as usize, 0);
    r.read_exact(buf)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_detect_clean_close() {
        let mut pipe = Vec::new();
        write_frame(&mut pipe, b"hello").unwrap();
        write_frame(&mut pipe, b"").unwrap();
        let mut r = &pipe[..];
        let mut buf = Vec::new();
        assert!(read_frame(&mut r, &mut buf).unwrap());
        assert_eq!(buf, b"hello");
        assert!(read_frame(&mut r, &mut buf).unwrap());
        assert!(buf.is_empty());
        assert!(!read_frame(&mut r, &mut buf).unwrap());
    }

    #[test]
    fn oversized_and_cut_frames_fail() {
        let mut r = &(MAX_FRAME + 1).to_le_bytes()[..];
        assert!(read_frame(&mut r, &mut Vec::new()).is_err());
        let mut r = &[5u8, 0, 0, 0, b'a'][..];
        assert!(read_frame(&mut r, &mut Vec::new()).is_err());
        let mut r = &[5u8, 0][..];
        assert!(read_frame(&mut r, &mut Vec::new()).is_err());
    }

    #[test]
    fn decoder_never_reads_past_the_end() {
        let mut d = Dec::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(matches!(d.bytes("x", usize::MAX), Err(WireError::Truncated)));
        let mut d = Dec::new(&[1, 0]);
        assert_eq!(d.u32(), Err(WireError::Truncated));
    }
}
