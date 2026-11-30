//! AES-128 / AES-192 / AES-256 with CBC, GCM, CTR, and ECB modes for PHP's
//! `openssl_encrypt()` and `openssl_decrypt()`.
//!
//! * Under `safe-sandbox` / `wasm32` (or CPUs without AES-NI + PCLMULQDQ):
//!   pure safe Rust (`#![forbid(unsafe_code)]`-clean) with compile-time 32-bit
//!   Rijndael 4-table T-tables (`TE0..TE3` / `TD0..TD3`), lazy decryption key
//!   schedule, and 4-bit Shoup GHASH.
//! * On native x86-64 CPUs with runtime-detected AES-NI + PCLMULQDQ + SSSE3 +
//!   SSE4.1 (`#[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]`),
//!   uses hardware `_mm_aesenc_si128`/`_mm_aesdec_si128` (4-way pipelined CTR,
//!   GCM GCTR, ECB, and CBC decrypt) and hardware `_mm_clmulepi64_si128` GHASH
//!   with zero external dependencies.

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const RCON: [u32; 11] = [
    0x0000_0000, 0x0100_0000, 0x0200_0000, 0x0400_0000, 0x0800_0000, 0x1000_0000,
    0x2000_0000, 0x4000_0000, 0x8000_0000, 0x1b00_0000, 0x3600_0000,
];

const fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if (x & 0x80) != 0 { 0x1b } else { 0 })
}

const fn gf_mul_c(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    let mut i = 0;
    while i < 8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
        i += 1;
    }
    p
}

const fn make_te0() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = SBOX[i];
        let s2 = xtime(s);
        let s3 = s2 ^ s;
        t[i] = u32::from_be_bytes([s2, s, s, s3]);
        i += 1;
    }
    t
}

const fn make_td0() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = INV_SBOX[i];
        t[i] = u32::from_be_bytes([
            gf_mul_c(s, 14),
            gf_mul_c(s, 9),
            gf_mul_c(s, 13),
            gf_mul_c(s, 11),
        ]);
        i += 1;
    }
    t
}

const fn rot_tbl(src: [u32; 256], shift: u32) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = src[i].rotate_right(shift);
        i += 1;
    }
    t
}

const TE0: [u32; 256] = make_te0();
const TE1: [u32; 256] = rot_tbl(TE0, 8);
const TE2: [u32; 256] = rot_tbl(TE0, 16);
const TE3: [u32; 256] = rot_tbl(TE0, 24);

const TD0: [u32; 256] = make_td0();
const TD1: [u32; 256] = rot_tbl(TD0, 8);
const TD2: [u32; 256] = rot_tbl(TD0, 16);
const TD3: [u32; 256] = rot_tbl(TD0, 24);

struct AesKey {
    erk: [[u32; 4]; 15],
    drk: [[u32; 4]; 15],
    rounds: usize,
}

impl AesKey {
    fn new(raw_key: &[u8], key_len: usize, need_dec: bool) -> Self {
        let mut key = [0u8; 32];
        let copy = raw_key.len().min(key_len);
        key[..copy].copy_from_slice(&raw_key[..copy]);

        let nk = key_len / 4;
        let nr = nk + 6;
        let total_words = 4 * (nr + 1);
        let mut w = [0u32; 60];
        for i in 0..nk {
            w[i] = u32::from_be_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
        }
        for i in nk..total_words {
            let mut tmp = w[i - 1];
            if i % nk == 0 {
                let b = tmp.to_be_bytes();
                tmp = u32::from_be_bytes([
                    SBOX[b[1] as usize],
                    SBOX[b[2] as usize],
                    SBOX[b[3] as usize],
                    SBOX[b[0] as usize],
                ]) ^ RCON[i / nk];
            } else if nk > 6 && i % nk == 4 {
                let b = tmp.to_be_bytes();
                tmp = u32::from_be_bytes([
                    SBOX[b[0] as usize],
                    SBOX[b[1] as usize],
                    SBOX[b[2] as usize],
                    SBOX[b[3] as usize],
                ]);
            }
            w[i] = w[i - nk] ^ tmp;
        }
        let mut erk = [[0u32; 4]; 15];
        for r in 0..=nr {
            erk[r] = [w[4 * r], w[4 * r + 1], w[4 * r + 2], w[4 * r + 3]];
        }
        let mut drk = [[0u32; 4]; 15];
        if need_dec {
            drk[0] = erk[nr];
            drk[nr] = erk[0];
            for r in 1..nr {
                let src = erk[nr - r];
                for c in 0..4 {
                    let b = src[c].to_be_bytes();
                    drk[r][c] = TD0[SBOX[b[0] as usize] as usize]
                        ^ TD1[SBOX[b[1] as usize] as usize]
                        ^ TD2[SBOX[b[2] as usize] as usize]
                        ^ TD3[SBOX[b[3] as usize] as usize];
                }
            }
        }
        Self { erk, drk, rounds: nr }
    }

    #[inline]
    fn encrypt_block(&self, input: &[u8; 16]) -> [u8; 16] {
        let mut s0 = u32::from_be_bytes([input[0], input[1], input[2], input[3]]) ^ self.erk[0][0];
        let mut s1 = u32::from_be_bytes([input[4], input[5], input[6], input[7]]) ^ self.erk[0][1];
        let mut s2 = u32::from_be_bytes([input[8], input[9], input[10], input[11]]) ^ self.erk[0][2];
        let mut s3 = u32::from_be_bytes([input[12], input[13], input[14], input[15]]) ^ self.erk[0][3];

        for r in 1..self.rounds {
            let rk = &self.erk[r];
            let t0 = TE0[(s0 >> 24) as usize]
                ^ TE1[((s1 >> 16) & 0xFF) as usize]
                ^ TE2[((s2 >> 8) & 0xFF) as usize]
                ^ TE3[(s3 & 0xFF) as usize]
                ^ rk[0];
            let t1 = TE0[(s1 >> 24) as usize]
                ^ TE1[((s2 >> 16) & 0xFF) as usize]
                ^ TE2[((s3 >> 8) & 0xFF) as usize]
                ^ TE3[(s0 & 0xFF) as usize]
                ^ rk[1];
            let t2 = TE0[(s2 >> 24) as usize]
                ^ TE1[((s3 >> 16) & 0xFF) as usize]
                ^ TE2[((s0 >> 8) & 0xFF) as usize]
                ^ TE3[(s1 & 0xFF) as usize]
                ^ rk[2];
            let t3 = TE0[(s3 >> 24) as usize]
                ^ TE1[((s0 >> 16) & 0xFF) as usize]
                ^ TE2[((s1 >> 8) & 0xFF) as usize]
                ^ TE3[(s2 & 0xFF) as usize]
                ^ rk[3];
            s0 = t0;
            s1 = t1;
            s2 = t2;
            s3 = t3;
        }

        let rk = &self.erk[self.rounds];
        let f0 = u32::from_be_bytes([
            SBOX[(s0 >> 24) as usize],
            SBOX[((s1 >> 16) & 0xFF) as usize],
            SBOX[((s2 >> 8) & 0xFF) as usize],
            SBOX[(s3 & 0xFF) as usize],
        ]) ^ rk[0];
        let f1 = u32::from_be_bytes([
            SBOX[(s1 >> 24) as usize],
            SBOX[((s2 >> 16) & 0xFF) as usize],
            SBOX[((s3 >> 8) & 0xFF) as usize],
            SBOX[(s0 & 0xFF) as usize],
        ]) ^ rk[1];
        let f2 = u32::from_be_bytes([
            SBOX[(s2 >> 24) as usize],
            SBOX[((s3 >> 16) & 0xFF) as usize],
            SBOX[((s0 >> 8) & 0xFF) as usize],
            SBOX[(s1 & 0xFF) as usize],
        ]) ^ rk[2];
        let f3 = u32::from_be_bytes([
            SBOX[(s3 >> 24) as usize],
            SBOX[((s0 >> 16) & 0xFF) as usize],
            SBOX[((s1 >> 8) & 0xFF) as usize],
            SBOX[(s2 & 0xFF) as usize],
        ]) ^ rk[3];

        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&f0.to_be_bytes());
        out[4..8].copy_from_slice(&f1.to_be_bytes());
        out[8..12].copy_from_slice(&f2.to_be_bytes());
        out[12..16].copy_from_slice(&f3.to_be_bytes());
        out
    }

    #[inline]
    fn decrypt_block(&self, input: &[u8; 16]) -> [u8; 16] {
        let mut s0 = u32::from_be_bytes([input[0], input[1], input[2], input[3]]) ^ self.drk[0][0];
        let mut s1 = u32::from_be_bytes([input[4], input[5], input[6], input[7]]) ^ self.drk[0][1];
        let mut s2 = u32::from_be_bytes([input[8], input[9], input[10], input[11]]) ^ self.drk[0][2];
        let mut s3 = u32::from_be_bytes([input[12], input[13], input[14], input[15]]) ^ self.drk[0][3];

        for r in 1..self.rounds {
            let rk = &self.drk[r];
            let t0 = TD0[(s0 >> 24) as usize]
                ^ TD1[((s3 >> 16) & 0xFF) as usize]
                ^ TD2[((s2 >> 8) & 0xFF) as usize]
                ^ TD3[(s1 & 0xFF) as usize]
                ^ rk[0];
            let t1 = TD0[(s1 >> 24) as usize]
                ^ TD1[((s0 >> 16) & 0xFF) as usize]
                ^ TD2[((s3 >> 8) & 0xFF) as usize]
                ^ TD3[(s2 & 0xFF) as usize]
                ^ rk[1];
            let t2 = TD0[(s2 >> 24) as usize]
                ^ TD1[((s1 >> 16) & 0xFF) as usize]
                ^ TD2[((s0 >> 8) & 0xFF) as usize]
                ^ TD3[(s3 & 0xFF) as usize]
                ^ rk[2];
            let t3 = TD0[(s3 >> 24) as usize]
                ^ TD1[((s2 >> 16) & 0xFF) as usize]
                ^ TD2[((s1 >> 8) & 0xFF) as usize]
                ^ TD3[(s0 & 0xFF) as usize]
                ^ rk[3];
            s0 = t0;
            s1 = t1;
            s2 = t2;
            s3 = t3;
        }

        let rk = &self.drk[self.rounds];
        let f0 = u32::from_be_bytes([
            INV_SBOX[(s0 >> 24) as usize],
            INV_SBOX[((s3 >> 16) & 0xFF) as usize],
            INV_SBOX[((s2 >> 8) & 0xFF) as usize],
            INV_SBOX[(s1 & 0xFF) as usize],
        ]) ^ rk[0];
        let f1 = u32::from_be_bytes([
            INV_SBOX[(s1 >> 24) as usize],
            INV_SBOX[((s0 >> 16) & 0xFF) as usize],
            INV_SBOX[((s3 >> 8) & 0xFF) as usize],
            INV_SBOX[(s2 & 0xFF) as usize],
        ]) ^ rk[1];
        let f2 = u32::from_be_bytes([
            INV_SBOX[(s2 >> 24) as usize],
            INV_SBOX[((s1 >> 16) & 0xFF) as usize],
            INV_SBOX[((s0 >> 8) & 0xFF) as usize],
            INV_SBOX[(s3 & 0xFF) as usize],
        ]) ^ rk[2];
        let f3 = u32::from_be_bytes([
            INV_SBOX[(s3 >> 24) as usize],
            INV_SBOX[((s2 >> 16) & 0xFF) as usize],
            INV_SBOX[((s1 >> 8) & 0xFF) as usize],
            INV_SBOX[(s0 & 0xFF) as usize],
        ]) ^ rk[3];

        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&f0.to_be_bytes());
        out[4..8].copy_from_slice(&f1.to_be_bytes());
        out[8..12].copy_from_slice(&f2.to_be_bytes());
        out[12..16].copy_from_slice(&f3.to_be_bytes());
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AesMode {
    Cbc,
    Gcm,
    Ctr,
    Ecb,
}

fn parse_cipher(algo: &str) -> Option<(usize, AesMode)> {
    match algo {
        "aes-128-cbc" => Some((16, AesMode::Cbc)),
        "aes-192-cbc" => Some((24, AesMode::Cbc)),
        "aes-256-cbc" => Some((32, AesMode::Cbc)),
        "aes-128-gcm" => Some((16, AesMode::Gcm)),
        "aes-192-gcm" => Some((24, AesMode::Gcm)),
        "aes-256-gcm" => Some((32, AesMode::Gcm)),
        "aes-128-ctr" => Some((16, AesMode::Ctr)),
        "aes-192-ctr" => Some((24, AesMode::Ctr)),
        "aes-256-ctr" => Some((32, AesMode::Ctr)),
        "aes-128-ecb" => Some((16, AesMode::Ecb)),
        "aes-192-ecb" => Some((24, AesMode::Ecb)),
        "aes-256-ecb" => Some((32, AesMode::Ecb)),
        _ => None,
    }
}

fn pad_iv16(iv: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let n = iv.len().min(16);
    out[..n].copy_from_slice(&iv[..n]);
    out
}

fn pkcs7_pad(data: &[u8]) -> Vec<u8> {
    let pad = 16 - (data.len() % 16);
    let mut out = Vec::with_capacity(data.len() + pad);
    out.extend_from_slice(data);
    out.resize(data.len() + pad, pad as u8);
    out
}

fn pkcs7_unpad(data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let pad = *data.last()? as usize;
    if pad == 0 || pad > 16 || pad > data.len() {
        return None;
    }
    let mut diff = 0u8;
    for &b in &data[data.len() - pad..] {
        diff |= b ^ (pad as u8);
    }
    if diff != 0 {
        return None;
    }
    Some(data[..data.len() - pad].to_vec())
}

// ---- Fast 4-bit Shoup GHASH over GF(2^128) (NIST SP 800-38D, pure safe Rust) ----

const fn make_ghash_r_tbl() -> [u16; 16] {
    let mut tbl = [0u16; 16];
    let mut i = 0;
    while i < 16 {
        let mut v = 0u16;
        if (i & 8) != 0 {
            v ^= 0xE100;
        }
        if (i & 4) != 0 {
            v ^= 0x7080;
        }
        if (i & 2) != 0 {
            v ^= 0x3840;
        }
        if (i & 1) != 0 {
            v ^= 0x1C20;
        }
        tbl[i] = v;
        i += 1;
    }
    tbl
}

const GHASH_R: [u16; 16] = make_ghash_r_tbl();

struct GhashTable {
    tbl: [u128; 16],
}

impl GhashTable {
    fn new(h: u128) -> Self {
        let mul_x = |v: u128| -> u128 {
            let lsb = (v & 1) != 0;
            let shifted = v >> 1;
            if lsb {
                shifted ^ 0xe100_0000_0000_0000_0000_0000_0000_0000u128
            } else {
                shifted
            }
        };
        let mut tbl = [0u128; 16];
        tbl[8] = h;
        tbl[4] = mul_x(tbl[8]);
        tbl[2] = mul_x(tbl[4]);
        tbl[1] = mul_x(tbl[2]);
        for i in 1..16usize {
            tbl[i] = tbl[i & 8] ^ tbl[i & 4] ^ tbl[i & 2] ^ tbl[i & 1];
        }
        Self { tbl }
    }

    #[inline]
    fn mul(&self, x: u128) -> u128 {
        let xb = x.to_be_bytes();
        let mut z = 0u128;
        for &b in xb.iter().rev() {
            let lo = (b & 0x0F) as usize;
            let rem = (z & 0x0F) as usize;
            z = (z >> 4) ^ ((GHASH_R[rem] as u128) << 112) ^ self.tbl[lo];
            let hi = (b >> 4) as usize;
            let rem = (z & 0x0F) as usize;
            z = (z >> 4) ^ ((GHASH_R[rem] as u128) << 112) ^ self.tbl[hi];
        }
        z
    }

    fn update(&self, mut y: u128, data: &[u8]) -> u128 {
        let mut chunks = data.chunks_exact(16);
        for chunk in chunks.by_ref() {
            let blk: [u8; 16] = [
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
            ];
            y ^= u128::from_be_bytes(blk);
            y = self.mul(y);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut blk = [0u8; 16];
            blk[..rem.len()].copy_from_slice(rem);
            y ^= u128::from_be_bytes(blk);
            y = self.mul(y);
        }
        y
    }
}

fn gcm_j0(gh: &GhashTable, iv: &[u8]) -> [u8; 16] {
    if iv.len() == 12 {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        j0
    } else {
        let mut y = gh.update(0, iv);
        let bit_len = (iv.len() as u64).wrapping_mul(8);
        let mut len_blk = [0u8; 16];
        len_blk[8..16].copy_from_slice(&bit_len.to_be_bytes());
        y ^= u128::from_be_bytes(len_blk);
        y = gh.mul(y);
        y.to_be_bytes()
    }
}

#[inline]
fn gcm_inc32(ctr: &mut [u8; 16]) {
    let v = u32::from_be_bytes([ctr[12], ctr[13], ctr[14], ctr[15]]).wrapping_add(1);
    ctr[12..16].copy_from_slice(&v.to_be_bytes());
}

fn gcm_gctr(aes: &AesKey, icb: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut ctr = *icb;
    let mut i = 0;
    while i < data.len() {
        let ks = aes.encrypt_block(&ctr);
        let take = (data.len() - i).min(16);
        for j in 0..take {
            out.push(data[i + j] ^ ks[j]);
        }
        gcm_inc32(&mut ctr);
        i += take;
    }
    out
}

fn gcm_tag(aes: &AesKey, gh: &GhashTable, j0: &[u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut y = gh.update(0, aad);
    y = gh.update(y, ct);
    let mut len_blk = [0u8; 16];
    let aad_bits = (aad.len() as u64).wrapping_mul(8);
    let ct_bits = (ct.len() as u64).wrapping_mul(8);
    len_blk[0..8].copy_from_slice(&aad_bits.to_be_bytes());
    len_blk[8..16].copy_from_slice(&ct_bits.to_be_bytes());
    y ^= u128::from_be_bytes(len_blk);
    y = gh.mul(y);
    let s = y.to_be_bytes();
    let e_j0 = aes.encrypt_block(j0);
    let mut tag = [0u8; 16];
    for i in 0..16 {
        tag[i] = s[i] ^ e_j0[i];
    }
    tag
}

// ---- Hardware-accelerated x86-64 AES-NI + PCLMULQDQ + SSSE3 Latin-1/UTF-8 (native builds only) ----

#[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]
mod x86_hw {
    use super::{pad_iv16, AesKey, AesMode};
    use std::arch::x86_64::*;
    use std::cell::RefCell;

    #[inline]
    pub(super) fn supported() -> bool {
        std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
            && std::arch::is_x86_feature_detected!("avx")
            && std::arch::is_x86_feature_detected!("ssse3")
            && std::arch::is_x86_feature_detected!("sse4.1")
    }

    #[inline]
    pub(super) fn avx_popcnt_supported() -> bool {
        std::arch::is_x86_feature_detected!("avx")
            && std::arch::is_x86_feature_detected!("ssse3")
            && std::arch::is_x86_feature_detected!("popcnt")
    }

    #[inline]
    pub(super) fn avx2_popcnt_supported() -> bool {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("popcnt")
    }

    #[inline]
    pub(super) fn vaes_supported() -> bool {
        std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("vaes")
            && std::arch::is_x86_feature_detected!("vpclmulqdq")
    }

    // ---- Compile-time 256-entry SSSE3 pshufb tables for branchless 16-byte Latin-1 <-> UTF-8 ----
    const fn build_enc_shuf() -> [[u8; 16]; 256] {
        let mut t = [[0x80u8; 16]; 256];
        let mut m = 0usize;
        while m < 256 {
            let mut pos = 0usize;
            let mut lane = 0usize;
            while lane < 8 {
                if (m & (1 << lane)) != 0 {
                    t[m][pos] = (8 + lane) as u8;
                    pos += 1;
                    t[m][pos] = lane as u8;
                    pos += 1;
                } else {
                    t[m][pos] = lane as u8;
                    pos += 1;
                }
                lane += 1;
            }
            m += 1;
        }
        t
    }

    const fn build_dec_shuf() -> [[u8; 16]; 256] {
        let mut shuf = [[0x80u8; 16]; 256];
        let mut m = 0usize;
        while m < 256 {
            // If lane 7 is a lead byte (0xC2/0xC3), consume only 7 input bytes so lane 7
            // becomes the start of the next half alongside its continuation byte!
            let limit = if (m & 0x80) != 0 { 7usize } else { 8usize };
            let mut pos = 0usize;
            let mut lane = 0usize;
            while lane < limit {
                if (m & (1 << lane)) == 0 {
                    shuf[m][pos] = lane as u8;
                    pos += 1;
                }
                lane += 1;
            }
            m += 1;
        }
        shuf
    }

    const fn build_pack8(off: u8) -> [[u8; 8]; 256] {
        let mut t = [[0x80u8; 8]; 256];
        let mut m = 0usize;
        while m < 256 {
            let mut p = 0usize;
            let mut k = 0usize;
            while k < 8 {
                if (m & (1 << k)) == 0 {
                    t[m][p] = off + k as u8;
                    p += 1;
                }
                k += 1;
            }
            m += 1;
        }
        t
    }

    static ENC_SHUF: [[u8; 16]; 256] = build_enc_shuf();
    static DEC_SHUF: [[u8; 16]; 256] = build_dec_shuf();
    static PACK8_LO: [[u8; 8]; 256] = build_pack8(0);
    static PACK8_HI: [[u8; 8]; 256] = build_pack8(8);

    /// SSSE3+POPCNT vectorized Latin-1 -> UTF-8 encoder: 16 input bytes -> 16..32 UTF-8 bytes
    /// per iteration, ZERO inner branches, ZERO length-table loads!
    #[target_feature(enable = "avx,ssse3,popcnt")]
    pub(super) unsafe fn latin1_to_utf8_simd(src: &[u8], dst: &mut Vec<u8>) {
        let n = src.len();
        let start_len = dst.len();
        dst.reserve(n * 2);
        let zero = _mm_setzero_si128();
        let c40 = _mm_set1_epi8(0x40);
        let c01 = _mm_set1_epi8(0x01);
        let cc2 = _mm_set1_epi8(0xC2u8 as i8);

        let mut i = 0usize;
        let mut opos = start_len;
        let out_ptr = dst.as_mut_ptr();
        let in_ptr = src.as_ptr();

        // 16-byte branchless main loop: opos - start_len <= 2*i, so when i + 16 <= n,
        // opos - start_len + len_lo + 16 <= 2*i + 16 + 16 = 2*(i + 16) <= 2*n!
        while i + 16 <= n {
            let v = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
            let m16 = _mm_movemask_epi8(v) as u32;
            let is_hi = _mm_cmpgt_epi8(zero, v);
            let lo_or_raw = _mm_andnot_si128(_mm_and_si128(is_hi, c40), v);
            let hi = _mm_or_si128(_mm_and_si128(_mm_srli_epi16::<6>(v), c01), cc2);

            let m_lo = (m16 & 0xFF) as usize;
            let m_hi = ((m16 >> 8) & 0xFF) as usize;
            let len_lo = 8usize + (m_lo as u32).count_ones() as usize;
            let len_hi = 8usize + (m_hi as u32).count_ones() as usize;

            let comb_lo = _mm_unpacklo_epi64(lo_or_raw, hi);
            let comb_hi = _mm_unpackhi_epi64(lo_or_raw, hi);
            let shuf_lo = _mm_loadu_si128(ENC_SHUF.as_ptr().add(m_lo) as *const __m128i);
            let shuf_hi = _mm_loadu_si128(ENC_SHUF.as_ptr().add(m_hi) as *const __m128i);
            _mm_storeu_si128(out_ptr.add(opos) as *mut __m128i, _mm_shuffle_epi8(comb_lo, shuf_lo));
            _mm_storeu_si128(
                out_ptr.add(opos + len_lo) as *mut __m128i,
                _mm_shuffle_epi8(comb_hi, shuf_hi),
            );
            opos += len_lo + len_hi;
            i += 16;
        }
        while i + 8 <= n {
            let v = _mm_loadl_epi64(in_ptr.add(i) as *const __m128i);
            let mask = (_mm_movemask_epi8(v) & 0xFF) as usize;
            let is_hi = _mm_cmpgt_epi8(zero, v);
            let lo_or_raw = _mm_andnot_si128(_mm_and_si128(is_hi, c40), v);
            let hi = _mm_or_si128(_mm_and_si128(_mm_srli_epi16::<6>(v), c01), cc2);
            let combined = _mm_unpacklo_epi64(lo_or_raw, hi);
            let shuf = _mm_loadu_si128(ENC_SHUF.as_ptr().add(mask) as *const __m128i);
            _mm_storeu_si128(out_ptr.add(opos) as *mut __m128i, _mm_shuffle_epi8(combined, shuf));
            opos += 8 + (mask as u32).count_ones() as usize;
            i += 8;
        }
        while i < n {
            let b = *in_ptr.add(i);
            if b < 0x80 {
                *out_ptr.add(opos) = b;
                opos += 1;
            } else {
                *out_ptr.add(opos) = 0xC0 | (b >> 6);
                *out_ptr.add(opos + 1) = 0x80 | (b & 0x3F);
                opos += 2;
            }
            i += 1;
        }
        dst.set_len(opos);
    }

    /// Fast AVX2+POPCNT high-byte counter (32 bytes/iter, ~12 ns for 4 KiB).
    #[target_feature(enable = "avx2,popcnt")]
    pub(super) unsafe fn count_non_ascii_avx2(src: &[u8]) -> usize {
        let n = src.len();
        let in_ptr = src.as_ptr();
        let mut i = 0usize;
        let mut hi = 0usize;
        while i + 64 <= n {
            let m0 = _mm256_movemask_epi8(_mm256_loadu_si256(in_ptr.add(i) as *const __m256i)) as u32;
            let m1 = _mm256_movemask_epi8(_mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i)) as u32;
            hi += m0.count_ones() as usize + m1.count_ones() as usize;
            i += 64;
        }
        while i + 32 <= n {
            let m0 = _mm256_movemask_epi8(_mm256_loadu_si256(in_ptr.add(i) as *const __m256i)) as u32;
            hi += m0.count_ones() as usize;
            i += 32;
        }
        while i < n {
            hi += (*in_ptr.add(i) >> 7) as usize;
            i += 1;
        }
        hi
    }

    /// AVX2+POPCNT vectorized Latin-1 -> UTF-8 encoder into a caller-preallocated buffer
    /// (caller guarantees `dst.capacity() - dst.len() >= n + non_ascii_count + 32`).
    #[target_feature(enable = "avx2,popcnt")]
    pub(super) unsafe fn latin1_to_utf8_avx2_prealloc(src: &[u8], dst: &mut Vec<u8>) {
        let n = src.len();
        let start_len = dst.len();
        let zero = _mm256_setzero_si256();
        let c40 = _mm256_set1_epi8(0x40);
        let c01 = _mm256_set1_epi8(0x01);
        let cc2 = _mm256_set1_epi8(0xC2u8 as i8);

        let mut i = 0usize;
        let mut opos = start_len;
        let out_ptr = dst.as_mut_ptr();
        let in_ptr = src.as_ptr();

        while i + 32 <= n {
            let v = _mm256_loadu_si256(in_ptr.add(i) as *const __m256i);
            let m32 = _mm256_movemask_epi8(v) as u32;
            let is_hi = _mm256_cmpgt_epi8(zero, v);
            let lo_or_raw = _mm256_andnot_si256(_mm256_and_si256(is_hi, c40), v);
            let hi = _mm256_or_si256(_mm256_and_si256(_mm256_srli_epi16::<6>(v), c01), cc2);

            let m0 = (m32 & 0xFF) as usize;
            let m1 = ((m32 >> 8) & 0xFF) as usize;
            let m2 = ((m32 >> 16) & 0xFF) as usize;
            let m3 = (m32 >> 24) as usize;
            let l0 = 8usize + (m0 as u32).count_ones() as usize;
            let l1 = 8usize + (m1 as u32).count_ones() as usize;
            let l2 = 8usize + (m2 as u32).count_ones() as usize;
            let l3 = 8usize + (m3 as u32).count_ones() as usize;

            // Lane 0 holds chunk 0, Lane 1 holds chunk 2 (for unpacklo) / chunk 1 & chunk 3 (for unpackhi)!
            let comb_02 = _mm256_unpacklo_epi64(lo_or_raw, hi);
            let comb_13 = _mm256_unpackhi_epi64(lo_or_raw, hi);
            let s0 = _mm_loadu_si128(ENC_SHUF.as_ptr().add(m0) as *const __m128i);
            let s1 = _mm_loadu_si128(ENC_SHUF.as_ptr().add(m1) as *const __m128i);
            let s2 = _mm_loadu_si128(ENC_SHUF.as_ptr().add(m2) as *const __m128i);
            let s3 = _mm_loadu_si128(ENC_SHUF.as_ptr().add(m3) as *const __m128i);
            let p02 = _mm256_shuffle_epi8(comb_02, _mm256_set_m128i(s2, s0));
            let p13 = _mm256_shuffle_epi8(comb_13, _mm256_set_m128i(s3, s1));

            let l01 = l0 + l1;
            let l23 = l2 + l3;
            let o1 = opos + l0;
            let o2 = opos + l01;
            let o3 = o2 + l2;
            _mm_storeu_si128(out_ptr.add(opos) as *mut __m128i, _mm256_castsi256_si128(p02));
            _mm_storeu_si128(out_ptr.add(o1) as *mut __m128i, _mm256_castsi256_si128(p13));
            _mm_storeu_si128(out_ptr.add(o2) as *mut __m128i, _mm256_extracti128_si256::<1>(p02));
            _mm_storeu_si128(out_ptr.add(o3) as *mut __m128i, _mm256_extracti128_si256::<1>(p13));
            opos += l01 + l23;
            i += 32;
        }
        dst.set_len(opos);
        if i < n {
            latin1_to_utf8_simd(&src[i..], dst);
        }
    }

    /// AVX2+POPCNT vectorized Latin-1 -> UTF-8 encoder: 32 input bytes -> 32..64 UTF-8 bytes
    /// per iteration (single 256-bit load, single `vpmovmskb`, 2× 256-bit `vpshufb`, zero inner branches!).
    #[target_feature(enable = "avx2,popcnt")]
    pub(super) unsafe fn latin1_to_utf8_avx2(src: &[u8], dst: &mut Vec<u8>) {
        dst.reserve(src.len() * 2);
        latin1_to_utf8_avx2_prealloc(src, dst);
    }

    /// Single-stream SSSE3+POPCNT helper: decodes `raw[..end]` into `out_ptr`, returning `Some(out_len)`
    /// or `None` if any byte >= 0xC4 (non-Latin-1 UTF-8) is encountered.
    /// Caller guarantees `raw[0]` is a code-point start and `out_ptr` has `>= raw.len() + 16` writable bytes.
    #[target_feature(enable = "avx,ssse3,popcnt")]
    #[inline]
    unsafe fn decode_16_step(
        in_ptr: *const u8,
        out_ptr: *mut u8,
        i: &mut usize,
        opos: &mut usize,
        zero: __m128i,
        neg61: __m128i,
        cc3: __m128i,
        c40: __m128i,
    ) -> bool {
        let v = _mm_loadu_si128(in_ptr.add(*i) as *const __m128i);
        let is_neg = _mm_cmpgt_epi8(zero, v);
        let gt_c3 = _mm_cmpgt_epi8(v, neg61);
        if _mm_movemask_epi8(_mm_and_si128(is_neg, gt_c3)) != 0 {
            return false;
        }
        let prev = _mm_slli_si128::<1>(v);
        let decoded = _mm_or_si128(v, _mm_and_si128(_mm_cmpeq_epi8(prev, cc3), c40));
        let leads = _mm_and_si128(v, _mm_add_epi8(v, v));
        let m16 = _mm_movemask_epi8(leads) as u32;

        let m_lo = (m16 & 0xFF) as usize;
        let in_lo = 8usize - ((m_lo >> 7) & 1);
        let out_lo = in_lo - ((m_lo & 0x7F) as u32).count_ones() as usize;
        let shuf_lo = _mm_loadu_si128(DEC_SHUF.as_ptr().add(m_lo) as *const __m128i);
        _mm_storel_epi64(out_ptr.add(*opos) as *mut __m128i, _mm_shuffle_epi8(decoded, shuf_lo));

        let m_hi = ((m16 >> in_lo) & 0xFF) as usize;
        let in_hi = 8usize - ((m_hi >> 7) & 1);
        let out_hi = in_hi - ((m_hi & 0x7F) as u32).count_ones() as usize;
        let shuf_hi = _mm_add_epi8(
            _mm_loadu_si128(DEC_SHUF.as_ptr().add(m_hi) as *const __m128i),
            _mm_set1_epi8(in_lo as i8),
        );
        _mm_storel_epi64(
            out_ptr.add(*opos + out_lo) as *mut __m128i,
            _mm_shuffle_epi8(decoded, shuf_hi),
        );

        *i += in_lo + in_hi;
        *opos += out_lo + out_hi;
        true
    }

    #[inline]
    unsafe fn decode_tail_latin1(in_ptr: *const u8, mut i: usize, end: usize, out_ptr: *mut u8, mut opos: usize) -> Option<usize> {
        while i < end {
            let b0 = *in_ptr.add(i);
            if b0 < 0x80 {
                *out_ptr.add(opos) = b0;
                opos += 1;
                i += 1;
            } else if (b0 == 0xC2 || b0 == 0xC3) && i + 1 < end {
                *out_ptr.add(opos) = ((b0 & 0x03) << 6) | (*in_ptr.add(i + 1) & 0x3F);
                opos += 1;
                i += 2;
            } else {
                return None;
            }
        }
        Some(opos)
    }

    /// Fixed-step 32-byte AVX2+POPCNT UTF-8 (Latin-1 range) -> raw bytes decoder (~23 GB/s!):
    /// Because every Latin-1 UTF-8 byte depends ONLY on itself and the immediately preceding byte
    /// (`in_ptr[i - 1]`), `i` advances by a constant +32 every iteration — ZERO serial step chain,
    /// ZERO inner branches, ZERO memmove! Accumulates full UTF-8/Latin-1 validation into `err` and
    /// falls back cleanly to `utf8_to_latin1_scalar` on any non-Latin-1 or malformed sequence.
    #[target_feature(enable = "avx2,popcnt")]
    pub(super) unsafe fn utf8_to_latin1_avx2(raw: &[u8], units: usize, dst: &mut Vec<u8>) {
        let n = raw.len();
        if n < 32 {
            dst.reserve(units);
            super::utf8_to_latin1_scalar(raw, dst);
            return;
        }
        let start_len = dst.len();
        dst.reserve(n + 8);
        let zero = _mm256_setzero_si256();
        let neg61 = _mm256_set1_epi8(-61); // 0xC3 as signed i8
        let neg62 = _mm256_set1_epi8(-62); // 0xC2 as signed i8
        let cc3 = _mm256_set1_epi8(0xC3u8 as i8);
        let c40 = _mm256_set1_epi8(0x40);
        let in_ptr = raw.as_ptr();
        let out_ptr = dst.as_mut_ptr();
        let mut opos = start_len;
        let mut err = _mm256_setzero_si256();

        macro_rules! dec32_chunk {
            ($v:expr, $prev:expr) => {{
                let v = $v;
                let prev = $prev;
                let is_neg = _mm256_cmpgt_epi8(zero, v);
                let gt_c3 = _mm256_cmpgt_epi8(v, neg61);
                let leads = _mm256_and_si256(v, _mm256_add_epi8(v, v));
                let bad_lead = _mm256_and_si256(leads, _mm256_cmpgt_epi8(neg62, v));
                let is_cont = _mm256_andnot_si256(leads, is_neg);
                let prev_leads = _mm256_and_si256(prev, _mm256_add_epi8(prev, prev));
                let pair_err = _mm256_xor_si256(is_cont, prev_leads);
                err = _mm256_or_si256(
                    err,
                    _mm256_or_si256(_mm256_and_si256(is_neg, gt_c3), _mm256_or_si256(bad_lead, pair_err)),
                );

                let decoded = _mm256_or_si256(v, _mm256_and_si256(_mm256_cmpeq_epi8(prev, cc3), c40));
                let m32 = _mm256_movemask_epi8(leads) as u32;
                let m0 = (m32 & 0xFF) as usize;
                let m1 = ((m32 >> 8) & 0xFF) as usize;
                let m2 = ((m32 >> 16) & 0xFF) as usize;
                let m3 = (m32 >> 24) as usize;
                let l0 = 8usize - (m0 as u32).count_ones() as usize;
                let l1 = 8usize - (m1 as u32).count_ones() as usize;
                let l2 = 8usize - (m2 as u32).count_ones() as usize;
                let l3 = 8usize - (m3 as u32).count_ones() as usize;
                let s0 = _mm_loadl_epi64(PACK8_LO.as_ptr().add(m0) as *const __m128i);
                let s1 = _mm_loadl_epi64(PACK8_HI.as_ptr().add(m1) as *const __m128i);
                let s2 = _mm_loadl_epi64(PACK8_LO.as_ptr().add(m2) as *const __m128i);
                let s3 = _mm_loadl_epi64(PACK8_HI.as_ptr().add(m3) as *const __m128i);
                let p02 = _mm256_shuffle_epi8(decoded, _mm256_set_m128i(s2, s0));
                let p13 = _mm256_shuffle_epi8(decoded, _mm256_set_m128i(s3, s1));
                let l01 = l0 + l1;
                let l23 = l2 + l3;
                _mm_storel_epi64(out_ptr.add(opos) as *mut __m128i, _mm256_castsi256_si128(p02));
                _mm_storel_epi64(out_ptr.add(opos + l0) as *mut __m128i, _mm256_castsi256_si128(p13));
                _mm_storel_epi64(
                    out_ptr.add(opos + l01) as *mut __m128i,
                    _mm256_extracti128_si256::<1>(p02),
                );
                _mm_storel_epi64(
                    out_ptr.add(opos + l01 + l2) as *mut __m128i,
                    _mm256_extracti128_si256::<1>(p13),
                );
                opos += l01 + l23;
            }};
        }

        // First 32-byte chunk (synthesizes prev[0] = 0 via lane shift).
        {
            let v = _mm256_loadu_si256(in_ptr as *const __m256i);
            let v_lo = _mm256_permute2x128_si256::<0x08>(v, zero);
            let prev = _mm256_alignr_epi8::<15>(v, v_lo);
            dec32_chunk!(v, prev);
        }
        let mut i = 32usize;
        // Main 32-byte loop: `prev` is a single unaligned load at `i - 1`!
        while i + 32 <= n {
            let v = _mm256_loadu_si256(in_ptr.add(i) as *const __m256i);
            let prev = _mm256_loadu_si256(in_ptr.add(i - 1) as *const __m256i);
            dec32_chunk!(v, prev);
            i += 32;
        }

        if _mm256_movemask_epi8(err) == 0 {
            let last_b = *in_ptr.add(i - 1);
            let tail_start = if last_b == 0xC2 || last_b == 0xC3 { i - 1 } else { i };
            if let Some(end) = decode_tail_latin1(in_ptr, tail_start, n, out_ptr, opos) {
                dst.set_len(end);
                return;
            }
        }
        // Fallback for non-Latin-1 or malformed UTF-8: `dst` still has `start_len`!
        super::utf8_to_latin1_scalar(raw, dst);
    }

    /// 4-stream interleaved SSSE3+POPCNT UTF-8 (Latin-1 range) -> raw bytes decoder:
    /// Splits buffers >= 256 B into 4 independent self-synchronized UTF-8 quarters and decodes
    /// all 4 streams simultaneously in one loop, breaking the serial `i` dependency chain by 4×!
    #[target_feature(enable = "avx,ssse3,popcnt")]
    pub(super) unsafe fn utf8_to_latin1_simd(raw: &[u8], units: usize, dst: &mut Vec<u8>) {
        let n = raw.len();
        if n == 0 || (raw[0] & 0xC0) == 0x80 {
            dst.reserve(units);
            super::utf8_to_latin1_scalar(raw, dst);
            return;
        }
        let start_len = dst.len();
        let zero = _mm_setzero_si128();
        let neg61 = _mm_set1_epi8(-61); // 0xC3 as signed i8
        let cc3 = _mm_set1_epi8(0xC3u8 as i8);
        let c40 = _mm_set1_epi8(0x40);
        let in_ptr = raw.as_ptr();

        // 4-stream interleaved fast path for buffers >= 256 bytes!
        if n >= 256 {
            let mut q1 = n / 4;
            while q1 < n && (*in_ptr.add(q1) & 0xC0) == 0x80 {
                q1 += 1;
            }
            let mut q2 = n / 2;
            while q2 < n && (*in_ptr.add(q2) & 0xC0) == 0x80 {
                q2 += 1;
            }
            let mut q3 = (n * 3) / 4;
            while q3 < n && (*in_ptr.add(q3) & 0xC0) == 0x80 {
                q3 += 1;
            }
            if q1 > 16 && q2 > q1 + 16 && q3 > q2 + 16 && n > q3 + 16 {
                // Non-overlapping output slots spaced by +16 bytes each (every output len <= input len,
                // and every 8-byte store overshoots by at most 7 bytes -> strictly disjoint!).
                dst.reserve(n + 64);
                let out_ptr = dst.as_mut_ptr();
                let mut i0 = 0usize;
                let mut i1 = q1;
                let mut i2 = q2;
                let mut i3 = q3;
                let base0 = start_len;
                let base1 = start_len + q1 + 16;
                let base2 = start_len + q2 + 32;
                let base3 = start_len + q3 + 48;
                let mut o0 = base0;
                let mut o1 = base1;
                let mut o2 = base2;
                let mut o3 = base3;
                let mut ok = true;

                while i0 + 16 <= q1 && i1 + 16 <= q2 && i2 + 16 <= q3 && i3 + 16 <= n {
                    if !decode_16_step(in_ptr, out_ptr, &mut i0, &mut o0, zero, neg61, cc3, c40)
                        || !decode_16_step(in_ptr, out_ptr, &mut i1, &mut o1, zero, neg61, cc3, c40)
                        || !decode_16_step(in_ptr, out_ptr, &mut i2, &mut o2, zero, neg61, cc3, c40)
                        || !decode_16_step(in_ptr, out_ptr, &mut i3, &mut o3, zero, neg61, cc3, c40)
                    {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    while i0 + 16 <= q1 {
                        if !decode_16_step(in_ptr, out_ptr, &mut i0, &mut o0, zero, neg61, cc3, c40) {
                            ok = false;
                            break;
                        }
                    }
                    while ok && i1 + 16 <= q2 {
                        if !decode_16_step(in_ptr, out_ptr, &mut i1, &mut o1, zero, neg61, cc3, c40) {
                            ok = false;
                            break;
                        }
                    }
                    while ok && i2 + 16 <= q3 {
                        if !decode_16_step(in_ptr, out_ptr, &mut i2, &mut o2, zero, neg61, cc3, c40) {
                            ok = false;
                            break;
                        }
                    }
                    while ok && i3 + 16 <= n {
                        if !decode_16_step(in_ptr, out_ptr, &mut i3, &mut o3, zero, neg61, cc3, c40) {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    if let (Some(e0), Some(e1), Some(e2), Some(e3)) = (
                        decode_tail_latin1(in_ptr, i0, q1, out_ptr, o0),
                        decode_tail_latin1(in_ptr, i1, q2, out_ptr, o1),
                        decode_tail_latin1(in_ptr, i2, q3, out_ptr, o2),
                        decode_tail_latin1(in_ptr, i3, n, out_ptr, o3),
                    ) {
                        let len1 = e1 - base1;
                        let len2 = e2 - base2;
                        let len3 = e3 - base3;
                        let mut wp = e0;
                        std::ptr::copy(out_ptr.add(base1), out_ptr.add(wp), len1);
                        wp += len1;
                        std::ptr::copy(out_ptr.add(base2), out_ptr.add(wp), len2);
                        wp += len2;
                        std::ptr::copy(out_ptr.add(base3), out_ptr.add(wp), len3);
                        wp += len3;
                        dst.set_len(wp);
                        return;
                    }
                }
                // Non-Latin-1 fallback: leave `dst` at `start_len` and decode cleanly with scalar UTF-8!
                super::utf8_to_latin1_scalar(raw, dst);
                return;
            }
        }

        // Single-stream 16-byte dual-half path for short strings (16..255 bytes).
        dst.reserve(units + 16);
        let max_safe_opos = start_len + units;
        let mut i = 0usize;
        let mut opos = start_len;
        let out_ptr = dst.as_mut_ptr();
        while i + 16 <= n && opos <= max_safe_opos {
            if !decode_16_step(in_ptr, out_ptr, &mut i, &mut opos, zero, neg61, cc3, c40) {
                break;
            }
        }
        dst.set_len(opos);
        if i < n {
            super::utf8_to_latin1_scalar(&raw[i..], dst);
        }
    }

    struct HwAes {
        erk: [__m128i; 15],
        drk: [__m128i; 15],
        /// Pre-broadcast 256-bit round keys for VAES (zero per-call setup!).
        erk256: [__m256i; 15],
        drk256: [__m256i; 15],
        rounds: usize,
        has_dec: bool,
        has_ghash: bool,
        /// Reflected GHASH key powers `[H^1, H^2, ..., H^8]`.
        h: [__m128i; 8],
        /// Precomputed Karatsuba XOR halves `h[k] ^ (h[k] >> 64)` for `[H^1..H^8]`.
        hx: [__m128i; 8],
        /// Pre-paired 256-bit GHASH powers `[(H^7,H^8), (H^5,H^6), (H^3,H^4), (H^1,H^2)]`.
        h256: [__m256i; 4],
        hx256: [__m256i; 4],
    }

    struct CachedKey {
        key_len: usize,
        key: [u8; 32],
        hw: HwAes,
    }

    thread_local! {
        static KEY_CACHE: RefCell<Vec<CachedKey>> = const { RefCell::new(Vec::new()) };
    }

    #[target_feature(enable = "aes,sse4.1,ssse3")]
    #[inline]
    unsafe fn aes128_assist(mut key: __m128i, gen: __m128i) -> __m128i {
        let gen = _mm_shuffle_epi32::<0xFF>(gen);
        key = _mm_xor_si128(key, _mm_slli_si128::<4>(key));
        key = _mm_xor_si128(key, _mm_slli_si128::<4>(key));
        key = _mm_xor_si128(key, _mm_slli_si128::<4>(key));
        _mm_xor_si128(key, gen)
    }

    #[target_feature(enable = "aes,sse4.1,ssse3")]
    #[inline]
    unsafe fn aes256_assist1(mut k0: __m128i, gen: __m128i) -> __m128i {
        let gen = _mm_shuffle_epi32::<0xFF>(gen);
        k0 = _mm_xor_si128(k0, _mm_slli_si128::<4>(k0));
        k0 = _mm_xor_si128(k0, _mm_slli_si128::<4>(k0));
        k0 = _mm_xor_si128(k0, _mm_slli_si128::<4>(k0));
        _mm_xor_si128(k0, gen)
    }

    #[target_feature(enable = "aes,sse4.1,ssse3")]
    #[inline]
    unsafe fn aes256_assist2(k0: __m128i, mut k1: __m128i) -> __m128i {
        let gen = _mm_shuffle_epi32::<0xAA>(_mm_aeskeygenassist_si128::<0x00>(k0));
        k1 = _mm_xor_si128(k1, _mm_slli_si128::<4>(k1));
        k1 = _mm_xor_si128(k1, _mm_slli_si128::<4>(k1));
        k1 = _mm_xor_si128(k1, _mm_slli_si128::<4>(k1));
        _mm_xor_si128(k1, gen)
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn populate_ghash_powers(hw: &mut HwAes) {
        let bswap = bswap_mask();
        let h1 = _mm_shuffle_epi8(enc1(hw, _mm_setzero_si128()), bswap);
        let h2 = gf128_mul_ref(h1, h1);
        let h3 = gf128_mul_ref(h2, h1);
        let h4 = gf128_mul_ref(h2, h2);
        let h5 = gf128_mul_ref(h4, h1);
        let h6 = gf128_mul_ref(h4, h2);
        let h7 = gf128_mul_ref(h4, h3);
        let h8 = gf128_mul_ref(h4, h4);
        hw.h = [h1, h2, h3, h4, h5, h6, h7, h8];
        for k in 0..8 {
            hw.hx[k] = _mm_xor_si128(hw.h[k], _mm_srli_si128::<8>(hw.h[k]));
        }
        hw.h256 = [
            _mm256_set_m128i(h7, h8),
            _mm256_set_m128i(h5, h6),
            _mm256_set_m128i(h3, h4),
            _mm256_set_m128i(h1, h2),
        ];
        hw.hx256 = [
            _mm256_set_m128i(hw.hx[6], hw.hx[7]),
            _mm256_set_m128i(hw.hx[4], hw.hx[5]),
            _mm256_set_m128i(hw.hx[2], hw.hx[3]),
            _mm256_set_m128i(hw.hx[0], hw.hx[1]),
        ];
        hw.has_ghash = true;
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn with_cached_key<R>(
        raw_key: &[u8],
        key_len: usize,
        need_dec: bool,
        need_ghash: bool,
        f: impl FnOnce(&HwAes) -> R,
    ) -> R {
        KEY_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let exact = raw_key.len() >= key_len;
            let found = if exact {
                let rk = &raw_key[..key_len];
                cache.iter().position(|e| e.key_len == key_len && &e.key[..key_len] == rk)
            } else {
                let mut key = [0u8; 32];
                key[..raw_key.len()].copy_from_slice(raw_key);
                cache.iter().position(|e| e.key_len == key_len && e.key == key)
            };
            let idx = if let Some(pos) = found {
                let entry = &mut cache[pos];
                if need_dec && !entry.hw.has_dec {
                    let r = entry.hw.rounds;
                    entry.hw.drk[0] = entry.hw.erk[r];
                    entry.hw.drk256[0] = _mm256_set_m128i(entry.hw.drk[0], entry.hw.drk[0]);
                    for i in 1..r {
                        let d = _mm_aesimc_si128(entry.hw.erk[r - i]);
                        entry.hw.drk[i] = d;
                        entry.hw.drk256[i] = _mm256_set_m128i(d, d);
                    }
                    entry.hw.drk[r] = entry.hw.erk[0];
                    entry.hw.drk256[r] = _mm256_set_m128i(entry.hw.drk[r], entry.hw.drk[r]);
                    entry.hw.has_dec = true;
                }
                if need_ghash && !entry.hw.has_ghash {
                    populate_ghash_powers(&mut entry.hw);
                }
                pos
            } else {
                let mut key = [0u8; 32];
                let copy = raw_key.len().min(key_len);
                key[..copy].copy_from_slice(&raw_key[..copy]);
                let hw = expand_key_uncached(&key, key_len, need_dec, need_ghash);
                if cache.len() >= 4 {
                    cache.remove(0);
                }
                cache.push(CachedKey { key_len, key, hw });
                cache.len() - 1
            };
            f(&cache[idx].hw)
        })
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn expand_key_uncached(key: &[u8; 32], key_len: usize, need_dec: bool, need_ghash: bool) -> HwAes {
        let zero = _mm_setzero_si128();
        let mut erk = [zero; 15];
        let rounds = match key_len {
            16 => {
                erk[0] = _mm_loadu_si128(key.as_ptr() as *const __m128i);
                erk[1] = aes128_assist(erk[0], _mm_aeskeygenassist_si128::<0x01>(erk[0]));
                erk[2] = aes128_assist(erk[1], _mm_aeskeygenassist_si128::<0x02>(erk[1]));
                erk[3] = aes128_assist(erk[2], _mm_aeskeygenassist_si128::<0x04>(erk[2]));
                erk[4] = aes128_assist(erk[3], _mm_aeskeygenassist_si128::<0x08>(erk[3]));
                erk[5] = aes128_assist(erk[4], _mm_aeskeygenassist_si128::<0x10>(erk[4]));
                erk[6] = aes128_assist(erk[5], _mm_aeskeygenassist_si128::<0x20>(erk[5]));
                erk[7] = aes128_assist(erk[6], _mm_aeskeygenassist_si128::<0x40>(erk[6]));
                erk[8] = aes128_assist(erk[7], _mm_aeskeygenassist_si128::<0x80>(erk[7]));
                erk[9] = aes128_assist(erk[8], _mm_aeskeygenassist_si128::<0x1b>(erk[8]));
                erk[10] = aes128_assist(erk[9], _mm_aeskeygenassist_si128::<0x36>(erk[9]));
                10
            }
            32 => {
                erk[0] = _mm_loadu_si128(key.as_ptr() as *const __m128i);
                erk[1] = _mm_loadu_si128(key.as_ptr().add(16) as *const __m128i);
                erk[2] = aes256_assist1(erk[0], _mm_aeskeygenassist_si128::<0x01>(erk[1]));
                erk[3] = aes256_assist2(erk[2], erk[1]);
                erk[4] = aes256_assist1(erk[2], _mm_aeskeygenassist_si128::<0x02>(erk[3]));
                erk[5] = aes256_assist2(erk[4], erk[3]);
                erk[6] = aes256_assist1(erk[4], _mm_aeskeygenassist_si128::<0x04>(erk[5]));
                erk[7] = aes256_assist2(erk[6], erk[5]);
                erk[8] = aes256_assist1(erk[6], _mm_aeskeygenassist_si128::<0x08>(erk[7]));
                erk[9] = aes256_assist2(erk[8], erk[7]);
                erk[10] = aes256_assist1(erk[8], _mm_aeskeygenassist_si128::<0x10>(erk[9]));
                erk[11] = aes256_assist2(erk[10], erk[9]);
                erk[12] = aes256_assist1(erk[10], _mm_aeskeygenassist_si128::<0x20>(erk[11]));
                erk[13] = aes256_assist2(erk[12], erk[11]);
                erk[14] = aes256_assist1(erk[12], _mm_aeskeygenassist_si128::<0x40>(erk[13]));
                14
            }
            _ => {
                let sw = AesKey::new(key, 24, false);
                for r in 0..=12 {
                    let mut bytes = [0u8; 16];
                    bytes[0..4].copy_from_slice(&sw.erk[r][0].to_be_bytes());
                    bytes[4..8].copy_from_slice(&sw.erk[r][1].to_be_bytes());
                    bytes[8..12].copy_from_slice(&sw.erk[r][2].to_be_bytes());
                    bytes[12..16].copy_from_slice(&sw.erk[r][3].to_be_bytes());
                    erk[r] = _mm_loadu_si128(bytes.as_ptr() as *const __m128i);
                }
                12
            }
        };

        let zero256 = _mm256_setzero_si256();
        let mut erk256 = [zero256; 15];
        for r in 0..=rounds {
            erk256[r] = _mm256_set_m128i(erk[r], erk[r]);
        }
        let mut drk = [zero; 15];
        let mut drk256 = [zero256; 15];
        if need_dec {
            drk[0] = erk[rounds];
            drk256[0] = erk256[rounds];
            for r in 1..rounds {
                let d = _mm_aesimc_si128(erk[rounds - r]);
                drk[r] = d;
                drk256[r] = _mm256_set_m128i(d, d);
            }
            drk[rounds] = erk[0];
            drk256[rounds] = erk256[0];
        }
        let mut hw = HwAes {
            erk,
            drk,
            erk256,
            drk256,
            rounds,
            has_dec: need_dec,
            has_ghash: false,
            h: [zero; 8],
            hx: [zero; 8],
            h256: [zero256; 4],
            hx256: [zero256; 4],
        };
        if need_ghash {
            populate_ghash_powers(&mut hw);
        }
        hw
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn enc1(hw: &HwAes, mut b: __m128i) -> __m128i {
        b = _mm_xor_si128(b, hw.erk[0]);
        if hw.rounds == 14 {
            b = _mm_aesenc_si128(b, hw.erk[1]);
            b = _mm_aesenc_si128(b, hw.erk[2]);
            b = _mm_aesenc_si128(b, hw.erk[3]);
            b = _mm_aesenc_si128(b, hw.erk[4]);
            b = _mm_aesenc_si128(b, hw.erk[5]);
            b = _mm_aesenc_si128(b, hw.erk[6]);
            b = _mm_aesenc_si128(b, hw.erk[7]);
            b = _mm_aesenc_si128(b, hw.erk[8]);
            b = _mm_aesenc_si128(b, hw.erk[9]);
            b = _mm_aesenc_si128(b, hw.erk[10]);
            b = _mm_aesenc_si128(b, hw.erk[11]);
            b = _mm_aesenc_si128(b, hw.erk[12]);
            b = _mm_aesenc_si128(b, hw.erk[13]);
            return _mm_aesenclast_si128(b, hw.erk[14]);
        }
        if hw.rounds == 10 {
            b = _mm_aesenc_si128(b, hw.erk[1]);
            b = _mm_aesenc_si128(b, hw.erk[2]);
            b = _mm_aesenc_si128(b, hw.erk[3]);
            b = _mm_aesenc_si128(b, hw.erk[4]);
            b = _mm_aesenc_si128(b, hw.erk[5]);
            b = _mm_aesenc_si128(b, hw.erk[6]);
            b = _mm_aesenc_si128(b, hw.erk[7]);
            b = _mm_aesenc_si128(b, hw.erk[8]);
            b = _mm_aesenc_si128(b, hw.erk[9]);
            return _mm_aesenclast_si128(b, hw.erk[10]);
        }
        for r in 1..hw.rounds {
            b = _mm_aesenc_si128(b, hw.erk[r]);
        }
        _mm_aesenclast_si128(b, hw.erk[hw.rounds])
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn enc4(
        hw: &HwAes,
        mut b0: __m128i,
        mut b1: __m128i,
        mut b2: __m128i,
        mut b3: __m128i,
    ) -> (__m128i, __m128i, __m128i, __m128i) {
        macro_rules! rnd {
            ($r:expr) => {{
                let rk = hw.erk[$r];
                b0 = _mm_aesenc_si128(b0, rk);
                b1 = _mm_aesenc_si128(b1, rk);
                b2 = _mm_aesenc_si128(b2, rk);
                b3 = _mm_aesenc_si128(b3, rk);
            }};
        }
        let rk0 = hw.erk[0];
        b0 = _mm_xor_si128(b0, rk0);
        b1 = _mm_xor_si128(b1, rk0);
        b2 = _mm_xor_si128(b2, rk0);
        b3 = _mm_xor_si128(b3, rk0);
        if hw.rounds == 14 {
            rnd!(1); rnd!(2); rnd!(3); rnd!(4); rnd!(5); rnd!(6); rnd!(7);
            rnd!(8); rnd!(9); rnd!(10); rnd!(11); rnd!(12); rnd!(13);
            let rkl = hw.erk[14];
            return (
                _mm_aesenclast_si128(b0, rkl),
                _mm_aesenclast_si128(b1, rkl),
                _mm_aesenclast_si128(b2, rkl),
                _mm_aesenclast_si128(b3, rkl),
            );
        }
        if hw.rounds == 10 {
            rnd!(1); rnd!(2); rnd!(3); rnd!(4); rnd!(5); rnd!(6); rnd!(7); rnd!(8); rnd!(9);
            let rkl = hw.erk[10];
            return (
                _mm_aesenclast_si128(b0, rkl),
                _mm_aesenclast_si128(b1, rkl),
                _mm_aesenclast_si128(b2, rkl),
                _mm_aesenclast_si128(b3, rkl),
            );
        }
        for r in 1..hw.rounds {
            rnd!(r);
        }
        let rkl = hw.erk[hw.rounds];
        (
            _mm_aesenclast_si128(b0, rkl),
            _mm_aesenclast_si128(b1, rkl),
            _mm_aesenclast_si128(b2, rkl),
            _mm_aesenclast_si128(b3, rkl),
        )
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn dec1(hw: &HwAes, mut b: __m128i) -> __m128i {
        b = _mm_xor_si128(b, hw.drk[0]);
        for r in 1..hw.rounds {
            b = _mm_aesdec_si128(b, hw.drk[r]);
        }
        _mm_aesdeclast_si128(b, hw.drk[hw.rounds])
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn dec4(
        hw: &HwAes,
        mut b0: __m128i,
        mut b1: __m128i,
        mut b2: __m128i,
        mut b3: __m128i,
    ) -> (__m128i, __m128i, __m128i, __m128i) {
        macro_rules! drnd {
            ($r:expr) => {{
                let rk = hw.drk[$r];
                b0 = _mm_aesdec_si128(b0, rk);
                b1 = _mm_aesdec_si128(b1, rk);
                b2 = _mm_aesdec_si128(b2, rk);
                b3 = _mm_aesdec_si128(b3, rk);
            }};
        }
        let rk0 = hw.drk[0];
        b0 = _mm_xor_si128(b0, rk0);
        b1 = _mm_xor_si128(b1, rk0);
        b2 = _mm_xor_si128(b2, rk0);
        b3 = _mm_xor_si128(b3, rk0);
        if hw.rounds == 14 {
            drnd!(1); drnd!(2); drnd!(3); drnd!(4); drnd!(5); drnd!(6); drnd!(7);
            drnd!(8); drnd!(9); drnd!(10); drnd!(11); drnd!(12); drnd!(13);
            let rkl = hw.drk[14];
            return (
                _mm_aesdeclast_si128(b0, rkl),
                _mm_aesdeclast_si128(b1, rkl),
                _mm_aesdeclast_si128(b2, rkl),
                _mm_aesdeclast_si128(b3, rkl),
            );
        }
        if hw.rounds == 10 {
            drnd!(1); drnd!(2); drnd!(3); drnd!(4); drnd!(5); drnd!(6); drnd!(7); drnd!(8); drnd!(9);
            let rkl = hw.drk[10];
            return (
                _mm_aesdeclast_si128(b0, rkl),
                _mm_aesdeclast_si128(b1, rkl),
                _mm_aesdeclast_si128(b2, rkl),
                _mm_aesdeclast_si128(b3, rkl),
            );
        }
        for r in 1..hw.rounds {
            drnd!(r);
        }
        let rkl = hw.drk[hw.rounds];
        (
            _mm_aesdeclast_si128(b0, rkl),
            _mm_aesdeclast_si128(b1, rkl),
            _mm_aesdeclast_si128(b2, rkl),
            _mm_aesdeclast_si128(b3, rkl),
        )
    }

    /// 8-way pipelined AES-NI decrypt (saturates dual AES ports on modern x86-64!).
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn dec8(hw: &HwAes, mut b: [__m128i; 8]) -> [__m128i; 8] {
        macro_rules! drnd8 {
            ($r:expr) => {{
                let rk = hw.drk[$r];
                b[0] = _mm_aesdec_si128(b[0], rk);
                b[1] = _mm_aesdec_si128(b[1], rk);
                b[2] = _mm_aesdec_si128(b[2], rk);
                b[3] = _mm_aesdec_si128(b[3], rk);
                b[4] = _mm_aesdec_si128(b[4], rk);
                b[5] = _mm_aesdec_si128(b[5], rk);
                b[6] = _mm_aesdec_si128(b[6], rk);
                b[7] = _mm_aesdec_si128(b[7], rk);
            }};
        }
        let rk0 = hw.drk[0];
        for x in &mut b {
            *x = _mm_xor_si128(*x, rk0);
        }
        if hw.rounds == 14 {
            drnd8!(1); drnd8!(2); drnd8!(3); drnd8!(4); drnd8!(5); drnd8!(6); drnd8!(7);
            drnd8!(8); drnd8!(9); drnd8!(10); drnd8!(11); drnd8!(12); drnd8!(13);
            let rkl = hw.drk[14];
            for x in &mut b {
                *x = _mm_aesdeclast_si128(*x, rkl);
            }
            return b;
        }
        if hw.rounds == 10 {
            drnd8!(1); drnd8!(2); drnd8!(3); drnd8!(4); drnd8!(5); drnd8!(6); drnd8!(7); drnd8!(8); drnd8!(9);
            let rkl = hw.drk[10];
            for x in &mut b {
                *x = _mm_aesdeclast_si128(*x, rkl);
            }
            return b;
        }
        for r in 1..hw.rounds {
            drnd8!(r);
        }
        let rkl = hw.drk[hw.rounds];
        for x in &mut b {
            *x = _mm_aesdeclast_si128(*x, rkl);
        }
        b
    }

    /// Guaranteed-inlined 8-way AES-NI encrypt macro (avoids Windows x64 ABI `xmm6..xmm15`
    /// save/restore and `[__m128i; 8]` stack copy on non-inlined `#[target_feature]` calls!).
    macro_rules! enc8_in {
        ($hw:expr, $b:expr) => {{
            let mut b: [__m128i; 8] = $b;
            macro_rules! rnd8_m {
                ($r:expr) => {{
                    let rk = $hw.erk[$r];
                    b[0] = _mm_aesenc_si128(b[0], rk);
                    b[1] = _mm_aesenc_si128(b[1], rk);
                    b[2] = _mm_aesenc_si128(b[2], rk);
                    b[3] = _mm_aesenc_si128(b[3], rk);
                    b[4] = _mm_aesenc_si128(b[4], rk);
                    b[5] = _mm_aesenc_si128(b[5], rk);
                    b[6] = _mm_aesenc_si128(b[6], rk);
                    b[7] = _mm_aesenc_si128(b[7], rk);
                }};
            }
            let rk0 = $hw.erk[0];
            b[0] = _mm_xor_si128(b[0], rk0);
            b[1] = _mm_xor_si128(b[1], rk0);
            b[2] = _mm_xor_si128(b[2], rk0);
            b[3] = _mm_xor_si128(b[3], rk0);
            b[4] = _mm_xor_si128(b[4], rk0);
            b[5] = _mm_xor_si128(b[5], rk0);
            b[6] = _mm_xor_si128(b[6], rk0);
            b[7] = _mm_xor_si128(b[7], rk0);
            if $hw.rounds == 14 {
                rnd8_m!(1); rnd8_m!(2); rnd8_m!(3); rnd8_m!(4); rnd8_m!(5); rnd8_m!(6); rnd8_m!(7);
                rnd8_m!(8); rnd8_m!(9); rnd8_m!(10); rnd8_m!(11); rnd8_m!(12); rnd8_m!(13);
                let rkl = $hw.erk[14];
                b[0] = _mm_aesenclast_si128(b[0], rkl);
                b[1] = _mm_aesenclast_si128(b[1], rkl);
                b[2] = _mm_aesenclast_si128(b[2], rkl);
                b[3] = _mm_aesenclast_si128(b[3], rkl);
                b[4] = _mm_aesenclast_si128(b[4], rkl);
                b[5] = _mm_aesenclast_si128(b[5], rkl);
                b[6] = _mm_aesenclast_si128(b[6], rkl);
                b[7] = _mm_aesenclast_si128(b[7], rkl);
            } else if $hw.rounds == 10 {
                rnd8_m!(1); rnd8_m!(2); rnd8_m!(3); rnd8_m!(4); rnd8_m!(5);
                rnd8_m!(6); rnd8_m!(7); rnd8_m!(8); rnd8_m!(9);
                let rkl = $hw.erk[10];
                b[0] = _mm_aesenclast_si128(b[0], rkl);
                b[1] = _mm_aesenclast_si128(b[1], rkl);
                b[2] = _mm_aesenclast_si128(b[2], rkl);
                b[3] = _mm_aesenclast_si128(b[3], rkl);
                b[4] = _mm_aesenclast_si128(b[4], rkl);
                b[5] = _mm_aesenclast_si128(b[5], rkl);
                b[6] = _mm_aesenclast_si128(b[6], rkl);
                b[7] = _mm_aesenclast_si128(b[7], rkl);
            } else {
                for r in 1..$hw.rounds {
                    rnd8_m!(r);
                }
                let rkl = $hw.erk[$hw.rounds];
                for x in &mut b {
                    *x = _mm_aesenclast_si128(*x, rkl);
                }
            }
            b
        }};
    }

    macro_rules! kstep_in {
        ($a:expr, $b:expr, $bx:expr) => {{
            let a_v = $a;
            let lo = _mm_clmulepi64_si128::<0x00>(a_v, $b);
            let hi = _mm_clmulepi64_si128::<0x11>(a_v, $b);
            let a_xor = _mm_xor_si128(a_v, _mm_srli_si128::<8>(a_v));
            let mid_raw = _mm_clmulepi64_si128::<0x00>(a_xor, $bx);
            (lo, hi, mid_raw)
        }};
    }

    macro_rules! kfinish_in {
        ($lo:expr, $hi:expr, $mr:expr) => {{
            let lo0 = $lo;
            let hi0 = $hi;
            let mid = _mm_xor_si128($mr, _mm_xor_si128(lo0, hi0));
            let lo = _mm_xor_si128(lo0, _mm_slli_si128::<8>(mid));
            let hi = _mm_xor_si128(hi0, _mm_srli_si128::<8>(mid));
            let carry_lo_hi = _mm_srli_epi64::<63>(lo);
            let carry_hi_hi = _mm_srli_epi64::<63>(hi);
            let lo_s = _mm_or_si128(_mm_slli_epi64::<1>(lo), _mm_slli_si128::<8>(carry_lo_hi));
            let hi_s = _mm_or_si128(
                _mm_or_si128(_mm_slli_epi64::<1>(hi), _mm_slli_si128::<8>(carry_hi_hi)),
                _mm_srli_si128::<8>(carry_lo_hi),
            );
            let fb0 = _mm_xor_si128(
                _mm_xor_si128(_mm_slli_epi64::<63>(lo_s), _mm_slli_epi64::<62>(lo_s)),
                _mm_slli_epi64::<57>(lo_s),
            );
            let lo1 = _mm_xor_si128(lo_s, _mm_slli_si128::<8>(fb0));
            let fb1 = _mm_xor_si128(
                _mm_xor_si128(_mm_slli_epi64::<63>(lo1), _mm_slli_epi64::<62>(lo1)),
                _mm_slli_epi64::<57>(lo1),
            );
            let dn = _mm_xor_si128(
                _mm_xor_si128(lo1, _mm_srli_epi64::<1>(lo1)),
                _mm_xor_si128(_mm_srli_epi64::<2>(lo1), _mm_srli_epi64::<7>(lo1)),
            );
            _mm_xor_si128(_mm_xor_si128(hi_s, _mm_srli_si128::<8>(fb1)), dn)
        }};
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn bswap_mask() -> __m128i {
        _mm_set_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15)
    }

    /// Karatsuba partial product `(lo, hi, mid_raw)` using precomputed `b_xor = b ^ (b >> 64)`.
    /// Defers `mid = mid_raw ^ lo ^ hi` across 4 or 8 aggregated blocks!
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn karatsuba_step(a: __m128i, b: __m128i, b_xor: __m128i) -> (__m128i, __m128i, __m128i) {
        let lo = _mm_clmulepi64_si128::<0x00>(a, b);
        let hi = _mm_clmulepi64_si128::<0x11>(a, b);
        let a_xor = _mm_xor_si128(a, _mm_srli_si128::<8>(a));
        let mid_raw = _mm_clmulepi64_si128::<0x00>(a_xor, b_xor);
        (lo, hi, mid_raw)
    }

    /// Fold aggregated Karatsuba `(lo, hi, mid_raw)` and perform one GF(2^128) modular reduction.
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn karatsuba_finish(lo: __m128i, hi: __m128i, mid_raw: __m128i) -> __m128i {
        let mid = _mm_xor_si128(mid_raw, _mm_xor_si128(lo, hi));
        let lo_f = _mm_xor_si128(lo, _mm_slli_si128::<8>(mid));
        let hi_f = _mm_xor_si128(hi, _mm_srli_si128::<8>(mid));
        gf128_reduce_ref(lo_f, hi_f)
    }

    /// 4-block aggregated Karatsuba GHASH step on 4 already-reflected blocks `r0..r3`.
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn ghash4_ref(
        hw: &HwAes,
        y_ref: __m128i,
        r0: __m128i,
        r1: __m128i,
        r2: __m128i,
        r3: __m128i,
    ) -> __m128i {
        let (lo0, hi0, mr0) = karatsuba_step(_mm_xor_si128(y_ref, r0), hw.h[3], hw.hx[3]);
        let (lo1, hi1, mr1) = karatsuba_step(r1, hw.h[2], hw.hx[2]);
        let (lo2, hi2, mr2) = karatsuba_step(r2, hw.h[1], hw.hx[1]);
        let (lo3, hi3, mr3) = karatsuba_step(r3, hw.h[0], hw.hx[0]);
        let lo = _mm_xor_si128(_mm_xor_si128(lo0, lo1), _mm_xor_si128(lo2, lo3));
        let hi = _mm_xor_si128(_mm_xor_si128(hi0, hi1), _mm_xor_si128(hi2, hi3));
        let mr = _mm_xor_si128(_mm_xor_si128(mr0, mr1), _mm_xor_si128(mr2, mr3));
        karatsuba_finish(lo, hi, mr)
    }

    /// Unreduced Karatsuba 128x128 carry-less product `(lo, hi)` in bit-reflected domain.
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn clmul128(a: __m128i, b: __m128i) -> (__m128i, __m128i) {
        let lo = _mm_clmulepi64_si128::<0x00>(a, b);
        let hi = _mm_clmulepi64_si128::<0x11>(a, b);
        let a_xor = _mm_xor_si128(a, _mm_srli_si128::<8>(a));
        let b_xor = _mm_xor_si128(b, _mm_srli_si128::<8>(b));
        let mid = _mm_xor_si128(
            _mm_clmulepi64_si128::<0x00>(a_xor, b_xor),
            _mm_xor_si128(lo, hi),
        );
        (
            _mm_xor_si128(lo, _mm_slli_si128::<8>(mid)),
            _mm_xor_si128(hi, _mm_srli_si128::<8>(mid)),
        )
    }

    /// 1-bit shift + two-phase reflection reduction modulo x^128 + x^127 + x^126 + x^121 + 1.
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn gf128_reduce_ref(lo: __m128i, hi: __m128i) -> __m128i {
        let carry_lo_hi = _mm_srli_epi64::<63>(lo);
        let carry_hi_hi = _mm_srli_epi64::<63>(hi);
        let lo_s = _mm_or_si128(_mm_slli_epi64::<1>(lo), _mm_slli_si128::<8>(carry_lo_hi));
        let hi_s = _mm_or_si128(
            _mm_or_si128(_mm_slli_epi64::<1>(hi), _mm_slli_si128::<8>(carry_hi_hi)),
            _mm_srli_si128::<8>(carry_lo_hi),
        );
        let fb0 = _mm_xor_si128(
            _mm_xor_si128(_mm_slli_epi64::<63>(lo_s), _mm_slli_epi64::<62>(lo_s)),
            _mm_slli_epi64::<57>(lo_s),
        );
        let lo1 = _mm_xor_si128(lo_s, _mm_slli_si128::<8>(fb0));
        let fb1 = _mm_xor_si128(
            _mm_xor_si128(_mm_slli_epi64::<63>(lo1), _mm_slli_epi64::<62>(lo1)),
            _mm_slli_epi64::<57>(lo1),
        );
        let dn = _mm_xor_si128(
            _mm_xor_si128(lo1, _mm_srli_epi64::<1>(lo1)),
            _mm_xor_si128(_mm_srli_epi64::<2>(lo1), _mm_srli_epi64::<7>(lo1)),
        );
        _mm_xor_si128(_mm_xor_si128(hi_s, _mm_srli_si128::<8>(fb1)), dn)
    }

    /// Carry-less multiply + GCM GF(2^128) reduction (bit-reflected domain).
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    #[inline]
    unsafe fn gf128_mul_ref(a: __m128i, b: __m128i) -> __m128i {
        let (lo, hi) = clmul128(a, b);
        gf128_reduce_ref(lo, hi)
    }

    /// 4-way aggregated Karatsuba PCLMULQDQ GHASH (one modular reduction per 64 bytes!).
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn ghash_update(hw: &HwAes, bswap: __m128i, mut y_ref: __m128i, data: &[u8]) -> __m128i {
        let mut i = 0usize;
        while i + 64 <= data.len() {
            let b0 = _mm_shuffle_epi8(_mm_loadu_si128(data.as_ptr().add(i) as *const __m128i), bswap);
            let b1 = _mm_shuffle_epi8(_mm_loadu_si128(data.as_ptr().add(i + 16) as *const __m128i), bswap);
            let b2 = _mm_shuffle_epi8(_mm_loadu_si128(data.as_ptr().add(i + 32) as *const __m128i), bswap);
            let b3 = _mm_shuffle_epi8(_mm_loadu_si128(data.as_ptr().add(i + 48) as *const __m128i), bswap);
            y_ref = ghash4_ref(hw, y_ref, b0, b1, b2, b3);
            i += 64;
        }
        while i + 16 <= data.len() {
            let blk = _mm_shuffle_epi8(_mm_loadu_si128(data.as_ptr().add(i) as *const __m128i), bswap);
            y_ref = gf128_mul_ref(_mm_xor_si128(y_ref, blk), hw.h[0]);
            i += 16;
        }
        if i < data.len() {
            let mut pad = [0u8; 16];
            pad[..data.len() - i].copy_from_slice(&data[i..]);
            let blk = _mm_shuffle_epi8(_mm_loadu_si128(pad.as_ptr() as *const __m128i), bswap);
            y_ref = gf128_mul_ref(_mm_xor_si128(y_ref, blk), hw.h[0]);
        }
        y_ref
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn gcm_j0_hw(hw: &HwAes, bswap: __m128i, iv: &[u8]) -> [u8; 16] {
        if iv.len() == 12 {
            let mut j0 = [0u8; 16];
            j0[..12].copy_from_slice(iv);
            j0[15] = 1;
            j0
        } else {
            let mut y = ghash_update(hw, bswap, _mm_setzero_si128(), iv);
            let bit_len = (iv.len() as u64).wrapping_mul(8);
            let mut len_blk = [0u8; 16];
            len_blk[8..16].copy_from_slice(&bit_len.to_be_bytes());
            let lb = _mm_shuffle_epi8(_mm_loadu_si128(len_blk.as_ptr() as *const __m128i), bswap);
            y = gf128_mul_ref(_mm_xor_si128(y, lb), hw.h[0]);
            let mut out = [0u8; 16];
            _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, _mm_shuffle_epi8(y, bswap));
            out
        }
    }

    /// Pure zero-spill 256-bit VPCLMULQDQ 8-way GHASH loop (5 YMM regs live, fits in uop cache!).
    #[target_feature(enable = "avx2,vpclmulqdq,aes,pclmulqdq,sse4.1,ssse3")]
    unsafe fn ghash_vaes256_loop(
        hw: &HwAes,
        bswap256: __m256i,
        mut y: __m128i,
        ct_ptr: *const u8,
        done: usize,
    ) -> __m128i {
        let h256 = &hw.h256;
        let hx256 = &hw.hx256;
        let mut j = 0usize;
        while j < done {
            let r0 = _mm256_xor_si256(
                _mm256_shuffle_epi8(_mm256_loadu_si256(ct_ptr.add(j) as *const __m256i), bswap256),
                _mm256_zextsi128_si256(y),
            );
            let mut lo = _mm256_clmulepi64_epi128::<0x00>(r0, h256[0]);
            let mut hi = _mm256_clmulepi64_epi128::<0x11>(r0, h256[0]);
            let mut mr = _mm256_clmulepi64_epi128::<0x00>(
                _mm256_xor_si256(r0, _mm256_srli_si256::<8>(r0)),
                hx256[0],
            );

            macro_rules! acc256 {
                ($off:expr, $k:expr) => {{
                    let av = _mm256_shuffle_epi8(
                        _mm256_loadu_si256(ct_ptr.add(j + $off) as *const __m256i),
                        bswap256,
                    );
                    lo = _mm256_xor_si256(lo, _mm256_clmulepi64_epi128::<0x00>(av, h256[$k]));
                    hi = _mm256_xor_si256(hi, _mm256_clmulepi64_epi128::<0x11>(av, h256[$k]));
                    let ax = _mm256_xor_si256(av, _mm256_srli_si256::<8>(av));
                    mr = _mm256_xor_si256(mr, _mm256_clmulepi64_epi128::<0x00>(ax, hx256[$k]));
                }};
            }
            acc256!(32, 1);
            acc256!(64, 2);
            acc256!(96, 3);

            let lo128 = _mm_xor_si128(_mm256_castsi256_si128(lo), _mm256_extracti128_si256::<1>(lo));
            let hi128 = _mm_xor_si128(_mm256_castsi256_si128(hi), _mm256_extracti128_si256::<1>(hi));
            let mr128 = _mm_xor_si128(_mm256_castsi256_si128(mr), _mm256_extracti128_si256::<1>(mr));
            y = kfinish_in!(lo128, hi128, mr128);
            j += 128;
        }
        y
    }

    /// Zero-spill 2-pass 256-bit VAES CTR + 8-way VPCLMULQDQ GHASH for GCM encrypt:
    /// Keeping CTR (7 YMM regs) and GHASH (5 YMM regs) in separate tight loops eliminates ALL
    /// register spills while keeping 4K/64K buffers 100% L1D/L2 hot (~0.23 ms / 2 MB!).
    #[target_feature(enable = "avx2,vaes,vpclmulqdq,aes,pclmulqdq,sse4.1,ssse3")]
    unsafe fn gcm_encrypt_vaes256_body(
        hw: &HwAes,
        bswap: __m128i,
        ctr_le: __m128i,
        y: __m128i,
        in_ptr: *const u8,
        out_ptr: *mut u8,
        n: usize,
    ) -> (usize, __m128i, __m128i) {
        let rk = &hw.erk256;
        let bswap256 = _mm256_broadcastsi128_si256(bswap);
        let one128 = _mm_set_epi32(0, 0, 0, 1);
        let two256 = _mm256_set_epi32(0, 0, 0, 2, 0, 0, 0, 2);
        let mut ctr256 = _mm256_set_m128i(_mm_add_epi32(ctr_le, one128), ctr_le);

        macro_rules! vr4 {
            ($b0:ident, $b1:ident, $b2:ident, $b3:ident, $r:expr) => {{
                let kr = rk[$r];
                $b0 = _mm256_aesenc_epi128($b0, kr);
                $b1 = _mm256_aesenc_epi128($b1, kr);
                $b2 = _mm256_aesenc_epi128($b2, kr);
                $b3 = _mm256_aesenc_epi128($b3, kr);
            }};
        }

        let mut i = 0usize;
        if hw.rounds == 14 {
            while i + 128 <= n {
                let mut b0 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b1 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b2 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b3 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                vr4!(b0, b1, b2, b3, 1); vr4!(b0, b1, b2, b3, 2); vr4!(b0, b1, b2, b3, 3);
                vr4!(b0, b1, b2, b3, 4); vr4!(b0, b1, b2, b3, 5); vr4!(b0, b1, b2, b3, 6);
                vr4!(b0, b1, b2, b3, 7); vr4!(b0, b1, b2, b3, 8); vr4!(b0, b1, b2, b3, 9);
                vr4!(b0, b1, b2, b3, 10); vr4!(b0, b1, b2, b3, 11); vr4!(b0, b1, b2, b3, 12);
                vr4!(b0, b1, b2, b3, 13);
                let kl = rk[14];
                _mm256_storeu_si256(out_ptr.add(i) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i) as *const __m256i), _mm256_aesenclast_epi128(b0, kl)));
                _mm256_storeu_si256(out_ptr.add(i + 32) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i), _mm256_aesenclast_epi128(b1, kl)));
                _mm256_storeu_si256(out_ptr.add(i + 64) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 64) as *const __m256i), _mm256_aesenclast_epi128(b2, kl)));
                _mm256_storeu_si256(out_ptr.add(i + 96) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 96) as *const __m256i), _mm256_aesenclast_epi128(b3, kl)));
                i += 128;
            }
        } else {
            while i + 128 <= n {
                let mut b0 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b1 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b2 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b3 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                for r in 1..hw.rounds {
                    vr4!(b0, b1, b2, b3, r);
                }
                let kl = rk[hw.rounds];
                _mm256_storeu_si256(out_ptr.add(i) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i) as *const __m256i), _mm256_aesenclast_epi128(b0, kl)));
                _mm256_storeu_si256(out_ptr.add(i + 32) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i), _mm256_aesenclast_epi128(b1, kl)));
                _mm256_storeu_si256(out_ptr.add(i + 64) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 64) as *const __m256i), _mm256_aesenclast_epi128(b2, kl)));
                _mm256_storeu_si256(out_ptr.add(i + 96) as *mut __m256i, _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 96) as *const __m256i), _mm256_aesenclast_epi128(b3, kl)));
                i += 128;
            }
        }
        let next_y = ghash_vaes256_loop(hw, bswap256, y, out_ptr, i);
        (i, _mm256_castsi256_si128(ctr256), next_y)
    }

    /// Zero-spill 2-pass 256-bit VAES CTR + 8-way VPCLMULQDQ GHASH for GCM decrypt (+ free ASCII check!).
    #[target_feature(enable = "avx2,vaes,vpclmulqdq,aes,pclmulqdq,sse4.1,ssse3")]
    unsafe fn gcm_decrypt_vaes256_body(
        hw: &HwAes,
        bswap: __m128i,
        ctr_le: __m128i,
        y: __m128i,
        in_ptr: *const u8,
        out_ptr: *mut u8,
        n: usize,
    ) -> (usize, __m128i, __m128i, __m128i) {
        let rk = &hw.erk256;
        let bswap256 = _mm256_broadcastsi128_si256(bswap);
        let one128 = _mm_set_epi32(0, 0, 0, 1);
        let two256 = _mm256_set_epi32(0, 0, 0, 2, 0, 0, 0, 2);
        let mut ctr256 = _mm256_set_m128i(_mm_add_epi32(ctr_le, one128), ctr_le);
        let mut ascii_or256 = _mm256_setzero_si256();

        macro_rules! vr4 {
            ($b0:ident, $b1:ident, $b2:ident, $b3:ident, $r:expr) => {{
                let kr = rk[$r];
                $b0 = _mm256_aesenc_epi128($b0, kr);
                $b1 = _mm256_aesenc_epi128($b1, kr);
                $b2 = _mm256_aesenc_epi128($b2, kr);
                $b3 = _mm256_aesenc_epi128($b3, kr);
            }};
        }

        let mut i = 0usize;
        if hw.rounds == 14 {
            while i + 128 <= n {
                let mut b0 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b1 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b2 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b3 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                vr4!(b0, b1, b2, b3, 1); vr4!(b0, b1, b2, b3, 2); vr4!(b0, b1, b2, b3, 3);
                vr4!(b0, b1, b2, b3, 4); vr4!(b0, b1, b2, b3, 5); vr4!(b0, b1, b2, b3, 6);
                vr4!(b0, b1, b2, b3, 7); vr4!(b0, b1, b2, b3, 8); vr4!(b0, b1, b2, b3, 9);
                vr4!(b0, b1, b2, b3, 10); vr4!(b0, b1, b2, b3, 11); vr4!(b0, b1, b2, b3, 12);
                vr4!(b0, b1, b2, b3, 13);
                let kl = rk[14];
                let p0 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i) as *const __m256i), _mm256_aesenclast_epi128(b0, kl));
                let p1 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i), _mm256_aesenclast_epi128(b1, kl));
                let p2 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 64) as *const __m256i), _mm256_aesenclast_epi128(b2, kl));
                let p3 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 96) as *const __m256i), _mm256_aesenclast_epi128(b3, kl));
                _mm256_storeu_si256(out_ptr.add(i) as *mut __m256i, p0);
                _mm256_storeu_si256(out_ptr.add(i + 32) as *mut __m256i, p1);
                _mm256_storeu_si256(out_ptr.add(i + 64) as *mut __m256i, p2);
                _mm256_storeu_si256(out_ptr.add(i + 96) as *mut __m256i, p3);
                ascii_or256 = _mm256_or_si256(
                    ascii_or256,
                    _mm256_or_si256(_mm256_or_si256(p0, p1), _mm256_or_si256(p2, p3)),
                );
                i += 128;
            }
        } else {
            while i + 128 <= n {
                let mut b0 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b1 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b2 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                let mut b3 = _mm256_xor_si256(_mm256_shuffle_epi8(ctr256, bswap256), rk[0]);
                ctr256 = _mm256_add_epi32(ctr256, two256);
                for r in 1..hw.rounds {
                    vr4!(b0, b1, b2, b3, r);
                }
                let kl = rk[hw.rounds];
                let p0 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i) as *const __m256i), _mm256_aesenclast_epi128(b0, kl));
                let p1 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i), _mm256_aesenclast_epi128(b1, kl));
                let p2 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 64) as *const __m256i), _mm256_aesenclast_epi128(b2, kl));
                let p3 = _mm256_xor_si256(_mm256_loadu_si256(in_ptr.add(i + 96) as *const __m256i), _mm256_aesenclast_epi128(b3, kl));
                _mm256_storeu_si256(out_ptr.add(i) as *mut __m256i, p0);
                _mm256_storeu_si256(out_ptr.add(i + 32) as *mut __m256i, p1);
                _mm256_storeu_si256(out_ptr.add(i + 64) as *mut __m256i, p2);
                _mm256_storeu_si256(out_ptr.add(i + 96) as *mut __m256i, p3);
                ascii_or256 = _mm256_or_si256(
                    ascii_or256,
                    _mm256_or_si256(_mm256_or_si256(p0, p1), _mm256_or_si256(p2, p3)),
                );
                i += 128;
            }
        }
        let next_y = ghash_vaes256_loop(hw, bswap256, y, in_ptr, i);
        let ascii_or = _mm_or_si128(
            _mm256_castsi256_si128(ascii_or256),
            _mm256_extracti128_si256::<1>(ascii_or256),
        );
        (i, _mm256_castsi256_si128(ctr256), next_y, ascii_or)
    }

    /// 256-bit VAES 128-byte core for CBC decrypt using precomputed `hw.drk256` (+ free ASCII check!).
    #[target_feature(enable = "avx2,vaes,aes,sse4.1,ssse3")]
    unsafe fn cbc_decrypt_vaes256_body(
        hw: &HwAes,
        mut prev: __m128i,
        in_ptr: *const u8,
        out_ptr: *mut u8,
        n: usize,
    ) -> (usize, __m128i, __m128i) {
        let dk = &hw.drk256;
        let mut ascii_or256 = _mm256_setzero_si256();
        let mut i = 0usize;
        if hw.rounds == 14 {
            while i + 128 <= n {
                let c0 = _mm256_loadu_si256(in_ptr.add(i) as *const __m256i);
                let c1 = _mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i);
                let c2 = _mm256_loadu_si256(in_ptr.add(i + 64) as *const __m256i);
                let c3 = _mm256_loadu_si256(in_ptr.add(i + 96) as *const __m256i);
                let k0 = dk[0];
                let mut d0 = _mm256_xor_si256(c0, k0);
                let mut d1 = _mm256_xor_si256(c1, k0);
                let mut d2 = _mm256_xor_si256(c2, k0);
                let mut d3 = _mm256_xor_si256(c3, k0);
                macro_rules! vdr {
                    ($r:expr) => {{
                        let kr = dk[$r];
                        d0 = _mm256_aesdec_epi128(d0, kr);
                        d1 = _mm256_aesdec_epi128(d1, kr);
                        d2 = _mm256_aesdec_epi128(d2, kr);
                        d3 = _mm256_aesdec_epi128(d3, kr);
                    }};
                }
                vdr!(1); vdr!(2); vdr!(3); vdr!(4); vdr!(5); vdr!(6); vdr!(7);
                vdr!(8); vdr!(9); vdr!(10); vdr!(11); vdr!(12); vdr!(13);
                let kl = dk[14];
                let p0 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d0, kl), _mm256_set_m128i(_mm256_castsi256_si128(c0), prev));
                let p1 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d1, kl), _mm256_loadu_si256(in_ptr.add(i + 16) as *const __m256i));
                let p2 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d2, kl), _mm256_loadu_si256(in_ptr.add(i + 48) as *const __m256i));
                let p3 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d3, kl), _mm256_loadu_si256(in_ptr.add(i + 80) as *const __m256i));
                _mm256_storeu_si256(out_ptr.add(i) as *mut __m256i, p0);
                _mm256_storeu_si256(out_ptr.add(i + 32) as *mut __m256i, p1);
                _mm256_storeu_si256(out_ptr.add(i + 64) as *mut __m256i, p2);
                _mm256_storeu_si256(out_ptr.add(i + 96) as *mut __m256i, p3);
                ascii_or256 = _mm256_or_si256(ascii_or256, _mm256_or_si256(_mm256_or_si256(p0, p1), _mm256_or_si256(p2, p3)));
                prev = _mm256_extracti128_si256::<1>(c3);
                i += 128;
            }
        } else {
            while i + 128 <= n {
                let c0 = _mm256_loadu_si256(in_ptr.add(i) as *const __m256i);
                let c1 = _mm256_loadu_si256(in_ptr.add(i + 32) as *const __m256i);
                let c2 = _mm256_loadu_si256(in_ptr.add(i + 64) as *const __m256i);
                let c3 = _mm256_loadu_si256(in_ptr.add(i + 96) as *const __m256i);
                let k0 = dk[0];
                let mut d0 = _mm256_xor_si256(c0, k0);
                let mut d1 = _mm256_xor_si256(c1, k0);
                let mut d2 = _mm256_xor_si256(c2, k0);
                let mut d3 = _mm256_xor_si256(c3, k0);
                for r in 1..hw.rounds {
                    let kr = dk[r];
                    d0 = _mm256_aesdec_epi128(d0, kr);
                    d1 = _mm256_aesdec_epi128(d1, kr);
                    d2 = _mm256_aesdec_epi128(d2, kr);
                    d3 = _mm256_aesdec_epi128(d3, kr);
                }
                let kl = dk[hw.rounds];
                let p0 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d0, kl), _mm256_set_m128i(_mm256_castsi256_si128(c0), prev));
                let p1 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d1, kl), _mm256_loadu_si256(in_ptr.add(i + 16) as *const __m256i));
                let p2 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d2, kl), _mm256_loadu_si256(in_ptr.add(i + 48) as *const __m256i));
                let p3 = _mm256_xor_si256(_mm256_aesdeclast_epi128(d3, kl), _mm256_loadu_si256(in_ptr.add(i + 80) as *const __m256i));
                _mm256_storeu_si256(out_ptr.add(i) as *mut __m256i, p0);
                _mm256_storeu_si256(out_ptr.add(i + 32) as *mut __m256i, p1);
                _mm256_storeu_si256(out_ptr.add(i + 64) as *mut __m256i, p2);
                _mm256_storeu_si256(out_ptr.add(i + 96) as *mut __m256i, p3);
                ascii_or256 = _mm256_or_si256(ascii_or256, _mm256_or_si256(_mm256_or_si256(p0, p1), _mm256_or_si256(p2, p3)));
                prev = _mm256_extracti128_si256::<1>(c3);
                i += 128;
            }
        }
        let ascii_or = _mm_or_si128(
            _mm256_castsi256_si128(ascii_or256),
            _mm256_extracti128_si256::<1>(ascii_or256),
        );
        (i, prev, ascii_or)
    }

    /// Fused 1-pass AES-GCM encrypt: 8-way pipelined AES-NI CTR + 8-way aggregated Karatsuba GHASH
    /// (uses 256-bit VAES+VPCLMULQDQ when available, falling back to 128-bit VEX AES-NI+PCLMULQDQ!).
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn gcm_encrypt_fused_hw(
        hw: &HwAes,
        bswap: __m128i,
        j0: &[u8; 16],
        aad: &[u8],
        plaintext: &[u8],
        out: &mut Vec<u8>,
    ) -> [u8; 16] {
        let n = plaintext.len();
        out.clear();
        out.reserve(n);
        let out_ptr = out.as_mut_ptr();
        let in_ptr = plaintext.as_ptr();

        let mut y = ghash_update(hw, bswap, _mm_setzero_si128(), aad);
        let mut cb = *j0;
        super::gcm_inc32(&mut cb);
        let mut ctr_le = _mm_shuffle_epi8(_mm_loadu_si128(cb.as_ptr() as *const __m128i), bswap);
        let one = _mm_set_epi32(0, 0, 0, 1);

        let mut i = 0usize;
        if n >= 128 && vaes_supported() {
            let (done, next_ctr, next_y) = gcm_encrypt_vaes256_body(hw, bswap, ctr_le, y, in_ptr, out_ptr, n);
            i = done;
            ctr_le = next_ctr;
            y = next_y;
        }
        while i + 128 <= n {
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c1 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c2 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c3 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c4 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c5 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c6 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c7 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);

            let ks = enc8_in!(hw, [c0, c1, c2, c3, c4, c5, c6, c7]);
            let ct0 = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(i) as *const __m128i), ks[0]);
            _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, ct0);
            let (mut lo, mut hi, mut mr) =
                kstep_in!(_mm_xor_si128(y, _mm_shuffle_epi8(ct0, bswap)), hw.h[7], hw.hx[7]);
            macro_rules! enc_acc {
                ($idx:expr, $p:expr) => {{
                    let off = i + $idx * 16;
                    let ct = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(off) as *const __m128i), ks[$idx]);
                    _mm_storeu_si128(out_ptr.add(off) as *mut __m128i, ct);
                    let (l, h, m) = kstep_in!(_mm_shuffle_epi8(ct, bswap), hw.h[$p], hw.hx[$p]);
                    lo = _mm_xor_si128(lo, l);
                    hi = _mm_xor_si128(hi, h);
                    mr = _mm_xor_si128(mr, m);
                }};
            }
            enc_acc!(1, 6);
            enc_acc!(2, 5);
            enc_acc!(3, 4);
            enc_acc!(4, 3);
            enc_acc!(5, 2);
            enc_acc!(6, 1);
            enc_acc!(7, 0);
            y = kfinish_in!(lo, hi, mr);
            i += 128;
        }
        while i + 64 <= n {
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c1 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c2 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c3 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);

            let (k0, k1, k2, k3) = enc4(hw, c0, c1, c2, c3);
            let ct0 = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(i) as *const __m128i), k0);
            let ct1 = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i), k1);
            let ct2 = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i), k2);
            let ct3 = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i), k3);
            _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, ct0);
            _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, ct1);
            _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, ct2);
            _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, ct3);
            y = ghash4_ref(
                hw,
                y,
                _mm_shuffle_epi8(ct0, bswap),
                _mm_shuffle_epi8(ct1, bswap),
                _mm_shuffle_epi8(ct2, bswap),
                _mm_shuffle_epi8(ct3, bswap),
            );
            i += 64;
        }
        while i + 16 <= n {
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let k0 = enc1(hw, c0);
            let ct0 = _mm_xor_si128(_mm_loadu_si128(in_ptr.add(i) as *const __m128i), k0);
            _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, ct0);
            y = gf128_mul_ref(_mm_xor_si128(y, _mm_shuffle_epi8(ct0, bswap)), hw.h[0]);
            i += 16;
        }
        if i < n {
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            let k0 = enc1(hw, c0);
            let mut ks = [0u8; 16];
            _mm_storeu_si128(ks.as_mut_ptr() as *mut __m128i, k0);
            let mut pad = [0u8; 16];
            let rem = n - i;
            for j in 0..rem {
                let b = *in_ptr.add(i + j) ^ ks[j];
                *out_ptr.add(i + j) = b;
                pad[j] = b;
            }
            let blk = _mm_shuffle_epi8(_mm_loadu_si128(pad.as_ptr() as *const __m128i), bswap);
            y = gf128_mul_ref(_mm_xor_si128(y, blk), hw.h[0]);
        }
        out.set_len(n);

        let mut len_blk = [0u8; 16];
        len_blk[0..8].copy_from_slice(&((aad.len() as u64).wrapping_mul(8)).to_be_bytes());
        len_blk[8..16].copy_from_slice(&((n as u64).wrapping_mul(8)).to_be_bytes());
        let lb = _mm_shuffle_epi8(_mm_loadu_si128(len_blk.as_ptr() as *const __m128i), bswap);
        y = gf128_mul_ref(_mm_xor_si128(y, lb), hw.h[0]);
        let s = _mm_shuffle_epi8(y, bswap);
        let e_j0 = enc1(hw, _mm_loadu_si128(j0.as_ptr() as *const __m128i));
        let mut tag = [0u8; 16];
        _mm_storeu_si128(tag.as_mut_ptr() as *mut __m128i, _mm_xor_si128(s, e_j0));
        tag
    }

    /// Fused 1-pass AES-GCM decrypt: 8-way pipelined AES-NI CTR + 8-way aggregated Karatsuba GHASH
    /// + free in-register ASCII check, verifying the auth tag in constant time BEFORE returning plaintext!
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    unsafe fn gcm_decrypt_fused_hw(
        hw: &HwAes,
        bswap: __m128i,
        j0: &[u8; 16],
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Option<(Vec<u8>, bool)> {
        let n = ciphertext.len();
        let mut out: Vec<u8> = Vec::with_capacity(n);
        let out_ptr = out.as_mut_ptr();
        let in_ptr = ciphertext.as_ptr();

        let mut y = ghash_update(hw, bswap, _mm_setzero_si128(), aad);
        let mut cb = *j0;
        super::gcm_inc32(&mut cb);
        let mut ctr_le = _mm_shuffle_epi8(_mm_loadu_si128(cb.as_ptr() as *const __m128i), bswap);
        let one = _mm_set_epi32(0, 0, 0, 1);
        let mut ascii_or = _mm_setzero_si128();
        let mut tail_or = 0u8;

        let mut i = 0usize;
        if n >= 128 && vaes_supported() {
            let (done, next_ctr, next_y, or_v) =
                gcm_decrypt_vaes256_body(hw, bswap, ctr_le, y, in_ptr, out_ptr, n);
            i = done;
            ctr_le = next_ctr;
            y = next_y;
            ascii_or = or_v;
        }
        while i + 128 <= n {
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c1 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c2 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c3 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c4 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c5 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c6 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c7 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);

            let ks = enc8_in!(hw, [c0, c1, c2, c3, c4, c5, c6, c7]);
            let ct0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
            let p0 = _mm_xor_si128(ct0, ks[0]);
            _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, p0);
            let mut or_a = p0;
            let (mut lo, mut hi, mut mr) =
                kstep_in!(_mm_xor_si128(y, _mm_shuffle_epi8(ct0, bswap)), hw.h[7], hw.hx[7]);
            macro_rules! dec_acc {
                ($idx:expr, $p:expr) => {{
                    let off = i + $idx * 16;
                    let ct = _mm_loadu_si128(in_ptr.add(off) as *const __m128i);
                    let pt = _mm_xor_si128(ct, ks[$idx]);
                    _mm_storeu_si128(out_ptr.add(off) as *mut __m128i, pt);
                    or_a = _mm_or_si128(or_a, pt);
                    let (l, h, m) = kstep_in!(_mm_shuffle_epi8(ct, bswap), hw.h[$p], hw.hx[$p]);
                    lo = _mm_xor_si128(lo, l);
                    hi = _mm_xor_si128(hi, h);
                    mr = _mm_xor_si128(mr, m);
                }};
            }
            dec_acc!(1, 6);
            dec_acc!(2, 5);
            dec_acc!(3, 4);
            dec_acc!(4, 3);
            dec_acc!(5, 2);
            dec_acc!(6, 1);
            dec_acc!(7, 0);
            ascii_or = _mm_or_si128(ascii_or, or_a);
            y = kfinish_in!(lo, hi, mr);
            i += 128;
        }
        while i + 64 <= n {
            let ct0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
            let ct1 = _mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i);
            let ct2 = _mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i);
            let ct3 = _mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i);

            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c1 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c2 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let c3 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);

            let (k0, k1, k2, k3) = enc4(hw, c0, c1, c2, c3);
            let p0 = _mm_xor_si128(ct0, k0);
            let p1 = _mm_xor_si128(ct1, k1);
            let p2 = _mm_xor_si128(ct2, k2);
            let p3 = _mm_xor_si128(ct3, k3);
            ascii_or = _mm_or_si128(ascii_or, _mm_or_si128(_mm_or_si128(p0, p1), _mm_or_si128(p2, p3)));
            _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, p0);
            _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, p1);
            _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, p2);
            _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, p3);
            y = ghash4_ref(
                hw,
                y,
                _mm_shuffle_epi8(ct0, bswap),
                _mm_shuffle_epi8(ct1, bswap),
                _mm_shuffle_epi8(ct2, bswap),
                _mm_shuffle_epi8(ct3, bswap),
            );
            i += 64;
        }
        while i + 16 <= n {
            let ct0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            ctr_le = _mm_add_epi32(ctr_le, one);
            let k0 = enc1(hw, c0);
            let p0 = _mm_xor_si128(ct0, k0);
            ascii_or = _mm_or_si128(ascii_or, p0);
            _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, p0);
            y = gf128_mul_ref(_mm_xor_si128(y, _mm_shuffle_epi8(ct0, bswap)), hw.h[0]);
            i += 16;
        }
        if i < n {
            let c0 = _mm_shuffle_epi8(ctr_le, bswap);
            let k0 = enc1(hw, c0);
            let mut ks = [0u8; 16];
            _mm_storeu_si128(ks.as_mut_ptr() as *mut __m128i, k0);
            let mut pad = [0u8; 16];
            let rem = n - i;
            for j in 0..rem {
                let c = *in_ptr.add(i + j);
                pad[j] = c;
                let p = c ^ ks[j];
                tail_or |= p;
                *out_ptr.add(i + j) = p;
            }
            let blk = _mm_shuffle_epi8(_mm_loadu_si128(pad.as_ptr() as *const __m128i), bswap);
            y = gf128_mul_ref(_mm_xor_si128(y, blk), hw.h[0]);
        }
        out.set_len(n);

        let mut len_blk = [0u8; 16];
        len_blk[0..8].copy_from_slice(&((aad.len() as u64).wrapping_mul(8)).to_be_bytes());
        len_blk[8..16].copy_from_slice(&((n as u64).wrapping_mul(8)).to_be_bytes());
        let lb = _mm_shuffle_epi8(_mm_loadu_si128(len_blk.as_ptr() as *const __m128i), bswap);
        y = gf128_mul_ref(_mm_xor_si128(y, lb), hw.h[0]);
        let s = _mm_shuffle_epi8(y, bswap);
        let e_j0 = enc1(hw, _mm_loadu_si128(j0.as_ptr() as *const __m128i));
        let mut expected = [0u8; 16];
        _mm_storeu_si128(expected.as_mut_ptr() as *mut __m128i, _mm_xor_si128(s, e_j0));

        let mut diff = 0u8;
        for j in 0..tag.len() {
            diff |= expected[j] ^ tag[j];
        }
        if diff != 0 {
            return None;
        }
        let is_ascii = _mm_movemask_epi8(ascii_or) == 0 && (tail_or & 0x80) == 0;
        Some((out, is_ascii))
    }

    #[inline]
    fn pkcs7_unpad_in_place(mut out: Vec<u8>) -> Option<Vec<u8>> {
        if out.is_empty() || out.len() % 16 != 0 {
            return None;
        }
        let pad = *out.last()? as usize;
        if pad == 0 || pad > 16 || pad > out.len() {
            return None;
        }
        let mut diff = 0u8;
        for &b in &out[out.len() - pad..] {
            diff |= b ^ (pad as u8);
        }
        if diff != 0 {
            return None;
        }
        out.truncate(out.len() - pad);
        Some(out)
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    pub(super) unsafe fn aes_encrypt_hw_into(
        key_len: usize,
        mode: AesMode,
        plaintext: &[u8],
        key: &[u8],
        iv: &[u8],
        options: u32,
        aad: &[u8],
        tag_len: usize,
        out: &mut Vec<u8>,
    ) -> Option<Option<([u8; 16], usize)>> {
        let zero_pad = (options & 2) != 0;
        with_cached_key(key, key_len, false, mode == AesMode::Gcm, |hw| match mode {
            AesMode::Cbc => {
                if zero_pad && plaintext.len() % 16 != 0 {
                    return None;
                }
                let full_len = (plaintext.len() / 16) * 16;
                let total_len = if zero_pad { plaintext.len() } else { full_len + 16 };
                let iv16 = pad_iv16(iv);
                let mut prev = _mm_loadu_si128(iv16.as_ptr() as *const __m128i);
                out.clear();
                out.reserve(total_len);
                let out_ptr = out.as_mut_ptr();
                let in_ptr = plaintext.as_ptr();
                let mut i = 0;
                if hw.rounds == 14 {
                    // Hoist all 15 round keys into XMM registers so the serial CBC chain has ZERO key loads!
                    let (k0, k1, k2, k3) = (hw.erk[0], hw.erk[1], hw.erk[2], hw.erk[3]);
                    let (k4, k5, k6, k7) = (hw.erk[4], hw.erk[5], hw.erk[6], hw.erk[7]);
                    let (k8, k9, k10, k11) = (hw.erk[8], hw.erk[9], hw.erk[10], hw.erk[11]);
                    let (k12, k13, k14) = (hw.erk[12], hw.erk[13], hw.erk[14]);
                    while i < full_len {
                        let pt = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                        let mut b = _mm_xor_si128(_mm_xor_si128(pt, prev), k0);
                        b = _mm_aesenc_si128(b, k1);
                        b = _mm_aesenc_si128(b, k2);
                        b = _mm_aesenc_si128(b, k3);
                        b = _mm_aesenc_si128(b, k4);
                        b = _mm_aesenc_si128(b, k5);
                        b = _mm_aesenc_si128(b, k6);
                        b = _mm_aesenc_si128(b, k7);
                        b = _mm_aesenc_si128(b, k8);
                        b = _mm_aesenc_si128(b, k9);
                        b = _mm_aesenc_si128(b, k10);
                        b = _mm_aesenc_si128(b, k11);
                        b = _mm_aesenc_si128(b, k12);
                        b = _mm_aesenc_si128(b, k13);
                        prev = _mm_aesenclast_si128(b, k14);
                        _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, prev);
                        i += 16;
                    }
                } else if hw.rounds == 10 {
                    let (k0, k1, k2, k3) = (hw.erk[0], hw.erk[1], hw.erk[2], hw.erk[3]);
                    let (k4, k5, k6, k7) = (hw.erk[4], hw.erk[5], hw.erk[6], hw.erk[7]);
                    let (k8, k9, k10) = (hw.erk[8], hw.erk[9], hw.erk[10]);
                    while i < full_len {
                        let pt = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                        let mut b = _mm_xor_si128(_mm_xor_si128(pt, prev), k0);
                        b = _mm_aesenc_si128(b, k1);
                        b = _mm_aesenc_si128(b, k2);
                        b = _mm_aesenc_si128(b, k3);
                        b = _mm_aesenc_si128(b, k4);
                        b = _mm_aesenc_si128(b, k5);
                        b = _mm_aesenc_si128(b, k6);
                        b = _mm_aesenc_si128(b, k7);
                        b = _mm_aesenc_si128(b, k8);
                        b = _mm_aesenc_si128(b, k9);
                        prev = _mm_aesenclast_si128(b, k10);
                        _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, prev);
                        i += 16;
                    }
                } else {
                    while i < full_len {
                        let pt = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                        prev = enc1(hw, _mm_xor_si128(pt, prev));
                        _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, prev);
                        i += 16;
                    }
                }
                if !zero_pad {
                    let rem = plaintext.len() - full_len;
                    let pad_b = (16 - rem) as u8;
                    let mut last = [pad_b; 16];
                    last[..rem].copy_from_slice(&plaintext[full_len..]);
                    let pt = _mm_loadu_si128(last.as_ptr() as *const __m128i);
                    prev = enc1(hw, _mm_xor_si128(pt, prev));
                    _mm_storeu_si128(out_ptr.add(full_len) as *mut __m128i, prev);
                }
                out.set_len(total_len);
                Some(None)
            }
            AesMode::Ecb => {
                if zero_pad && plaintext.len() % 16 != 0 {
                    return None;
                }
                let full_len = (plaintext.len() / 16) * 16;
                let total_len = if zero_pad { plaintext.len() } else { full_len + 16 };
                out.clear();
                out.reserve(total_len);
                let out_ptr = out.as_mut_ptr();
                let in_ptr = plaintext.as_ptr();
                let mut i = 0;
                while i + 64 <= full_len {
                    let (c0, c1, c2, c3) = enc4(
                        hw,
                        _mm_loadu_si128(in_ptr.add(i) as *const __m128i),
                        _mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i),
                        _mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i),
                        _mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i),
                    );
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, c0);
                    _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, c1);
                    _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, c2);
                    _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, c3);
                    i += 64;
                }
                while i < full_len {
                    let c0 = enc1(hw, _mm_loadu_si128(in_ptr.add(i) as *const __m128i));
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, c0);
                    i += 16;
                }
                if !zero_pad {
                    let rem = plaintext.len() - full_len;
                    let pad_b = (16 - rem) as u8;
                    let mut last = [pad_b; 16];
                    last[..rem].copy_from_slice(&plaintext[full_len..]);
                    let c0 = enc1(hw, _mm_loadu_si128(last.as_ptr() as *const __m128i));
                    _mm_storeu_si128(out_ptr.add(full_len) as *mut __m128i, c0);
                }
                out.set_len(total_len);
                Some(None)
            }
            AesMode::Ctr => {
                let mut ctr = pad_iv16(iv);
                let n = plaintext.len();
                out.clear();
                out.reserve(n);
                let out_ptr = out.as_mut_ptr();
                let in_ptr = plaintext.as_ptr();
                let mut i = 0;
                while i + 64 <= n {
                    let mut c1 = u128::from_be_bytes(ctr);
                    let b0 = ctr;
                    c1 = c1.wrapping_add(1);
                    let b1 = c1.to_be_bytes();
                    c1 = c1.wrapping_add(1);
                    let b2 = c1.to_be_bytes();
                    c1 = c1.wrapping_add(1);
                    let b3 = c1.to_be_bytes();
                    ctr = c1.wrapping_add(1).to_be_bytes();
                    let (k0, k1, k2, k3) = enc4(
                        hw,
                        _mm_loadu_si128(b0.as_ptr() as *const __m128i),
                        _mm_loadu_si128(b1.as_ptr() as *const __m128i),
                        _mm_loadu_si128(b2.as_ptr() as *const __m128i),
                        _mm_loadu_si128(b3.as_ptr() as *const __m128i),
                    );
                    let p0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                    let p1 = _mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i);
                    let p2 = _mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i);
                    let p3 = _mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i);
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, _mm_xor_si128(p0, k0));
                    _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, _mm_xor_si128(p1, k1));
                    _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, _mm_xor_si128(p2, k2));
                    _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, _mm_xor_si128(p3, k3));
                    i += 64;
                }
                while i < n {
                    let k0 = enc1(hw, _mm_loadu_si128(ctr.as_ptr() as *const __m128i));
                    ctr = u128::from_be_bytes(ctr).wrapping_add(1).to_be_bytes();
                    let take = (n - i).min(16);
                    if take == 16 {
                        let p0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                        _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, _mm_xor_si128(p0, k0));
                    } else {
                        let mut ks = [0u8; 16];
                        _mm_storeu_si128(ks.as_mut_ptr() as *mut __m128i, k0);
                        for j in 0..take {
                            *out_ptr.add(i + j) = *in_ptr.add(i + j) ^ ks[j];
                        }
                    }
                    i += take;
                }
                out.set_len(n);
                Some(None)
            }
            AesMode::Gcm => {
                if iv.is_empty() || !(4..=16).contains(&tag_len) {
                    return None;
                }
                let bswap = bswap_mask();
                let j0 = gcm_j0_hw(hw, bswap, iv);
                let full_tag = gcm_encrypt_fused_hw(hw, bswap, &j0, aad, plaintext, out);
                Some(Some((full_tag, tag_len)))
            }
        })
    }

    #[cfg(test)]
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    pub(super) unsafe fn aes_encrypt_hw(
        key_len: usize,
        mode: AesMode,
        plaintext: &[u8],
        key: &[u8],
        iv: &[u8],
        options: u32,
        aad: &[u8],
        tag_len: usize,
    ) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let tag = aes_encrypt_hw_into(key_len, mode, plaintext, key, iv, options, aad, tag_len, &mut out)?
            .map(|(t, n)| t[..n].to_vec());
        Some((out, tag))
    }

    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    pub(super) unsafe fn aes_decrypt_hw_with_ascii(
        key_len: usize,
        mode: AesMode,
        ciphertext: &[u8],
        key: &[u8],
        iv: &[u8],
        options: u32,
        aad: &[u8],
        tag: &[u8],
    ) -> Option<(Vec<u8>, bool)> {
        let need_dec = matches!(mode, AesMode::Cbc | AesMode::Ecb);
        let zero_pad = (options & 2) != 0;
        if mode == AesMode::Ctr {
            let mut out = Vec::new();
            aes_encrypt_hw_into(key_len, AesMode::Ctr, ciphertext, key, iv, options, aad, 16, &mut out)?;
            let ascii = out.is_ascii();
            return Some((out, ascii));
        }
        with_cached_key(key, key_len, need_dec, mode == AesMode::Gcm, |hw| match mode {
            AesMode::Cbc => {
                if ciphertext.len() % 16 != 0 {
                    return None;
                }
                if ciphertext.is_empty() {
                    return if zero_pad { Some((Vec::new(), true)) } else { None };
                }
                let n = ciphertext.len();
                let iv16 = pad_iv16(iv);
                let mut prev = _mm_loadu_si128(iv16.as_ptr() as *const __m128i);
                let mut out: Vec<u8> = Vec::with_capacity(n);
                let out_ptr = out.as_mut_ptr();
                let in_ptr = ciphertext.as_ptr();
                let mut ascii_or = _mm_setzero_si128();
                let mut i = 0;
                if n >= 128 && vaes_supported() {
                    let (done, next_prev, or_v) = cbc_decrypt_vaes256_body(hw, prev, in_ptr, out_ptr, n);
                    i = done;
                    prev = next_prev;
                    ascii_or = or_v;
                }
                while i + 128 <= n {
                    let c0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                    let c1 = _mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i);
                    let c2 = _mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i);
                    let c3 = _mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i);
                    let c4 = _mm_loadu_si128(in_ptr.add(i + 64) as *const __m128i);
                    let c5 = _mm_loadu_si128(in_ptr.add(i + 80) as *const __m128i);
                    let c6 = _mm_loadu_si128(in_ptr.add(i + 96) as *const __m128i);
                    let c7 = _mm_loadu_si128(in_ptr.add(i + 112) as *const __m128i);
                    let d = dec8(hw, [c0, c1, c2, c3, c4, c5, c6, c7]);
                    let p0 = _mm_xor_si128(d[0], prev);
                    let p1 = _mm_xor_si128(d[1], c0);
                    let p2 = _mm_xor_si128(d[2], c1);
                    let p3 = _mm_xor_si128(d[3], c2);
                    let p4 = _mm_xor_si128(d[4], c3);
                    let p5 = _mm_xor_si128(d[5], c4);
                    let p6 = _mm_xor_si128(d[6], c5);
                    let p7 = _mm_xor_si128(d[7], c6);
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, p0);
                    _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, p1);
                    _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, p2);
                    _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, p3);
                    _mm_storeu_si128(out_ptr.add(i + 64) as *mut __m128i, p4);
                    _mm_storeu_si128(out_ptr.add(i + 80) as *mut __m128i, p5);
                    _mm_storeu_si128(out_ptr.add(i + 96) as *mut __m128i, p6);
                    _mm_storeu_si128(out_ptr.add(i + 112) as *mut __m128i, p7);
                    ascii_or = _mm_or_si128(
                        ascii_or,
                        _mm_or_si128(
                            _mm_or_si128(_mm_or_si128(p0, p1), _mm_or_si128(p2, p3)),
                            _mm_or_si128(_mm_or_si128(p4, p5), _mm_or_si128(p6, p7)),
                        ),
                    );
                    prev = c7;
                    i += 128;
                }
                while i + 64 <= n {
                    let c0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                    let c1 = _mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i);
                    let c2 = _mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i);
                    let c3 = _mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i);
                    let (d0, d1, d2, d3) = dec4(hw, c0, c1, c2, c3);
                    let p0 = _mm_xor_si128(d0, prev);
                    let p1 = _mm_xor_si128(d1, c0);
                    let p2 = _mm_xor_si128(d2, c1);
                    let p3 = _mm_xor_si128(d3, c2);
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, p0);
                    _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, p1);
                    _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, p2);
                    _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, p3);
                    ascii_or = _mm_or_si128(ascii_or, _mm_or_si128(_mm_or_si128(p0, p1), _mm_or_si128(p2, p3)));
                    prev = c3;
                    i += 64;
                }
                while i < n {
                    let c0 = _mm_loadu_si128(in_ptr.add(i) as *const __m128i);
                    let d0 = dec1(hw, c0);
                    let p0 = _mm_xor_si128(d0, prev);
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, p0);
                    ascii_or = _mm_or_si128(ascii_or, p0);
                    prev = c0;
                    i += 16;
                }
                out.set_len(n);
                let out = if zero_pad { out } else { pkcs7_unpad_in_place(out)? };
                // Note: PKCS#7 padding bytes are in 1..=16 (always ASCII < 0x80), so `ascii_or` is exact!
                let is_ascii = _mm_movemask_epi8(ascii_or) == 0;
                Some((out, is_ascii))
            }
            AesMode::Ecb => {
                if ciphertext.len() % 16 != 0 {
                    return None;
                }
                if ciphertext.is_empty() {
                    return if zero_pad { Some((Vec::new(), true)) } else { None };
                }
                let n = ciphertext.len();
                let mut out: Vec<u8> = Vec::with_capacity(n);
                let out_ptr = out.as_mut_ptr();
                let in_ptr = ciphertext.as_ptr();
                let mut ascii_or = _mm_setzero_si128();
                let mut i = 0;
                while i + 64 <= n {
                    let (d0, d1, d2, d3) = dec4(
                        hw,
                        _mm_loadu_si128(in_ptr.add(i) as *const __m128i),
                        _mm_loadu_si128(in_ptr.add(i + 16) as *const __m128i),
                        _mm_loadu_si128(in_ptr.add(i + 32) as *const __m128i),
                        _mm_loadu_si128(in_ptr.add(i + 48) as *const __m128i),
                    );
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, d0);
                    _mm_storeu_si128(out_ptr.add(i + 16) as *mut __m128i, d1);
                    _mm_storeu_si128(out_ptr.add(i + 32) as *mut __m128i, d2);
                    _mm_storeu_si128(out_ptr.add(i + 48) as *mut __m128i, d3);
                    ascii_or = _mm_or_si128(ascii_or, _mm_or_si128(_mm_or_si128(d0, d1), _mm_or_si128(d2, d3)));
                    i += 64;
                }
                while i < n {
                    let d0 = dec1(hw, _mm_loadu_si128(in_ptr.add(i) as *const __m128i));
                    _mm_storeu_si128(out_ptr.add(i) as *mut __m128i, d0);
                    ascii_or = _mm_or_si128(ascii_or, d0);
                    i += 16;
                }
                out.set_len(n);
                let out = if zero_pad { out } else { pkcs7_unpad_in_place(out)? };
                let is_ascii = _mm_movemask_epi8(ascii_or) == 0;
                Some((out, is_ascii))
            }
            AesMode::Ctr => unreachable!(),
            AesMode::Gcm => {
                if iv.is_empty() || !(4..=16).contains(&tag.len()) {
                    return None;
                }
                let bswap = bswap_mask();
                let j0 = gcm_j0_hw(hw, bswap, iv);
                gcm_decrypt_fused_hw(hw, bswap, &j0, aad, ciphertext, tag)
            }
        })
    }

    #[cfg(test)]
    #[target_feature(enable = "aes,pclmulqdq,avx,sse4.1,ssse3")]
    pub(super) unsafe fn aes_decrypt_hw(
        key_len: usize,
        mode: AesMode,
        ciphertext: &[u8],
        key: &[u8],
        iv: &[u8],
        options: u32,
        aad: &[u8],
        tag: &[u8],
    ) -> Option<Vec<u8>> {
        aes_decrypt_hw_with_ascii(key_len, mode, ciphertext, key, iv, options, aad, tag).map(|(pt, _)| pt)
    }
}

/// Pure safe Rust encryption path (used on `safe-sandbox`, `wasm32`, and CPUs without AES-NI).
fn aes_encrypt_sw(
    key_len: usize,
    mode: AesMode,
    plaintext: &[u8],
    key: &[u8],
    iv: &[u8],
    options: u32,
    aad: &[u8],
    tag_len: usize,
) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let aes = AesKey::new(key, key_len, false);
    let zero_pad = (options & 2) != 0;

    match mode {
        AesMode::Cbc => {
            let input = if zero_pad {
                if plaintext.len() % 16 != 0 {
                    return None;
                }
                plaintext.to_vec()
            } else {
                pkcs7_pad(plaintext)
            };
            let mut prev = pad_iv16(iv);
            let mut out = Vec::with_capacity(input.len());
            for chunk in input.chunks_exact(16) {
                let mut blk = [0u8; 16];
                for i in 0..16 {
                    blk[i] = chunk[i] ^ prev[i];
                }
                let ct = aes.encrypt_block(&blk);
                out.extend_from_slice(&ct);
                prev = ct;
            }
            Some((out, None))
        }
        AesMode::Ecb => {
            let input = if zero_pad {
                if plaintext.len() % 16 != 0 {
                    return None;
                }
                plaintext.to_vec()
            } else {
                pkcs7_pad(plaintext)
            };
            let mut out = Vec::with_capacity(input.len());
            for chunk in input.chunks_exact(16) {
                let mut blk = [0u8; 16];
                blk.copy_from_slice(chunk);
                out.extend_from_slice(&aes.encrypt_block(&blk));
            }
            Some((out, None))
        }
        AesMode::Ctr => {
            let mut ctr = pad_iv16(iv);
            let mut out = Vec::with_capacity(plaintext.len());
            let mut i = 0;
            while i < plaintext.len() {
                let ks = aes.encrypt_block(&ctr);
                let take = (plaintext.len() - i).min(16);
                for j in 0..take {
                    out.push(plaintext[i + j] ^ ks[j]);
                }
                let next = u128::from_be_bytes(ctr).wrapping_add(1);
                ctr = next.to_be_bytes();
                i += take;
            }
            Some((out, None))
        }
        AesMode::Gcm => {
            if iv.is_empty() || !(4..=16).contains(&tag_len) {
                return None;
            }
            let h = u128::from_be_bytes(aes.encrypt_block(&[0u8; 16]));
            let gh = GhashTable::new(h);
            let j0 = gcm_j0(&gh, iv);
            let mut cb = j0;
            gcm_inc32(&mut cb);
            let ct = gcm_gctr(&aes, &cb, plaintext);
            let full_tag = gcm_tag(&aes, &gh, &j0, aad, &ct);
            Some((ct, Some(full_tag[..tag_len].to_vec())))
        }
    }
}

/// Pure safe Rust decryption path.
fn aes_decrypt_sw(
    key_len: usize,
    mode: AesMode,
    ciphertext: &[u8],
    key: &[u8],
    iv: &[u8],
    options: u32,
    aad: &[u8],
    tag: &[u8],
) -> Option<Vec<u8>> {
    let need_dec = matches!(mode, AesMode::Cbc | AesMode::Ecb);
    let aes = AesKey::new(key, key_len, need_dec);
    let zero_pad = (options & 2) != 0;

    match mode {
        AesMode::Cbc => {
            if ciphertext.len() % 16 != 0 {
                return None;
            }
            if ciphertext.is_empty() {
                return if zero_pad { Some(Vec::new()) } else { None };
            }
            let mut prev = pad_iv16(iv);
            let mut out = Vec::with_capacity(ciphertext.len());
            for chunk in ciphertext.chunks_exact(16) {
                let mut blk = [0u8; 16];
                blk.copy_from_slice(chunk);
                let dec = aes.decrypt_block(&blk);
                for i in 0..16 {
                    out.push(dec[i] ^ prev[i]);
                }
                prev = blk;
            }
            if zero_pad { Some(out) } else { pkcs7_unpad(&out) }
        }
        AesMode::Ecb => {
            if ciphertext.len() % 16 != 0 {
                return None;
            }
            if ciphertext.is_empty() {
                return if zero_pad { Some(Vec::new()) } else { None };
            }
            let mut out = Vec::with_capacity(ciphertext.len());
            for chunk in ciphertext.chunks_exact(16) {
                let mut blk = [0u8; 16];
                blk.copy_from_slice(chunk);
                out.extend_from_slice(&aes.decrypt_block(&blk));
            }
            if zero_pad { Some(out) } else { pkcs7_unpad(&out) }
        }
        AesMode::Ctr => {
            let mut ctr = pad_iv16(iv);
            let mut out = Vec::with_capacity(ciphertext.len());
            let mut i = 0;
            while i < ciphertext.len() {
                let ks = aes.encrypt_block(&ctr);
                let take = (ciphertext.len() - i).min(16);
                for j in 0..take {
                    out.push(ciphertext[i + j] ^ ks[j]);
                }
                let next = u128::from_be_bytes(ctr).wrapping_add(1);
                ctr = next.to_be_bytes();
                i += take;
            }
            Some(out)
        }
        AesMode::Gcm => {
            if iv.is_empty() || !(4..=16).contains(&tag.len()) {
                return None;
            }
            let h = u128::from_be_bytes(aes.encrypt_block(&[0u8; 16]));
            let gh = GhashTable::new(h);
            let j0 = gcm_j0(&gh, iv);
            let expected = gcm_tag(&aes, &gh, &j0, aad, ciphertext);
            let mut diff = 0u8;
            for i in 0..tag.len() {
                diff |= expected[i] ^ tag[i];
            }
            if diff != 0 {
                return None;
            }
            let mut cb = j0;
            gcm_inc32(&mut cb);
            Some(gcm_gctr(&aes, &cb, ciphertext))
        }
    }
}

/// Pure safe branchless Latin-1 -> UTF-8 encoder (256-byte stack chunks, zero unpredictable branches).
pub(crate) fn latin1_to_utf8_scalar(src: &[u8], dst: &mut Vec<u8>) {
    dst.reserve(src.len() + (src.len() >> 1));
    let mut buf = [0u8; 512];
    for chunk in src.chunks(255) {
        let mut pos = 0usize;
        for &b in chunk {
            let hi = (b >> 7) as usize;
            let mask = 0u8.wrapping_sub(b >> 7);
            buf[pos] = (b & !mask) | ((0xC0 | (b >> 6)) & mask);
            buf[pos + 1] = 0x80 | (b & 0x3F);
            pos += 1 + hi;
        }
        dst.extend_from_slice(&buf[..pos]);
    }
}

/// Pure safe branchless UTF-8 (Latin-1 range) -> raw bytes decoder with full UTF-8 fallback.
pub(crate) fn utf8_to_latin1_scalar(raw: &[u8], dst: &mut Vec<u8>) {
    let n = raw.len();
    let mut i = 0usize;
    let mut buf = [0u8; 256];
    let mut pos = 0usize;
    while i + 1 < n {
        let b0 = raw[i];
        if b0 <= 0xC3 {
            let hi = (b0 >> 7) as usize;
            let mask = 0u8.wrapping_sub(b0 >> 7);
            let two = ((b0 & 0x03) << 6) | (raw[i + 1] & 0x3F);
            buf[pos] = (b0 & !mask) | (two & mask);
            pos += 1;
            i += 1 + hi;
            if pos == buf.len() {
                dst.extend_from_slice(&buf);
                pos = 0;
            }
        } else {
            if pos > 0 {
                dst.extend_from_slice(&buf[..pos]);
                pos = 0;
            }
            let cp = if (b0 & 0xE0) == 0xC0 && i + 1 < n {
                let c = (((b0 & 0x1F) as u32) << 6) | ((raw[i + 1] & 0x3F) as u32);
                i += 2;
                c
            } else if (b0 & 0xF0) == 0xE0 && i + 2 < n {
                let c = (((b0 & 0x0F) as u32) << 12)
                    | (((raw[i + 1] & 0x3F) as u32) << 6)
                    | ((raw[i + 2] & 0x3F) as u32);
                i += 3;
                c
            } else if (b0 & 0xF8) == 0xF0 && i + 3 < n {
                let c = (((b0 & 0x07) as u32) << 18)
                    | (((raw[i + 1] & 0x3F) as u32) << 12)
                    | (((raw[i + 2] & 0x3F) as u32) << 6)
                    | ((raw[i + 3] & 0x3F) as u32);
                i += 4;
                c
            } else {
                i += 1;
                b0 as u32
            };
            dst.push((cp & 0xFF) as u8);
        }
    }
    if pos > 0 {
        dst.extend_from_slice(&buf[..pos]);
    }
    if i < n {
        dst.push(raw[i]);
    }
}

/// Fast Latin-1 -> UTF-8 exact-capacity builder for `JsStr`:
/// Returns `None` if `src` is pure ASCII (single-pass AVX2 check, zero allocation!),
/// or `Some(utf8_bytes)` allocated with exact capacity `n + non_ascii + 32` (saves ~25% RAM vs `2*n`!).
#[inline]
pub(crate) fn latin1_to_utf8_jsstr_bytes(src: &[u8]) -> Option<Vec<u8>> {
    #[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]
    if src.len() >= 32 && x86_hw::avx2_popcnt_supported() {
        // SAFETY: `x86_hw::avx2_popcnt_supported()` verified AVX2 and POPCNT.
        let hi = unsafe { x86_hw::count_non_ascii_avx2(src) };
        if hi == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(src.len() + hi + 32);
        // SAFETY: `out` has `src.len() + hi + 32` spare capacity, verified AVX2+POPCNT.
        unsafe { x86_hw::latin1_to_utf8_avx2_prealloc(src, &mut out) };
        return Some(out);
    }
    if src.is_ascii() {
        return None;
    }
    let hi = src.iter().filter(|&&b| b >= 0x80).count();
    let mut out = Vec::with_capacity(src.len() + hi);
    latin1_to_utf8_scalar(src, &mut out);
    Some(out)
}

/// Fast Latin-1 -> UTF-8 append (uses AVX2 32-byte or SSSE3 16-byte SIMD on x86-64 native, branchless scalar otherwise).
#[allow(dead_code)]
#[inline]
pub(crate) fn latin1_to_utf8_into(src: &[u8], dst: &mut Vec<u8>) {
    #[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]
    {
        if src.len() >= 32 && x86_hw::avx2_popcnt_supported() {
            // SAFETY: `x86_hw::avx2_popcnt_supported()` verified AVX2 and POPCNT.
            unsafe { x86_hw::latin1_to_utf8_avx2(src, dst) };
            return;
        }
        if src.len() >= 16 && x86_hw::avx_popcnt_supported() {
            // SAFETY: `x86_hw::avx_popcnt_supported()` verified SSSE3 and POPCNT.
            unsafe { x86_hw::latin1_to_utf8_simd(src, dst) };
            return;
        }
    }
    latin1_to_utf8_scalar(src, dst);
}

/// Fast UTF-8 (Latin-1 range) -> raw bytes append (uses fixed-step AVX2 32-byte or SSSE3 16-byte SIMD on x86-64 native, branchless scalar otherwise).
#[inline]
pub(crate) fn utf8_to_latin1_into(raw: &[u8], units: usize, dst: &mut Vec<u8>) {
    #[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]
    {
        if raw.len() >= 32 && x86_hw::avx2_popcnt_supported() {
            // SAFETY: `x86_hw::avx2_popcnt_supported()` verified AVX2 and POPCNT.
            unsafe { x86_hw::utf8_to_latin1_avx2(raw, units, dst) };
            return;
        }
        if raw.len() >= 16 && x86_hw::avx_popcnt_supported() {
            // SAFETY: `x86_hw::avx_popcnt_supported()` verified SSSE3 and POPCNT.
            unsafe { x86_hw::utf8_to_latin1_simd(raw, units, dst) };
            return;
        }
    }
    dst.reserve(units);
    utf8_to_latin1_scalar(raw, dst);
}

/// Encrypt with AES-CBC/GCM/CTR/ECB directly into caller buffer `out`. Returns `Some(Option<(gcm_tag, tag_len)>)`.
pub(crate) fn aes_encrypt_into(
    algo: &str,
    plaintext: &[u8],
    key: &[u8],
    iv: &[u8],
    options: u32,
    aad: &[u8],
    tag_len: usize,
    out: &mut Vec<u8>,
) -> Option<Option<([u8; 16], usize)>> {
    let (key_len, mode) = parse_cipher(algo)?;
    #[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]
    if x86_hw::supported() {
        // SAFETY: `x86_hw::supported()` verified AES-NI, PCLMULQDQ, AVX, SSSE3, SSE4.1.
        return unsafe {
            x86_hw::aes_encrypt_hw_into(key_len, mode, plaintext, key, iv, options, aad, tag_len, out)
        };
    }
    let (ct, tag) = aes_encrypt_sw(key_len, mode, plaintext, key, iv, options, aad, tag_len)?;
    out.clear();
    out.extend_from_slice(&ct);
    let fixed_tag = tag.map(|t| {
        let mut buf = [0u8; 16];
        let n = t.len().min(16);
        buf[..n].copy_from_slice(&t[..n]);
        (buf, n)
    });
    Some(fixed_tag)
}

/// Encrypt with AES-CBC/GCM/CTR/ECB. Returns `(ciphertext, Option<gcm_tag>)`.
#[allow(dead_code)]
pub(crate) fn aes_encrypt(
    algo: &str,
    plaintext: &[u8],
    key: &[u8],
    iv: &[u8],
    options: u32,
    aad: &[u8],
    tag_len: usize,
) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    let tag = aes_encrypt_into(algo, plaintext, key, iv, options, aad, tag_len, &mut out)?
        .map(|(t, n)| t[..n].to_vec());
    Some((out, tag))
}

/// Decrypt with AES-CBC/GCM/CTR/ECB, returning `(plaintext, is_ascii)` where `is_ascii` is
/// computed for free in XMM registers during hardware decryption (zero second pass!).
pub(crate) fn aes_decrypt_with_ascii(
    algo: &str,
    ciphertext: &[u8],
    key: &[u8],
    iv: &[u8],
    options: u32,
    aad: &[u8],
    tag: &[u8],
) -> Option<(Vec<u8>, bool)> {
    let (key_len, mode) = parse_cipher(algo)?;
    #[cfg(all(not(feature = "safe-sandbox"), target_arch = "x86_64"))]
    if x86_hw::supported() {
        // SAFETY: `x86_hw::supported()` verified AES-NI, PCLMULQDQ, SSSE3, SSE4.1.
        return unsafe {
            x86_hw::aes_decrypt_hw_with_ascii(key_len, mode, ciphertext, key, iv, options, aad, tag)
        };
    }
    let pt = aes_decrypt_sw(key_len, mode, ciphertext, key, iv, options, aad, tag)?;
    let ascii = pt.is_ascii();
    Some((pt, ascii))
}

/// Decrypt with AES-CBC/GCM/CTR/ECB. Returns `Some(plaintext)` on success or `None` on auth/padding error.
#[allow(dead_code)]
pub(crate) fn aes_decrypt(
    algo: &str,
    ciphertext: &[u8],
    key: &[u8],
    iv: &[u8],
    options: u32,
    aad: &[u8],
    tag: &[u8],
) -> Option<Vec<u8>> {
    aes_decrypt_with_ascii(algo, ciphertext, key, iv, options, aad, tag).map(|(pt, _)| pt)
}

#[cfg(all(test, not(feature = "safe-sandbox"), target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn x86_latin1_utf8_simd_matches_scalar() {
        if !x86_hw::avx_popcnt_supported() {
            return;
        }
        // Exhaustive all-256 byte values + lengths 0..=129 + 4096-byte random ciphertext!
        let all256: Vec<u8> = (0..=255u8).collect();
        let mut s_enc = Vec::new();
        let mut h_enc = Vec::new();
        latin1_to_utf8_scalar(&all256, &mut s_enc);
        unsafe { x86_hw::latin1_to_utf8_simd(&all256, &mut h_enc) };
        assert_eq!(h_enc, s_enc, "all256 encode mismatch");

        let mut s_dec = Vec::new();
        let mut h_dec = Vec::new();
        utf8_to_latin1_scalar(&s_enc, &mut s_dec);
        unsafe { x86_hw::utf8_to_latin1_simd(&s_enc, all256.len(), &mut h_dec) };
        assert_eq!(s_dec, all256, "all256 scalar decode mismatch");
        assert_eq!(h_dec, all256, "all256 simd decode mismatch");

        let mut rng: u64 = 0x1234_5678_9abc_def0;
        let mut next_u8 = || -> u8 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (rng >> 56) as u8
        };
        for &len in &(0..=129usize)
            .chain([255, 256, 257, 511, 1024, 4096].into_iter())
            .collect::<Vec<_>>()
        {
            let data: Vec<u8> = (0..len).map(|_| next_u8()).collect();
            let mut se = Vec::new();
            let mut he = Vec::new();
            latin1_to_utf8_scalar(&data, &mut se);
            unsafe { x86_hw::latin1_to_utf8_simd(&data, &mut he) };
            assert_eq!(he, se, "ssse3 encode mismatch at len={len}");
            if x86_hw::avx2_popcnt_supported() {
                let mut ae = Vec::new();
                unsafe { x86_hw::latin1_to_utf8_avx2(&data, &mut ae) };
                assert_eq!(ae, se, "avx2 encode mismatch at len={len}");
            }
            assert!(std::str::from_utf8(&he).is_ok(), "invalid utf8 at len={len}");

            let mut sd = Vec::new();
            let mut hd = Vec::new();
            utf8_to_latin1_scalar(&se, &mut sd);
            unsafe { x86_hw::utf8_to_latin1_simd(&se, len, &mut hd) };
            assert_eq!(sd, data, "scalar decode mismatch at len={len}");
            assert_eq!(hd, data, "simd decode mismatch at len={len}");
            if x86_hw::avx2_popcnt_supported() {
                let mut ad = Vec::new();
                unsafe { x86_hw::utf8_to_latin1_avx2(&se, len, &mut ad) };
                assert_eq!(ad, data, "avx2 decode mismatch at len={len}");
                let exact = latin1_to_utf8_jsstr_bytes(&data);
                if data.is_ascii() {
                    assert!(exact.is_none(), "expected None for ascii at len={len}");
                } else {
                    assert_eq!(exact.as_deref(), Some(se.as_slice()), "exact encode mismatch at len={len}");
                }
            }
        }

        // Mixed Latin-1 + non-Latin-1 UTF-8 fallback test across short and 4-stream (>=256 B) buffers
        for pad in [0usize, 80, 180, 280, 380] {
            let mut mixed = "é".repeat(pad);
            mixed.push_str("Hello café 0123456789 € world 😀 end!");
            mixed.push_str(&"ÿ".repeat(400 - pad));
            let mut sd = Vec::new();
            let mut hd = Vec::new();
            let units = mixed.encode_utf16().count();
            utf8_to_latin1_scalar(mixed.as_bytes(), &mut sd);
            unsafe { x86_hw::utf8_to_latin1_simd(mixed.as_bytes(), units, &mut hd) };
            assert_eq!(hd, sd, "mixed non-Latin-1 utf8 fallback mismatch pad={pad}");
            if x86_hw::avx2_popcnt_supported() {
                let mut ad = Vec::new();
                unsafe { x86_hw::utf8_to_latin1_avx2(mixed.as_bytes(), units, &mut ad) };
                assert_eq!(ad, sd, "mixed non-Latin-1 avx2 fallback mismatch pad={pad}");
            }
        }

        // Boundary-split 2-byte UTF-8 across bytes 31/32, 63/64 and malformed byte fallback tests
        if x86_hw::avx2_popcnt_supported() {
            for prefix in 0..=40usize {
                let mut s = "a".repeat(prefix);
                s.push_str("éÿ€àß");
                s.push_str(&"b".repeat(40));
                let mut sd = Vec::new();
                let mut ad = Vec::new();
                utf8_to_latin1_scalar(s.as_bytes(), &mut sd);
                unsafe { x86_hw::utf8_to_latin1_avx2(s.as_bytes(), s.encode_utf16().count(), &mut ad) };
                assert_eq!(ad, sd, "boundary split mismatch prefix={prefix}");
            }
            for bad in [
                [b'a'; 31].iter().copied().chain([0xC2u8]).collect::<Vec<_>>(),
                [b'a'; 30].iter().copied().chain([0xC0u8, 0x80u8, b'z', b'z']).collect::<Vec<_>>(),
                [b'a'; 32].iter().copied().chain([0x80u8, b'z']).collect::<Vec<_>>(),
            ] {
                let mut sd = Vec::new();
                let mut ad = Vec::new();
                utf8_to_latin1_scalar(&bad, &mut sd);
                unsafe { x86_hw::utf8_to_latin1_avx2(&bad, bad.len(), &mut ad) };
                assert_eq!(ad, sd, "malformed utf8 avx2 fallback mismatch");
            }
        }
    }

    #[test]
    fn x86_aesni_matches_software_all_modes() {
        if !x86_hw::supported() {
            return;
        }
        let key: Vec<u8> = (0..32u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        let iv12 = b"0123456789ab";
        let iv16 = b"0123456789abcdef";
        let iv20 = b"0123456789abcdefghij";
        let aads: &[&[u8]] = &[b"", b"short", b"longer-associated-data-spanning-two-blocks-1234567890"];
        let lens = [0usize, 1, 15, 16, 17, 63, 64, 65, 127, 128, 129, 255, 256, 1024, 4096];

        for &(kl, mode) in &[
            (16, AesMode::Cbc),
            (24, AesMode::Cbc),
            (32, AesMode::Cbc),
            (16, AesMode::Ecb),
            (24, AesMode::Ecb),
            (32, AesMode::Ecb),
            (16, AesMode::Ctr),
            (24, AesMode::Ctr),
            (32, AesMode::Ctr),
            (16, AesMode::Gcm),
            (24, AesMode::Gcm),
            (32, AesMode::Gcm),
        ] {
            for &n in &lens {
                let pt: Vec<u8> = (0..n).map(|i| ((i * 131 + 7) & 0xFF) as u8).collect();
                let ivs: &[&[u8]] = if mode == AesMode::Gcm { &[iv12, iv20] } else { &[iv16] };
                for &iv in ivs {
                    for &aad in if mode == AesMode::Gcm { aads } else { &aads[..1] } {
                        let sw_enc = aes_encrypt_sw(kl, mode, &pt, &key[..kl], iv, 1, aad, 16).unwrap();
                        let hw_enc = unsafe {
                            x86_hw::aes_encrypt_hw(kl, mode, &pt, &key[..kl], iv, 1, aad, 16).unwrap()
                        };
                        assert_eq!(hw_enc, sw_enc, "encrypt mismatch kl={kl} n={n} ivlen={}", iv.len());
                        let tag = hw_enc.1.as_deref().unwrap_or(&[]);
                        let sw_dec = aes_decrypt_sw(kl, mode, &hw_enc.0, &key[..kl], iv, 1, aad, tag).unwrap();
                        let hw_dec = unsafe {
                            x86_hw::aes_decrypt_hw(kl, mode, &hw_enc.0, &key[..kl], iv, 1, aad, tag).unwrap()
                        };
                        assert_eq!(hw_dec, pt, "hw decrypt != pt");
                        assert_eq!(sw_dec, pt, "sw decrypt != pt");
                    }
                }
            }
        }
    }
}
