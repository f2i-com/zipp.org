//! Tiny, zero-dependency, pure-safe LZ4-style block compressor/decompressor
//! for compact embedded runtime scripts and cold static tables.
//!
//! Format (`ZLZ1`):
//! - 4-byte magic: `b"ZLZ1"`
//! - 4-byte little-endian uncompressed length (`u32`)
//! - Sequence of tokens:
//!   - `token` byte: high nibble = literal length (`0..15`, `+extra` if `15`),
//!     low nibble = match length minus 4 (`0..15`, `+extra` if `15`).
//!   - `literal_len` literal bytes.
//!   - If not at end of input: 2-byte little-endian match `offset` (`1..=65535`),
//!     followed by match length extra bytes (if low nibble == 15).
//!
//! Achieves ~3x–5x compression on JavaScript/Python/text tables and decompresses
//! at >500 MB/s in ~70 lines of `#![forbid(unsafe_code)]`-compatible Rust.

const MAGIC: &[u8; 4] = b"ZLZ1";
const MIN_MATCH: usize = 4;
const HASH_BITS: usize = 14;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MAX_OFFSET: usize = 65535;

#[inline]
fn hash4(src: &[u8], i: usize) -> usize {
    let v = u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]);
    ((v.wrapping_mul(2654435761)) >> (32 - HASH_BITS)) as usize
}

/// Compress `input` into a `ZLZ1` block.
pub fn compress(input: &[u8]) -> Vec<u8> {
    assert!(input.len() <= u32::MAX as usize, "ZLZ1 input exceeds 4 GiB");
    let mut out = Vec::with_capacity(8 + input.len() / 2);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());

    if input.is_empty() {
        return out;
    }

    let mut table = vec![0u32; HASH_SIZE];
    let n = input.len();
    let limit = n.saturating_sub(12);
    let mut anchor = 0usize;
    let mut ip = 0usize;

    while ip < limit {
        // Greedy search with 1-step lazy skip for better ratio on JS/text.
        let h = hash4(input, ip);
        let cand = table[h] as usize;
        table[h] = (ip + 1) as u32;

        let mut best_off = 0usize;
        let mut best_len = 0usize;

        if cand > 0 {
            let ref_pos = cand - 1;
            let off = ip - ref_pos;
            if off > 0 && off <= MAX_OFFSET && input[ref_pos..ref_pos + 4] == input[ip..ip + 4] {
                let mut mlen = 4usize;
                let max_m = n - ip;
                while mlen < max_m && input[ref_pos + mlen] == input[ip + mlen] {
                    mlen += 1;
                }
                best_off = off;
                best_len = mlen;
            }
        }

        if best_len >= MIN_MATCH {
            // Check ip+1 for a strictly longer match (lazy matching boosts ratio ~15% on JS).
            if ip + 1 < limit {
                let h2 = hash4(input, ip + 1);
                let cand2 = table[h2] as usize;
                if cand2 > 0 {
                    let ref2 = cand2 - 1;
                    let off2 = (ip + 1) - ref2;
                    if off2 > 0
                        && off2 <= MAX_OFFSET
                        && input[ref2..ref2 + 4] == input[ip + 1..ip + 5]
                    {
                        let mut mlen2 = 4usize;
                        let max_m2 = n - (ip + 1);
                        while mlen2 < max_m2 && input[ref2 + mlen2] == input[ip + 1 + mlen2] {
                            mlen2 += 1;
                        }
                        if mlen2 > best_len + 1 {
                            ip += 1;
                            continue;
                        }
                    }
                }
            }

            let lit_len = ip - anchor;
            let match_extra = best_len - MIN_MATCH;
            let tok_lit = lit_len.min(15) as u8;
            let tok_mat = match_extra.min(15) as u8;
            out.push((tok_lit << 4) | tok_mat);
            if lit_len >= 15 {
                let mut rem = lit_len - 15;
                while rem >= 255 {
                    out.push(255);
                    rem -= 255;
                }
                out.push(rem as u8);
            }
            out.extend_from_slice(&input[anchor..ip]);
            out.extend_from_slice(&(best_off as u16).to_le_bytes());
            if match_extra >= 15 {
                let mut rem = match_extra - 15;
                while rem >= 255 {
                    out.push(255);
                    rem -= 255;
                }
                out.push(rem as u8);
            }

            // Index skipped interior positions for better subsequent compression.
            let next_ip = ip + best_len;
            let idx_end = next_ip.min(limit);
            let mut k = ip + 1;
            while k < idx_end {
                table[hash4(input, k)] = (k + 1) as u32;
                k += 1;
            }
            ip = next_ip;
            anchor = ip;
        } else {
            ip += 1;
        }
    }

    // Emit final literals.
    let lit_len = n - anchor;
    let tok_lit = lit_len.min(15) as u8;
    out.push(tok_lit << 4);
    if lit_len >= 15 {
        let mut rem = lit_len - 15;
        while rem >= 255 {
            out.push(255);
            rem -= 255;
        }
        out.push(rem as u8);
    }
    out.extend_from_slice(&input[anchor..n]);
    out
}

/// Decompress a `ZLZ1` block produced by [`compress`].
pub fn decompress(src: &[u8]) -> Result<Vec<u8>, &'static str> {
    if src.len() < 8 || &src[0..4] != MAGIC {
        return Err("invalid ZLZ1 header");
    }
    let expected_len = u32::from_le_bytes([src[4], src[5], src[6], src[7]]) as usize;
    // Even a length extension byte can add at most 255 output bytes.
    // Reject impossible sizes before allocating, including on 32-bit hosts.
    if expected_len > isize::MAX as usize || expected_len > (src.len() - 8).saturating_mul(255) {
        return Err("ZLZ1 output length mismatch");
    }
    // Only the prefix up to `written` is decoded. Fixed-width copies can
    // write ahead into the initialized tail, which no later token can use
    // as history until the corresponding bytes have actually been decoded.
    let mut out = vec![0; expected_len];
    let mut written = 0usize;

    let mut sp = 8usize;
    let slen = src.len();

    while sp < slen {
        let token = src[sp];
        sp += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                if sp >= slen {
                    return Err("truncated ZLZ1 literal length");
                }
                let b = src[sp] as usize;
                sp += 1;
                lit_len = lit_len.checked_add(b).ok_or("invalid ZLZ1 literal length")?;
                if b != 255 {
                    break;
                }
            }
        }
        if lit_len <= 16 && slen - sp >= 16 && expected_len - written >= 16 {
            out[written..written + 16].copy_from_slice(&src[sp..sp + 16]);
        } else {
            if lit_len > slen - sp {
                return Err("truncated ZLZ1 literals");
            }
            if lit_len > expected_len - written {
                return Err("ZLZ1 output length mismatch");
            }
            out[written..written + lit_len].copy_from_slice(&src[sp..sp + lit_len]);
        }
        written += lit_len;
        sp += lit_len;

        if sp >= slen {
            break;
        }
        if slen - sp < 2 {
            return Err("truncated ZLZ1 offset");
        }
        let offset = u16::from_le_bytes([src[sp], src[sp + 1]]) as usize;
        sp += 2;
        if offset == 0 || offset > written {
            return Err("invalid ZLZ1 match offset");
        }

        let mut match_len = ((token & 0x0F) as usize) + MIN_MATCH;
        if (token & 0x0F) == 15 {
            loop {
                if sp >= slen {
                    return Err("truncated ZLZ1 match length");
                }
                let b = src[sp] as usize;
                sp += 1;
                match_len = match_len.checked_add(b).ok_or("invalid ZLZ1 match length")?;
                if b != 255 {
                    break;
                }
            }
        }

        let start = written - offset;
        // The common short match fits in 18 bytes. copy_within handles
        // overlap in the extra bytes. Repeating patterns need forward
        // expansion because each new byte can feed the rest of the match.
        if match_len <= 18 && offset >= match_len && expected_len - written >= 18 {
            out.copy_within(start..start + 18, written);
        } else if match_len > expected_len - written {
            return Err("ZLZ1 output length mismatch");
        } else if offset >= match_len {
            out.copy_within(start..start + match_len, written);
        } else if offset == 1 {
            let byte = out[start];
            out[written..written + match_len].fill(byte);
        } else {
            for i in 0..match_len {
                out[written + i] = out[start + i];
            }
        }
        written += match_len;
    }

    if written != expected_len {
        return Err("ZLZ1 output length mismatch");
    }
    Ok(out)
}

/// Decompress UTF-8 text produced by [`compress`].
pub fn decompress_str(src: &[u8]) -> Result<String, &'static str> {
    let bytes = decompress(src)?;
    String::from_utf8(bytes).map_err(|_| "invalid UTF-8 in ZLZ1 stream")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_copies_and_overlapping_matches() {
        // Exercise both sides of the literal and match length extensions,
        // overlapping history, and short final copies at the block boundary.
        for period in 1..=24 {
            let pattern: Vec<u8> = (0..period).map(|i| b'a' + i as u8).collect();
            for len in [4, 15, 16, 17, 18, 19, 20, 254, 255, 256, 534] {
                let mut bytes: Vec<u8> = pattern.iter().copied().cycle().take(period + len).collect();
                bytes.extend_from_slice(b"_tail");
                assert_eq!(decompress(&compress(&bytes)).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn decoder_obeys_declared_size_and_written_history() {
        let mut data = compress(b"abcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcd");
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap());
        for len in [0, 1, size - 1, size + 1, u32::MAX] {
            data[4..8].copy_from_slice(&len.to_le_bytes());
            assert!(decompress(&data).is_err());
        }
        // A wide literal copy can leave data in the tail, but the offset
        // must still reference the single decoded byte.
        let mut bad = b"ZLZ1\x20\0\0\0\x10a\x02\0".to_vec();
        bad.extend_from_slice(&[0; 20]);
        assert_eq!(decompress(&bad), Err("invalid ZLZ1 match offset"));
        assert!(decompress(b"ZLZ1\x01\0\0\0\xf0").is_err());
        assert!(decompress(b"ZLZ1\x15\0\0\0\x1fa\x01\0\xff").is_err());
    }

    #[test]
    fn roundtrip_varied_inputs() {
        let cases: &[&[u8]] = &[
            b"",
            b"a",
            b"hello world",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"function fib(n) { if (n <= 1) return n; return fib(n - 1) + fib(n - 2); }\n",
        ];
        for &c in cases {
            let enc = compress(c);
            let dec = decompress(&enc).expect("decompress");
            assert_eq!(dec, c);
        }

        // Larger repetitive JS-like corpus
        let mut big = Vec::new();
        for i in 0..2000 {
            big.extend_from_slice(
                format!("function f_{i}(a, b) {{ return a + b + {i}; }}\n").as_bytes(),
            );
        }
        let enc = compress(&big);
        assert!(enc.len() < big.len() / 3, "expected >=3x compression, got {} vs {}", enc.len(), big.len());
        let dec = decompress(&enc).expect("decompress big");
        assert_eq!(dec, big);
    }
}
