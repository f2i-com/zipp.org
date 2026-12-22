//! Built-in Rust macros (`println!`, `format!`, `vec!`, `assert*!`, `panic!`, `dbg!`,
//! `matches!`, `json!`, `write!`, `concat!`, `stringify!`, `include_str!`, `env!`, `cfg!`)
//! plus declarative `macro_rules!` token-tree matching & expansion.

use super::emitter::{RsEmitter, R};
use super::types::Ty;
use super::visit::{FormatArgs, Json, Mac};
use crate::bytecode::{Instr, Reg};
use zipp_rsparse::ast::*;
use zipp_rsparse::token::{Token, TokenKind};

/// How a value is formatted.
enum How {
    Display,
    Debug,
    /// `{:.2}`
    Fixed(u8),
}

enum Hole {
    Text(String),
    Arg(String, How),
}

/// Parts of a format string with holes of the simplest forms only.
fn holes(s: &str) -> Option<Vec<Hole>> {
    let (mut parts, mut text, mut next) = (Vec::new(), String::new(), 0);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if !matches!(c, '{' | '}') {
            text.push(c);
            continue;
        }
        if it.peek() == Some(&c) {
            it.next();
            text.push(c);
            continue;
        }
        if c == '}' {
            return None;
        }
        let mut inside = String::new();
        loop {
            match it.next()? {
                '}' => break,
                c => inside.push(c),
            }
        }
        let (key, spec) = inside.split_once(':').unwrap_or((&inside, ""));
        let how = match (spec, spec.strip_prefix('.')) {
            ("", _) => How::Display,
            ("?", _) => How::Debug,
            (_, Some(n)) => How::Fixed(n.parse().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit()))?),
            _ => return None,
        };
        let key = match key.trim() {
            "" => {
                next += 1;
                (next - 1).to_string()
            }
            k => k.to_owned(),
        };
        if !text.is_empty() {
            parts.push(Hole::Text(std::mem::take(&mut text)));
        }
        parts.push(Hole::Arg(key, how));
    }
    if !text.is_empty() {
        parts.push(Hole::Text(text));
    }
    Some(parts)
}

impl<'a> RsEmitter<'a> {
    pub(super) fn emit_macro_call(&mut self, mc: &MacroCall) -> R<Reg> {
        let name = mc.path.last_ident();
        let m = self.u.macros.get(mc, self.syms, self.file.source)?;
        match (name, &*m) {
            (_, Mac::Expr(e)) => self.emit_expr(e),
            ("println" | "print" | "eprintln" | "eprint" | "format" | "format_args", Mac::Format(_, fmt)) => {
                let helper = if name == "format_args" { "format" } else { name };
                self.emit_format(helper, fmt.as_ref())
            }
            ("anyhow", Mac::Format(_, fmt)) => self.emit_anyhow(fmt.as_ref()),
            ("write" | "writeln", Mac::Format(dst, fmt)) => {
                let dst = self.emit_read(&dst[0])?;
                let end = if name == "writeln" { "\n" } else { "" };
                if let Some(text) = self.emit_text_of(fmt.as_ref(), end)? {
                    return self.helper("writeText", &[dst, text]);
                }
                let mut args = vec![dst];
                args.extend(self.format_args(fmt.as_ref())?);
                let nl = self.boolean(name == "writeln")?;
                args.insert(4, nl);
                self.helper("writeFmt", &args)
            }
            ("panic" | "todo" | "unimplemented" | "unreachable", Mac::Format(_, fmt)) => {
                let (alone, prefix) = match name {
                    "panic" => ("explicit panic", ""),
                    "todo" => ("not yet implemented", "not yet implemented: "),
                    "unimplemented" => ("not implemented", "not implemented: "),
                    _ => (
                        "internal error: entered unreachable code",
                        "internal error: entered unreachable code: ",
                    ),
                };
                let msg = match fmt {
                    None => self.string(alone)?,
                    Some(FormatArgs { literal: Some(s), positional, named, .. })
                        if positional.is_empty() && named.is_empty() && !s.contains(['{', '}']) =>
                    {
                        self.string(s)?
                    }
                    Some(_) => self.emit_format("format", fmt.as_ref())?,
                };
                if fmt.is_some() && !prefix.is_empty() {
                    let p = self.string(prefix)?;
                    return self.helper("panic", &[msg, p]);
                }
                self.helper("panic", &[msg])
            }
            ("assert" | "debug_assert", Mac::Format(args, fmt)) => {
                let ok = self.emit_expr(&args[0])?;
                let pass = self.jump_if_true(ok)?;
                let msg = match fmt {
                    Some(_) => self.emit_format("format", fmt.as_ref())?,
                    None => {
                        let chunks = split_top_level_commas(&mc.tokens);
                        let text = tokens_to_source(self.file.source, &chunks[0]);
                        self.string(&format!("assertion failed: {text}"))?
                    }
                };
                self.helper("panic", &[msg])?;
                self.patch(pass, self.here())?;
                self.undefined()
            }
            ("assert_eq" | "debug_assert_eq" | "assert_ne" | "debug_assert_ne", Mac::Format(args, fmt)) => {
                let equal = name.ends_with("eq");
                let left = self.emit_read(&args[0])?;
                let right = self.emit_read(&args[1])?;
                // The message is only made when the assertion fails.
                let ok = self.helper(if equal { "eq" } else { "ne" }, &[left, right])?;
                let pass = self.jump_if_true(ok)?;
                let msg = match fmt {
                    Some(_) => self.emit_format("format", fmt.as_ref())?,
                    None => self.undefined()?,
                };
                let lt = self.string(&self.desc(&self.ty(&args[0])))?;
                let rt = self.string(&self.desc(&self.ty(&args[1])))?;
                let helper = if equal { "assertEq" } else { "assertNe" };
                self.helper(helper, &[left, right, msg, lt, rt])?;
                self.patch(pass, self.here())?;
                self.undefined()
            }
            ("vec", Mac::Repeat(elem, count)) => self.emit_repeat(elem, count),
            ("vec", Mac::Args(elems)) => {
                let arr = self.emit_list(elems)?;
                self.helper("mkVec", &[arr])
            }
            ("dbg", Mac::Args(args)) => {
                let texts = split_top_level_commas(&mc.tokens);
                let mut regs = Vec::with_capacity(args.len());
                for (e, text) in args.iter().zip(texts) {
                    let val = self.emit_expr(e)?;
                    let label = self.string(&tokens_to_source(self.file.source, &text))?;
                    let ty = self.string(&self.desc(&self.ty(e)))?;
                    regs.push(self.helper("dbg", &[label, val, ty])?);
                }
                match regs[..] {
                    [] => self.undefined(),
                    [r] => Ok(r),
                    _ => {
                        let arr = self.js_array(&regs)?;
                        self.helper("mkTuple", &[arr])
                    }
                }
            }
            // `tokio::join!(a, b)` -> `(a.await, b.await)`
            ("join", Mac::Args(args)) => {
                let mut regs = Vec::with_capacity(args.len());
                for e in args {
                    let r = self.emit_expr(e)?;
                    regs.push(self.emit_await(r)?);
                }
                let arr = self.js_array(&regs)?;
                self.helper("mkTuple", &[arr])
            }
            ("try_join", Mac::Args(args)) => self.emit_try_join(args),
            ("select", Mac::Args(arms)) => self.emit_select(arms),
            ("json", Mac::Json(j)) => {
                let raw = self.emit_json(j)?;
                self.helper("mkJson", &[raw])
            }
            ("info" | "warn" | "error" | "debug" | "trace", Mac::Log(fields, fmt)) => {
                self.emit_log(&name.to_ascii_uppercase(), fields, fmt.as_ref())
            }
            ("bail", Mac::Format(_, fmt)) => {
                let e = self.emit_anyhow(fmt.as_ref())?;
                self.return_error(e)?;
                self.undefined()
            }
            ("ensure", Mac::Format(args, fmt)) => {
                let ok = self.emit_expr(&args[0])?;
                let pass = self.jump_if_true(ok)?;
                let e = match fmt {
                    Some(_) => self.emit_anyhow(fmt.as_ref())?,
                    None => {
                        let chunks = split_top_level_commas(&mc.tokens);
                        let text = tokens_to_source(self.file.source, &chunks[0]);
                        let text = self.string(&format!("Condition failed: `{text}`"))?;
                        self.helper("anyhow", &[text])?
                    }
                };
                self.return_error(e)?;
                self.patch(pass, self.here())?;
                self.undefined()
            }
            ("concat", _) => self.emit_concat_macro(&mc.tokens),
            ("stringify", _) => {
                let text = tokens_to_source(self.file.source, &mc.tokens);
                self.string(&text)
            }
            ("file", _) => self.string(self.file.file),
            ("line", _) => {
                let line = self.file.line_of(mc.span.start);
                self.small_int(line as i32)
            }
            ("column", _) => self.small_int(1),
            ("module_path", _) => {
                let mp = if self.scope.module.is_empty() {
                    "crate".to_owned()
                } else {
                    format!("crate::{}", self.scope.module)
                };
                self.string(&mp)
            }
            ("cfg", _) => {
                let s = tokens_to_source(self.file.source, &mc.tokens);
                let ok = match s.trim() {
                    "test" => self.file.is_test_mode,
                    "debug_assertions" => false,
                    "unix" => cfg!(any(unix, target_arch = "wasm32")),
                    "windows" => cfg!(windows),
                    _ => true,
                };
                self.boolean(ok)
            }
            ("env" | "option_env", _) => {
                let Some(TokenKind::Str(key)) = mc.tokens.first().map(|t| &t.kind) else {
                    return Err("env! requires a string literal".into());
                };
                let p1 = self.string("std")?;
                let p2 = self.string("env")?;
                let p3 = self.string(if name == "env" { "var" } else { "var_os" })?;
                let path_arr = self.js_array(&[p1, p2, p3])?;
                let key = self.string(key)?;
                let arg_arr = self.js_array(&[key])?;
                let res = self.helper("callAssoc", &[path_arr, arg_arr])?;
                if name == "env" {
                    self.helper("unwrap", &[res])
                } else {
                    Ok(res)
                }
            }
            ("include_str" | "include_bytes", _) => {
                let Some(TokenKind::Str(rel)) = mc.tokens.first().map(|t| &t.kind) else {
                    return Err(format!("{name}! expects a string literal path"));
                };
                let content = (self.file.read_relative)(rel)?;
                if name == "include_str" {
                    return self.string(&content);
                }
                self.emit_literal(&Literal::ByteStr(content.into_bytes()), &Ty::Unknown)
            }
            // `time::macros::format_description!("[year]-[month]-[day]")`
            ("format_description", _) => {
                let desc = split_top_level_commas(&mc.tokens).iter().find_map(|ch| {
                    ch.last().and_then(|t| match &t.kind {
                        TokenKind::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                });
                self.string(&desc.unwrap_or_default())
            }
            _ => Err(format!("Rust: unsupported macro `{name}!`")),
        }
    }

    /// The `anyhow::Error` of a message or of another error.
    fn emit_anyhow(&mut self, fmt: Option<&FormatArgs>) -> R<Reg> {
        let v = match fmt {
            Some(f) if f.literal.is_none() => self.emit_expr(&f.template)?,
            _ => self.emit_format("format", fmt)?,
        };
        self.helper("anyhow", &[v])
    }

    /// Return `Err(e)`, converted to the function's error type.
    fn return_error(&mut self, e: Reg) -> R<()> {
        let mut err = self.helper("Err", &[e])?;
        if let Some(et) = self.ret_err_type.clone() {
            let et = self.string(&et)?;
            err = self.helper("tryErr", &[err, et])?;
        }
        self.leave(0)?;
        self.emit(Instr::Return { src: err })?;
        Ok(())
    }

    fn emit_format(&mut self, helper: &str, fmt: Option<&FormatArgs>) -> R<Reg> {
        let (out, end) = match helper {
            "print" => ("outText", ""),
            "println" => ("outText", "\n"),
            "eprint" => ("errText", ""),
            "eprintln" => ("errText", "\n"),
            _ => ("", ""),
        };
        if let Some(text) = self.emit_text_of(fmt, end)? {
            if !out.is_empty() {
                return self.helper(out, &[text]);
            }
            let vals = [self.int(4)?, text];
            return self.js_object(&["__rs", "s"], &vals);
        }
        if fmt.is_none() && helper != "format" {
            return self.helper(helper, &[]);
        }
        let args = self.format_args(fmt)?;
        self.helper(helper, &args)
    }

    /// The formatted text and `end`, joined here if the template has only
    /// plain holes.
    fn emit_text_of(&mut self, fmt: Option<&FormatArgs>, end: &str) -> R<Option<Reg>> {
        let Some(f) = fmt else {
            return if end.is_empty() { Ok(None) } else { self.string(end).map(Some) };
        };
        let Some(mut parts) = f.literal.as_deref().and_then(holes) else {
            return Ok(None);
        };
        let find = |key: &str| {
            let at = f.named.iter().position(|(n, _)| n == key).map(|i| i + f.positional.len());
            key.parse::<usize>().ok().filter(|&i| i < f.positional.len()).or(at)
        };
        let args: Vec<&Expr> = f.positional.iter().chain(f.named.iter().map(|(_, e)| e)).collect();
        let types: Vec<Ty> = args.iter().map(|e| self.ty(e)).collect();
        for p in &parts {
            if let Hole::Arg(key, how) = p {
                let Some(t) = find(key).map(|i| types[i].peel()) else { return Ok(None) };
                let fits = match how {
                    How::Display => !t.is_open(),
                    How::Debug => matches!(t, Ty::Int(_) | Ty::Bool),
                    How::Fixed(_) => matches!(t, Ty::F32 | Ty::F64),
                };
                if !fits {
                    return Ok(None);
                }
            }
        }
        if !end.is_empty() {
            match parts.last_mut() {
                Some(Hole::Text(s)) => s.push_str(end),
                _ => parts.push(Hole::Text(end.to_owned())),
            }
        }
        // All arguments are evaluated before any is formatted.
        let mut regs = Vec::with_capacity(args.len());
        for e in args {
            regs.push(self.emit_read(e)?);
        }
        if !matches!(parts.first(), Some(Hole::Text(_))) {
            parts.insert(0, Hole::Text(String::new()));
        }
        let mut text = None;
        for p in &parts {
            let part = match p {
                Hole::Text(s) => self.string(s)?,
                Hole::Arg(key, how) => {
                    let i = find(key).unwrap_or(0);
                    self.shown(regs[i], &types[i], how)?
                }
            };
            text = Some(match text {
                None => part,
                Some(a) => {
                    let dst = self.alloc()?;
                    self.emit(Instr::Add { dst, a, b: part })?;
                    dst
                }
            });
        }
        Ok(text)
    }

    /// What `{}` shows of a value: a script string, integer or boolean.
    fn shown(&mut self, r: Reg, ty: &Ty, how: &How) -> R<Reg> {
        if let How::Fixed(n) = how {
            let r = self.number(r, ty)?;
            let n = self.small_int(*n as i32)?;
            return self.helper("fmtFixed", &[r, n]);
        }
        match ty.peel() {
            Ty::Int(_) => return self.number(r, ty),
            Ty::Str => return self.text_of(r, ty),
            Ty::Std(n, _) if &**n == "String" => return self.text_of(r, ty),
            Ty::Bool | Ty::Char if !matches!(ty, Ty::Bool | Ty::Char | Ty::Ref(false, _)) => {}
            Ty::Bool if !matches!(ty, Ty::Ref(_, t) if matches!(**t, Ty::Ref(..))) => return Ok(r),
            Ty::Char if !matches!(ty, Ty::Ref(_, t) if matches!(**t, Ty::Ref(..))) => return self.prop(r, "ch"),
            _ => {}
        }
        let t = match self.u.table.has_float(ty) {
            true => {
                let d = self.desc(ty);
                self.string(&d)?
            }
            false => self.undefined()?,
        };
        self.helper("show", &[r, t])
    }

    /// Template, positional arguments, named arguments and their types, as the
    /// runtime's format functions take them.
    fn format_args(&mut self, fmt: Option<&FormatArgs>) -> R<Vec<Reg>> {
        let Some(f) = fmt else {
            return Ok(vec![self.string("")?, self.js_array(&[])?, self.null()?, self.undefined()?]);
        };
        let tmpl = self.emit_read(&f.template)?;
        let mut pos = Vec::with_capacity(f.positional.len());
        for e in &f.positional {
            pos.push(self.emit_read(e)?);
        }
        let mut named = Vec::with_capacity(f.named.len());
        for (_, e) in &f.named {
            named.push(self.emit_read(e)?);
        }
        // Whole floats print like integers do at run time, and negative
        // integers print in hexadecimal by their width.
        let radix = f.literal.as_ref().map_or(true, |s| {
            ["x}", "X}", "b}", "o}", "e}"].iter().any(|end| s.contains(end)) || s.contains("x?}") || s.contains("X?}")
        });
        let mut types = String::new();
        let names = (0..f.positional.len()).map(|i| i.to_string()).chain(f.named.iter().map(|(n, _)| n.clone()));
        for (key, e) in names.zip(f.positional.iter().chain(f.named.iter().map(|(_, e)| e))) {
            let t = self.ty(e);
            if self.u.table.has_float(&t) || radix && !matches!(t.peel(), Ty::Unknown | Ty::Str) {
                let d = self.desc(&t);
                if !d.is_empty() {
                    types.push_str(&format!("{key}\t{d}\n"));
                }
            }
        }
        let pos = self.js_array(&pos)?;
        let names: Vec<&str> = f.named.iter().map(|(n, _)| n.as_str()).collect();
        let named = if names.is_empty() { self.null()? } else { self.js_object(&names, &named)? };
        let types = if types.is_empty() {
            self.undefined()?
        } else {
            self.shared(format!("#{types}"))?
        };
        Ok(vec![tmpl, pos, named, types])
    }

    fn emit_log(&mut self, level: &str, fields: &[(String, Expr)], fmt: Option<&FormatArgs>) -> R<Reg> {
        let lvl = self.string(level)?;
        let mut tmpl = String::new();
        let mut pos = Vec::with_capacity(fields.len() + 1);
        for (k, e) in fields {
            tmpl.push_str(&k.replace('{', "{{").replace('}', "}}"));
            tmpl.push_str("={} ");
            pos.push(self.emit_expr(e)?);
        }
        tmpl.push_str("{}");
        pos.push(match fmt {
            Some(_) => self.emit_format("format", fmt)?,
            None => self.string("")?,
        });
        let tmpl = self.string(&tmpl)?;
        let pos = self.js_array(&pos)?;
        self.helper("logMsg", &[lvl, tmpl, pos])
    }

    /// `tokio::try_join!(f1, f2, ...)` -> awaits each future, short-circuits on `Err`,
    /// otherwise returns `Ok((v1, v2, ...))`.
    fn emit_try_join(&mut self, args: &[Expr]) -> R<Reg> {
        let dst = self.alloc()?;
        let mut ok_regs = Vec::with_capacity(args.len());
        let mut err_jumps = Vec::new();
        for e in args {
            let r = self.emit_expr(e)?;
            let awaited = self.emit_await(r)?;
            let is_err = self.helper("isErr", &[awaited])?;
            let j_ok = self.jump_if_false(is_err)?;
            self.emit(Instr::Move { dst, src: awaited })?;
            err_jumps.push(self.jump()?);
            self.patch(j_ok, self.here())?;
            ok_regs.push(self.helper("unwrapOk", &[awaited])?);
        }
        let arr = self.js_array(&ok_regs)?;
        let tup = self.helper("mkTuple", &[arr])?;
        let ok = self.helper("Ok", &[tup])?;
        self.emit(Instr::Move { dst, src: ok })?;
        for j in err_jumps {
            self.patch(j, self.here())?;
        }
        Ok(dst)
    }

    /// `tokio::select! { pat = fut => body, ... }`, whose arms arrive as
    /// `match fut.await { pat => body, _ => {} }`. Races the futures through
    /// `__zipp_rs.selectRace([...])` and runs the winning arm.
    fn emit_select(&mut self, arms: &[Expr]) -> R<Reg> {
        let mut parts = Vec::with_capacity(arms.len());
        let mut futures = Vec::with_capacity(arms.len());
        for e in arms {
            let ExprKind::Match { scrutinee, arms } = &e.kind else {
                return Err("select! arm did not parse".into());
            };
            let ExprKind::Await(fut) = &scrutinee.kind else {
                return Err("select! arm did not parse".into());
            };
            futures.push(self.emit_expr(fut)?);
            parts.push((&**scrutinee, &arms[0]));
        }
        if parts.is_empty() {
            return self.undefined();
        }
        // `selectRace` resolves to `[index, value]`.
        let futures = self.js_array(&futures)?;
        let raced = self.helper("selectRace", &[futures])?;
        let raced = self.emit_await(raced)?;
        let zero = self.small_int(0)?;
        let one = self.small_int(1)?;
        let won = self.alloc()?;
        self.emit(Instr::GetIndex {
            dst: won,
            obj: raced,
            key: zero,
        })?;
        let val = self.alloc()?;
        self.emit(Instr::GetIndex {
            dst: val,
            obj: raced,
            key: one,
        })?;
        let dst = self.undefined()?;
        let mut done = Vec::new();
        for (i, (scrutinee, arm)) in parts.into_iter().enumerate() {
            let i = self.small_int(i as i32)?;
            let is_arm = self.alloc()?;
            self.emit(Instr::Eq {
                dst: is_arm,
                a: won,
                b: i,
            })?;
            let mut fails = vec![self.jump_if_false(is_arm)?];
            self.push_scope();
            let ty = self.ty(scrutinee);
            self.emit_pat_match(&arm.pat, val, &ty, &mut fails)?;
            let res = self.emit_expr(&arm.body)?;
            self.emit(Instr::Move { dst, src: res })?;
            self.settle_moves(None)?;
            self.pop_scope()?;
            done.push(self.jump()?);
            for j in fails {
                self.patch(j, self.here())?;
            }
        }
        for j in done {
            self.patch(j, self.here())?;
        }
        Ok(dst)
    }

    /// Raw JSON value of `serde_json::json!` arguments.
    fn emit_json(&mut self, j: &Json) -> R<Reg> {
        match j {
            Json::Null => self.null(),
            Json::Str(s) => self.string(s),
            Json::List(items) => {
                let mut regs = Vec::with_capacity(items.len());
                for i in items {
                    regs.push(self.emit_json(i)?);
                }
                self.js_array(&regs)
            }
            Json::Object(entries) => {
                let obj = self.new_js_obj()?;
                for (k, v) in entries {
                    match k {
                        Json::Str(k) => {
                            let v = self.emit_json(v)?;
                            self.set_prop(obj, k, v)?;
                        }
                        k => {
                            let key = self.emit_json(k)?;
                            let val = self.emit_json(v)?;
                            self.emit(Instr::SetIndex { obj, key, val })?;
                        }
                    }
                }
                Ok(obj)
            }
            // Any Rust expression, converted by the runtime.
            Json::Expr(e) => {
                let ty = self.ty(e);
                let val = self.emit_expr(e)?;
                if matches!(ty.peel(), Ty::Int(t) if t.small()) {
                    return self.plain(val, &ty);
                }
                let rt = self.prop(self.r_rt, "__rt")?;
                let callee = self.prop(rt, "toJsonRaw")?;
                let mut args = vec![val];
                if self.u.table.has_float(&ty) {
                    args.push(self.string(&self.desc(&ty))?);
                }
                self.call_raw(callee, &args)
            }
        }
    }

    fn emit_concat_macro(&mut self, tokens: &[Token]) -> R<Reg> {
        let chunks = split_top_level_commas(tokens);
        let mut out = String::new();
        for ch in chunks {
            if let Some(tok) = ch.first() {
                match &tok.kind {
                    TokenKind::Str(s) => out.push_str(s),
                    TokenKind::Char(c) => out.push(*c),
                    TokenKind::Int(v, _) => out.push_str(&v.to_string()),
                    TokenKind::Float(v, _) => out.push_str(&v.to_string()),
                    TokenKind::True => out.push_str("true"),
                    TokenKind::False => out.push_str("false"),
                    _ => {}
                }
            }
        }
        self.string(&out)
    }
}

// ---- Token-tree helpers ----

pub(super) fn split_top_level_commas(tokens: &[Token]) -> Vec<Vec<Token>> {
    let mut parts = Vec::new();
    let mut cur = Vec::new();
    let mut depth = 0usize;
    let mut angle_depth = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                depth += 1;
                cur.push(tok.clone());
            }
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
                cur.push(tok.clone());
            }
            TokenKind::Lt => {
                // Track turbofish `::<T, U>` and nested generic angle brackets
                if angle_depth > 0
                    || (i > 0 && matches!(tokens[i - 1].kind, TokenKind::ColonColon))
                {
                    angle_depth += 1;
                }
                cur.push(tok.clone());
            }
            TokenKind::Gt => {
                if angle_depth > 0 {
                    angle_depth -= 1;
                }
                cur.push(tok.clone());
            }
            TokenKind::Shr => {
                if angle_depth > 0 {
                    angle_depth = angle_depth.saturating_sub(2);
                }
                cur.push(tok.clone());
            }
            TokenKind::Comma if depth == 0 && angle_depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(tok.clone()),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

pub(super) fn find_top_level_token(tokens: &[Token], needle: &TokenKind) -> Option<usize> {
    let mut depth = 0usize;
    let mut angle_depth = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if depth == 0 && angle_depth == 0 && &tok.kind == needle {
            return Some(i);
        }
        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
            }
            TokenKind::Lt => {
                if angle_depth > 0
                    || (i > 0 && matches!(tokens[i - 1].kind, TokenKind::ColonColon))
                {
                    angle_depth += 1;
                }
            }
            TokenKind::Gt => {
                if angle_depth > 0 {
                    angle_depth -= 1;
                }
            }
            TokenKind::Shr => {
                if angle_depth > 0 {
                    angle_depth = angle_depth.saturating_sub(2);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn tokens_to_source(source: &str, tokens: &[Token]) -> String {
    let mut out = String::new();
    let tokens: Vec<&Token> = tokens.iter().filter(|t| t.span.start != zipp_rsparse::mbe::GROUP).collect();
    let written = |from: u32, to: u32| source.get(from as usize..to as usize);
    for (i, tok) in tokens.iter().enumerate() {
        if i > 0 {
            // As written, when the tokens follow each other in the source.
            let gap = written(tokens[i - 1].span.end, tok.span.start).filter(|s| s.trim().is_empty());
            let needs_space = gap.map(|s| !s.is_empty()).unwrap_or_else(|| !matches!(
                tok.kind,
                TokenKind::Comma
                    | TokenKind::Semi
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Dot
                    | TokenKind::ColonColon
                    | TokenKind::LParen
                    | TokenKind::LBracket
                    | TokenKind::Question
            ) && !matches!(
                tokens[i - 1].kind,
                TokenKind::LParen
                    | TokenKind::LBracket
                    | TokenKind::Dot
                    | TokenKind::ColonColon
                    | TokenKind::Amp
                    | TokenKind::Bang
                    | TokenKind::Minus
            ));
            if needs_space {
                out.push(' ');
            }
        }
        match &tok.kind {
            TokenKind::Ident(s) => out.push_str(s),
            TokenKind::Lifetime(s) => {
                out.push('\'');
                out.push_str(s);
            }
            TokenKind::Int(..) | TokenKind::Float(..)
                if written(tok.span.start, tok.span.end).is_some_and(|s| {
                    s.starts_with(|c: char| c.is_ascii_digit()) && !s.contains(char::is_whitespace)
                }) =>
            {
                out.push_str(written(tok.span.start, tok.span.end).unwrap_or_default());
            }
            TokenKind::Int(v, _) => out.push_str(&v.to_string()),
            TokenKind::Float(v, _) => out.push_str(&format!("{v:?}")),
            TokenKind::Char(c) => {
                out.push('\'');
                out.push_str(&c.escape_default().to_string());
                out.push('\'');
            }
            TokenKind::Byte(b) => out.push_str(&format!("b'\\x{b:02x}'")),
            TokenKind::Str(s) => out.push_str(&format!("{s:?}")),
            TokenKind::ByteStr(bs) => out.push_str(&format!("b{:?}", String::from_utf8_lossy(bs))),
            TokenKind::As => out.push_str("as"),
            TokenKind::Async => out.push_str("async"),
            TokenKind::Await => out.push_str("await"),
            TokenKind::Break => out.push_str("break"),
            TokenKind::Const => out.push_str("const"),
            TokenKind::Continue => out.push_str("continue"),
            TokenKind::Crate => out.push_str("crate"),
            TokenKind::Dyn => out.push_str("dyn"),
            TokenKind::Else => out.push_str("else"),
            TokenKind::Enum => out.push_str("enum"),
            TokenKind::Extern => out.push_str("extern"),
            TokenKind::False => out.push_str("false"),
            TokenKind::Fn => out.push_str("fn"),
            TokenKind::For => out.push_str("for"),
            TokenKind::If => out.push_str("if"),
            TokenKind::Impl => out.push_str("impl"),
            TokenKind::In => out.push_str("in"),
            TokenKind::Let => out.push_str("let"),
            TokenKind::Loop => out.push_str("loop"),
            TokenKind::Match => out.push_str("match"),
            TokenKind::Mod => out.push_str("mod"),
            TokenKind::Move => out.push_str("move"),
            TokenKind::Mut => out.push_str("mut"),
            TokenKind::Pub => out.push_str("pub"),
            TokenKind::Ref => out.push_str("ref"),
            TokenKind::Return => out.push_str("return"),
            TokenKind::SelfLower => out.push_str("self"),
            TokenKind::SelfUpper => out.push_str("Self"),
            TokenKind::Static => out.push_str("static"),
            TokenKind::Struct => out.push_str("struct"),
            TokenKind::Super => out.push_str("super"),
            TokenKind::Trait => out.push_str("trait"),
            TokenKind::True => out.push_str("true"),
            TokenKind::Type => out.push_str("type"),
            TokenKind::Unsafe => out.push_str("unsafe"),
            TokenKind::Use => out.push_str("use"),
            TokenKind::Where => out.push_str("where"),
            TokenKind::While => out.push_str("while"),
            TokenKind::LParen => out.push('('),
            TokenKind::RParen => out.push(')'),
            TokenKind::LBracket => out.push('['),
            TokenKind::RBracket => out.push(']'),
            TokenKind::LBrace => out.push('{'),
            TokenKind::RBrace => out.push('}'),
            TokenKind::Comma => out.push(','),
            TokenKind::Semi => out.push(';'),
            TokenKind::Colon => out.push(':'),
            TokenKind::ColonColon => out.push_str("::"),
            TokenKind::Dot => out.push('.'),
            TokenKind::DotDot => out.push_str(".."),
            TokenKind::DotDotEq => out.push_str("..="),
            TokenKind::DotDotDot => out.push_str("..."),
            TokenKind::Arrow => out.push_str("->"),
            TokenKind::FatArrow => out.push_str("=>"),
            TokenKind::Pound => out.push('#'),
            TokenKind::Dollar => out.push('$'),
            TokenKind::Question => out.push('?'),
            TokenKind::At => out.push('@'),
            TokenKind::Tilde => out.push('~'),
            TokenKind::Plus => out.push('+'),
            TokenKind::Minus => out.push('-'),
            TokenKind::Star => out.push('*'),
            TokenKind::Slash => out.push('/'),
            TokenKind::Percent => out.push('%'),
            TokenKind::Caret => out.push('^'),
            TokenKind::Bang => out.push('!'),
            TokenKind::Amp => out.push('&'),
            TokenKind::Pipe => out.push('|'),
            TokenKind::AmpAmp => out.push_str("&&"),
            TokenKind::PipePipe => out.push_str("||"),
            TokenKind::Shl => out.push_str("<<"),
            TokenKind::Shr => out.push_str(">>"),
            TokenKind::Eq => out.push('='),
            TokenKind::EqEq => out.push_str("=="),
            TokenKind::NotEq => out.push_str("!="),
            TokenKind::Lt => out.push('<'),
            TokenKind::Le => out.push_str("<="),
            TokenKind::Gt => out.push('>'),
            TokenKind::Ge => out.push_str(">="),
            TokenKind::PlusEq => out.push_str("+="),
            TokenKind::MinusEq => out.push_str("-="),
            TokenKind::StarEq => out.push_str("*="),
            TokenKind::SlashEq => out.push_str("/="),
            TokenKind::PercentEq => out.push_str("%="),
            TokenKind::CaretEq => out.push_str("^="),
            TokenKind::AmpEq => out.push_str("&="),
            TokenKind::PipeEq => out.push_str("|="),
            TokenKind::ShlEq => out.push_str("<<="),
            TokenKind::ShrEq => out.push_str(">>="),
            TokenKind::Eof => {}
        }
    }
    out
}
