//! Base64 text and bytes: `Uint8Array`'s codecs, `atob`/`btoa`, `Buffer`'s
//! encodings and data URLs. Each reads the alphabets through one table and
//! whole groups of four digits in one loop, and differs in what it makes of
//! any other character.

use super::Thrown;

const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Not a digit of the alphabet. Every digit's value is below 64.
const NO: u8 = 0xFF;

const fn values(alphabets: [&[u8; 64]; 2]) -> [u8; 256] {
    let mut t = [NO; 256];
    let mut a = 0;
    while a < 2 {
        let mut i = 0;
        while i < 64 {
            t[alphabets[a][i] as usize] = i as u8;
            i += 1;
        }
        a += 1;
    }
    t
}

static STD_VALUES: [u8; 256] = values([STD, STD]);
static URL_VALUES: [u8; 256] = values([URL, URL]);
/// Both alphabets, as `Buffer` reads either.
#[cfg(feature = "node")]
static ANY_VALUES: [u8; 256] = values([STD, URL]);

/// ASCII whitespace, which base64 text may hold anywhere.
fn is_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

/// Decode groups of four digits from the front of `input`, at most `max` of
/// them and up to the first with any other character. Returns the characters
/// read.
fn groups(input: &[u8], values: &[u8; 256], max: usize, out: &mut Vec<u8>) -> usize {
    // By blocks, so text with a line break every few groups does not have
    // the room for the rest of it cleared at each.
    const BLOCK: usize = 256;
    let mut read = 0;
    loop {
        let rest = &input[read..];
        let block = (rest.len() / 4).min(max - read / 4).min(BLOCK);
        let start = out.len();
        out.resize(start + block * 3, 0);
        let mut n = 0;
        for (q, o) in rest.chunks_exact(4).zip(out[start..].chunks_exact_mut(3)) {
            let [a, b, c, d] = [q[0], q[1], q[2], q[3]].map(|b| values[b as usize]);
            if (a | b | c | d) >= 64 {
                break;
            }
            o[0] = a << 2 | b >> 4;
            o[1] = b << 4 | c >> 2;
            o[2] = c << 6 | d;
            n += 1;
        }
        out.truncate(start + n * 3);
        read += n * 4;
        if n < BLOCK {
            return read;
        }
    }
}

/// FromBase64 (ECMA-262). Accumulate one atomic four-sextet chunk in a
/// register. Only ASCII characters can be consumed, so the original byte
/// index also counts code units, including whitespace. The output retains
/// the committed prefix on error for setFromBase64.
pub(super) fn from_base64(
    input: &str,
    url: bool,
    lch: u8,
    max_len: usize,
    out: &mut Vec<u8>,
) -> Result<usize, Thrown> {
    let invalid = || Thrown::from_static("SyntaxError: invalid base64 string");
    if max_len == 0 {
        return Ok(0);
    }
    let input = input.as_bytes();
    let values = if url { &URL_VALUES } else { &STD_VALUES };
    let mut at = 0;
    let mut read = 0;
    let mut bits = 0u32;
    let mut count = 0;
    loop {
        if count == 0 {
            let n = groups(&input[at..], values, (max_len - out.len()) / 3, out);
            if n != 0 {
                at += n;
                read = at;
                if out.len() == max_len {
                    return Ok(read);
                }
            }
        }
        let Some((index, byte)) = next_char(input, &mut at) else {
            if count == 0 {
                return Ok(input.len());
            }
            if lch == 2 {
                return Ok(read); // stop-before-partial
            }
            if lch == 1 || count == 1 {
                return Err(invalid());
            }
            break; // loose, without padding
        };
        if byte == b'=' {
            if count < 2 {
                return Err(invalid());
            }
            if count == 2 {
                match next_char(input, &mut at) {
                    Some((_, b'=')) => {}
                    None if lch == 2 => return Ok(read),
                    _ => return Err(invalid()),
                }
            }
            if next_char(input, &mut at).is_some() {
                return Err(invalid());
            }
            break;
        }
        let value = values[byte as usize];
        if value == NO {
            return Err(invalid());
        }
        // Validate this character before deciding whether accepting it
        // would overflow the target. Never inspect later input in that case.
        if count >= 2 && max_len - out.len() == count - 1 {
            return Ok(read);
        }
        bits = (bits << 6) | u32::from(value);
        count += 1;
        if count == 4 {
            out.extend_from_slice(&bits.to_be_bytes()[1..]);
            bits = 0;
            count = 0;
            read = index + 1;
            if out.len() == max_len {
                return Ok(read);
            }
        }
    }
    // Strict decoding requires the unused low bits to be zero.
    let shift = if count == 2 { 4 } else { 2 };
    if lch == 1 && bits & ((1 << shift) - 1) != 0 {
        return Err(invalid());
    }
    let tail = (bits >> shift).to_be_bytes();
    out.extend_from_slice(&tail[5 - count..]);
    Ok(input.len())
}

/// The next character of `input` from `at` that is not whitespace, and its
/// index.
fn next_char(input: &[u8], at: &mut usize) -> Option<(usize, u8)> {
    while let Some(&b) = input.get(*at) {
        *at += 1;
        if !is_space(b) {
            return Some((*at - 1, b));
        }
    }
    None
}

/// The bytes of base64 text, `None` when it is malformed.
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    from_base64(text, false, 0, usize::MAX, &mut out).ok()?;
    Some(out)
}

/// What `atob` refuses.
#[cfg(feature = "node")]
#[derive(Debug, PartialEq)]
pub(crate) enum BadBase64 {
    /// A character no base64 text has there.
    Character,
    /// One digit past the last whole byte.
    Length,
}

/// Forgiving-base64 decode (WHATWG Infra), `atob`'s: whitespace anywhere,
/// and padding only where it completes the last group.
#[cfg(feature = "node")]
pub(crate) fn decode_forgiving(input: &[u8]) -> Result<Vec<u8>, BadBase64> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 2);
    let (mut at, mut bits, mut count) = (0, 0u32, 0);
    loop {
        if count == 0 {
            at += groups(&input[at..], &STD_VALUES, usize::MAX, &mut out);
        }
        let Some((_, byte)) = next_char(input, &mut at) else {
            break;
        };
        let value = STD_VALUES[byte as usize];
        if value != NO {
            bits = bits << 6 | u32::from(value);
            count += 1;
            if count == 4 {
                out.extend_from_slice(&bits.to_be_bytes()[1..]);
                (bits, count) = (0, 0);
            }
            continue;
        }
        let more = match (byte, count) {
            (b'=', 2) => 1,
            (b'=', 3) => 0,
            _ => return Err(BadBase64::Character),
        };
        for _ in 0..more {
            if !matches!(next_char(input, &mut at), Some((_, b'='))) {
                return Err(BadBase64::Character);
            }
        }
        if next_char(input, &mut at).is_some() {
            return Err(BadBase64::Character);
        }
        break;
    }
    match count {
        1 => return Err(BadBase64::Length),
        2 => out.push((bits >> 4) as u8),
        3 => out.extend_from_slice(&[(bits >> 10) as u8, (bits >> 2) as u8]),
        _ => {}
    }
    Ok(out)
}

/// `Buffer.from(text, "base64")` and `"base64url"`: digits of either
/// alphabet up to the first `=`, any other character passed over, and what
/// does not make a whole byte dropped.
#[cfg(feature = "node")]
pub(crate) fn decode_lenient(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 2);
    let (mut at, mut bits, mut count) = (0, 0u32, 0);
    loop {
        if count == 0 {
            at += groups(&input[at..], &ANY_VALUES, usize::MAX, &mut out);
        }
        let Some(&byte) = input.get(at) else {
            break;
        };
        at += 1;
        if byte == b'=' {
            break;
        }
        let value = ANY_VALUES[byte as usize];
        if value == NO {
            continue;
        }
        bits = bits << 6 | u32::from(value);
        count += 1;
        if count == 4 {
            out.extend_from_slice(&bits.to_be_bytes()[1..]);
            (bits, count) = (0, 0);
        }
    }
    match count {
        2 => out.push((bits >> 4) as u8),
        3 => out.extend_from_slice(&[(bits >> 10) as u8, (bits >> 2) as u8]),
        _ => {}
    }
    out
}

/// Encode bytes as base64. `url` selects the base64url alphabet (`-_` for
/// `+/`); `omit_padding` drops trailing `=`.
pub(super) fn to_base64_into(bytes: &[u8], url: bool, omit_padding: bool, out: &mut String) {
    let t = if url { URL } else { STD };
    let digit = |n: u8| t[(n & 0x3f) as usize];
    // By blocks of whole groups: ASCII, so each is text of its own.
    const BLOCK: usize = 192;
    let mut text = [0u8; BLOCK / 3 * 4];
    let whole = bytes.len() / 3 * 3;
    for block in bytes[..whole].chunks(BLOCK) {
        for (b, o) in block.chunks_exact(3).zip(text.chunks_exact_mut(4)) {
            o[0] = digit(b[0] >> 2);
            o[1] = digit(b[0] << 4 | b[1] >> 4);
            o[2] = digit(b[1] << 2 | b[2] >> 6);
            o[3] = digit(b[2]);
        }
        out.push_str(std::str::from_utf8(&text[..block.len() / 3 * 4]).unwrap_or_default());
    }
    let padding = match bytes[whole..] {
        [b0] => {
            out.push(digit(b0 >> 2) as char);
            out.push(digit(b0 << 4) as char);
            "=="
        }
        [b0, b1] => {
            out.push(digit(b0 >> 2) as char);
            out.push(digit(b0 << 4 | b1 >> 4) as char);
            out.push(digit(b1 << 2) as char);
            "="
        }
        _ => "",
    };
    if !omit_padding {
        out.push_str(padding);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every length and a run of bytes, long enough to cross the blocks.
    #[test]
    fn text_and_bytes_agree() {
        let data: Vec<u8> = (0..2000u32).map(|i| (i * 167 + i / 7) as u8).collect();
        for len in (0..200).chain([767, 768, 769, 770, 1999, 2000]) {
            for url in [false, true] {
                for omit in [false, true] {
                    let mut text = String::new();
                    to_base64_into(&data[..len], url, omit, &mut text);
                    let mut back = Vec::new();
                    let read = from_base64(&text, url, 0, usize::MAX, &mut back).unwrap();
                    assert_eq!((read, &back[..]), (text.len(), &data[..len]));
                    // The same text over lines.
                    let lines: Vec<&str> =
                        text.as_bytes().chunks(76).map(|l| std::str::from_utf8(l).unwrap()).collect();
                    let lines = lines.join("\r\n");
                    back.clear();
                    from_base64(&lines, url, 0, usize::MAX, &mut back).unwrap();
                    assert_eq!(back, data[..len]);
                }
            }
        }
    }

    #[test]
    fn a_target_takes_whole_groups() {
        for max in 0..12 {
            let mut out = Vec::new();
            let read = from_base64("QUJDREVGR0hJSktM", false, 0, max, &mut out).unwrap();
            assert_eq!(out, b"ABCDEFGHIJKL"[..max / 3 * 3]);
            assert_eq!(read, max / 3 * 4);
        }
    }

    #[cfg(feature = "node")]
    #[test]
    fn atob_text() {
        use BadBase64::*;
        let ok = |s: &str| decode_forgiving(s.as_bytes()).map(|b| String::from_utf8(b).unwrap());
        for (text, want) in [
            ("", ""), (" \t\n\x0c\r", ""), ("YWJj", "abc"), (" YW Jj\n", "abc"), ("YWI", "ab"),
            ("YWI=", "ab"), ("YQ", "a"), ("YQ==", "a"), ("YR==", "a"), ("Y Q = =", "a"),
        ] {
            assert_eq!(ok(text), Ok(want.to_string()), "{text:?}");
        }
        for (text, want) in [
            ("a", Length), ("YWJjZ", Length), ("=", Character), ("====", Character), ("YQ=", Character),
            ("YWI==", Character), ("YWJj=", Character), ("ab=c", Character), ("_-8=", Character),
            ("YWJj\u{b}", Character), ("YWJj\u{141}", Character), ("YWJj\0", Character),
        ] {
            assert_eq!(ok(text), Err(want), "{text:?}");
        }
    }

    #[cfg(feature = "node")]
    #[test]
    fn buffer_text() {
        for (text, want) in [
            ("YWJj=ZGVm", "abc"), ("YW$%Jj", "abc"), ("YW=JjZGVm", "a"), ("Y", ""), ("YWJjZ", "abc"),
            ("YWJj ZG\nVm", "abcdef"), ("=YWJj", ""), ("", ""),
        ] {
            assert_eq!(decode_lenient(text.as_bytes()), want.as_bytes(), "{text:?}");
        }
        assert_eq!(decode_lenient(b"-_-_"), decode_lenient(b"+/+/"));
    }
}
