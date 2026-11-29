//! Pure safe Rust GD-compatible image processing engine for PHP (`__zipp_php_gd`).
//!
//! Implements image header probing (`getimagesize` / `getimagesizefromstring`),
//! decoding (JPEG baseline/extended/progressive, PNG non-interlaced & Adam7 via `py_zlib`,
//! GIF87a/89a LZW, BMP 24/32-bit), manipulation (truecolor canvas, high-quality area/bilinear
//! resampling, exact CCW rotation, flipping, fill/rect/pixel drawing), and encoding
//! (EXIF-stripped JFIF baseline JPEG + PNG via `py_zlib`).
//!
//! Zero external crate dependencies and zero `unsafe`, working identically in native,
//! `safe-sandbox`, and `wasm32-unknown-unknown` (`zipp-php.wasm`).

use super::py_zlib;

pub(crate) const MAX_DIM: u32 = 16_384;
pub(crate) const MAX_PIXELS: usize = 32 * 1024 * 1024;
pub(crate) const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const MAX_IMAGES: usize = 1024;

pub(crate) const IMAGETYPE_GIF: u32 = 1;
pub(crate) const IMAGETYPE_JPEG: u32 = 2;
pub(crate) const IMAGETYPE_PNG: u32 = 3;
pub(crate) const IMAGETYPE_BMP: u32 = 6;
pub(crate) const IMAGETYPE_WEBP: u32 = 18;

pub(crate) struct GdImage {
    pub width: u32,
    pub height: u32,
    /// Packed RGBA8888 (4 bytes per pixel; alpha 255 = opaque, 0 = transparent).
    pub rgba: Vec<u8>,
    pub alpha_blending: bool,
    pub save_alpha: bool,
}

pub(crate) struct ImageInfo {
    pub width: u32,
    pub height: u32,
    pub imagetype: u32,
    pub bits: u32,
    pub channels: Option<u32>,
    pub mime: &'static str,
}

impl GdImage {
    pub(crate) fn new_truecolor(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
            return None;
        }
        let pixels = (width as usize).checked_mul(height as usize)?;
        if pixels > MAX_PIXELS {
            return None;
        }
        let len = pixels.checked_mul(4)?;
        let mut rgba = vec![0u8; len];
        // PHP `imagecreatetruecolor` fills with opaque black (R=0,G=0,B=0,A=255).
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Some(Self {
            width,
            height,
            rgba,
            alpha_blending: true,
            save_alpha: false,
        })
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.rgba.len()
    }
}

/// Decode a PHP GD 32-bit color int `((a7 & 0x7F) << 24) | (r << 16) | (g << 8) | b`
/// into RGBA8888 (GD alpha: 0 = opaque -> 255, 127 = transparent -> 0).
#[inline]
pub(crate) fn gd_color_to_rgba(color: i64) -> [u8; 4] {
    let u = color as u32;
    let a7 = ((u >> 24) & 0x7F) as u32;
    let r = ((u >> 16) & 0xFF) as u8;
    let g = ((u >> 8) & 0xFF) as u8;
    let b = (u & 0xFF) as u8;
    let a = (((127 - a7) * 255 + 63) / 127) as u8;
    [r, g, b, a]
}

/// Encode RGBA8888 into a PHP GD 32-bit color int.
#[inline]
pub(crate) fn rgba_to_gd_color(px: [u8; 4]) -> i64 {
    let a7 = (((255 - px[3] as u32) * 127 + 127) / 255) & 0x7F;
    ((a7 << 24) | ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32)) as i64
}

#[inline]
fn blend_pixel(dst: &mut [u8], src: [u8; 4], alpha_blending: bool) {
    if !alpha_blending || src[3] == 255 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        if !alpha_blending {
            dst[3] = src[3];
        } else {
            dst[3] = 255;
        }
        return;
    }
    if src[3] == 0 {
        return;
    }
    let sa = src[3] as u32;
    let da = dst[3] as u32;
    let inv_sa = 255 - sa;
    let out_a = sa + (da * inv_sa + 127) / 255;
    if out_a == 0 {
        dst[0] = 0;
        dst[1] = 0;
        dst[2] = 0;
        dst[3] = 0;
        return;
    }
    for c in 0..3 {
        let num = src[c] as u32 * sa * 255 + dst[c] as u32 * da * inv_sa;
        dst[c] = ((num + (out_a * 255) / 2) / (out_a * 255)).min(255) as u8;
    }
    dst[3] = out_a.min(255) as u8;
}

// ============================================================================
// Header Probing (`getimagesize` / `getimagesizefromstring`)
// ============================================================================

pub(crate) fn probe_image_info(data: &[u8]) -> Option<ImageInfo> {
    if data.len() < 4 {
        return None;
    }
    // PNG
    if data.len() >= 29 && &data[0..8] == b"\x89PNG\r\n\x1a\n" && &data[12..16] == b"IHDR" {
        let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        let bits = data[24] as u32;
        return Some(ImageInfo {
            width,
            height,
            imagetype: IMAGETYPE_PNG,
            bits,
            channels: None,
            mime: "image/png",
        });
    }
    // JPEG
    if data[0] == 0xFF && data[1] == 0xD8 {
        let mut pos = 2usize;
        while pos + 1 < data.len() {
            while pos < data.len() && data[pos] != 0xFF {
                pos += 1;
            }
            while pos < data.len() && data[pos] == 0xFF {
                pos += 1;
            }
            if pos >= data.len() {
                break;
            }
            let marker = data[pos];
            pos += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
                continue;
            }
            if pos + 2 > data.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            if seg_len < 2 || pos + seg_len > data.len() {
                break;
            }
            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof && seg_len >= 8 {
                let bits = data[pos + 2] as u32;
                let height = u16::from_be_bytes([data[pos + 3], data[pos + 4]]) as u32;
                let width = u16::from_be_bytes([data[pos + 5], data[pos + 6]]) as u32;
                let channels = data[pos + 7] as u32;
                return Some(ImageInfo {
                    width,
                    height,
                    imagetype: IMAGETYPE_JPEG,
                    bits,
                    channels: Some(channels),
                    mime: "image/jpeg",
                });
            }
            pos += seg_len;
        }
        return None;
    }
    // GIF
    if data.len() >= 11 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        let width = u16::from_le_bytes([data[6], data[7]]) as u32;
        let height = u16::from_le_bytes([data[8], data[9]]) as u32;
        let bits = ((data[10] & 0x07) as u32) + 1;
        return Some(ImageInfo {
            width,
            height,
            imagetype: IMAGETYPE_GIF,
            bits,
            channels: Some(3),
            mime: "image/gif",
        });
    }
    // WebP
    if data.len() >= 30 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        let chunk = &data[12..16];
        if chunk == b"VP8 " && data[23] == 0x9D && data[24] == 0x01 && data[25] == 0x2A {
            let width = (u16::from_le_bytes([data[26], data[27]]) & 0x3FFF) as u32;
            let height = (u16::from_le_bytes([data[28], data[29]]) & 0x3FFF) as u32;
            return Some(ImageInfo {
                width,
                height,
                imagetype: IMAGETYPE_WEBP,
                bits: 8,
                channels: None,
                mime: "image/webp",
            });
        }
        if chunk == b"VP8L" && data[20] == 0x2F {
            let b = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
            let width = (b & 0x3FFF) + 1;
            let height = ((b >> 14) & 0x3FFF) + 1;
            return Some(ImageInfo {
                width,
                height,
                imagetype: IMAGETYPE_WEBP,
                bits: 8,
                channels: None,
                mime: "image/webp",
            });
        }
        if chunk == b"VP8X" {
            let width = 1 + (data[24] as u32 | ((data[25] as u32) << 8) | ((data[26] as u32) << 16));
            let height = 1 + (data[27] as u32 | ((data[28] as u32) << 8) | ((data[29] as u32) << 16));
            return Some(ImageInfo {
                width,
                height,
                imagetype: IMAGETYPE_WEBP,
                bits: 8,
                channels: None,
                mime: "image/webp",
            });
        }
    }
    // BMP
    if data.len() >= 30 && &data[0..2] == b"BM" {
        let dib = u32::from_le_bytes([data[14], data[15], data[16], data[17]]);
        if dib >= 40 {
            let width = i32::from_le_bytes([data[18], data[19], data[20], data[21]]).unsigned_abs();
            let height = i32::from_le_bytes([data[22], data[23], data[24], data[25]]).unsigned_abs();
            let bits = u16::from_le_bytes([data[28], data[29]]) as u32;
            return Some(ImageInfo {
                width,
                height,
                imagetype: IMAGETYPE_BMP,
                bits,
                channels: None,
                mime: "image/bmp",
            });
        }
    }
    None
}

// ============================================================================
// Unified Auto-Detecting Decoder (`imagecreatefromstring`)
// ============================================================================

pub(crate) fn decode_any(data: &[u8]) -> Result<GdImage, String> {
    if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        return decode_jpeg(data);
    }
    if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        return decode_png(data);
    }
    if data.len() >= 6 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        return decode_gif(data);
    }
    if data.len() >= 26 && &data[0..2] == b"BM" {
        return decode_bmp(data);
    }
    Err("Unsupported or unrecognized image format".into())
}

// ============================================================================
// JPEG Decoder (Baseline SOF0, Extended SOF1, Progressive SOF2)
// ============================================================================

const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone)]
struct JpegHuffTable {
    maxcode: [i32; 17],
    valoffset: [i32; 17],
    huffval: [u8; 256],
    /// O(1) 8-bit prefix lookup: `fast_len[byte] > 0` means symbol decoded in `fast_len` bits.
    fast_sym: [u8; 256],
    fast_len: [u8; 256],
    valid: bool,
}

impl Default for JpegHuffTable {
    fn default() -> Self {
        Self {
            maxcode: [-1; 17],
            valoffset: [0; 17],
            huffval: [0; 256],
            fast_sym: [0; 256],
            fast_len: [0; 256],
            valid: false,
        }
    }
}

impl JpegHuffTable {
    fn build(counts: &[u8; 16], values: &[u8]) -> Self {
        let mut t = Self::default();
        let n = values.len().min(256);
        t.huffval[..n].copy_from_slice(&values[..n]);
        let mut code: i32 = 0;
        let mut idx: i32 = 0;
        for bits in 1..=16usize {
            let c = counts[bits - 1] as i32;
            if c == 0 {
                t.maxcode[bits] = -1;
            } else {
                t.valoffset[bits] = idx - code;
                if bits <= 8 {
                    let shift = 8 - bits;
                    let span = 1usize << shift;
                    for j in 0..c {
                        let sym = t.huffval[(idx + j) as usize & 0xFF];
                        let base = ((code + j) as usize) << shift;
                        for k in 0..span {
                            let slot = (base + k) & 0xFF;
                            t.fast_sym[slot] = sym;
                            t.fast_len[slot] = bits as u8;
                        }
                    }
                }
                idx += c;
                code += c;
                t.maxcode[bits] = code - 1;
            }
            code <<= 1;
        }
        t.valid = true;
        t
    }
}

struct JpegBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u8,
    hit_marker: Option<u8>,
}

impl<'a> JpegBitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buf: 0,
            bits: 0,
            hit_marker: None,
        }
    }

    #[inline]
    fn fill(&mut self) {
        while self.bits <= 24 {
            if self.hit_marker.is_some() || self.pos >= self.data.len() {
                self.buf <<= 8;
                self.bits += 8;
                continue;
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b == 0xFF {
                let mut next = 0xFFu8;
                while self.pos < self.data.len() && next == 0xFF {
                    next = self.data[self.pos];
                    self.pos += 1;
                }
                if next == 0x00 {
                    self.buf = (self.buf << 8) | 0xFF;
                    self.bits += 8;
                } else {
                    // Encountered a real marker (RSTm or EOI or next SOS/DHT).
                    self.hit_marker = Some(next);
                    // Rewind so `self.pos` points right before the 0xFF marker byte.
                    self.pos = self.pos.saturating_sub(2);
                    self.buf <<= 8;
                    self.bits += 8;
                }
            } else {
                self.buf = (self.buf << 8) | (b as u32);
                self.bits += 8;
            }
        }
    }

    #[inline]
    fn read_bit(&mut self) -> i32 {
        if self.bits == 0 {
            self.fill();
        }
        self.bits -= 1;
        ((self.buf >> self.bits) & 1) as i32
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> i32 {
        if n == 0 {
            return 0;
        }
        if self.bits < n {
            self.fill();
        }
        self.bits -= n;
        ((self.buf >> self.bits) & ((1u32 << n) - 1)) as i32
    }

    #[inline]
    fn decode_huff(&mut self, tbl: &JpegHuffTable) -> Result<u8, String> {
        if !tbl.valid {
            return Err("JPEG: missing Huffman table".into());
        }
        if self.bits < 8 {
            self.fill();
        }
        let peek = ((self.buf >> (self.bits - 8)) & 0xFF) as usize;
        let flen = tbl.fast_len[peek];
        if flen > 0 {
            self.bits -= flen;
            return Ok(tbl.fast_sym[peek]);
        }
        let mut code: i32 = peek as i32;
        self.bits -= 8;
        for bits in 9..=16usize {
            code = (code << 1) | self.read_bit();
            if code <= tbl.maxcode[bits] {
                let idx = (code + tbl.valoffset[bits]) as usize;
                return Ok(tbl.huffval[idx & 0xFF]);
            }
        }
        Err("JPEG: invalid Huffman code".into())
    }

    #[inline]
    fn receive_extend(&mut self, s: u8) -> i32 {
        if s == 0 {
            return 0;
        }
        let v = self.read_bits(s);
        let half = 1i32 << (s - 1);
        if v < half {
            v - ((1i32 << s) - 1)
        } else {
            v
        }
    }

    fn consume_restart(&mut self) {
        self.buf = 0;
        self.bits = 0;
        if let Some(m) = self.hit_marker.take() {
            if (0xD0..=0xD7).contains(&m) {
                self.pos = (self.pos + 2).min(self.data.len());
                return;
            }
        }
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                    return;
                } else if m == 0xFF {
                    self.pos += 1;
                    continue;
                } else {
                    return;
                }
            }
            self.pos += 1;
        }
    }

    fn finish_scan_pos(&self) -> usize {
        if self.hit_marker.is_some() {
            return self.pos;
        }
        // Scan forward for next real 0xFF non-0x00 marker.
        let mut p = self.pos;
        while p + 1 < self.data.len() {
            if self.data[p] == 0xFF && self.data[p + 1] != 0x00 && self.data[p + 1] != 0xFF {
                return p;
            }
            p += 1;
        }
        self.data.len()
    }
}

#[inline]
fn clamp_u8_f32(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

/// Fast unrolled separable even/odd butterfly 8x8 2D Inverse DCT (ITU-T T.81).
fn idct_8x8(coeffs: &[f32; 64], out: &mut [u8; 64]) {
    const C1: f32 = 0.49039264;
    const C2: f32 = 0.46193977;
    const C3: f32 = 0.41573481;
    const C4: f32 = 0.35355339;
    const C5: f32 = 0.27778512;
    const C6: f32 = 0.19134172;
    const C7: f32 = 0.09754516;

    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        let row = y * 8;
        let r0 = coeffs[row];
        let r1 = coeffs[row + 1];
        let r2 = coeffs[row + 2];
        let r3 = coeffs[row + 3];
        let r4 = coeffs[row + 4];
        let r5 = coeffs[row + 5];
        let r6 = coeffs[row + 6];
        let r7 = coeffs[row + 7];
        if r1 == 0.0 && r2 == 0.0 && r3 == 0.0 && r4 == 0.0 && r5 == 0.0 && r6 == 0.0 && r7 == 0.0 {
            let dc = r0 * C4;
            tmp[row..row + 8].fill(dc);
        } else {
            let t0 = (r0 + r4) * C4;
            let t1 = (r0 - r4) * C4;
            let t2 = r2 * C2 + r6 * C6;
            let t3 = r2 * C6 - r6 * C2;
            let e0 = t0 + t2;
            let e3 = t0 - t2;
            let e1 = t1 + t3;
            let e2 = t1 - t3;
            let o0 = r1 * C1 + r3 * C3 + r5 * C5 + r7 * C7;
            let o1 = r1 * C3 - r3 * C7 - r5 * C1 - r7 * C5;
            let o2 = r1 * C5 - r3 * C1 + r5 * C7 + r7 * C3;
            let o3 = r1 * C7 - r3 * C5 + r5 * C3 - r7 * C1;
            tmp[row] = e0 + o0;
            tmp[row + 7] = e0 - o0;
            tmp[row + 1] = e1 + o1;
            tmp[row + 6] = e1 - o1;
            tmp[row + 2] = e2 + o2;
            tmp[row + 5] = e2 - o2;
            tmp[row + 3] = e3 + o3;
            tmp[row + 4] = e3 - o3;
        }
    }
    for x in 0..8 {
        let c0 = tmp[x];
        let c1 = tmp[8 + x];
        let c2 = tmp[16 + x];
        let c3 = tmp[24 + x];
        let c4 = tmp[32 + x];
        let c5 = tmp[40 + x];
        let c6 = tmp[48 + x];
        let c7 = tmp[56 + x];
        let t0 = (c0 + c4) * C4;
        let t1 = (c0 - c4) * C4;
        let t2 = c2 * C2 + c6 * C6;
        let t3 = c2 * C6 - c6 * C2;
        let e0 = t0 + t2 + 128.0;
        let e3 = t0 - t2 + 128.0;
        let e1 = t1 + t3 + 128.0;
        let e2 = t1 - t3 + 128.0;
        let o0 = c1 * C1 + c3 * C3 + c5 * C5 + c7 * C7;
        let o1 = c1 * C3 - c3 * C7 - c5 * C1 - c7 * C5;
        let o2 = c1 * C5 - c3 * C1 + c5 * C7 + c7 * C3;
        let o3 = c1 * C7 - c3 * C5 + c5 * C3 - c7 * C1;
        out[x] = clamp_u8_f32(e0 + o0);
        out[56 + x] = clamp_u8_f32(e0 - o0);
        out[8 + x] = clamp_u8_f32(e1 + o1);
        out[48 + x] = clamp_u8_f32(e1 - o1);
        out[16 + x] = clamp_u8_f32(e2 + o2);
        out[40 + x] = clamp_u8_f32(e2 - o2);
        out[24 + x] = clamp_u8_f32(e3 + o3);
        out[32 + x] = clamp_u8_f32(e3 - o3);
    }
}

#[derive(Clone)]
struct JpegComp {
    id: u8,
    h_samp: usize,
    v_samp: usize,
    qt_id: usize,
    blocks_w: usize,
    blocks_h: usize,
    /// Zig-zag quantized coefficients (`blocks_w * blocks_h * 64`).
    coeffs: Vec<i16>,
    /// Decoded pixel plane (`blocks_w * 8 * blocks_h * 8`).
    plane: Vec<u8>,
}

pub(crate) fn decode_jpeg(data: &[u8]) -> Result<GdImage, String> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err("JPEG: missing SOI".into());
    }
    let mut qt = [[0u16; 64]; 4];
    let mut qt_valid = [false; 4];
    let mut dc_ht: [JpegHuffTable; 4] = Default::default();
    let mut ac_ht: [JpegHuffTable; 4] = Default::default();
    let mut restart_interval: usize = 0;
    let mut adobe_transform: Option<u8> = None;

    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut progressive = false;
    let mut max_h: usize = 1;
    let mut max_v: usize = 1;
    let mut mcu_w: usize = 0;
    let mut mcu_h: usize = 0;
    let mut comps: Vec<JpegComp> = Vec::new();
    let mut had_sof = false;
    let mut had_scan = false;

    let mut pos = 2usize;
    while pos + 1 < data.len() {
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if pos + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return Err("JPEG: truncated marker segment".into());
        }
        let seg = &data[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                // DQT
                let mut p = 0;
                while p < seg.len() {
                    let info = seg[p];
                    p += 1;
                    let pq = (info >> 4) as usize;
                    let tq = (info & 0x0F) as usize;
                    if tq >= 4 {
                        return Err("JPEG: invalid DQT id".into());
                    }
                    if pq == 0 {
                        if p + 64 > seg.len() {
                            return Err("JPEG: truncated DQT".into());
                        }
                        for i in 0..64 {
                            qt[tq][i] = seg[p + i] as u16;
                        }
                        p += 64;
                    } else if pq == 1 {
                        if p + 128 > seg.len() {
                            return Err("JPEG: truncated 16-bit DQT".into());
                        }
                        for i in 0..64 {
                            qt[tq][i] = u16::from_be_bytes([seg[p + i * 2], seg[p + i * 2 + 1]]);
                        }
                        p += 128;
                    } else {
                        return Err("JPEG: invalid DQT precision".into());
                    }
                    qt_valid[tq] = true;
                }
            }
            0xC4 => {
                // DHT
                let mut p = 0;
                while p < seg.len() {
                    if p + 17 > seg.len() {
                        return Err("JPEG: truncated DHT".into());
                    }
                    let info = seg[p];
                    p += 1;
                    let tc = (info >> 4) as usize;
                    let th = (info & 0x0F) as usize;
                    if tc > 1 || th >= 4 {
                        return Err("JPEG: invalid DHT id".into());
                    }
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[p..p + 16]);
                    p += 16;
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    if p + total > seg.len() {
                        return Err("JPEG: truncated DHT values".into());
                    }
                    let tbl = JpegHuffTable::build(&counts, &seg[p..p + total]);
                    p += total;
                    if tc == 0 {
                        dc_ht[th] = tbl;
                    } else {
                        ac_ht[th] = tbl;
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xEE => {
                // APP14 Adobe
                if seg.len() >= 12 && &seg[0..5] == b"Adobe" {
                    adobe_transform = Some(seg[11]);
                }
            }
            0xC0 | 0xC1 | 0xC2 => {
                if seg.len() < 6 {
                    return Err("JPEG: truncated SOF".into());
                }
                let prec = seg[0];
                if prec != 8 {
                    return Err("JPEG: only 8-bit precision supported".into());
                }
                height = u16::from_be_bytes([seg[1], seg[2]]) as u32;
                width = u16::from_be_bytes([seg[3], seg[4]]) as u32;
                let ncomp = seg[5] as usize;
                if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
                    return Err("JPEG: invalid dimensions".into());
                }
                if (width as usize).saturating_mul(height as usize) > MAX_PIXELS {
                    return Err("JPEG: image exceeds pixel limit".into());
                }
                if ncomp != 1 && ncomp != 3 && ncomp != 4 {
                    return Err("JPEG: unsupported component count".into());
                }
                if seg.len() < 6 + ncomp * 3 {
                    return Err("JPEG: truncated SOF components".into());
                }
                progressive = marker == 0xC2;
                comps.clear();
                max_h = 1;
                max_v = 1;
                for i in 0..ncomp {
                    let id = seg[6 + i * 3];
                    let sf = seg[7 + i * 3];
                    let h = ((sf >> 4) & 0x0F) as usize;
                    let v = (sf & 0x0F) as usize;
                    let qt_id = seg[8 + i * 3] as usize;
                    if h == 0 || v == 0 || h > 4 || v > 4 || qt_id >= 4 {
                        return Err("JPEG: invalid sampling factor or quant id".into());
                    }
                    max_h = max_h.max(h);
                    max_v = max_v.max(v);
                    comps.push(JpegComp {
                        id,
                        h_samp: h,
                        v_samp: v,
                        qt_id,
                        blocks_w: 0,
                        blocks_h: 0,
                        coeffs: Vec::new(),
                        plane: Vec::new(),
                    });
                }
                mcu_w = (width as usize).div_ceil(max_h * 8);
                mcu_h = (height as usize).div_ceil(max_v * 8);
                for c in &mut comps {
                    c.blocks_w = mcu_w * c.h_samp;
                    c.blocks_h = mcu_h * c.v_samp;
                    if progressive {
                        let total_coeffs = c
                            .blocks_w
                            .checked_mul(c.blocks_h)
                            .and_then(|b| b.checked_mul(64))
                            .ok_or_else(|| "JPEG: overflow".to_owned())?;
                        c.coeffs = vec![0i16; total_coeffs];
                    } else {
                        let plane_len = (c.blocks_w * 8)
                            .checked_mul(c.blocks_h * 8)
                            .ok_or_else(|| "JPEG: overflow".to_owned())?;
                        c.plane = vec![128u8; plane_len];
                    }
                }
                had_sof = true;
            }
            0xDA => {
                // SOS
                if !had_sof {
                    return Err("JPEG: SOS before SOF".into());
                }
                if seg.is_empty() {
                    return Err("JPEG: truncated SOS".into());
                }
                let ns = seg[0] as usize;
                if ns == 0 || seg.len() < 1 + ns * 2 + 3 {
                    return Err("JPEG: invalid SOS header".into());
                }
                let mut scan_comps: Vec<(usize, usize, usize)> = Vec::with_capacity(ns);
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let td_ta = seg[2 + i * 2];
                    let td = ((td_ta >> 4) & 0x0F) as usize;
                    let ta = (td_ta & 0x0F) as usize;
                    let cidx = comps
                        .iter()
                        .position(|c| c.id == cid)
                        .ok_or_else(|| "JPEG: unknown SOS component id".to_owned())?;
                    if td >= 4 || ta >= 4 {
                        return Err("JPEG: invalid Huffman selector".into());
                    }
                    scan_comps.push((cidx, td, ta));
                }
                let ss = seg[1 + ns * 2] as usize;
                let se = seg[2 + ns * 2] as usize;
                let ah_al = seg[3 + ns * 2];
                let ah = (ah_al >> 4) as u8;
                let al = (ah_al & 0x0F) as u8;

                let mut br = JpegBitReader::new(data, pos);
                let mut dc_pred = [0i32; 4];
                let mut mcu_until_rst = restart_interval;

                if !progressive {
                    // Baseline / Sequential scan
                    let single_non_interleaved = ns == 1;
                    let (scan_mcus_w, scan_mcus_h) = if single_non_interleaved {
                        let c = &comps[scan_comps[0].0];
                        let bw = (width as usize * c.h_samp).div_ceil(max_h).div_ceil(8);
                        let bh = (height as usize * c.v_samp).div_ceil(max_v).div_ceil(8);
                        (bw, bh)
                    } else {
                        (mcu_w, mcu_h)
                    };
                    let mut dequant = [0.0f32; 64];
                    let mut pix = [0u8; 64];

                    for my in 0..scan_mcus_h {
                        for mx in 0..scan_mcus_w {
                            if restart_interval > 0 && mcu_until_rst == 0 {
                                br.consume_restart();
                                dc_pred = [0; 4];
                                mcu_until_rst = restart_interval;
                            }
                            for &(cidx, td, ta) in &scan_comps {
                                let qtbl = &qt[comps[cidx].qt_id];
                                if !qt_valid[comps[cidx].qt_id] {
                                    return Err("JPEG: missing DQT".into());
                                }
                                let (hs, vs) = if single_non_interleaved {
                                    (1, 1)
                                } else {
                                    (comps[cidx].h_samp, comps[cidx].v_samp)
                                };
                                let stride = comps[cidx].blocks_w * 8;
                                for v in 0..vs {
                                    for h in 0..hs {
                                        let mut zz = [0i32; 64];
                                        let s = br.decode_huff(&dc_ht[td])?;
                                        let diff = br.receive_extend(s & 0x0F);
                                        dc_pred[cidx] += diff;
                                        zz[0] = dc_pred[cidx];
                                        let mut k = 1usize;
                                        while k < 64 {
                                            let rs = br.decode_huff(&ac_ht[ta])?;
                                            let r = (rs >> 4) as usize;
                                            let s = rs & 0x0F;
                                            if s == 0 {
                                                if r == 15 {
                                                    k += 16;
                                                } else {
                                                    break;
                                                }
                                            } else {
                                                k += r;
                                                if k >= 64 {
                                                    break;
                                                }
                                                zz[k] = br.receive_extend(s);
                                                k += 1;
                                            }
                                        }
                                        for i in 0..64 {
                                            dequant[ZIGZAG[i]] = (zz[i] * qtbl[i] as i32) as f32;
                                        }
                                        idct_8x8(&dequant, &mut pix);
                                        let bx = mx * hs + h;
                                        let by = my * vs + v;
                                        if bx < comps[cidx].blocks_w && by < comps[cidx].blocks_h {
                                            for py in 0..8 {
                                                let dst_off = (by * 8 + py) * stride + bx * 8;
                                                comps[cidx].plane[dst_off..dst_off + 8]
                                                    .copy_from_slice(&pix[py * 8..py * 8 + 8]);
                                            }
                                        }
                                    }
                                }
                            }
                            if restart_interval > 0 {
                                mcu_until_rst -= 1;
                            }
                        }
                    }
                } else {
                    // Progressive scan (SOF2)
                    if ss == 0 {
                        // DC scan (may be interleaved across multiple components)
                        let single = ns == 1;
                        let (scan_w, scan_h) = if single {
                            let c = &comps[scan_comps[0].0];
                            let bw = (width as usize * c.h_samp).div_ceil(max_h).div_ceil(8);
                            let bh = (height as usize * c.v_samp).div_ceil(max_v).div_ceil(8);
                            (bw, bh)
                        } else {
                            (mcu_w, mcu_h)
                        };
                        for my in 0..scan_h {
                            for mx in 0..scan_w {
                                if restart_interval > 0 && mcu_until_rst == 0 {
                                    br.consume_restart();
                                    dc_pred = [0; 4];
                                    mcu_until_rst = restart_interval;
                                }
                                for &(cidx, td, _) in &scan_comps {
                                    let (hs, vs) = if single {
                                        (1, 1)
                                    } else {
                                        (comps[cidx].h_samp, comps[cidx].v_samp)
                                    };
                                    let bw = comps[cidx].blocks_w;
                                    for v in 0..vs {
                                        for h in 0..hs {
                                            let bx = mx * hs + h;
                                            let by = my * vs + v;
                                            let boff = (by * bw + bx) * 64;
                                            if ah == 0 {
                                                let s = br.decode_huff(&dc_ht[td])?;
                                                let diff = br.receive_extend(s & 0x0F);
                                                dc_pred[cidx] += diff;
                                                if boff < comps[cidx].coeffs.len() {
                                                    comps[cidx].coeffs[boff] = (dc_pred[cidx] << al) as i16;
                                                }
                                            } else {
                                                let bit = br.read_bit();
                                                if boff < comps[cidx].coeffs.len() && bit != 0 {
                                                    comps[cidx].coeffs[boff] |= (1i16) << al;
                                                }
                                            }
                                        }
                                    }
                                }
                                if restart_interval > 0 {
                                    mcu_until_rst -= 1;
                                }
                            }
                        }
                    } else {
                        // AC scan (always single component per ITU-T T.81)
                        let (cidx, _, ta) = scan_comps[0];
                        let c_h = comps[cidx].h_samp;
                        let c_v = comps[cidx].v_samp;
                        let scan_bw = (width as usize * c_h).div_ceil(max_h).div_ceil(8);
                        let scan_bh = (height as usize * c_v).div_ceil(max_v).div_ceil(8);
                        let bw = comps[cidx].blocks_w;
                        let se = se.min(63);
                        let mut eobrun: usize = 0;

                        for by in 0..scan_bh {
                            for bx in 0..scan_bw {
                                if restart_interval > 0 && mcu_until_rst == 0 {
                                    br.consume_restart();
                                    eobrun = 0;
                                    mcu_until_rst = restart_interval;
                                }
                                let boff = (by * bw + bx) * 64;
                                if boff + 64 > comps[cidx].coeffs.len() {
                                    continue;
                                }
                                if ah == 0 {
                                    // AC first pass
                                    if eobrun > 0 {
                                        eobrun -= 1;
                                    } else {
                                        let mut k = ss;
                                        while k <= se {
                                            let rs = br.decode_huff(&ac_ht[ta])?;
                                            let r = (rs >> 4) as usize;
                                            let s = rs & 0x0F;
                                            if s == 0 {
                                                if r == 15 {
                                                    k += 16;
                                                } else {
                                                    eobrun = 1usize << r;
                                                    if r > 0 {
                                                        eobrun += br.read_bits(r as u8) as usize;
                                                    }
                                                    eobrun -= 1;
                                                    break;
                                                }
                                            } else {
                                                k += r;
                                                if k > se {
                                                    break;
                                                }
                                                let v = br.receive_extend(s);
                                                if boff + k < comps[cidx].coeffs.len() {
                                                    comps[cidx].coeffs[boff + k] = (v << al) as i16;
                                                }
                                                k += 1;
                                            }
                                        }
                                    }
                                } else {
                                    // AC refinement pass (ITU-T T.81 G.1.2.3)
                                    let p1 = 1i16 << al;
                                    let m1 = -p1;
                                    let mut k = ss;
                                    if eobrun == 0 {
                                        while k <= se {
                                            let rs = br.decode_huff(&ac_ht[ta])?;
                                            let mut r = (rs >> 4) as usize;
                                            let s = rs & 0x0F;
                                            let mut new_val = 0i16;
                                            if s != 0 {
                                                new_val = if br.read_bit() != 0 { p1 } else { m1 };
                                            } else if r != 15 {
                                                eobrun = 1usize << r;
                                                if r > 0 {
                                                    eobrun += br.read_bits(r as u8) as usize;
                                                }
                                                break;
                                            }
                                            // Advance past `r` zero coefficients, refining any non-zero ones along the way.
                                            while k <= se {
                                                let coef = comps[cidx].coeffs[boff + k];
                                                if coef != 0 {
                                                    if br.read_bit() != 0 {
                                                        if coef > 0 {
                                                            comps[cidx].coeffs[boff + k] = coef.wrapping_add(p1);
                                                        } else {
                                                            comps[cidx].coeffs[boff + k] = coef.wrapping_add(m1);
                                                        }
                                                    }
                                                } else {
                                                    if r == 0 {
                                                        break;
                                                    }
                                                    r -= 1;
                                                }
                                                k += 1;
                                            }
                                            if s != 0 && k <= se {
                                                comps[cidx].coeffs[boff + k] = new_val;
                                            }
                                            k += 1;
                                        }
                                    }
                                    if eobrun > 0 {
                                        while k <= se {
                                            let coef = comps[cidx].coeffs[boff + k];
                                            if coef != 0 && br.read_bit() != 0 {
                                                if coef > 0 {
                                                    comps[cidx].coeffs[boff + k] = coef.wrapping_add(p1);
                                                } else {
                                                    comps[cidx].coeffs[boff + k] = coef.wrapping_add(m1);
                                                }
                                            }
                                            k += 1;
                                        }
                                        eobrun -= 1;
                                    }
                                }
                                if restart_interval > 0 {
                                    mcu_until_rst -= 1;
                                }
                            }
                        }
                    }
                }
                had_scan = true;
                pos = br.finish_scan_pos();
            }
            _ => {}
        }
    }

    if !had_sof || !had_scan {
        return Err("JPEG: incomplete image data".into());
    }

    // For progressive images, run dequantization + IDCT across all component blocks now.
    if progressive {
        let mut dequant = [0.0f32; 64];
        let mut pix = [0u8; 64];
        for c in &mut comps {
            if !qt_valid[c.qt_id] {
                return Err("JPEG: missing DQT".into());
            }
            let qtbl = &qt[c.qt_id];
            let stride = c.blocks_w * 8;
            c.plane = vec![128u8; stride * c.blocks_h * 8];
            for by in 0..c.blocks_h {
                for bx in 0..c.blocks_w {
                    let boff = (by * c.blocks_w + bx) * 64;
                    for i in 0..64 {
                        dequant[ZIGZAG[i]] = (c.coeffs[boff + i] as i32 * qtbl[i] as i32) as f32;
                    }
                    idct_8x8(&dequant, &mut pix);
                    for py in 0..8 {
                        let dst_off = (by * 8 + py) * stride + bx * 8;
                        c.plane[dst_off..dst_off + 8].copy_from_slice(&pix[py * 8..py * 8 + 8]);
                    }
                }
            }
        }
    }

    // Assemble final RGBA8888 buffer with upsampling & color conversion.
    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![255u8; w * h * 4];
    let ncomp = comps.len();
    let is_rgb_3 = ncomp == 3
        && (adobe_transform == Some(0)
            || (comps[0].id == b'R' && comps[1].id == b'G' && comps[2].id == b'B'));

    let sample_comp = |c: &JpegComp, x: usize, y: usize| -> u8 {
        let sx = (x * c.h_samp) / max_h;
        let sy = (y * c.v_samp) / max_v;
        let stride = c.blocks_w * 8;
        c.plane[sy * stride + sx]
    };

    for y in 0..h {
        for x in 0..w {
            let off = (y * w + x) * 4;
            match ncomp {
                1 => {
                    let g = sample_comp(&comps[0], x, y);
                    rgba[off] = g;
                    rgba[off + 1] = g;
                    rgba[off + 2] = g;
                    rgba[off + 3] = 255;
                }
                3 if is_rgb_3 => {
                    rgba[off] = sample_comp(&comps[0], x, y);
                    rgba[off + 1] = sample_comp(&comps[1], x, y);
                    rgba[off + 2] = sample_comp(&comps[2], x, y);
                    rgba[off + 3] = 255;
                }
                3 => {
                    let yv = sample_comp(&comps[0], x, y) as f32;
                    let cb = sample_comp(&comps[1], x, y) as f32 - 128.0;
                    let cr = sample_comp(&comps[2], x, y) as f32 - 128.0;
                    rgba[off] = clamp_u8_f32(yv + 1.402 * cr);
                    rgba[off + 1] = clamp_u8_f32(yv - 0.344136 * cb - 0.714136 * cr);
                    rgba[off + 2] = clamp_u8_f32(yv + 1.772 * cb);
                    rgba[off + 3] = 255;
                }
                4 => {
                    let (c_ch, m_ch, y_ch) = if adobe_transform == Some(2) {
                        // YCCK -> inverted CMY
                        let yv = sample_comp(&comps[0], x, y) as f32;
                        let cb = sample_comp(&comps[1], x, y) as f32 - 128.0;
                        let cr = sample_comp(&comps[2], x, y) as f32 - 128.0;
                        (
                            clamp_u8_f32(yv + 1.402 * cr) as f32,
                            clamp_u8_f32(yv - 0.344136 * cb - 0.714136 * cr) as f32,
                            clamp_u8_f32(yv + 1.772 * cb) as f32,
                        )
                    } else {
                        (
                            sample_comp(&comps[0], x, y) as f32,
                            sample_comp(&comps[1], x, y) as f32,
                            sample_comp(&comps[2], x, y) as f32,
                        )
                    };
                    let k_ch = sample_comp(&comps[3], x, y) as f32;
                    rgba[off] = clamp_u8_f32(c_ch * k_ch / 255.0);
                    rgba[off + 1] = clamp_u8_f32(m_ch * k_ch / 255.0);
                    rgba[off + 2] = clamp_u8_f32(y_ch * k_ch / 255.0);
                    rgba[off + 3] = 255;
                }
                _ => {}
            }
        }
    }

    Ok(GdImage {
        width,
        height,
        rgba,
        alpha_blending: true,
        save_alpha: false,
    })
}

// ============================================================================
// JPEG Encoder (EXIF-stripped JFIF Baseline SOF0, 4:2:0 YCbCr)
// ============================================================================

const STD_LUMA_QT: [u16; 64] = [
    16, 11, 10, 16,  24,  40,  51,  61,
    12, 12, 14, 19,  26,  58,  60,  55,
    14, 13, 16, 24,  40,  57,  69,  56,
    14, 17, 22, 29,  51,  87,  80,  62,
    18, 22, 37, 56,  68, 109, 103,  77,
    24, 35, 55, 64,  81, 104, 113,  92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103,  99,
];

const STD_CHROMA_QT: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

// ITU-T T.81 Annex K.3 standard Huffman tables
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

fn build_enc_huff(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut table = [(0u16, 0u8); 256];
    let mut code = 0u16;
    let mut idx = 0usize;
    for len in 1..=16u8 {
        for _ in 0..bits[(len - 1) as usize] {
            table[vals[idx] as usize] = (code, len);
            code = code.wrapping_add(1);
            idx += 1;
        }
        code <<= 1;
    }
    table
}

fn scale_qt(base: &[u16; 64], quality: i32) -> [u8; 64] {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [0u8; 64];
    for i in 0..64 {
        let v = ((base[ZIGZAG[i]] as u32) * scale + 50) / 100;
        out[i] = v.clamp(1, 255) as u8;
    }
    out
}

/// Fast unrolled separable even/odd butterfly 8x8 2D Forward DCT (level-shifted input `-128.0..=127.0`).
fn fdct_8x8(input: &[f32; 64], out: &mut [f32; 64]) {
    const C1: f32 = 0.49039264;
    const C2: f32 = 0.46193977;
    const C3: f32 = 0.41573481;
    const C4: f32 = 0.35355339;
    const C5: f32 = 0.27778512;
    const C6: f32 = 0.19134172;
    const C7: f32 = 0.09754516;

    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        let r = y * 8;
        let x0 = input[r];
        let x1 = input[r + 1];
        let x2 = input[r + 2];
        let x3 = input[r + 3];
        let x4 = input[r + 4];
        let x5 = input[r + 5];
        let x6 = input[r + 6];
        let x7 = input[r + 7];
        let s0 = x0 + x7;
        let s1 = x1 + x6;
        let s2 = x2 + x5;
        let s3 = x3 + x4;
        let d0 = x0 - x7;
        let d1 = x1 - x6;
        let d2 = x2 - x5;
        let d3 = x3 - x4;
        let t0 = s0 + s3;
        let t1 = s1 + s2;
        let t2 = s0 - s3;
        let t3 = s1 - s2;
        tmp[r] = (t0 + t1) * C4;
        tmp[r + 4] = (t0 - t1) * C4;
        tmp[r + 2] = t2 * C2 + t3 * C6;
        tmp[r + 6] = t2 * C6 - t3 * C2;
        tmp[r + 1] = d0 * C1 + d1 * C3 + d2 * C5 + d3 * C7;
        tmp[r + 3] = d0 * C3 - d1 * C7 - d2 * C1 - d3 * C5;
        tmp[r + 5] = d0 * C5 - d1 * C1 + d2 * C7 + d3 * C3;
        tmp[r + 7] = d0 * C7 - d1 * C5 + d2 * C3 - d3 * C1;
    }
    for u in 0..8 {
        let x0 = tmp[u];
        let x1 = tmp[8 + u];
        let x2 = tmp[16 + u];
        let x3 = tmp[24 + u];
        let x4 = tmp[32 + u];
        let x5 = tmp[40 + u];
        let x6 = tmp[48 + u];
        let x7 = tmp[56 + u];
        let s0 = x0 + x7;
        let s1 = x1 + x6;
        let s2 = x2 + x5;
        let s3 = x3 + x4;
        let d0 = x0 - x7;
        let d1 = x1 - x6;
        let d2 = x2 - x5;
        let d3 = x3 - x4;
        let t0 = s0 + s3;
        let t1 = s1 + s2;
        let t2 = s0 - s3;
        let t3 = s1 - s2;
        out[u] = (t0 + t1) * C4;
        out[32 + u] = (t0 - t1) * C4;
        out[16 + u] = t2 * C2 + t3 * C6;
        out[48 + u] = t2 * C6 - t3 * C2;
        out[8 + u] = d0 * C1 + d1 * C3 + d2 * C5 + d3 * C7;
        out[24 + u] = d0 * C3 - d1 * C7 - d2 * C1 - d3 * C5;
        out[40 + u] = d0 * C5 - d1 * C1 + d2 * C7 + d3 * C3;
        out[56 + u] = d0 * C7 - d1 * C5 + d2 * C3 - d3 * C1;
    }
}

struct JpegBitWriter {
    out: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl JpegBitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn put_bits(&mut self, val: u16, n: u8) {
        self.buf = (self.buf << n) | ((val as u32) & ((1u32 << n) - 1));
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            let b = ((self.buf >> self.bits) & 0xFF) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0x00);
            }
        }
    }

    fn flush(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.put_bits((1u16 << pad) - 1, pad);
        }
    }
}

#[inline]
fn jpeg_bit_size(v: i32) -> (u8, u16) {
    let abs = v.unsigned_abs();
    if abs == 0 {
        return (0, 0);
    }
    let n = (32 - abs.leading_zeros()) as u8;
    let bits = if v > 0 {
        v as u16
    } else {
        (v + ((1i32 << n) - 1)) as u16
    };
    (n, bits)
}

fn encode_jpeg_block(
    bw: &mut JpegBitWriter,
    block: &[f32; 64],
    qt_zz: &[u8; 64],
    dc_huff: &[(u16, u8); 256],
    ac_huff: &[(u16, u8); 256],
    dc_pred: &mut i32,
) {
    let mut dct = [0.0f32; 64];
    fdct_8x8(block, &mut dct);
    let mut zz = [0i32; 64];
    for i in 0..64 {
        let q = qt_zz[i] as f32;
        let v = dct[ZIGZAG[i]] / q;
        zz[i] = if v >= 0.0 {
            (v + 0.5) as i32
        } else {
            (v - 0.5) as i32
        };
    }
    // DC
    let diff = zz[0] - *dc_pred;
    *dc_pred = zz[0];
    let (dc_s, dc_bits) = jpeg_bit_size(diff);
    let (hcode, hlen) = dc_huff[dc_s as usize];
    bw.put_bits(hcode, hlen);
    if dc_s > 0 {
        bw.put_bits(dc_bits, dc_s);
    }
    // AC
    let mut last_nz = 63usize;
    while last_nz > 0 && zz[last_nz] == 0 {
        last_nz -= 1;
    }
    if last_nz == 0 {
        let (eob_c, eob_l) = ac_huff[0x00];
        bw.put_bits(eob_c, eob_l);
        return;
    }
    let mut zeros = 0usize;
    for i in 1..=last_nz {
        let v = zz[i];
        if v == 0 {
            zeros += 1;
            if zeros == 16 {
                let (z_c, z_l) = ac_huff[0xF0];
                bw.put_bits(z_c, z_l);
                zeros = 0;
            }
        } else {
            let (s, bits) = jpeg_bit_size(v);
            let sym = ((zeros as u8) << 4) | s;
            let (ac_c, ac_l) = ac_huff[sym as usize];
            bw.put_bits(ac_c, ac_l);
            bw.put_bits(bits, s);
            zeros = 0;
        }
    }
    if last_nz < 63 {
        let (eob_c, eob_l) = ac_huff[0x00];
        bw.put_bits(eob_c, eob_l);
    }
}

pub(crate) fn encode_jpeg(img: &GdImage, quality: i32) -> Vec<u8> {
    let eff_q = if quality < 0 { 75 } else { quality.clamp(0, 100) };
    let qt_y = scale_qt(&STD_LUMA_QT, eff_q);
    let qt_c = scale_qt(&STD_CHROMA_QT, eff_q);
    let dc_y = build_enc_huff(&DC_LUMA_BITS, &DC_LUMA_VALS);
    let ac_y = build_enc_huff(&AC_LUMA_BITS, &AC_LUMA_VALS);
    let dc_c = build_enc_huff(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
    let ac_c = build_enc_huff(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

    let w = img.width as usize;
    let h = img.height as usize;
    let mut bw = JpegBitWriter::new((w * h / 4).max(1024));

    // SOI
    bw.out.extend_from_slice(&[0xFF, 0xD8]);
    // APP0 JFIF (clean, zero EXIF!)
    bw.out.extend_from_slice(&[
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
    // DQT 0 (Y) & DQT 1 (CbCr)
    bw.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    bw.out.extend_from_slice(&qt_y);
    bw.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x01]);
    bw.out.extend_from_slice(&qt_c);
    // SOF0 (8-bit, 3 components, 4:2:0)
    bw.out.extend_from_slice(&[
        0xFF,
        0xC0,
        0x00,
        0x11,
        0x08,
        ((img.height >> 8) & 0xFF) as u8,
        (img.height & 0xFF) as u8,
        ((img.width >> 8) & 0xFF) as u8,
        (img.width & 0xFF) as u8,
        0x03,
        0x01, 0x22, 0x00, // Y: 2x2, QT 0
        0x02, 0x11, 0x01, // Cb: 1x1, QT 1
        0x03, 0x11, 0x01, // Cr: 1x1, QT 1
    ]);
    // DHT helper
    let write_dht = |out: &mut Vec<u8>, id: u8, bits: &[u8; 16], vals: &[u8]| {
        let len = (2 + 1 + 16 + vals.len()) as u16;
        out.extend_from_slice(&[0xFF, 0xC4, (len >> 8) as u8, (len & 0xFF) as u8, id]);
        out.extend_from_slice(bits);
        out.extend_from_slice(vals);
    };
    write_dht(&mut bw.out, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
    write_dht(&mut bw.out, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
    write_dht(&mut bw.out, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
    write_dht(&mut bw.out, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);
    // SOS
    bw.out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut dc_y_pred = 0i32;
    let mut dc_cb_pred = 0i32;
    let mut dc_cr_pred = 0i32;

    let mut y_blk = [0.0f32; 64];
    let mut cb_blk = [0.0f32; 64];
    let mut cr_blk = [0.0f32; 64];

    let mut y_mcu = [0.0f32; 256];
    let mut cb_mcu = [0.0f32; 256];
    let mut cr_mcu = [0.0f32; 256];

    for my in (0..h).step_by(16) {
        for mx in (0..w).step_by(16) {
            for dy in 0..16 {
                let sy = (my + dy).min(h - 1);
                let row_off = sy * w * 4;
                for dx in 0..16 {
                    let sx = (mx + dx).min(w - 1);
                    let p = row_off + sx * 4;
                    let r = img.rgba[p] as f32;
                    let g = img.rgba[p + 1] as f32;
                    let b = img.rgba[p + 2] as f32;
                    let idx = dy * 16 + dx;
                    y_mcu[idx] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    cb_mcu[idx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                    cr_mcu[idx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
                }
            }
            // 4 Y blocks (TL, TR, BL, BR)
            for by in 0..2 {
                for bx in 0..2 {
                    for py in 0..8 {
                        let srow = (by * 8 + py) * 16 + bx * 8;
                        y_blk[py * 8..py * 8 + 8].copy_from_slice(&y_mcu[srow..srow + 8]);
                    }
                    encode_jpeg_block(&mut bw, &y_blk, &qt_y, &dc_y, &ac_y, &mut dc_y_pred);
                }
            }
            // Downsample Cb & Cr 2x2
            for py in 0..8 {
                for px in 0..8 {
                    let i0 = (py * 2) * 16 + (px * 2);
                    let i1 = i0 + 1;
                    let i2 = i0 + 16;
                    let i3 = i2 + 1;
                    cb_blk[py * 8 + px] = 0.25 * (cb_mcu[i0] + cb_mcu[i1] + cb_mcu[i2] + cb_mcu[i3]);
                    cr_blk[py * 8 + px] = 0.25 * (cr_mcu[i0] + cr_mcu[i1] + cr_mcu[i2] + cr_mcu[i3]);
                }
            }
            encode_jpeg_block(&mut bw, &cb_blk, &qt_c, &dc_c, &ac_c, &mut dc_cb_pred);
            encode_jpeg_block(&mut bw, &cr_blk, &qt_c, &dc_c, &ac_c, &mut dc_cr_pred);
        }
    }

    bw.flush();
    // EOI
    bw.out.extend_from_slice(&[0xFF, 0xD9]);
    bw.out
}

// ============================================================================
// PNG Decoder & Encoder (reusing `super::py_zlib`)
// ============================================================================

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let ia = a as i32;
    let ib = b as i32;
    let ic = c as i32;
    let p = ia + ib - ic;
    let pa = (p - ia).abs();
    let pb = (p - ib).abs();
    let pc = (p - ic).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn png_unfilter_pass(
    raw: &[u8],
    pos: &mut usize,
    pass_w: usize,
    pass_h: usize,
    bpp_bits: usize,
) -> Result<Vec<u8>, String> {
    let row_bytes = (pass_w * bpp_bits).div_ceil(8);
    let bpp = bpp_bits.div_ceil(8).max(1);
    let mut out = vec![0u8; row_bytes * pass_h];
    let mut prev = vec![0u8; row_bytes];
    for y in 0..pass_h {
        if *pos + 1 + row_bytes > raw.len() {
            return Err("PNG: truncated scanline data".into());
        }
        let ftype = raw[*pos];
        *pos += 1;
        let src = &raw[*pos..*pos + row_bytes];
        *pos += row_bytes;
        let dst = &mut out[y * row_bytes..(y + 1) * row_bytes];
        match ftype {
            0 => dst.copy_from_slice(src),
            1 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { dst[i - bpp] } else { 0 };
                    dst[i] = src[i].wrapping_add(left);
                }
            }
            2 => {
                for i in 0..row_bytes {
                    dst[i] = src[i].wrapping_add(prev[i]);
                }
            }
            3 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { dst[i - bpp] as u16 } else { 0 };
                    let up = prev[i] as u16;
                    dst[i] = src[i].wrapping_add(((left + up) >> 1) as u8);
                }
            }
            4 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { dst[i - bpp] } else { 0 };
                    let up = prev[i];
                    let ul = if i >= bpp { prev[i - bpp] } else { 0 };
                    dst[i] = src[i].wrapping_add(paeth(left, up, ul));
                }
            }
            _ => return Err("PNG: invalid filter type".into()),
        }
        prev.copy_from_slice(dst);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn png_row_to_rgba(
    row: &[u8],
    pass_w: usize,
    color_type: u8,
    bit_depth: u8,
    plte: &[u8],
    trns: &[u8],
    mut emit: impl FnMut(usize, [u8; 4]),
) {
    let scale_sub8 = |v: u8, bd: u8| -> u8 {
        match bd {
            1 => if v != 0 { 255 } else { 0 },
            2 => v * 85,
            4 => v * 17,
            _ => v,
        }
    };
    let get_sample = |x: usize| -> u8 {
        let bits = bit_depth as usize;
        let bit_pos = x * bits;
        let byte = row[bit_pos >> 3];
        let shift = 8 - bits - (bit_pos & 7);
        (byte >> shift) & ((1u8 << bits) - 1)
    };
    match color_type {
        0 => {
            // Grayscale
            let trns_v = if trns.len() >= 2 {
                Some(u16::from_be_bytes([trns[0], trns[1]]))
            } else {
                None
            };
            for x in 0..pass_w {
                let (raw_v, g) = if bit_depth == 16 {
                    let v16 = u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]);
                    (v16, (v16 >> 8) as u8)
                } else if bit_depth == 8 {
                    (row[x] as u16, row[x])
                } else {
                    let s = get_sample(x);
                    (s as u16, scale_sub8(s, bit_depth))
                };
                let a = if trns_v == Some(raw_v) { 0 } else { 255 };
                emit(x, [g, g, g, a]);
            }
        }
        2 => {
            // RGB
            let trns_rgb = if trns.len() >= 6 {
                Some((
                    u16::from_be_bytes([trns[0], trns[1]]),
                    u16::from_be_bytes([trns[2], trns[3]]),
                    u16::from_be_bytes([trns[4], trns[5]]),
                ))
            } else {
                None
            };
            for x in 0..pass_w {
                if bit_depth == 16 {
                    let o = x * 6;
                    let r16 = u16::from_be_bytes([row[o], row[o + 1]]);
                    let g16 = u16::from_be_bytes([row[o + 2], row[o + 3]]);
                    let b16 = u16::from_be_bytes([row[o + 4], row[o + 5]]);
                    let a = if trns_rgb == Some((r16, g16, b16)) { 0 } else { 255 };
                    emit(x, [(r16 >> 8) as u8, (g16 >> 8) as u8, (b16 >> 8) as u8, a]);
                } else {
                    let o = x * 3;
                    let (r, g, b) = (row[o], row[o + 1], row[o + 2]);
                    let a = if trns_rgb == Some((r as u16, g as u16, b as u16)) { 0 } else { 255 };
                    emit(x, [r, g, b, a]);
                }
            }
        }
        3 => {
            // Indexed palette
            for x in 0..pass_w {
                let idx = if bit_depth == 8 {
                    row[x] as usize
                } else {
                    get_sample(x) as usize
                };
                let (r, g, b) = if idx * 3 + 2 < plte.len() {
                    (plte[idx * 3], plte[idx * 3 + 1], plte[idx * 3 + 2])
                } else {
                    (0, 0, 0)
                };
                let a = if idx < trns.len() { trns[idx] } else { 255 };
                emit(x, [r, g, b, a]);
            }
        }
        4 => {
            // Grayscale + Alpha
            for x in 0..pass_w {
                if bit_depth == 16 {
                    let o = x * 4;
                    let g = row[o];
                    let a = row[o + 2];
                    emit(x, [g, g, g, a]);
                } else {
                    let o = x * 2;
                    let g = row[o];
                    let a = row[o + 1];
                    emit(x, [g, g, g, a]);
                }
            }
        }
        6 => {
            // RGBA
            for x in 0..pass_w {
                if bit_depth == 16 {
                    let o = x * 8;
                    emit(x, [row[o], row[o + 2], row[o + 4], row[o + 6]]);
                } else {
                    let o = x * 4;
                    emit(x, [row[o], row[o + 1], row[o + 2], row[o + 3]]);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn decode_png(data: &[u8]) -> Result<GdImage, String> {
    if data.len() < 33 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("PNG: invalid signature".into());
    }
    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlace = 0u8;
    let mut got_ihdr = false;
    let mut plte: Vec<u8> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();

    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let ctype = &data[pos + 4..pos + 8];
        let cdata_start = pos + 8;
        let Some(cdata_end) = cdata_start.checked_add(len) else {
            return Err("PNG: chunk length overflow".into());
        };
        if cdata_end + 4 > data.len() {
            return Err("PNG: truncated chunk".into());
        }
        let cdata = &data[cdata_start..cdata_end];
        pos = cdata_end + 4;

        match ctype {
            b"IHDR" => {
                if cdata.len() < 13 {
                    return Err("PNG: invalid IHDR".into());
                }
                width = u32::from_be_bytes([cdata[0], cdata[1], cdata[2], cdata[3]]);
                height = u32::from_be_bytes([cdata[4], cdata[5], cdata[6], cdata[7]]);
                bit_depth = cdata[8];
                color_type = cdata[9];
                let comp = cdata[10];
                let filt = cdata[11];
                interlace = cdata[12];
                if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
                    return Err("PNG: invalid dimensions".into());
                }
                if (width as usize).saturating_mul(height as usize) > MAX_PIXELS {
                    return Err("PNG: image exceeds pixel limit".into());
                }
                if comp != 0 || filt != 0 || interlace > 1 {
                    return Err("PNG: unsupported header flags".into());
                }
                got_ihdr = true;
            }
            b"PLTE" => plte.extend_from_slice(cdata),
            b"tRNS" => trns.extend_from_slice(cdata),
            b"IDAT" => idat.extend_from_slice(cdata),
            b"IEND" => break,
            _ => {}
        }
    }
    if !got_ihdr || idat.is_empty() {
        return Err("PNG: missing IHDR or IDAT".into());
    }

    let channels: usize = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err("PNG: invalid color type".into()),
    };
    if !matches!(bit_depth, 1 | 2 | 4 | 8 | 16) {
        return Err("PNG: invalid bit depth".into());
    }
    let bpp_bits = channels * (bit_depth as usize);
    let max_raw = ((width as usize * bpp_bits).div_ceil(8) + 1)
        .saturating_mul(height as usize)
        .saturating_mul(2)
        .max(1024);
    let raw = py_zlib::decompress_framed(&idat, 15, max_raw)?;

    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![0u8; w * h * 4];
    let mut rpos = 0usize;

    if interlace == 0 {
        let unf = png_unfilter_pass(&raw, &mut rpos, w, h, bpp_bits)?;
        let row_bytes = (w * bpp_bits).div_ceil(8);
        for y in 0..h {
            let row = &unf[y * row_bytes..(y + 1) * row_bytes];
            png_row_to_rgba(row, w, color_type, bit_depth, &plte, &trns, |x, px| {
                let o = (y * w + x) * 4;
                rgba[o..o + 4].copy_from_slice(&px);
            });
        }
    } else {
        // Adam7 7-pass interlacing
        const X_START: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
        const Y_START: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
        const X_STEP: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
        const Y_STEP: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];
        for p in 0..7 {
            if w <= X_START[p] || h <= Y_START[p] {
                continue;
            }
            let pw = (w - X_START[p]).div_ceil(X_STEP[p]);
            let ph = (h - Y_START[p]).div_ceil(Y_STEP[p]);
            let unf = png_unfilter_pass(&raw, &mut rpos, pw, ph, bpp_bits)?;
            let row_bytes = (pw * bpp_bits).div_ceil(8);
            for py in 0..ph {
                let dy = Y_START[p] + py * Y_STEP[p];
                let row = &unf[py * row_bytes..(py + 1) * row_bytes];
                png_row_to_rgba(row, pw, color_type, bit_depth, &plte, &trns, |px_i, px| {
                    let dx = X_START[p] + px_i * X_STEP[p];
                    let o = (dy * w + dx) * 4;
                    rgba[o..o + 4].copy_from_slice(&px);
                });
            }
        }
    }

    Ok(GdImage {
        width,
        height,
        rgba,
        alpha_blending: true,
        save_alpha: false,
    })
}

pub(crate) fn encode_png(img: &GdImage, quality: i32) -> Result<Vec<u8>, String> {
    let level = if quality < 0 { 6 } else { quality.clamp(0, 9) };
    let use_rgba = img.save_alpha;
    let bpp = if use_rgba { 4usize } else { 3usize };
    let w = img.width as usize;
    let h = img.height as usize;
    let row_bytes = w * bpp;
    let mut raw = Vec::with_capacity((row_bytes + 1) * h);
    let mut cur = vec![0u8; row_bytes];

    for y in 0..h {
        let src_row = &img.rgba[y * w * 4..(y + 1) * w * 4];
        if use_rgba {
            cur.copy_from_slice(src_row);
        } else {
            for x in 0..w {
                cur[x * 3] = src_row[x * 4];
                cur[x * 3 + 1] = src_row[x * 4 + 1];
                cur[x * 3 + 2] = src_row[x * 4 + 2];
            }
        }
        // Filter type 1 (Sub) for fast, solid compression
        raw.push(1);
        for i in 0..row_bytes {
            let left = if i >= bpp { cur[i - bpp] } else { 0 };
            raw.push(cur[i].wrapping_sub(left));
        }
    }

    let zdata = py_zlib::compress_framed(&raw, level, 15)?;
    let mut out = Vec::with_capacity(zdata.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let push_chunk = |out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]| {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let crc_start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        let c = py_zlib::crc32(&out[crc_start..], 0);
        out.extend_from_slice(&c.to_be_bytes());
    };

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&img.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&img.height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = if use_rgba { 6 } else { 2 };
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &zdata);
    push_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

// ============================================================================
// GIF87a / GIF89a Decoder (LZW, Global/Local Palette, Interlace, Transparency)
// ============================================================================

pub(crate) fn decode_gif(data: &[u8]) -> Result<GdImage, String> {
    if data.len() < 13 || (&data[0..6] != b"GIF87a" && &data[0..6] != b"GIF89a") {
        return Err("GIF: invalid header".into());
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as u32;
    let height = u16::from_le_bytes([data[8], data[9]]) as u32;
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err("GIF: invalid dimensions".into());
    }
    if (width as usize).saturating_mul(height as usize) > MAX_PIXELS {
        return Err("GIF: image exceeds pixel limit".into());
    }
    let packed = data[10];
    let mut pos = 13usize;
    let global_ct = if (packed & 0x80) != 0 {
        let sz = 3usize * (1usize << ((packed & 7) + 1));
        if pos + sz > data.len() {
            return Err("GIF: truncated global color table".into());
        }
        let ct = &data[pos..pos + sz];
        pos += sz;
        Some(ct)
    } else {
        None
    };

    let mut transp_idx: Option<u8> = None;
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];

    while pos < data.len() {
        match data[pos] {
            0x21 => {
                // Extension block
                if pos + 2 > data.len() {
                    break;
                }
                let label = data[pos + 1];
                pos += 2;
                if label == 0xF9 && pos + 6 <= data.len() && data[pos] == 4 {
                    let gce_flags = data[pos + 1];
                    transp_idx = if (gce_flags & 1) != 0 { Some(data[pos + 4]) } else { None };
                }
                while pos < data.len() {
                    let blen = data[pos] as usize;
                    pos += 1;
                    if blen == 0 {
                        break;
                    }
                    pos = (pos + blen).min(data.len());
                }
            }
            0x2C => {
                // Image descriptor (decode first frame)
                if pos + 10 > data.len() {
                    return Err("GIF: truncated image descriptor".into());
                }
                let left = u16::from_le_bytes([data[pos + 1], data[pos + 2]]) as usize;
                let top = u16::from_le_bytes([data[pos + 3], data[pos + 4]]) as usize;
                let iw = u16::from_le_bytes([data[pos + 5], data[pos + 6]]) as usize;
                let ih = u16::from_le_bytes([data[pos + 7], data[pos + 8]]) as usize;
                let iflags = data[pos + 9];
                pos += 10;
                let interlaced = (iflags & 0x40) != 0;
                let local_ct = if (iflags & 0x80) != 0 {
                    let sz = 3usize * (1usize << ((iflags & 7) + 1));
                    if pos + sz > data.len() {
                        return Err("GIF: truncated local color table".into());
                    }
                    let ct = &data[pos..pos + sz];
                    pos += sz;
                    Some(ct)
                } else {
                    None
                };
                let ct = local_ct.or(global_ct).ok_or_else(|| "GIF: missing palette".to_owned())?;
                if pos >= data.len() {
                    return Err("GIF: missing LZW min code size".into());
                }
                let min_code_size = data[pos] as usize;
                pos += 1;
                if !(2..=8).contains(&min_code_size) {
                    return Err("GIF: invalid LZW code size".into());
                }
                // Gather sub-blocks
                let mut lzw_data = Vec::new();
                while pos < data.len() {
                    let blen = data[pos] as usize;
                    pos += 1;
                    if blen == 0 {
                        break;
                    }
                    if pos + blen > data.len() {
                        lzw_data.extend_from_slice(&data[pos..]);
                        break;
                    }
                    lzw_data.extend_from_slice(&data[pos..pos + blen]);
                    pos += blen;
                }
                let indices = gif_lzw_decode(&lzw_data, min_code_size, iw.saturating_mul(ih))?;
                // Map indices into RGBA canvas (handling interlace passes)
                let mut row_map = Vec::with_capacity(ih);
                if interlaced {
                    for &(start, step) in &[(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < ih {
                            row_map.push(y);
                            y += step;
                        }
                    }
                } else {
                    for y in 0..ih {
                        row_map.push(y);
                    }
                }
                let cw = width as usize;
                let ch = height as usize;
                for (src_y, &dst_rel_y) in row_map.iter().enumerate() {
                    let dy = top + dst_rel_y;
                    if dy >= ch {
                        continue;
                    }
                    for sx in 0..iw {
                        let dx = left + sx;
                        if dx >= cw {
                            continue;
                        }
                        let i = src_y * iw + sx;
                        if i >= indices.len() {
                            break;
                        }
                        let cidx = indices[i];
                        let o = (dy * cw + dx) * 4;
                        if transp_idx == Some(cidx) {
                            rgba[o + 3] = 0;
                        } else {
                            let ci = (cidx as usize) * 3;
                            if ci + 2 < ct.len() {
                                rgba[o] = ct[ci];
                                rgba[o + 1] = ct[ci + 1];
                                rgba[o + 2] = ct[ci + 2];
                                rgba[o + 3] = 255;
                            }
                        }
                    }
                }
                break;
            }
            0x3B => break,
            _ => pos += 1,
        }
    }

    Ok(GdImage {
        width,
        height,
        rgba,
        alpha_blending: true,
        save_alpha: false,
    })
}

fn gif_lzw_decode(data: &[u8], min_code_size: usize, expected: usize) -> Result<Vec<u8>, String> {
    let clear_code = 1u16 << min_code_size;
    let eoi_code = clear_code + 1;
    let mut code_size = min_code_size + 1;
    let mut next_code = eoi_code + 1;

    let mut prefix = [0u16; 4096];
    let mut suffix = [0u8; 4096];
    let mut stack = Vec::with_capacity(4096);
    for i in 0..clear_code {
        suffix[i as usize] = i as u8;
    }

    let mut out = Vec::with_capacity(expected);
    let mut bit_buf = 0u32;
    let mut bit_cnt = 0usize;
    let mut byte_pos = 0usize;
    let mut prev_code: Option<u16> = None;
    let mut first_char = 0u8;

    while out.len() < expected {
        while bit_cnt < code_size {
            if byte_pos >= data.len() {
                return Ok(out);
            }
            bit_buf |= (data[byte_pos] as u32) << bit_cnt;
            byte_pos += 1;
            bit_cnt += 8;
        }
        let code = (bit_buf & ((1u32 << code_size) - 1)) as u16;
        bit_buf >>= code_size;
        bit_cnt -= code_size;

        if code == clear_code {
            code_size = min_code_size + 1;
            next_code = eoi_code + 1;
            prev_code = None;
            continue;
        }
        if code == eoi_code {
            break;
        }

        let mut cur = code;
        stack.clear();
        if cur >= next_code {
            let Some(p) = prev_code else {
                break;
            };
            stack.push(first_char);
            cur = p;
        }
        while cur >= clear_code {
            if stack.len() >= 4096 {
                return Err("GIF: corrupt LZW stream".into());
            }
            stack.push(suffix[cur as usize]);
            cur = prefix[cur as usize];
        }
        first_char = cur as u8;
        stack.push(first_char);
        while let Some(b) = stack.pop() {
            out.push(b);
            if out.len() >= expected {
                break;
            }
        }
        if let Some(p) = prev_code {
            if next_code < 4096 {
                prefix[next_code as usize] = p;
                suffix[next_code as usize] = first_char;
                next_code += 1;
                if next_code == (1u16 << code_size) && code_size < 12 {
                    code_size += 1;
                }
            }
        }
        prev_code = Some(code);
    }
    Ok(out)
}

// ============================================================================
// BMP Decoder (24-bit BGR and 32-bit BGRA uncompressed)
// ============================================================================

pub(crate) fn decode_bmp(data: &[u8]) -> Result<GdImage, String> {
    if data.len() < 54 || &data[0..2] != b"BM" {
        return Err("BMP: invalid header".into());
    }
    let pixel_off = u32::from_le_bytes([data[10], data[11], data[12], data[13]]) as usize;
    let raw_w = i32::from_le_bytes([data[18], data[19], data[20], data[21]]);
    let raw_h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]);
    let bpp = u16::from_le_bytes([data[28], data[29]]);
    let comp = u32::from_le_bytes([data[30], data[31], data[32], data[33]]);
    if comp != 0 && comp != 3 {
        return Err("BMP: compressed BMP not supported".into());
    }
    if bpp != 24 && bpp != 32 {
        return Err("BMP: only 24/32-bit BMP supported".into());
    }
    let width = raw_w.unsigned_abs();
    let height = raw_h.unsigned_abs();
    let top_down = raw_h < 0;
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err("BMP: invalid dimensions".into());
    }
    if (width as usize).saturating_mul(height as usize) > MAX_PIXELS {
        return Err("BMP: image exceeds pixel limit".into());
    }
    let w = width as usize;
    let h = height as usize;
    let bytes_pp = (bpp / 8) as usize;
    let row_stride = (w * bytes_pp).div_ceil(4) * 4;
    if pixel_off + row_stride * h > data.len() {
        return Err("BMP: truncated pixel data".into());
    }
    let mut rgba = vec![255u8; w * h * 4];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src_row = pixel_off + src_y * row_stride;
        for x in 0..w {
            let s = src_row + x * bytes_pp;
            let d = (y * w + x) * 4;
            rgba[d] = data[s + 2];
            rgba[d + 1] = data[s + 1];
            rgba[d + 2] = data[s];
            rgba[d + 3] = if bytes_pp == 4 { data[s + 3] } else { 255 };
        }
    }
    Ok(GdImage {
        width,
        height,
        rgba,
        alpha_blending: true,
        save_alpha: false,
    })
}

// ============================================================================
// GD Image Manipulation (Resample, Resize, Rotate, Flip, Drawing)
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_resampled(
    dst: &mut GdImage,
    src_w_full: u32,
    src_h_full: u32,
    src_rgba: &[u8],
    dst_x: i32,
    dst_y: i32,
    src_x: i32,
    src_y: i32,
    dst_w: i32,
    dst_h: i32,
    src_w: i32,
    src_h: i32,
) {
    if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
        return;
    }
    let sw_full = src_w_full as usize;
    let sh_full = src_h_full as usize;
    let dw_full = dst.width as usize;
    let dh_full = dst.height as usize;

    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;
    let down_x = scale_x > 1.0;
    let down_y = scale_y > 1.0;
    let blend = dst.alpha_blending;

    for dy_i in 0..dst_h {
        let out_y = dst_y + dy_i;
        if out_y < 0 || (out_y as usize) >= dh_full {
            continue;
        }
        let oy = out_y as usize;

        if down_x || down_y {
            // High-quality area / box average resampling
            let fy0 = src_y as f64 + (dy_i as f64) * scale_y;
            let fy1 = (src_y as f64 + ((dy_i + 1) as f64) * scale_y).max(fy0 + 1e-6);
            let iy0 = (fy0.floor() as i32).max(0) as usize;
            let iy1 = ((fy1.ceil() as i32).min(sh_full as i32) - 1).max(iy0 as i32) as usize;

            for dx_i in 0..dst_w {
                let out_x = dst_x + dx_i;
                if out_x < 0 || (out_x as usize) >= dw_full {
                    continue;
                }
                let ox = out_x as usize;
                let fx0 = src_x as f64 + (dx_i as f64) * scale_x;
                let fx1 = (src_x as f64 + ((dx_i + 1) as f64) * scale_x).max(fx0 + 1e-6);
                let ix0 = (fx0.floor() as i32).max(0) as usize;
                let ix1 = ((fx1.ceil() as i32).min(sw_full as i32) - 1).max(ix0 as i32) as usize;

                let mut acc_r = 0.0f64;
                let mut acc_g = 0.0f64;
                let mut acc_b = 0.0f64;
                let mut acc_a = 0.0f64;
                let mut wsum = 0.0f64;

                for sy in iy0..=iy1 {
                    if sy >= sh_full {
                        continue;
                    }
                    let wy = ((sy as f64 + 1.0).min(fy1) - (sy as f64).max(fy0)).max(0.0);
                    let row = sy * sw_full * 4;
                    for sx in ix0..=ix1 {
                        if sx >= sw_full {
                            continue;
                        }
                        let wx = ((sx as f64 + 1.0).min(fx1) - (sx as f64).max(fx0)).max(0.0);
                        let wt = wx * wy;
                        if wt <= 0.0 {
                            continue;
                        }
                        let o = row + sx * 4;
                        acc_r += src_rgba[o] as f64 * wt;
                        acc_g += src_rgba[o + 1] as f64 * wt;
                        acc_b += src_rgba[o + 2] as f64 * wt;
                        acc_a += src_rgba[o + 3] as f64 * wt;
                        wsum += wt;
                    }
                }
                if wsum > 0.0 {
                    let px = [
                        (acc_r / wsum + 0.5).clamp(0.0, 255.0) as u8,
                        (acc_g / wsum + 0.5).clamp(0.0, 255.0) as u8,
                        (acc_b / wsum + 0.5).clamp(0.0, 255.0) as u8,
                        (acc_a / wsum + 0.5).clamp(0.0, 255.0) as u8,
                    ];
                    let doff = (oy * dw_full + ox) * 4;
                    blend_pixel(&mut dst.rgba[doff..doff + 4], px, blend);
                }
            }
        } else {
            // Bilinear interpolation for 1:1 and upscaling
            let sy_f = src_y as f64 + ((dy_i as f64 + 0.5) * scale_y - 0.5);
            let sy0 = sy_f.floor() as i32;
            let sy1 = sy0 + 1;
            let fy = sy_f - (sy0 as f64);
            let cy0 = sy0.clamp(0, sh_full as i32 - 1) as usize;
            let cy1 = sy1.clamp(0, sh_full as i32 - 1) as usize;

            for dx_i in 0..dst_w {
                let out_x = dst_x + dx_i;
                if out_x < 0 || (out_x as usize) >= dw_full {
                    continue;
                }
                let ox = out_x as usize;
                let sx_f = src_x as f64 + ((dx_i as f64 + 0.5) * scale_x - 0.5);
                let sx0 = sx_f.floor() as i32;
                let sx1 = sx0 + 1;
                let fx = sx_f - (sx0 as f64);
                let cx0 = sx0.clamp(0, sw_full as i32 - 1) as usize;
                let cx1 = sx1.clamp(0, sw_full as i32 - 1) as usize;

                let o00 = (cy0 * sw_full + cx0) * 4;
                let o10 = (cy0 * sw_full + cx1) * 4;
                let o01 = (cy1 * sw_full + cx0) * 4;
                let o11 = (cy1 * sw_full + cx1) * 4;

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let mut px = [0u8; 4];
                for c in 0..4 {
                    let v = src_rgba[o00 + c] as f64 * w00
                        + src_rgba[o10 + c] as f64 * w10
                        + src_rgba[o01 + c] as f64 * w01
                        + src_rgba[o11 + c] as f64 * w11;
                    px[c] = (v + 0.5).clamp(0.0, 255.0) as u8;
                }
                let doff = (oy * dw_full + ox) * 4;
                blend_pixel(&mut dst.rgba[doff..doff + 4], px, blend);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_resized(
    dst: &mut GdImage,
    src_w_full: u32,
    src_h_full: u32,
    src_rgba: &[u8],
    dst_x: i32,
    dst_y: i32,
    src_x: i32,
    src_y: i32,
    dst_w: i32,
    dst_h: i32,
    src_w: i32,
    src_h: i32,
) {
    if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
        return;
    }
    let sw_full = src_w_full as usize;
    let sh_full = src_h_full as usize;
    let dw_full = dst.width as usize;
    let dh_full = dst.height as usize;
    let blend = dst.alpha_blending;

    for dy_i in 0..dst_h {
        let oy = dst_y + dy_i;
        if oy < 0 || (oy as usize) >= dh_full {
            continue;
        }
        let sy = src_y + (dy_i as i64 * src_h as i64 / dst_h as i64) as i32;
        if sy < 0 || (sy as usize) >= sh_full {
            continue;
        }
        for dx_i in 0..dst_w {
            let ox = dst_x + dx_i;
            if ox < 0 || (ox as usize) >= dw_full {
                continue;
            }
            let sx = src_x + (dx_i as i64 * src_w as i64 / dst_w as i64) as i32;
            if sx < 0 || (sx as usize) >= sw_full {
                continue;
            }
            let so = ((sy as usize) * sw_full + (sx as usize)) * 4;
            let doff = ((oy as usize) * dw_full + (ox as usize)) * 4;
            let px = [src_rgba[so], src_rgba[so + 1], src_rgba[so + 2], src_rgba[so + 3]];
            blend_pixel(&mut dst.rgba[doff..doff + 4], px, blend);
        }
    }
}

/// Rotate image counter-clockwise by `angle_deg` degrees (PHP GD convention: `-90` / `270` = 90° CW).
pub(crate) fn rotate(src: &GdImage, angle_deg: f64, bg_color: i64) -> Option<GdImage> {
    let mut norm = angle_deg % 360.0;
    if norm < 0.0 {
        norm += 360.0;
    }
    let w = src.width as usize;
    let h = src.height as usize;

    // Exact fast paths for 0°, 90°, 180°, 270° (lossless, zero blur!)
    if norm.abs() < 1e-6 || (360.0 - norm).abs() < 1e-6 {
        return Some(GdImage {
            width: src.width,
            height: src.height,
            rgba: src.rgba.clone(),
            alpha_blending: src.alpha_blending,
            save_alpha: src.save_alpha,
        });
    }
    if (norm - 90.0).abs() < 1e-6 {
        // 90° CCW
        let mut out = GdImage::new_truecolor(src.height, src.width)?;
        out.alpha_blending = src.alpha_blending;
        out.save_alpha = src.save_alpha;
        let nw = out.width as usize;
        for dy in 0..w {
            let sx = w - 1 - dy;
            for dx in 0..h {
                let sy = dx;
                let so = (sy * w + sx) * 4;
                let doff = (dy * nw + dx) * 4;
                out.rgba[doff..doff + 4].copy_from_slice(&src.rgba[so..so + 4]);
            }
        }
        return Some(out);
    }
    if (norm - 180.0).abs() < 1e-6 {
        // 180°
        let mut out = GdImage::new_truecolor(src.width, src.height)?;
        out.alpha_blending = src.alpha_blending;
        out.save_alpha = src.save_alpha;
        for dy in 0..h {
            let sy = h - 1 - dy;
            for dx in 0..w {
                let sx = w - 1 - dx;
                let so = (sy * w + sx) * 4;
                let doff = (dy * w + dx) * 4;
                out.rgba[doff..doff + 4].copy_from_slice(&src.rgba[so..so + 4]);
            }
        }
        return Some(out);
    }
    if (norm - 270.0).abs() < 1e-6 {
        // 270° CCW == 90° CW (EXIF orientation 6: `imagerotate($img, -90, 0)`)
        let mut out = GdImage::new_truecolor(src.height, src.width)?;
        out.alpha_blending = src.alpha_blending;
        out.save_alpha = src.save_alpha;
        let nw = out.width as usize;
        for dy in 0..w {
            let sx = dy;
            for dx in 0..h {
                let sy = h - 1 - dx;
                let so = (sy * w + sx) * 4;
                let doff = (dy * nw + dx) * 4;
                out.rgba[doff..doff + 4].copy_from_slice(&src.rgba[so..so + 4]);
            }
        }
        return Some(out);
    }

    // General angle CCW rotation with bilinear sampling
    let rad = norm.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let new_w = ((w as f64) * cos_a.abs() + (h as f64) * sin_a.abs()).ceil().max(1.0) as u32;
    let new_h = ((w as f64) * sin_a.abs() + (h as f64) * cos_a.abs()).ceil().max(1.0) as u32;
    let mut out = GdImage::new_truecolor(new_w, new_h)?;
    out.alpha_blending = src.alpha_blending;
    out.save_alpha = src.save_alpha;
    let bg = gd_color_to_rgba(bg_color);

    let cx_src = (w as f64 - 1.0) * 0.5;
    let cy_src = (h as f64 - 1.0) * 0.5;
    let cx_dst = (new_w as f64 - 1.0) * 0.5;
    let cy_dst = (new_h as f64 - 1.0) * 0.5;
    let nw = new_w as usize;
    let nh = new_h as usize;

    for dy in 0..nh {
        let ry = dy as f64 - cy_dst;
        for dx in 0..nw {
            let rx = dx as f64 - cx_dst;
            // Inverse CCW rotation in y-down screen coordinates
            let sx = rx * cos_a - ry * sin_a + cx_src;
            let sy = rx * sin_a + ry * cos_a + cy_src;
            let doff = (dy * nw + dx) * 4;
            if sx < 0.0 || sy < 0.0 || sx > (w as f64 - 1.0) || sy > (h as f64 - 1.0) {
                out.rgba[doff..doff + 4].copy_from_slice(&bg);
            } else {
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let x1 = (x0 + 1).min(w - 1);
                let y1 = (y0 + 1).min(h - 1);
                let fx = sx - x0 as f64;
                let fy = sy - y0 as f64;
                let o00 = (y0 * w + x0) * 4;
                let o10 = (y0 * w + x1) * 4;
                let o01 = (y1 * w + x0) * 4;
                let o11 = (y1 * w + x1) * 4;
                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;
                for c in 0..4 {
                    let v = src.rgba[o00 + c] as f64 * w00
                        + src.rgba[o10 + c] as f64 * w10
                        + src.rgba[o01 + c] as f64 * w01
                        + src.rgba[o11 + c] as f64 * w11;
                    out.rgba[doff + c] = (v + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    Some(out)
}

/// Flip image in-place: `1` = horizontal, `2` = vertical, `3` = both.
pub(crate) fn flip(img: &mut GdImage, mode: i32) -> bool {
    let w = img.width as usize;
    let h = img.height as usize;
    let flip_h = mode == 1 || mode == 3;
    let flip_v = mode == 2 || mode == 3;
    if !flip_h && !flip_v {
        return false;
    }
    if flip_h {
        for y in 0..h {
            let row = y * w * 4;
            for x in 0..(w / 2) {
                let a = row + x * 4;
                let b = row + (w - 1 - x) * 4;
                for c in 0..4 {
                    img.rgba.swap(a + c, b + c);
                }
            }
        }
    }
    if flip_v {
        let row_bytes = w * 4;
        for y in 0..(h / 2) {
            let top = y * row_bytes;
            let bot = (h - 1 - y) * row_bytes;
            for i in 0..row_bytes {
                img.rgba.swap(top + i, bot + i);
            }
        }
    }
    true
}

pub(crate) fn fill_rect(img: &mut GdImage, x1: i32, y1: i32, x2: i32, y2: i32, color: i64) {
    let px = gd_color_to_rgba(color);
    let lx = x1.min(x2).max(0) as usize;
    let rx = x1.max(x2).min(img.width as i32 - 1);
    let ty = y1.min(y2).max(0) as usize;
    let by = y1.max(y2).min(img.height as i32 - 1);
    if rx < 0 || by < 0 {
        return;
    }
    let rx = rx as usize;
    let by = by as usize;
    let w = img.width as usize;
    let blend = img.alpha_blending;
    for y in ty..=by {
        for x in lx..=rx {
            let o = (y * w + x) * 4;
            blend_pixel(&mut img.rgba[o..o + 4], px, blend);
        }
    }
}

pub(crate) fn flood_fill(img: &mut GdImage, start_x: i32, start_y: i32, color: i64) {
    let w = img.width as usize;
    let h = img.height as usize;
    if start_x < 0 || start_y < 0 || (start_x as usize) >= w || (start_y as usize) >= h {
        return;
    }
    let sx = start_x as usize;
    let sy = start_y as usize;
    let fill = gd_color_to_rgba(color);
    let so = (sy * w + sx) * 4;
    let target = [img.rgba[so], img.rgba[so + 1], img.rgba[so + 2], img.rgba[so + 3]];
    if target == fill {
        return;
    }
    let mut stack = vec![(sx, sy)];
    let mut visited = vec![false; w * h];
    visited[sy * w + sx] = true;
    while let Some((x, y)) = stack.pop() {
        let o = (y * w + x) * 4;
        if img.rgba[o..o + 4] != target {
            continue;
        }
        img.rgba[o..o + 4].copy_from_slice(&fill);
        if x > 0 && !visited[y * w + x - 1] {
            visited[y * w + x - 1] = true;
            stack.push((x - 1, y));
        }
        if x + 1 < w && !visited[y * w + x + 1] {
            visited[y * w + x + 1] = true;
            stack.push((x + 1, y));
        }
        if y > 0 && !visited[(y - 1) * w + x] {
            visited[(y - 1) * w + x] = true;
            stack.push((x, y - 1));
        }
        if y + 1 < h && !visited[(y + 1) * w + x] {
            visited[(y + 1) * w + x] = true;
            stack.push((x, y + 1));
        }
    }
}
