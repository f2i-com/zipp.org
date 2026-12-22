//! `Buffer`'s encodings, `atob` and `btoa`, for `builtins/buffer.js`.

use crate::heap::{wtf8_push_cp, wtf8_units_iter, HeapObj, JsStr};
use crate::value::Value;
use crate::vm::base64::{decode_forgiving, decode_lenient, to_base64_into, BadBase64};
use crate::vm::natives::{base64_output_len, hex_lower, hex_val};
use crate::vm::text_codec::usv_utf8;
use crate::vm::{Thrown, Vm};

/// `buffer.js`'s canonical names of the encodings.
#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16le,
    Latin1,
    Ascii,
    Base64 { url: bool },
    Hex,
}

/// The low byte of each code unit, which is all these encodings take from one.
fn low_bytes(text: &JsStr) -> Vec<u8> {
    let bytes = text.as_bytes();
    if text.is_ascii() {
        bytes.to_vec()
    } else {
        wtf8_units_iter(bytes).map(|u| u as u8).collect()
    }
}

impl<'p> Vm<'p> {
    /// The string `v`, made flat.
    fn node_text(&mut self, v: Value) -> Result<&JsStr, Thrown> {
        if self.is_string_value(v) {
            self.heap.flatten(v.heap_index());
            if let HeapObj::Str(text) = self.heap.get(v.heap_index()) {
                self.preflight_native_iteration_work(text.as_bytes().len() as u64)?;
                return Ok(text);
            }
        }
        Err(Thrown::from_static("TypeError: argument must be a string"))
    }

    fn node_encoding(&mut self, v: Value) -> Result<Encoding, Thrown> {
        Ok(match self.to_js_string(v)?.as_str() {
            "utf8" => Encoding::Utf8,
            "utf16le" => Encoding::Utf16le,
            "latin1" => Encoding::Latin1,
            "ascii" => Encoding::Ascii,
            "base64" => Encoding::Base64 { url: false },
            "base64url" => Encoding::Base64 { url: true },
            "hex" => Encoding::Hex,
            other => return Err(Thrown::join3("TypeError: Unknown encoding: ", other, "")),
        })
    }

    /// `bytes(string, encoding)`: a Uint8Array of what `string` holds.
    pub(super) fn node_encode(&mut self, string: Value, encoding: Value) -> Result<Value, Thrown> {
        let encoding = self.node_encoding(encoding)?;
        let text = self.node_text(string)?;
        let bytes = match encoding {
            Encoding::Utf8 => usv_utf8(text.as_bytes()).into_owned(),
            Encoding::Utf16le => wtf8_units_iter(text.as_bytes()).flat_map(u16::to_le_bytes).collect(),
            Encoding::Latin1 | Encoding::Ascii => low_bytes(text),
            Encoding::Base64 { .. } => decode_lenient(&low_bytes(text)),
            // Up to the first pair that is not two digits.
            Encoding::Hex => low_bytes(text)
                .chunks_exact(2)
                .map_while(|d| Some(hex_val(d[0]).ok()? << 4 | hex_val(d[1]).ok()?))
                .collect(),
        };
        self.alloc_u8_array_copy(&bytes)
    }

    /// `text(bytes, encoding, start, end)`: a Uint8Array's elements from
    /// `start` up to `end`, which are within it, as a string.
    pub(super) fn node_decode(
        &mut self,
        bytes: Value,
        encoding: Value,
        start: Value,
        end: Value,
    ) -> Result<Value, Thrown> {
        let encoding = self.node_encoding(encoding)?;
        let (start, end) = (self.to_number_coerce(start)? as usize, self.to_number_coerce(end)? as usize);
        let idx = self.u8_brand(bytes)?;
        let len = self.ta_effective_len(idx).unwrap_or(0);
        let (start, end) = (start.min(len), end.min(len));
        self.preflight_native_iteration_work(end.saturating_sub(start) as u64)?;
        // The string is built from a copy: making one can grow the heap.
        let bytes = self.u8_bytes(idx, len).and_then(|b| b.get(start..end)).unwrap_or_default().to_vec();
        let text = match encoding {
            Encoding::Utf8 => {
                let text = String::from_utf8(bytes)
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                self.preflight_guest_string_size(text.len())?;
                text
            }
            Encoding::Utf16le => {
                let mut out = Vec::with_capacity(bytes.len());
                for unit in bytes.chunks_exact(2) {
                    wtf8_push_cp(&mut out, u32::from(u16::from_le_bytes([unit[0], unit[1]])));
                }
                self.preflight_guest_string_size(out.len())?;
                return Ok(Value::heap(self.heap.alloc_js(JsStr::from_wtf8(out))));
            }
            Encoding::Latin1 => return self.node_latin1(bytes),
            Encoding::Ascii => return self.node_latin1(bytes.into_iter().map(|b| b & 0x7F).collect()),
            Encoding::Base64 { url } => return self.node_base64(&bytes, url),
            Encoding::Hex => {
                let mut out = self.guest_string_with_capacity(bytes.len() * 2)?;
                out.extend(bytes.iter().flat_map(|&b| hex_lower(b)).map(char::from));
                out
            }
        };
        Ok(self.alloc_str(text))
    }

    /// One character for each byte.
    fn node_latin1(&mut self, bytes: Vec<u8>) -> Result<Value, Thrown> {
        let wide = bytes.iter().filter(|b| !b.is_ascii()).count();
        self.preflight_guest_string_size(bytes.len() + wide)?;
        let text = String::from_utf8(bytes);
        let text = match text {
            Ok(ascii) if wide == 0 => ascii,
            other => {
                let bytes = other.map_or_else(|e| e.into_bytes(), String::into_bytes);
                let mut out = String::with_capacity(bytes.len() + wide);
                out.extend(bytes.into_iter().map(char::from));
                out
            }
        };
        Ok(self.alloc_str(text))
    }

    fn node_base64(&mut self, bytes: &[u8], url: bool) -> Result<Value, Thrown> {
        let mut out = self.guest_string_with_capacity(base64_output_len(bytes.len(), url)?)?;
        to_base64_into(bytes, url, url, &mut out);
        Ok(self.alloc_str(out))
    }

    /// `atob(string)`; `null` or `false` when it is not base64 (one digit too
    /// many, or a character that has no place in it).
    pub(super) fn node_atob(&mut self, string: Value) -> Result<Value, Thrown> {
        let text = self.node_text(string)?;
        match decode_forgiving(text.as_bytes()) {
            Ok(bytes) => self.node_latin1(bytes),
            Err(BadBase64::Length) => Ok(Value::NULL),
            Err(BadBase64::Character) => Ok(Value::bool(false)),
        }
    }

    /// `btoa(string)`; `false` when a character of it does not fit a byte.
    pub(super) fn node_btoa(&mut self, string: Value) -> Result<Value, Thrown> {
        let text = self.node_text(string)?;
        if !text.is_ascii() && wtf8_units_iter(text.as_bytes()).any(|u| u > 0xFF) {
            return Ok(Value::bool(false));
        }
        let bytes = low_bytes(text);
        self.node_base64(&bytes, false)
    }
}
