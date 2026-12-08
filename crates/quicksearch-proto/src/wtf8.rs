//! WTF-8: UTF-8 extended so it can also carry lone UTF-16 surrogates.
//!
//! Every valid UTF-8 string is valid WTF-8 with the same bytes. A lone surrogate (which NTFS
//! allows in names) is written as its 3-byte generalized UTF-8 form. A surrogate *pair* is always
//! combined into one 4-byte code point, never written as two 3-byte halves.
//! Spec: <https://simonsapin.github.io/wtf-8/>.

use std::borrow::Cow;

/// Appends the WTF-8 form of a UTF-16 string to `out`.
pub fn from_wide(wide: &[u16], out: &mut Vec<u8>) {
    out.reserve(wide.len());
    let mut i = 0;
    while i < wide.len() {
        let u = wide[i] as u32;
        let cp = if (0xD800..0xDC00).contains(&u) && i + 1 < wide.len() && (0xDC00..0xE000).contains(&(wide[i + 1] as u32)) {
            i += 1;
            0x10000 + ((u - 0xD800) << 10) + (wide[i] as u32 - 0xDC00)
        } else {
            u
        };
        push_code_point(cp, out);
        i += 1;
    }
}

fn push_code_point(cp: u32, out: &mut Vec<u8>) {
    match cp {
        0..0x80 => out.push(cp as u8),
        0x80..0x800 => out.extend_from_slice(&[0xC0 | (cp >> 6) as u8, 0x80 | (cp & 0x3F) as u8]),
        0x800..0x10000 => out.extend_from_slice(&[0xE0 | (cp >> 12) as u8, 0x80 | ((cp >> 6) & 0x3F) as u8, 0x80 | (cp & 0x3F) as u8]),
        _ => out.extend_from_slice(&[
            0xF0 | (cp >> 18) as u8,
            0x80 | ((cp >> 12) & 0x3F) as u8,
            0x80 | ((cp >> 6) & 0x3F) as u8,
            0x80 | (cp & 0x3F) as u8,
        ]),
    }
}

/// Calls `f` with each code point (surrogates included). Returns false if `bytes` isn't WTF-8.
fn decode(bytes: &[u8], mut f: impl FnMut(u32)) -> bool {
    let cont = |b: u8| b & 0xC0 == 0x80;
    let mut i = 0;
    let mut prev_high = false;
    while i < bytes.len() {
        let c = bytes[i];
        let (cp, len) = if c < 0x80 {
            (c as u32, 1)
        } else if c & 0xE0 == 0xC0 {
            if c < 0xC2 || i + 1 >= bytes.len() || !cont(bytes[i + 1]) {
                return false;
            }
            (((c & 0x1F) as u32) << 6 | (bytes[i + 1] & 0x3F) as u32, 2)
        } else if c & 0xF0 == 0xE0 {
            if i + 2 >= bytes.len() || !cont(bytes[i + 1]) || !cont(bytes[i + 2]) {
                return false;
            }
            let cp = ((c & 0x0F) as u32) << 12 | ((bytes[i + 1] & 0x3F) as u32) << 6 | (bytes[i + 2] & 0x3F) as u32;
            if cp < 0x800 {
                return false;
            }
            (cp, 3)
        } else if c & 0xF8 == 0xF0 {
            if i + 3 >= bytes.len() || !cont(bytes[i + 1]) || !cont(bytes[i + 2]) || !cont(bytes[i + 3]) {
                return false;
            }
            let cp = ((c & 0x07) as u32) << 18
                | ((bytes[i + 1] & 0x3F) as u32) << 12
                | ((bytes[i + 2] & 0x3F) as u32) << 6
                | (bytes[i + 3] & 0x3F) as u32;
            if !(0x10000..=0x10FFFF).contains(&cp) {
                return false;
            }
            (cp, 4)
        } else {
            return false;
        };
        // A high surrogate followed by a low one must have been written as one 4-byte code point.
        let is_low = (0xDC00..0xE000).contains(&cp);
        if prev_high && is_low {
            return false;
        }
        prev_high = (0xD800..0xDC00).contains(&cp);
        f(cp);
        i += len;
    }
    true
}

/// True if `bytes` is well-formed WTF-8.
pub fn is_valid(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok() || decode(bytes, |_| {})
}

/// Appends the UTF-16 form of `bytes` to `out`, ready for Win32 `W` APIs (add the trailing 0
/// yourself). Returns false, leaving `out` partly written, if `bytes` isn't WTF-8.
pub fn to_wide(bytes: &[u8], out: &mut Vec<u16>) -> bool {
    out.reserve(bytes.len());
    decode(bytes, |cp| {
        if cp >= 0x10000 {
            let v = cp - 0x10000;
            out.push(0xD800 + (v >> 10) as u16);
            out.push(0xDC00 + (v & 0x3FF) as u16);
        } else {
            out.push(cp as u16);
        }
    })
}

/// For display and the CLI: borrowed when the bytes are plain UTF-8, otherwise each lone
/// surrogate becomes U+FFFD. Don't use the result to open a file; use [`to_wide`].
pub fn to_string_lossy(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(s);
    }
    let mut s = String::with_capacity(bytes.len());
    let ok = decode(bytes, |cp| s.push(char::from_u32(cp).unwrap_or('\u{FFFD}')));
    if !ok {
        return Cow::Owned(String::from_utf8_lossy(bytes).into_owned());
    }
    Cow::Owned(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(wide: &[u16]) -> Vec<u8> {
        let mut b = Vec::new();
        from_wide(wide, &mut b);
        assert!(is_valid(&b));
        let mut back = Vec::new();
        assert!(to_wide(&b, &mut back));
        assert_eq!(back, wide);
        b
    }

    #[test]
    fn valid_text_is_plain_utf8() {
        for s in ["", "notes.md", "C:\\Users\\Tim\\Ünïcødé", "日本語.txt", "rocket 🚀.png"] {
            let wide: Vec<u16> = s.encode_utf16().collect();
            assert_eq!(round_trip(&wide), s.as_bytes());
            assert_eq!(to_string_lossy(s.as_bytes()), s);
        }
    }

    #[test]
    fn lone_surrogates_survive() {
        let a: Vec<u16> = vec![b'a' as u16, 0xD800, b'b' as u16];
        let b: Vec<u16> = vec![0xDC00];
        let c: Vec<u16> = vec![b'x' as u16, 0xDBFF];
        let d: Vec<u16> = vec![0xDC00, 0xD800]; // low then high: two lone surrogates
        for w in [a, b, c, d] {
            let bytes = round_trip(&w);
            assert!(std::str::from_utf8(&bytes).is_err());
            assert!(to_string_lossy(&bytes).contains('\u{FFFD}'));
        }
    }

    #[test]
    fn rejects_bad_bytes() {
        assert!(!is_valid(&[0xC0, 0x80])); // overlong NUL
        assert!(!is_valid(&[0xE0, 0x80, 0x80])); // overlong
        assert!(!is_valid(&[0xF4, 0x90, 0x80, 0x80])); // above U+10FFFF
        assert!(!is_valid(&[0xE2, 0x82])); // truncated
        assert!(!is_valid(&[0xFF]));
        // A surrogate pair written as two 3-byte halves isn't WTF-8.
        assert!(!is_valid(&[0xED, 0xA0, 0x80, 0xED, 0xB0, 0x80]));
    }
}
