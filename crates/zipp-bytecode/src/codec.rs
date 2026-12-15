//! A compiled [`Program`] as bytes and back: what lets a large script, or the
//! Python runtime (about 0.7 MB of JavaScript every Python program starts
//! from), be compiled once and then loaded, instead of compiled, by every
//! later process (`code_cache`).
//!
//! The encoding is private to one build of the engine: [`FORMAT`] and the
//! caller's key (see `code_cache`) decide whether bytes
//! may be decoded at all. Decoding reproduces the program exactly —
//! `decode(encode(p))` prints (`{:?}`) the same as `p` — and a truncated or
//! mangled input is an error, never a panic. `Instr` is encoded by code
//! generated from `bytecode.rs` itself (build/instr_codec.rs).

use crate::bytecode::*;
use crate::value::Value;

/// Bumped when this file's layout changes.
pub const FORMAT: u32 = 9;

pub struct Writer {
    pub out: Vec<u8>,
}

impl Writer {
    #[inline(never)]
    fn u64(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.out.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.out.push(v as u8);
    }
    #[inline(never)]
    fn u32(&mut self, v: u32) {
        self.u64(v as u64)
    }
    #[inline(never)]
    fn u16(&mut self, v: u16) {
        self.u64(v as u64)
    }
    #[inline(never)]
    fn u8(&mut self, v: u8) {
        self.out.push(v)
    }
    #[inline(never)]
    fn bool(&mut self, v: bool) {
        self.out.push(v as u8)
    }
    #[inline(never)]
    fn i64(&mut self, v: i64) {
        self.u64(((v << 1) ^ (v >> 63)) as u64)
    }
    #[allow(dead_code)]
    #[inline(never)]
    fn f64(&mut self, v: f64) {
        self.out.extend_from_slice(&v.to_bits().to_le_bytes())
    }
    #[inline(never)]
    fn opt_u16(&mut self, v: Option<u16>) {
        self.u64(v.map_or(0, |v| v as u64 + 1))
    }
    #[inline(never)]
    fn opt_u32(&mut self, v: Option<u32>) {
        self.u64(v.map_or(0, |v| v as u64 + 1))
    }
    fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.out.extend_from_slice(s.as_bytes());
    }
    fn opt_str(&mut self, s: &Option<String>) {
        match s {
            None => self.u8(0),
            Some(s) => {
                self.u8(1);
                self.str(s);
            }
        }
    }
    fn len(&mut self, n: usize) {
        self.u64(n as u64)
    }
    fn strs(&mut self, v: &[String]) {
        self.len(v.len());
        for s in v {
            self.str(s);
        }
    }
    fn u32s(&mut self, v: &[u32]) {
        self.len(v.len());
        for &x in v {
            self.u32(x);
        }
    }
    fn named(&mut self, v: &[(String, u32)]) {
        self.len(v.len());
        for (s, x) in v {
            self.str(s);
            self.u32(*x);
        }
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

type R<T> = Result<T, String>;

impl<'a> Reader<'a> {
    #[inline]
    fn byte(&mut self) -> R<u8> {
        let b = *self
            .data
            .get(self.at)
            .ok_or_else(|| "truncated bytecode".to_owned())?;
        self.at += 1;
        Ok(b)
    }
    #[inline(never)]
    fn u64(&mut self) -> R<u64> {
        // Most numbers (registers, small indices) take one byte.
        if let Some(&b) = self.data.get(self.at) {
            if b < 0x80 {
                self.at += 1;
                return Ok(b as u64);
            }
        }
        self.u64_slow()
    }
    #[cold]
    fn u64_slow(&mut self) -> R<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            if shift >= 64 {
                return Err("bad varint".into());
            }
            v |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }
    #[inline(never)]
    fn u32(&mut self) -> R<u32> {
        u32::try_from(self.u64()?).map_err(|_| "u32 out of range".into())
    }
    #[inline(never)]
    fn u16(&mut self) -> R<u16> {
        u16::try_from(self.u64()?).map_err(|_| "u16 out of range".into())
    }
    #[inline(never)]
    fn u8(&mut self) -> R<u8> {
        self.byte()
    }
    #[inline(never)]
    fn bool(&mut self) -> R<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(format!("bad bool {b}")),
        }
    }
    #[inline(never)]
    fn i64(&mut self) -> R<i64> {
        let v = self.u64()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }
    #[allow(dead_code)]
    #[inline]
    fn f64(&mut self) -> R<f64> {
        let bytes = self
            .data
            .get(self.at..self.at + 8)
            .ok_or_else(|| "truncated bytecode".to_owned())?;
        self.at += 8;
        Ok(f64::from_bits(u64::from_le_bytes(bytes.try_into().unwrap())))
    }
    #[inline]
    fn opt_u16(&mut self) -> R<Option<u16>> {
        match self.u64()? {
            0 => Ok(None),
            v => u16::try_from(v - 1)
                .map(Some)
                .map_err(|_| "u16 out of range".into()),
        }
    }
    #[inline]
    fn opt_u32(&mut self) -> R<Option<u32>> {
        match self.u64()? {
            0 => Ok(None),
            v => u32::try_from(v - 1)
                .map(Some)
                .map_err(|_| "u32 out of range".into()),
        }
    }
    fn len(&mut self) -> R<usize> {
        let n = self.u64()? as usize;
        // No list is longer than the bytes left (every element takes one).
        if n > self.data.len() - self.at {
            return Err("bad length".into());
        }
        Ok(n)
    }
    fn str(&mut self) -> R<String> {
        let n = self.len()?;
        let bytes = &self.data[self.at..self.at + n];
        self.at += n;
        String::from_utf8(bytes.to_vec()).map_err(|_| "bad UTF-8".into())
    }
    fn opt_str(&mut self) -> R<Option<String>> {
        Ok(match self.u8()? {
            0 => None,
            1 => Some(self.str()?),
            b => return Err(format!("bad option {b}")),
        })
    }
    fn strs(&mut self) -> R<Vec<String>> {
        let n = self.len()?;
        (0..n).map(|_| self.str()).collect()
    }
    fn u32s(&mut self) -> R<Vec<u32>> {
        let n = self.len()?;
        (0..n).map(|_| self.u32()).collect()
    }
    fn named(&mut self) -> R<Vec<(String, u32)>> {
        let n = self.len()?;
        (0..n).map(|_| Ok((self.str()?, self.u32()?))).collect()
    }
}

include!(concat!(env!("OUT_DIR"), "/instr_codec.rs"));

/// A function's or class's source text: a range of the program's source when
/// it is one (the compiler slices it from there), so it is stored as a range
/// and decoded as a range of one shared copy.
struct Sources<'a> {
    base: Option<&'a str>,
    /// Where the last function's text started: functions come in source
    /// order, so the next one is usually just after it.
    cursor: usize,
    /// The shared copies ([`SourceText::shared`]) last found to hold, and
    /// not to hold, the same text as `base`: a text in the first is stored
    /// by its range, with no search.
    same: Option<*const u8>,
    other: Option<*const u8>,
    /// The decoder's one copy of `base`, made when first needed.
    shared: std::cell::OnceCell<std::sync::Arc<str>>,
}

impl<'a> Sources<'a> {
    fn new(base: Option<&'a str>) -> Self {
        Sources {
            base,
            cursor: 0,
            same: None,
            other: None,
            shared: std::cell::OnceCell::new(),
        }
    }

    fn encode(&mut self, w: &mut Writer, source: &SourceText) {
        if let Some(base) = self.base.filter(|_| !source.is_empty()) {
            let (whole, start, end) = source.parts();
            let copy = whole.as_ptr();
            if self.same != Some(copy) && self.other != Some(copy) {
                if whole == base {
                    self.same = Some(copy);
                } else {
                    self.other = Some(copy);
                }
            }
            if self.same == Some(copy) {
                self.cursor = start;
                w.u8(1);
                w.len(start);
                w.len(end - start);
                return;
            }
            let text = source.as_str();
            // Any occurrence will do (the text is what is stored). Look near
            // the last function's text first: a nested function's text is
            // usually just after its predecessor's, or (functions listed
            // children first) just before.
            const NEAR: usize = 1 << 14;
            let find_in = |lo: usize, hi: usize| {
                let (lo, hi) = (base.floor_char_boundary(lo), base.floor_char_boundary(hi));
                base[lo..hi].find(text).map(|i| i + lo)
            };
            let cursor = self.cursor.min(base.len());
            let at = find_in(cursor, cursor.saturating_add(text.len() + NEAR).min(base.len()))
                .or_else(|| {
                    find_in(
                        cursor.saturating_sub(NEAR),
                        cursor.saturating_add(text.len()).min(base.len()),
                    )
                })
                .or_else(|| base.find(text));
            if let Some(at) = at {
                self.cursor = at;
                w.u8(1);
                w.len(at);
                w.len(text.len());
                return;
            }
        }
        w.u8(0);
        w.str(source);
    }

    fn decode(&self, r: &mut Reader) -> R<SourceText> {
        match r.u8()? {
            0 => Ok(SourceText::from(r.str()?)),
            1 => {
                let at = r.u64()? as usize;
                let len = r.u64()? as usize;
                let end = at.checked_add(len);
                match (self.base, end) {
                    (Some(base), Some(end)) if base.get(at..end).is_some() => {
                        let shared = self.shared.get_or_init(|| std::sync::Arc::from(base));
                        Ok(SourceText::slice(shared, at, end))
                    }
                    _ => Err("source range outside the program's source".into()),
                }
            }
            b => Err(format!("bad source kind {b}")),
        }
    }
}

fn encode_func(w: &mut Writer, f: &FuncProto, sources: &mut Sources) -> std::ops::Range<usize> {
    // Every field, so a new one is a compile error here.
    let FuncProto {
        name,
        code,
        reg_count,
        param_count,
        length,
        rest_reg,
        arguments_reg,
        args_count_only,
        is_generator,
        is_async,
        non_constructable,
        lexical_this,
        super_static,
        is_strict,
        simple_params,
        constants,
        string_constants,
        static_key_plans,
        bigint_consts,
        wtf8_consts,
        name_global,
        upvalues,
        val_capture_regs,
        eval_sites,
        eval_calls,
        source,
        // The interpreter's superinstruction copy is rebuilt at run time.
        fused: _,
        call_sites,
    } = f;
    w.str(name);
    w.len(code.len());
    for i in code {
        encode_instr(w, i);
    }
    w.u16(*reg_count);
    w.u16(*param_count);
    w.u16(*length);
    w.opt_u16(*rest_reg);
    w.opt_u16(*arguments_reg);
    for b in [
        *args_count_only,
        *is_generator,
        *is_async,
        *non_constructable,
        *lexical_this,
        *super_static,
        *is_strict,
        *simple_params,
    ] {
        w.bool(b);
    }
    w.len(constants.len());
    for c in constants {
        w.u64(c.bits());
    }
    w.strs(string_constants);
    w.len(static_key_plans.len());
    for p in static_key_plans {
        w.strs(p.keys());
    }
    w.len(bigint_consts.len());
    for b in bigint_consts {
        let bytes = b.to_signed_bytes_le();
        w.len(bytes.len());
        w.out.extend_from_slice(&bytes);
    }
    w.u32s(wtf8_consts);
    w.opt_u32(*name_global);
    w.len(upvalues.len());
    for u in upvalues {
        match u {
            UpvalSource::ParentLocal(r) => {
                w.u8(0);
                w.u16(*r);
            }
            UpvalSource::ParentUpval(i) => {
                w.u8(1);
                w.u16(*i);
            }
            UpvalSource::ParentLocalVal(r) => {
                w.u8(2);
                w.u16(*r);
            }
            UpvalSource::ParentUpvalVal(i) => {
                w.u8(3);
                w.u16(*i);
            }
        }
    }
    w.len(val_capture_regs.len());
    for &r in val_capture_regs.iter() {
        w.u16(r);
    }
    w.len(eval_calls.len());
    for c in eval_calls {
        w.u32(c.home_class);
        w.u16(c.flags.0);
        w.u16(c.site);
    }
    w.len(eval_sites.len());
    for (bindings, collisions, lexical) in eval_sites.iter() {
        w.len(bindings.len());
        for (name, kind, idx) in bindings {
            w.str(name);
            w.u8(*kind);
            w.u16(*idx);
        }
        match collisions {
            None => w.u8(0),
            Some(v) => {
                w.u8(1);
                w.strs(v);
            }
        }
        w.strs(lexical);
    }
    let start = w.out.len();
    sources.encode(w, source);
    let span = start..w.out.len();
    w.len(call_sites.len());
    for s in call_sites.iter() {
        for v in [s.start, s.end, s.line, s.col] {
            w.u32(v);
        }
    }
    span
}

fn decode_func(r: &mut Reader, sources: &Sources) -> R<FuncProto> {
    let name = r.str()?;
    let n = r.len()?;
    let mut code = Vec::with_capacity(n);
    for _ in 0..n {
        code.push(decode_instr(r)?);
    }
    let reg_count = r.u16()?;
    let param_count = r.u16()?;
    let length = r.u16()?;
    let rest_reg = r.opt_u16()?;
    let arguments_reg = r.opt_u16()?;
    let args_count_only = r.bool()?;
    let is_generator = r.bool()?;
    let is_async = r.bool()?;
    let non_constructable = r.bool()?;
    let lexical_this = r.bool()?;
    let super_static = r.bool()?;
    let is_strict = r.bool()?;
    let simple_params = r.bool()?;
    let n = r.len()?;
    let mut constants = Vec::with_capacity(n);
    for _ in 0..n {
        constants.push(Value::from_bits(r.u64()?));
    }
    let string_constants = r.strs()?;
    let n = r.len()?;
    let mut static_key_plans = Vec::with_capacity(n);
    for _ in 0..n {
        static_key_plans.push(StaticKeyPlan::new(r.strs()?));
    }
    let n = r.len()?;
    let mut bigint_consts = Vec::with_capacity(n);
    for _ in 0..n {
        let len = r.len()?;
        let bytes = &r.data[r.at..r.at + len];
        r.at += len;
        bigint_consts.push(num_bigint::BigInt::from_signed_bytes_le(bytes));
    }
    let wtf8_consts = r.u32s()?;
    let name_global = r.opt_u32()?;
    let n = r.len()?;
    let mut upvalues = Vec::with_capacity(n);
    for _ in 0..n {
        upvalues.push(match r.u8()? {
            0 => UpvalSource::ParentLocal(r.u16()?),
            1 => UpvalSource::ParentUpval(r.u16()?),
            2 => UpvalSource::ParentLocalVal(r.u16()?),
            3 => UpvalSource::ParentUpvalVal(r.u16()?),
            b => return Err(format!("bad upvalue kind {b}")),
        });
    }
    let n = r.len()?;
    let mut val_capture_regs = Vec::with_capacity(n);
    for _ in 0..n {
        val_capture_regs.push(r.u16()?);
    }
    let n = r.len()?;
    let mut eval_calls = Vec::with_capacity(n);
    for _ in 0..n {
        eval_calls.push(EvalCall { home_class: r.u32()?, flags: EvalFlags(r.u16()?), site: r.u16()? });
    }
    let n = r.len()?;
    let mut eval_sites = Vec::with_capacity(n);
    for _ in 0..n {
        let m = r.len()?;
        let mut bindings = Vec::with_capacity(m);
        for _ in 0..m {
            bindings.push((r.str()?, r.u8()?, r.u16()?));
        }
        let collisions = match r.u8()? {
            0 => None,
            1 => Some(r.strs()?),
            b => return Err(format!("bad option {b}")),
        };
        eval_sites.push((bindings, collisions, r.strs()?));
    }
    let source = sources.decode(r)?;
    let n = r.len()?;
    let mut call_sites = Vec::with_capacity(n);
    for _ in 0..n {
        call_sites.push(CallSite {
            start: r.u32()?,
            end: r.u32()?,
            line: r.u32()?,
            col: r.u32()?,
        });
    }
    Ok(FuncProto {
        name,
        code,
        reg_count,
        param_count,
        length,
        rest_reg,
        arguments_reg,
        args_count_only,
        is_generator,
        is_async,
        non_constructable,
        lexical_this,
        super_static,
        is_strict,
        simple_params,
        constants,
        string_constants,
        static_key_plans,
        bigint_consts,
        wtf8_consts: wtf8_consts.into_boxed_slice(),
        name_global,
        upvalues,
        val_capture_regs: val_capture_regs.into_boxed_slice(),
        eval_sites: eval_sites.into_boxed_slice(),
        eval_calls: eval_calls.into_boxed_slice(),
        source,
        fused: Default::default(),
        call_sites: call_sites.into_boxed_slice(),
    })
}

fn encode_class(w: &mut Writer, c: &ClassDef, sources: &mut Sources) {
    let ClassDef {
        name,
        ctor,
        has_explicit_ctor,
        field_thunk,
        methods,
        getters,
        setters,
        proto_order,
        static_order,
        statics,
        static_getters,
        static_setters,
        source,
        instance_field_names,
        static_field_names,
        dec_plan,
    } = c;
    w.str(name);
    w.opt_u32(*ctor);
    w.bool(*has_explicit_ctor);
    w.opt_u32(*field_thunk);
    w.named(methods);
    w.named(getters);
    w.named(setters);
    w.strs(proto_order);
    w.strs(static_order);
    w.named(statics);
    w.named(static_getters);
    w.named(static_setters);
    sources.encode(w, source);
    w.strs(instance_field_names);
    w.strs(static_field_names);
    match dec_plan {
        None => w.u8(0),
        Some(plan) => {
            w.u8(1);
            w.u32(plan.class_decorators);
            w.len(plan.elements.len());
            for e in &plan.elements {
                let DecElemDef {
                    kind,
                    is_static,
                    is_private,
                    name,
                    computed,
                    sym_key,
                    storage,
                } = e;
                w.u8(*kind);
                w.bool(*is_static);
                w.bool(*is_private);
                w.str(name);
                w.bool(*computed);
                w.bool(*sym_key);
                w.str(storage);
            }
        }
    }
}

fn decode_class(r: &mut Reader, sources: &Sources) -> R<ClassDef> {
    Ok(ClassDef {
        name: r.str()?,
        ctor: r.opt_u32()?,
        has_explicit_ctor: r.bool()?,
        field_thunk: r.opt_u32()?,
        methods: r.named()?,
        getters: r.named()?,
        setters: r.named()?,
        proto_order: r.strs()?,
        static_order: r.strs()?,
        statics: r.named()?,
        static_getters: r.named()?,
        static_setters: r.named()?,
        source: sources.decode(r)?,
        instance_field_names: r.strs()?,
        static_field_names: r.strs()?,
        dec_plan: match r.u8()? {
            0 => None,
            1 => {
                let class_decorators = r.u32()?;
                let n = r.len()?;
                let mut elements = Vec::with_capacity(n);
                for _ in 0..n {
                    elements.push(DecElemDef {
                        kind: r.u8()?,
                        is_static: r.bool()?,
                        is_private: r.bool()?,
                        name: r.str()?,
                        computed: r.bool()?,
                        sym_key: r.bool()?,
                        storage: r.str()?,
                    });
                }
                Some(Box::new(DecPlan {
                    class_decorators,
                    elements,
                }))
            }
            b => return Err(format!("bad option {b}")),
        },
    })
}

fn encode_import(w: &mut Writer, i: &ImportEntry) {
    let ImportEntry {
        local_slot,
        import,
        specifier,
        mtype,
    } = i;
    w.u32(*local_slot);
    match import {
        ImportName::Named(s) => {
            w.u8(0);
            w.str(s);
        }
        ImportName::Default => w.u8(1),
        ImportName::Namespace => w.u8(2),
        ImportName::SideEffect => w.u8(3),
        ImportName::LoadOnly => w.u8(4),
        ImportName::Source => w.u8(5),
        ImportName::DeferNamespace => w.u8(6),
    }
    w.str(specifier);
    w.opt_str(mtype);
}

fn decode_import(r: &mut Reader) -> R<ImportEntry> {
    Ok(ImportEntry {
        local_slot: r.u32()?,
        import: match r.u8()? {
            0 => ImportName::Named(r.str()?),
            1 => ImportName::Default,
            2 => ImportName::Namespace,
            3 => ImportName::SideEffect,
            4 => ImportName::LoadOnly,
            5 => ImportName::Source,
            6 => ImportName::DeferNamespace,
            b => return Err(format!("bad import kind {b}")),
        },
        specifier: r.str()?,
        mtype: r.opt_str()?,
    })
}

/// A list of functions (a compiled Python library module or PHP OPcache unit)
/// as bytes.
#[allow(dead_code)]
#[cold]
pub fn encode_functions(functions: &[FuncProto]) -> Vec<u8> {
    let mut w = Writer {
        out: Vec::with_capacity(1 << 16),
    };
    w.u32(FORMAT);
    w.u32(INSTR_VARIANTS as u32);
    let mut sources = Sources::new(None);
    w.len(functions.len());
    for f in functions {
        encode_func(&mut w, f, &mut sources);
    }
    w.out
}

/// The functions `bytes` encode (from [`encode_functions`] of this build).
pub fn decode_functions(bytes: &[u8]) -> R<Vec<FuncProto>> {
    let mut r = Reader { data: bytes, at: 0 };
    if r.u32()? != FORMAT || r.u32()? != INSTR_VARIANTS as u32 {
        return Err("bytecode from another format".into());
    }
    let sources = Sources::new(None);
    let n = r.len()?;
    let mut functions = Vec::with_capacity(n);
    for _ in 0..n {
        functions.push(decode_func(&mut r, &sources)?);
    }
    if r.at != bytes.len() {
        return Err("trailing bytes after the functions".into());
    }
    Ok(functions)
}

/// `program` as bytes. `None` for a program that cannot be stored (one with
/// lazily compiled Python modules, which hold compile callbacks). `source`
/// is the text the program was compiled from, if the decoder will have it:
/// functions' source texts are then stored as ranges of it.
#[cold]
pub fn encode(program: &Program, source: Option<&str>) -> Option<Vec<u8>> {
    encode_program(program, source, None)
}

/// A language plugin replaces the bootstrap entry and appends its own
/// functions. The remaining JavaScript prototypes are immutable. Save their
/// exact wire bytes once at build time, so the plugin need never construct or
/// re-encode them. The host still receives and validates ordinary ZBC.
pub struct RuntimeFunctions<'a> {
    pub source: &'a str,
    pub entry: usize,
    pub count: usize,
    pub before: &'a [u8],
    pub after: &'a [u8],
}

/// Build-time counterpart to [`encode_with_runtime`]. Leave the function
/// slots in place for the frontend's function IDs and entry lookup.
pub fn split_runtime(program: &mut Program, entry: usize, source: &str) -> (Vec<u8>, Vec<u8>) {
    let mut before = Writer { out: Vec::new() };
    let mut after = Writer { out: Vec::new() };
    let mut sources = Sources::new(Some(source));
    let mut body = Writer { out: Vec::new() };
    for (index, f) in program.functions.iter_mut().enumerate() {
        if index == entry {
            continue;
        }
        let w = if index < entry { &mut before } else { &mut after };
        // Store each source as a span in the already bundled script. Only the
        // two surrounding byte ranges need to be copied to restore a function.
        body.out.clear();
        let span = encode_func(&mut body, f, &mut sources);
        w.len(span.start);
        w.len(body.out.len() - span.end);
        w.out.extend_from_slice(&body.out);
        *f = placeholder("");
    }
    (before.out, after.out)
}

fn append_runtime(w: &mut Writer, data: &[u8], source: &str) -> Option<()> {
    let mut r = Reader { data, at: 0 };
    while r.at < data.len() {
        let head = r.len().ok()?;
        let tail = r.len().ok()?;
        w.out.extend_from_slice(data.get(r.at..r.at.checked_add(head)?)?);
        r.at += head;
        // The host receives normal inline source text, including when it
        // predates the plugin. The span format stays private to this build.
        let text = match r.u8().ok()? {
            0 => {
                let n = r.len().ok()?;
                let bytes = data.get(r.at..r.at + n)?;
                r.at += n;
                bytes
            }
            1 => {
                let at = usize::try_from(r.u64().ok()?).ok()?;
                let len = usize::try_from(r.u64().ok()?).ok()?;
                source.get(at..at.checked_add(len)?)?.as_bytes()
            }
            _ => return None,
        };
        w.u8(0);
        w.len(text.len());
        w.out.extend_from_slice(text);
        w.out.extend_from_slice(data.get(r.at..r.at.checked_add(tail)?)?);
        r.at += tail;
    }
    Some(())
}

pub fn encode_with_runtime(program: &Program, runtime: RuntimeFunctions<'_>) -> Option<Vec<u8>> {
    if runtime.entry >= runtime.count || runtime.count > program.functions.len() {
        return None;
    }
    encode_program(program, None, Some(runtime))
}

fn encode_program(
    program: &Program,
    source: Option<&str>,
    runtime: Option<RuntimeFunctions<'_>>,
) -> Option<Vec<u8>> {
    let Program {
        functions,
        global_count,
        classes,
        global_names,
        hoisted_globals,
        decl_globals,
        lexical_globals,
        const_globals,
        eval_dynamic_names,
        module_exports,
        module_reexports,
        module_star_reexports,
        module_ns_reexports,
        module_imports,
        module_decl_globals,
        python_natives,
        python_lazy,
        php_natives,
        php_ctx,
        rust_natives,
        rust_ctx,
    } = program;
    if python_lazy.is_some() || php_ctx.is_some() || rust_ctx.is_some() {
        return None;
    }
    let capacity = runtime.as_ref().map_or(1 << 20, |r| r.before.len() + r.after.len() + r.source.len() * 2 + 4096);
    let mut w = Writer { out: Vec::with_capacity(capacity) };
    w.u32(FORMAT);
    w.u32(INSTR_VARIANTS as u32);
    let mut sources = Sources::new(source);
    w.len(functions.len());
    let mut first = 0;
    if let Some(runtime) = runtime {
        append_runtime(&mut w, runtime.before, runtime.source)?;
        encode_func(&mut w, &functions[runtime.entry], &mut sources);
        append_runtime(&mut w, runtime.after, runtime.source)?;
        first = runtime.count;
    }
    for f in functions.iter().skip(first) {
        encode_func(&mut w, f, &mut sources);
    }
    w.u32(*global_count);
    w.len(classes.len());
    for c in classes {
        encode_class(&mut w, c, &mut sources);
    }
    w.strs(global_names);
    w.u32s(hoisted_globals);
    w.u32s(decl_globals);
    w.u32s(lexical_globals);
    w.u32s(const_globals);
    w.strs(eval_dynamic_names);
    w.len(module_exports.len());
    for (a, b) in module_exports {
        w.str(a);
        w.str(b);
    }
    w.len(module_reexports.len());
    for (a, b, c) in module_reexports {
        w.str(a);
        w.str(b);
        w.str(c);
    }
    w.strs(module_star_reexports);
    w.len(module_ns_reexports.len());
    for (a, b) in module_ns_reexports {
        w.str(a);
        w.str(b);
    }
    w.len(module_imports.len());
    for i in module_imports {
        encode_import(&mut w, i);
    }
    w.u32s(module_decl_globals);
    w.bool(*python_natives);
    w.bool(*php_natives);
    w.bool(*rust_natives);
    Some(w.out)
}

/// The program `bytes` encode (from [`encode`] of this same build, given the
/// same `source`).
#[cold]
pub fn decode(bytes: &[u8], source: Option<&str>) -> R<Program> {
    let sources = Sources::new(source);
    let mut r = Reader { data: bytes, at: 0 };
    if r.u32()? != FORMAT || r.u32()? != INSTR_VARIANTS as u32 {
        return Err("bytecode from another format".into());
    }
    let n = r.len()?;
    let mut functions = Vec::with_capacity(n);
    for _ in 0..n {
        functions.push(decode_func(&mut r, &sources)?);
    }
    let global_count = r.u32()?;
    let n = r.len()?;
    let mut classes = Vec::with_capacity(n);
    for _ in 0..n {
        classes.push(decode_class(&mut r, &sources)?);
    }
    let global_names = r.strs()?;
    let hoisted_globals = r.u32s()?;
    let decl_globals = r.u32s()?;
    let lexical_globals = r.u32s()?;
    let const_globals = r.u32s()?;
    let eval_dynamic_names = r.strs()?;
    let n = r.len()?;
    let mut module_exports = Vec::with_capacity(n);
    for _ in 0..n {
        module_exports.push((r.str()?, r.str()?));
    }
    let n = r.len()?;
    let mut module_reexports = Vec::with_capacity(n);
    for _ in 0..n {
        module_reexports.push((r.str()?, r.str()?, r.str()?));
    }
    let module_star_reexports = r.strs()?;
    let n = r.len()?;
    let mut module_ns_reexports = Vec::with_capacity(n);
    for _ in 0..n {
        module_ns_reexports.push((r.str()?, r.str()?));
    }
    let n = r.len()?;
    let mut module_imports = Vec::with_capacity(n);
    for _ in 0..n {
        module_imports.push(decode_import(&mut r)?);
    }
    let module_decl_globals = r.u32s()?;
    let python_natives = r.bool()?;
    let php_natives = r.bool()?;
    let rust_natives = r.bool()?;
    if r.at != bytes.len() {
        return Err("trailing bytes after the program".into());
    }
    Ok(Program {
        functions: functions.into(),
        global_count,
        classes,
        global_names,
        hoisted_globals,
        decl_globals,
        lexical_globals,
        const_globals,
        eval_dynamic_names,
        module_exports,
        module_reexports,
        module_star_reexports,
        module_ns_reexports,
        module_imports,
        module_decl_globals,
        python_natives,
        python_lazy: None,
        php_natives,
        php_ctx: None,
        rust_natives,
        rust_ctx: None,
    })
}
