//! PHP expression lowering to ZIPP register bytecode.

use super::emitter::{
    HeldProp, PhpEmitter, PropHold, VarSlot, R, MAX_DEPTH, REG_ARGS, REG_CALLED, REG_SCOPE, REG_THIS,
};
use super::num_ops::{int_literal, NumOperand};
use super::props::PropRead;
use super::stmts::{peel_index_chain, FnSig};
use super::symtable::{arrow_captures, is_known_by_val_builtin, known_ref_arg_mask, list_has_refs};
use crate::bytecode::{Instr, Reg};
use std::borrow::Cow;
use zipp_phpparse::ast::*;

/// Whether the VM has the Rust versions of `strlen`, `count`, element reads and some builtins
/// (vm/php_fast.rs). The plugin runs on a VM without them, and does those inline or in the runtime.
const RUST_NATIVES: bool = cfg!(feature = "php");

/// How the runtime finds the function that a call reaches (`calledFn` in runtime/oop.js).
struct CalleeRef {
    kind: i32,
    /// Its lower-case name without a namespace, if the source has one.
    name: Option<String>,
    a: Reg,
    b: Reg,
}
const BY_NAME: i32 = 0;
const BY_METHOD: i32 = 1;
const BY_STATIC: i32 = 2;
const BY_NEW: i32 = 3;
const BY_VALUE: i32 = 4;

/// Which arguments of a call are passed by reference.
enum ArgMode {
    /// A known builtin: those in `ref_mask`. `calls_back` if it runs PHP code meanwhile.
    Builtin { ref_mask: u32, calls_back: bool },
    /// Any other function: those that it asks for when it is called.
    Call(CalleeRef),
}

/// Builtins with a by-reference parameter that call a PHP function.
fn calls_back(name: &str) -> bool {
    matches!(
        name,
        "array_walk" | "array_walk_recursive" | "usort" | "uasort" | "uksort" | "preg_replace_callback"
            | "preg_replace_callback_array"
    )
}

/// `TYPEOF_NAMES` indices from `crate::bytecode::TYPEOF_NAMES`.
pub(super) const TY_NUMBER: u8 = 0;
pub(super) const TY_STRING: u8 = 1;
const TY_BOOL: u8 = 2;
pub(super) const TY_UNDEFINED: u8 = 3;
pub(super) const TY_OBJECT: u8 = 4;
pub(super) const TY_BIGINT: u8 = 7;

/// Safe unboxed `small_bigint` magnitude bound (`2^45` = 35 trillion, well inside `SMALL_BIGINT` `±2^46` and PHP `i64`).
/// Any value outside `[-SAFE_SMALL_INT, SAFE_SMALL_INT]` falls back cleanly to the exact PHP 64-bit/float runtime helper.
pub(super) const SAFE_SMALL_INT: i64 = 1i64 << 45;

fn is_this(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Var(v) if v == "this")
}

/// The step of `x + k` or `x - k` for a small literal `k`.
fn small_step(op: BinOp, right: &Expr) -> Option<i32> {
    match (op, int_literal(right)?) {
        (BinOp::Add, k @ 1..=1_000_000) => Some(k as i32),
        (BinOp::Sub, k @ 1..=1_000_000) => Some(-(k as i32)),
        _ => None,
    }
}

/// True when `expr` is statically guaranteed to produce a JS `boolean` (`true` / `false`).
pub(super) fn is_known_bool(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Bool(_)
        | ExprKind::Isset(_)
        | ExprKind::Empty(_)
        | ExprKind::InstanceOf { .. } => true,
        ExprKind::Unary {
            op: UnaryOp::Not, ..
        } => true,
        ExprKind::Cast {
            kind: CastKind::Bool,
            ..
        } => true,
        ExprKind::Binary { op, .. } => matches!(
            op,
            BinOp::Eq
                | BinOp::NotEq
                | BinOp::StrictEq
                | BinOp::StrictNotEq
                | BinOp::Lt
                | BinOp::LtEq
                | BinOp::Gt
                | BinOp::GtEq
                | BinOp::LogAnd
                | BinOp::LogOr
                | BinOp::LogXor
        ),
        _ => false,
    }
}

/// True when `expr` is statically guaranteed NOT to produce a `PhpArray` (or `PhpObject`),
/// so storing it into a local never needs `R.share()`, and `===`/`!==` against it never needs deep array compare.
pub(super) fn is_known_scalar(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Null
        | ExprKind::Bool(_)
        | ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::String(_)
        | ExprKind::InterpString(_)
        | ExprKind::MagicConst(_)
        | ExprKind::Isset(_)
        | ExprKind::Empty(_)
        | ExprKind::Print(_)
        | ExprKind::InstanceOf { .. } => true,
        ExprKind::Unary { op, .. } => !matches!(op, UnaryOp::Suppress),
        ExprKind::Cast { kind, .. } => !matches!(kind, CastKind::Array | CastKind::Object),
        ExprKind::Binary { op, left, right } => match op {
            BinOp::Coalesce => is_known_scalar(left) && is_known_scalar(right),
            BinOp::Add => is_known_scalar(left) || is_known_scalar(right),
            _ => true,
        },
        ExprKind::Call {
            callee: Callee::Name(n),
            ..
        } if n.parts.len() == 1 => {
            let lo = n.parts[0].to_ascii_lowercase();
            matches!(
                lo.as_str(),
                "strlen"
                    | "count"
                    | "sizeof"
                    | "strpos"
                    | "stripos"
                    | "strrpos"
                    | "substr"
                    | "strtolower"
                    | "strtoupper"
                    | "trim"
                    | "ltrim"
                    | "rtrim"
                    | "implode"
                    | "join"
                    | "sprintf"
                    | "json_encode"
                    | "htmlspecialchars"
                    | "urlencode"
                    | "rawurlencode"
                    | "base64_encode"
                    | "base64_decode"
                    | "md5"
                    | "sha1"
                    | "crc32"
                    | "hash"
                    | "hash_hmac"
                    | "hash_equals"
                    | "time"
                    | "microtime"
                    | "intval"
                    | "floatval"
                    | "strval"
                    | "boolval"
                    | "is_array"
                    | "is_string"
                    | "is_int"
                    | "is_float"
                    | "is_bool"
                    | "is_null"
                    | "is_object"
                    | "is_numeric"
                    | "is_scalar"
                    | "is_callable"
                    | "array_key_exists"
                    | "in_array"
                    | "str_starts_with"
                    | "str_ends_with"
                    | "str_contains"
                    | "mb_strlen"
                    | "class_exists"
                    | "function_exists"
                    | "method_exists"
                    | "file_exists"
            )
        }
        _ => false,
    }
}

/// Whether the chain of `->`, `[]` and `::` that ends in `expr` has a `?->`.
fn chain_has_nullsafe(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Prop { target, nullsafe, .. } | ExprKind::MethodCall { target, nullsafe, .. } => {
            *nullsafe || chain_has_nullsafe(target)
        }
        ExprKind::Index { target, .. } => chain_has_nullsafe(target),
        ExprKind::StaticProp { class: ClassRef::Expr(e), .. }
        | ExprKind::StaticCall { class: ClassRef::Expr(e), .. }
        | ExprKind::ClassConst { class: ClassRef::Expr(e), .. } => chain_has_nullsafe(e),
        _ => false,
    }
}

/// Reading `expr` when a write takes place gives what PHP reads there: a variable, or a constant.
fn is_settled(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Null
        | ExprKind::Bool(_)
        | ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::String(_)
        | ExprKind::MagicConst(_)
        | ExprKind::Var(_)
        | ExprKind::ConstFetch(_) => true,
        ExprKind::ClassConst { class, name } => {
            matches!((class, name), (ClassRef::Name(_), PropName::Ident(_)))
        }
        _ => false,
    }
}

/// The parts of an assignment target that PHP evaluates once, before the assigned value:
/// computed keys and names, and calls. The rest is looked up when the write takes place.
fn target_parts<'t>(target: &'t Expr, out: &mut Vec<&'t Expr>) {
    let name = |p: &'t PropName| match p {
        PropName::Expr(e) => Some(&**e),
        PropName::Ident(_) => None,
    };
    let mut part = |e: Option<&'t Expr>| out.extend(e.filter(|e| !is_settled(e)));
    match &target.kind {
        ExprKind::Var(_) | ExprKind::Array(_) | ExprKind::List(_) => {}
        ExprKind::DynamicVar(e) => part(Some(e)),
        ExprKind::Index { target, index } => {
            part(index.as_deref());
            target_parts(target, out);
        }
        ExprKind::Prop { target, prop, .. } => {
            part(name(prop));
            target_parts(target, out);
        }
        ExprKind::StaticProp { class, prop } => {
            part(name(prop));
            if let ClassRef::Expr(e) = class {
                part(Some(e));
            }
        }
        _ => part(Some(target)),
    }
}

/// Whether evaluating `expr` can neither change a variable nor call PHP code that might.
fn is_pure(expr: &Expr) -> bool {
    let pure_name = |p: &PropName| match p {
        PropName::Ident(_) => true,
        PropName::Expr(e) => is_pure(e),
    };
    match &expr.kind {
        ExprKind::InterpString(parts) => parts.iter().all(|p| match p {
            StringPart::Expr(e) => is_pure(e),
            _ => true,
        }),
        ExprKind::Array(items) => items.iter().all(|it| {
            !it.by_ref && it.key.as_ref().is_none_or(is_pure) && is_pure(&it.value)
        }),
        ExprKind::Unary { op, expr } => {
            matches!(op, UnaryOp::Plus | UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot) && is_pure(expr)
        }
        ExprKind::Cast { expr, .. } | ExprKind::Empty(expr) => is_pure(expr),
        ExprKind::Binary { left, right, .. } => is_pure(left) && is_pure(right),
        ExprKind::Ternary { cond, then_expr, else_expr } => {
            is_pure(cond) && then_expr.as_ref().is_none_or(|e| is_pure(e)) && is_pure(else_expr)
        }
        ExprKind::Index { target, index } => is_pure(target) && index.as_ref().is_some_and(|i| is_pure(i)),
        ExprKind::Prop { target, prop, .. } => is_pure(target) && pure_name(prop),
        ExprKind::StaticProp { class: ClassRef::Name(_), prop } => pure_name(prop),
        ExprKind::InstanceOf { expr, .. } => is_pure(expr),
        ExprKind::Isset(list) => list.iter().all(is_pure),
        ExprKind::Closure { .. } | ExprKind::ArrowFn { .. } => true,
        ExprKind::Call { callee: Callee::Name(n), args: CallArgs::Normal(list) } => {
            n.parts.len() == 1
                && is_known_by_val_builtin(&n.parts[0])
                && !matches!(
                    n.parts[0].to_ascii_lowercase().as_str(),
                    "array_map" | "array_filter" | "array_reduce" | "array_find" | "array_find_key"
                        | "array_any" | "array_all"
                )
                && list.iter().all(|a| is_pure(&a.value))
        }
        _ => is_settled(expr),
    }
}

/// True when `expr` produces a freshly-owned value (known scalar OR brand-new array literal)
/// that cannot alias any existing variable, so `store_var_owned` is 100% sound.
pub(super) fn is_fresh_owned(expr: &Expr) -> bool {
    is_known_scalar(expr) || matches!(expr.kind, ExprKind::Array(_))
}

enum BuiltinConst {
    Int(i64),
    Float(f64),
    Str(&'static str),
}

/// Immutable global PHP built-in constants safe to fold at compile time (values match `stdlib.js` / `spl_reflection.js` / `db.js`).
fn known_builtin_const(fqn: &str) -> Option<BuiltinConst> {
    use BuiltinConst::*;
    Some(match fqn {
        "PHP_EOL" => Str("\n"),
        "PHP_INT_MAX" => Int(i64::MAX),
        "PHP_INT_MIN" => Int(i64::MIN),
        "PHP_INT_SIZE" => Int(8),
        "PHP_FLOAT_MAX" => Float(f64::MAX),
        "PHP_FLOAT_MIN" => Float(2.2250738585072014e-308),
        "PHP_FLOAT_EPSILON" => Float(f64::EPSILON),
        "PHP_MAJOR_VERSION" => Int(8),
        "PHP_MINOR_VERSION" => Int(4),
        "PHP_RELEASE_VERSION" => Int(15),
        "PHP_VERSION_ID" => Int(80415),
        "DIRECTORY_SEPARATOR" => Str("/"),
        "PATH_SEPARATOR" => Str(":"),
        "INF" => Float(f64::INFINITY),
        "NAN" => Float(f64::NAN),
        "M_PI" => Float(std::f64::consts::PI),
        "M_E" => Float(std::f64::consts::E),
        "M_LN2" => Float(std::f64::consts::LN_2),
        "M_LN10" => Float(std::f64::consts::LN_10),
        "M_SQRT2" => Float(std::f64::consts::SQRT_2),
        "OPENSSL_RAW_DATA" => Int(1),
        "OPENSSL_ZERO_PADDING" => Int(2),
        "JSON_HEX_TAG" => Int(1),
        "JSON_HEX_AMP" => Int(2),
        "JSON_HEX_APOS" => Int(4),
        "JSON_HEX_QUOT" => Int(8),
        "JSON_FORCE_OBJECT" => Int(16),
        "JSON_NUMERIC_CHECK" => Int(32),
        "JSON_UNESCAPED_SLASHES" => Int(64),
        "JSON_PRETTY_PRINT" => Int(128),
        "JSON_UNESCAPED_UNICODE" => Int(256),
        "JSON_THROW_ON_ERROR" => Int(4194304),
        "JSON_ERROR_NONE" => Int(0),
        "JSON_ERROR_SYNTAX" => Int(4),
        "PREG_PATTERN_ORDER" => Int(1),
        "PREG_SET_ORDER" => Int(2),
        "PREG_OFFSET_CAPTURE" => Int(256),
        "PREG_UNMATCHED_AS_NULL" => Int(512),
        "PREG_SPLIT_NO_EMPTY" => Int(1),
        "PREG_SPLIT_DELIM_CAPTURE" => Int(2),
        "PREG_SPLIT_OFFSET_CAPTURE" => Int(4),
        "STR_PAD_LEFT" => Int(0),
        "STR_PAD_RIGHT" => Int(1),
        "STR_PAD_BOTH" => Int(2),
        "ENT_NOQUOTES" => Int(0),
        "ENT_COMPAT" => Int(2),
        "ENT_QUOTES" => Int(3),
        "ENT_SUBSTITUTE" => Int(8),
        "ENT_HTML401" => Int(0),
        "ENT_HTML5" => Int(48),
        "ARRAY_FILTER_USE_BOTH" => Int(1),
        "ARRAY_FILTER_USE_KEY" => Int(2),
        "CASE_LOWER" => Int(0),
        "CASE_UPPER" => Int(1),
        "SORT_REGULAR" => Int(0),
        "SORT_NUMERIC" => Int(1),
        "SORT_STRING" => Int(2),
        "SORT_DESC" => Int(3),
        "SORT_ASC" => Int(4),
        "PHP_ROUND_HALF_UP" => Int(1),
        "PHP_ROUND_HALF_DOWN" => Int(2),
        "PHP_ROUND_HALF_EVEN" => Int(3),
        "PHP_ROUND_HALF_ODD" => Int(4),
        "E_ERROR" => Int(1),
        "E_WARNING" => Int(2),
        "E_PARSE" => Int(4),
        "E_NOTICE" => Int(8),
        "E_USER_ERROR" => Int(256),
        "E_USER_WARNING" => Int(512),
        "E_USER_NOTICE" => Int(1024),
        "E_DEPRECATED" => Int(8192),
        "E_ALL" => Int(32767),
        "FILE_USE_INCLUDE_PATH" => Int(1),
        "FILE_IGNORE_NEW_LINES" => Int(2),
        "FILE_SKIP_EMPTY_LINES" => Int(4),
        "FILE_APPEND" => Int(8),
        "LOCK_SH" => Int(1),
        "LOCK_EX" => Int(2),
        "LOCK_UN" => Int(3),
        "LOCK_NB" => Int(4),
        "SEEK_SET" => Int(0),
        "SEEK_CUR" => Int(1),
        "SEEK_END" => Int(2),
        "PATHINFO_DIRNAME" => Int(1),
        "PATHINFO_BASENAME" => Int(2),
        "PATHINFO_EXTENSION" => Int(4),
        "PATHINFO_FILENAME" => Int(8),
        "PHP_URL_SCHEME" => Int(0),
        "PHP_URL_HOST" => Int(1),
        "PHP_URL_PORT" => Int(2),
        "PHP_URL_USER" => Int(3),
        "PHP_URL_PASS" => Int(4),
        "PHP_URL_PATH" => Int(5),
        "PHP_URL_QUERY" => Int(6),
        "PHP_URL_FRAGMENT" => Int(7),
        "FILTER_VALIDATE_INT" => Int(257),
        "FILTER_VALIDATE_BOOLEAN" | "FILTER_VALIDATE_BOOL" => Int(258),
        "FILTER_VALIDATE_FLOAT" => Int(259),
        "FILTER_VALIDATE_URL" => Int(273),
        "FILTER_VALIDATE_EMAIL" => Int(274),
        "FILTER_VALIDATE_IP" => Int(275),
        "GLOB_ERR" => Int(1),
        "GLOB_MARK" => Int(2),
        "GLOB_NOSORT" => Int(4),
        "GLOB_NOCHECK" => Int(16),
        "GLOB_NOESCAPE" => Int(64),
        "GLOB_BRACE" => Int(1024),
        "GLOB_ONLYDIR" => Int(8192),
        "GLOB_AVAILABLE_FLAGS" => Int(9303),
        "IMG_FLIP_HORIZONTAL" => Int(1),
        "IMG_FLIP_VERTICAL" => Int(2),
        "IMG_FLIP_BOTH" => Int(3),
        "IMAGETYPE_GIF" => Int(1),
        "IMAGETYPE_JPEG" => Int(2),
        "IMAGETYPE_PNG" => Int(3),
        "IMAGETYPE_SWF" => Int(4),
        "IMAGETYPE_PSD" => Int(5),
        "IMAGETYPE_BMP" => Int(6),
        "IMAGETYPE_TIFF_II" => Int(7),
        "IMAGETYPE_TIFF_MM" => Int(8),
        "IMAGETYPE_WEBP" => Int(18),
        "IMAGETYPE_AVIF" => Int(19),
        "IMG_GIF" => Int(1),
        "IMG_JPG" | "IMG_JPEG" => Int(2),
        "IMG_PNG" => Int(4),
        "IMG_WBMP" => Int(8),
        "IMG_XPM" => Int(16),
        "IMG_WEBP" => Int(32),
        "IMG_BMP" => Int(64),
        "SQLITE3_ASSOC" => Int(1),
        "SQLITE3_NUM" => Int(2),
        "SQLITE3_BOTH" => Int(3),
        "SQLITE3_INTEGER" => Int(1),
        "SQLITE3_FLOAT" => Int(2),
        "SQLITE3_TEXT" => Int(3),
        "SQLITE3_BLOB" => Int(4),
        "SQLITE3_NULL" => Int(5),
        "SQLITE3_OPEN_READONLY" => Int(1),
        "SQLITE3_OPEN_READWRITE" => Int(2),
        "SQLITE3_OPEN_CREATE" => Int(4),
        _ => return None,
    })
}

impl<'a> PhpEmitter<'a> {
    pub fn emit_expr(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        if depth > MAX_DEPTH {
            return Err("PHP: expression nesting limit exceeded".into());
        }
        let chained = std::mem::take(&mut self.in_chain);
        let at = match &expr.kind {
            // Nothing in these can throw or record its position.
            ExprKind::Null
            | ExprKind::Bool(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::String(_)
            | ExprKind::Var(_) => return self.emit_expr_at(expr, depth),
            ExprKind::MethodCall { method_at, .. } => *method_at,
            _ => expr.span.start,
        };
        if chained || !chain_has_nullsafe(expr) {
            return self.at_offset(at, |e| e.emit_expr_settled(expr, depth));
        }
        // `$a?->b()->c`: a null `$a` skips the rest of the chain, and its value is null.
        self.short_circuits.push(Vec::new());
        let v = self.at_offset(at, |e| e.emit_expr_settled(expr, depth))?;
        let dst = self.alloc()?;
        self.emit(Instr::Move { dst, src: v })?;
        let done = self.jump()?;
        let skipped = self.here();
        for j in self.short_circuits.pop().unwrap_or_default() {
            self.patch(j, skipped)?;
        }
        self.emit(Instr::LoadNull { dst })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }

    /// Emit the target of a `->`, `[]` or `::` as part of the chain around it.
    fn emit_chain_target(&mut self, target: &Expr, depth: usize) -> R<Reg> {
        self.in_chain = !self.short_circuits.is_empty();
        let v = self.emit_expr(target, depth);
        self.in_chain = false;
        v
    }

    /// `?->`: leave the chain when `obj` is null.
    fn emit_nullsafe_exit(&mut self, obj: Reg) -> R<()> {
        let n = self.null()?;
        let is_null = self.alloc()?;
        self.emit(Instr::Eq { dst: is_null, a: obj, b: n })?;
        let j = self.jump_if_true(is_null)?;
        match self.short_circuits.last_mut() {
            Some(jumps) => jumps.push(j),
            None => return Err("PHP: ?-> outside of an expression".into()),
        }
        Ok(())
    }

    /// Emit `expr`, and give back the properties that its arguments held if it is a call.
    fn emit_expr_settled(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        if !matches!(
            expr.kind,
            ExprKind::Call { .. }
                | ExprKind::MethodCall { .. }
                | ExprKind::StaticCall { .. }
                | ExprKind::New { .. }
                | ExprKind::AnonClass { .. }
        ) {
            return self.emit_expr_at(expr, depth);
        }
        let outer = std::mem::take(&mut self.held);
        let v = self.emit_expr_at(expr, depth)?;
        let held = std::mem::replace(&mut self.held, outer);
        self.emit_settle(&held)?;
        Ok(v)
    }

    fn emit_expr_at(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        match &expr.kind {
            ExprKind::Null => self.null(),
            ExprKind::Bool(b) => self.boolean(*b),
            ExprKind::Int(v) => self.int64(*v),
            ExprKind::Float(v) => self.float(*v),
            ExprKind::String(s) => self.string(s),
            ExprKind::InterpString(parts) => {
                if parts.is_empty() {
                    return self.string("");
                }
                let mut acc: Option<Reg> = None;
                for p in parts {
                    let (seg, is_lit_str, is_int_lit) = match p {
                        StringPart::Literal(s) => (self.string(s)?, true, false),
                        StringPart::Expr(e) => {
                            let is_str = matches!(e.kind, ExprKind::String(_) | ExprKind::InterpString(_));
                            let is_int = matches!(e.kind, ExprKind::Int(_));
                            (self.emit_expr(e, depth + 1)?, is_str, is_int)
                        }
                    };
                    acc = Some(match acc {
                        None => {
                            if is_lit_str {
                                seg
                            } else {
                                let cast_str = self.small_int(2)?;
                                self.helper("cast", &[cast_str, seg])?
                            }
                        }
                        Some(prev) => self.emit_fast_concat(prev, true, seg, is_lit_str, is_int_lit)?,
                    });
                }
                Ok(acc.unwrap())
            }
            ExprKind::MagicConst(mc) => match mc {
                MagicConst::File => {
                    let s = self.file.file.clone();
                    self.string(&s)
                }
                MagicConst::Dir => {
                    let s = self.file.dir.clone();
                    self.string(&s)
                }
                MagicConst::Line => self.int64(self.file.line_of(expr.span.start)),
                MagicConst::Function => {
                    let s = self.fn_name.clone();
                    self.string(&s)
                }
                MagicConst::Class => {
                    let s = self.class_name.clone().unwrap_or_default();
                    self.string(&s)
                }
                MagicConst::Trait => {
                    let s = self.trait_name.clone().unwrap_or_default();
                    self.string(&s)
                }
                MagicConst::Method => {
                    let s = match (&self.class_name, self.fn_name.is_empty()) {
                        (Some(c), false) => format!("{c}::{}", self.fn_name),
                        _ => self.fn_name.clone(),
                    };
                    self.string(&s)
                }
                MagicConst::Namespace => {
                    let s = self.ns.namespace.clone();
                    self.string(&s)
                }
            },
            ExprKind::Var(name) => self.load_var(name, false),
            ExprKind::DynamicVar(inner) => {
                let n = self.emit_expr(inner, depth + 1)?;
                let scope = self.scope_map_reg()?;
                let q = self.boolean(false)?;
                self.helper("sget", &[scope, n, q])
            }
            ExprKind::ConstFetch(name) => {
                let (fqn, fb) = self.ns.resolve_const(name);
                // Compile-time constant folding for immutable global built-in PHP constants
                // (mirrors PHP 8.4 OPcache's `zend_try_ct_eval_const`; skipped when a namespace
                // fallback `fb` exists so namespaced user constants can shadow globals cleanly).
                if fb.is_none() {
                    if let Some(c) = known_builtin_const(&fqn) {
                        return match c {
                            BuiltinConst::Int(v) => self.int64(v),
                            BuiltinConst::Float(v) => self.float(v),
                            BuiltinConst::Str(s) => self.string(s),
                        };
                    }
                }
                let fr = self.string(&fqn)?;
                let fbr = match fb {
                    Some(g) => self.string(&g)?,
                    None => self.null()?,
                };
                self.helper("getConst", &[fr, fbr])
            }
            ExprKind::Array(items) => {
                // Constant PHP array literal hoisting (PHP 8.4 `ZEND_IMMUTABLE` CoW semantics):
                // Pure constant arrays like `['a', 'b', 'c']` or `$routes` are built once and
                // reused with `shared = true` (zero allocations on loop iterations 2..N!).
                if !items.is_empty() && is_pure_const_array(items) {
                    if let Some(slot) = self
                        .sink
                        .alloc_global(format!("__php_ca_{}_{}", self.proto.name, self.here()))
                    {
                        let dst = self.alloc()?;
                        self.emit(Instr::LoadGlobal { dst, idx: slot })?;
                        let j_hit = self.jump_if_true(dst)?;
                        let built = self.emit_array_literal_fresh(items, depth)?;
                        let t = self.boolean(true)?;
                        self.set_prop(built, "shared", t)?;
                        self.emit(Instr::StoreGlobal { idx: slot, src: built })?;
                        self.emit(Instr::Move { dst, src: built })?;
                        let end = self.here();
                        self.patch(j_hit, end)?;
                        return Ok(dst);
                    }
                }
                self.emit_array_literal_fresh(items, depth)
            }
            ExprKind::List(_) => Err("PHP: list() is only valid as an assignment target".into()),

            ExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::Plus => {
                    let v = self.emit_expr(inner, depth + 1)?;
                    self.helper("uplus", &[v])
                }
                UnaryOp::Neg => {
                    if let Some(v) = int_literal(expr) {
                        return self.int64(v);
                    }
                    let v = self.emit_expr(inner, depth + 1)?;
                    self.emit_neg(NumOperand::new(v, inner))
                }
                UnaryOp::Not => {
                    let v = self.emit_cond_bool(inner, depth + 1)?;
                    let dst = self.alloc()?;
                    self.emit(Instr::Not { dst, a: v })?;
                    Ok(dst)
                }
                UnaryOp::BitNot => {
                    let v = self.emit_expr(inner, depth + 1)?;
                    self.helper("bnot", &[v])
                }
                UnaryOp::Suppress => {
                    // An exception ends the suppression too.
                    self.helper("supPush", &[])?;
                    let thrown = self.alloc()?;
                    let push = self.emit(Instr::PushHandler { catch_target: 0, catch_reg: thrown })?;
                    self.handler_depth += 1;
                    let res = self.emit_expr(inner, depth + 1)?;
                    self.emit(Instr::PopHandler)?;
                    self.handler_depth -= 1;
                    self.helper("supPop", &[])?;
                    let done = self.jump()?;
                    self.patch(push, self.here())?;
                    self.helper("supPop", &[])?;
                    self.emit(Instr::Throw { src: thrown })?;
                    self.patch(done, self.here())?;
                    Ok(res)
                }
                UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                    let inner = &*self.emit_target_parts(inner, depth)?;
                    let cur = self.emit_expr(inner, depth + 1)?;
                    let is_inc = matches!(op, UnaryOp::PreInc | UnaryOp::PostInc);
                    let next = self.emit_inc_dec(cur, is_inc)?;
                    self.emit_assign_target_owned(inner, next, depth + 1)?;
                    if matches!(op, UnaryOp::PostInc | UnaryOp::PostDec) {
                        Ok(cur)
                    } else {
                        Ok(next)
                    }
                }
            },
            ExprKind::Cast { kind, expr: inner } => {
                let v = self.emit_expr(inner, depth + 1)?;
                if *kind == CastKind::String {
                    // Fast inline `(string)$x` for `string` (no-op) and `bigint` (`"" + $x`!)
                    let dst = self.alloc()?;
                    let is_s = self.type_of_is(v, TY_STRING, false)?;
                    let j_not_s = self.jump_if_false(is_s)?;
                    self.emit(Instr::Move { dst, src: v })?;
                    let j_done1 = self.jump()?;
                    let chk_bi = self.here();
                    self.patch(j_not_s, chk_bi)?;
                    let is_bi = self.type_of_is(v, TY_BIGINT, false)?;
                    let j_slow = self.jump_if_false(is_bi)?;
                    let emp = self.string("")?;
                    self.emit(Instr::Add { dst, a: emp, b: v })?;
                    let j_done2 = self.jump()?;
                    let slow = self.here();
                    self.patch(j_slow, slow)?;
                    let k = self.small_int(2)?;
                    let sr = self.helper("cast", &[k, v])?;
                    self.emit(Instr::Move { dst, src: sr })?;
                    let end = self.here();
                    self.patch(j_done1, end)?;
                    self.patch(j_done2, end)?;
                    return Ok(dst);
                }
                let code = match kind {
                    CastKind::Int => 0,
                    CastKind::Float => 1,
                    CastKind::String => 2,
                    CastKind::Bool => 3,
                    CastKind::Array => 4,
                    CastKind::Object => 5,
                    CastKind::Unset => 6,
                };
                let k = self.small_int(code)?;
                self.helper("cast", &[k, v])
            }
            ExprKind::Binary { op, left, right } => match op {
                BinOp::LogAnd => {
                    let dst = self.alloc()?;
                    let lb = self.emit_cond_bool(left, depth + 1)?;
                    self.emit(Instr::Move { dst, src: lb })?;
                    let skip = self.jump_if_false(lb)?;
                    let rb = self.emit_cond_bool(right, depth + 1)?;
                    self.emit(Instr::Move { dst, src: rb })?;
                    let end = self.here();
                    self.patch(skip, end)?;
                    Ok(dst)
                }
                BinOp::LogOr => {
                    let dst = self.alloc()?;
                    let lb = self.emit_cond_bool(left, depth + 1)?;
                    self.emit(Instr::Move { dst, src: lb })?;
                    let skip = self.jump_if_true(lb)?;
                    let rb = self.emit_cond_bool(right, depth + 1)?;
                    self.emit(Instr::Move { dst, src: rb })?;
                    let end = self.here();
                    self.patch(skip, end)?;
                    Ok(dst)
                }
                BinOp::LogXor => {
                    let lb = self.emit_cond_bool(left, depth + 1)?;
                    let rb = self.emit_cond_bool(right, depth + 1)?;
                    let dst = self.alloc()?;
                    self.emit(Instr::Ne { dst, a: lb, b: rb })?;
                    Ok(dst)
                }
                BinOp::Coalesce => {
                    let dst = self.alloc()?;
                    let use_rhs = match &left.kind {
                        ExprKind::Index {
                            target,
                            index: Some(idx),
                        } => {
                            if matches!(&target.kind, ExprKind::Var(v) if v == "GLOBALS") {
                                let k = self.emit_expr(idx, depth + 1)?;
                                let q = self.boolean(true)?;
                                let lv = self.helper("gget", &[k, q])?;
                                let n = self.null()?;
                                let ok = self.alloc()?;
                                self.emit(Instr::Ne { dst: ok, a: lv, b: n })?;
                                let j = self.jump_if_false(ok)?;
                                self.emit(Instr::Move { dst, src: lv })?;
                                j
                            } else {
                                let t = self.emit_expr_quiet(target, depth + 1)?;
                                let k = self.emit_expr(idx, depth + 1)?;
                                let lv = if is_static_canonical_key(idx) {
                                    self.emit_fast_arr_coalesce(t, k)?
                                } else {
                                    self.helper("idxCoalesce", &[t, k])?
                                };
                                let is_u = self.type_of_is(lv, TY_UNDEFINED, false)?;
                                let j = self.jump_if_true(is_u)?;
                                self.emit(Instr::Move { dst, src: lv })?;
                                j
                            }
                        }
                        // A quiet read of a property asks `__isset` first.
                        _ => {
                            let lv = self.emit_expr_quiet(left, depth + 1)?;
                            let n = self.null()?;
                            let ok = self.alloc()?;
                            self.emit(Instr::Ne { dst: ok, a: lv, b: n })?;
                            let j = self.jump_if_false(ok)?;
                            self.emit(Instr::Move { dst, src: lv })?;
                            j
                        }
                    };
                    let done = self.jump()?;
                    let rhs_at = self.here();
                    self.patch(use_rhs, rhs_at)?;
                    let rv = self.emit_expr(right, depth + 1)?;
                    self.emit(Instr::Move { dst, src: rv })?;
                    let end = self.here();
                    self.patch(done, end)?;
                    Ok(dst)
                }
                BinOp::StrictEq | BinOp::StrictNotEq => {
                    let lv = self.emit_expr(left, depth + 1)?;
                    let rv = self.emit_expr(right, depth + 1)?;
                    let is_eq = *op == BinOp::StrictEq;
                    if is_known_scalar(left) || is_known_scalar(right) {
                        let dst = self.alloc()?;
                        self.emit(if is_eq {
                            Instr::Eq { dst, a: lv, b: rv }
                        } else {
                            Instr::Ne { dst, a: lv, b: rv }
                        })?;
                        return Ok(dst);
                    }
                    self.emit_fast_strict_eq(lv, rv, is_eq)
                }
                BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                    let lv = self.emit_expr(left, depth + 1)?;
                    let rv = self.emit_expr(right, depth + 1)?;
                    self.emit_num_op(*op, NumOperand::new(lv, left), NumOperand::new(rv, right))
                }
                BinOp::Eq | BinOp::NotEq => {
                    let lv = self.emit_expr(left, depth + 1)?;
                    let rv = self.emit_expr(right, depth + 1)?;
                    self.emit_loose_eq(*op, left, lv, right, rv)
                }
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                    let lv = self.emit_expr(left, depth + 1)?;
                    if let Some(imm) = small_step(*op, right) {
                        return self.emit_add_imm(NumOperand::new(lv, left), imm);
                    }
                    let rv = self.emit_expr(right, depth + 1)?;
                    self.emit_num_op(*op, NumOperand::new(lv, left), NumOperand::new(rv, right))
                }
                BinOp::Mod | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shr => {
                    let lv = self.emit_expr(left, depth + 1)?;
                    let rv = self.emit_expr(right, depth + 1)?;
                    self.emit_int_op(*op, left, lv, right, rv)
                }
                BinOp::Concat => {
                    // Flatten left-nested `a . b . c . ...` chains iteratively to avoid deep
                    // recursion and reuse temp registers on huge generated concatenations!
                    let mut parts: Vec<&Expr> = vec![right];
                    let mut cur: &Expr = left;
                    while let ExprKind::Binary {
                        op: BinOp::Concat,
                        left: l2,
                        right: r2,
                    } = &cur.kind
                    {
                        parts.push(r2);
                        cur = l2;
                    }
                    parts.push(cur);
                    parts.reverse();
                    let acc = self.alloc()?;
                    let first = self.emit_expr(parts[0], depth + 1)?;
                    self.emit(Instr::Move { dst: acc, src: first })?;
                    let mut acc_is_str =
                        matches!(parts[0].kind, ExprKind::String(_) | ExprKind::InterpString(_));
                    for seg_expr in &parts[1..] {
                        let mark = self.mark();
                        let rv = self.emit_expr(seg_expr, depth + 1)?;
                        let r_str = matches!(
                            seg_expr.kind,
                            ExprKind::String(_) | ExprKind::InterpString(_)
                        );
                        let r_int = matches!(seg_expr.kind, ExprKind::Int(_));
                        let next = self.emit_fast_concat(acc, acc_is_str, rv, r_str, r_int)?;
                        self.emit(Instr::Move { dst: acc, src: next })?;
                        acc_is_str = true;
                        self.release(mark);
                    }
                    Ok(acc)
                }
                _ => {
                    let lv = self.emit_expr(left, depth + 1)?;
                    let rv = self.emit_expr(right, depth + 1)?;
                    let h = match op {
                        BinOp::Pow => "pow",
                        BinOp::Shl => "shl",
                        BinOp::Spaceship => "cmp",
                        _ => unreachable!(),
                    };
                    self.helper(h, &[lv, rv])
                }
            },
            ExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let dst = self.alloc()?;
                let (cv, cb) = if then_expr.is_some() {
                    let b = self.emit_cond_bool(cond, depth + 1)?;
                    (b, b)
                } else {
                    let v = self.emit_expr(cond, depth + 1)?;
                    let b = if is_known_bool(cond) { v } else { self.truthy(v)? };
                    (v, b)
                };
                let to_else = self.jump_if_false(cb)?;
                let tv = match then_expr {
                    Some(te) => self.emit_expr(te, depth + 1)?,
                    None => cv,
                };
                self.emit(Instr::Move { dst, src: tv })?;
                let done = self.jump()?;
                let else_at = self.here();
                self.patch(to_else, else_at)?;
                let ev = self.emit_expr(else_expr, depth + 1)?;
                self.emit(Instr::Move { dst, src: ev })?;
                let end = self.here();
                self.patch(done, end)?;
                Ok(dst)
            }
            ExprKind::Assign { op, target, value } => match op {
                AssignOp::Assign if list_has_refs(target) => {
                    let r = self.emit_lvalue_ref(value, depth + 1)?;
                    self.emit_list_refs(target, r, depth + 1)?;
                    self.helper("deref", &[r])
                }
                AssignOp::Assign => {
                    let mut parts = Vec::new();
                    target_parts(target, &mut parts);
                    let target = if parts.is_empty() || (is_pure(value) && parts.iter().all(|p| is_pure(p))) {
                        Cow::Borrowed(&**target)
                    } else {
                        self.emit_target_parts(target, depth)?
                    };
                    let target = &*target;
                    let v = self.emit_expr(value, depth + 1)?;
                    if is_fresh_owned(value) {
                        self.emit_assign_target_owned(target, v, depth + 1)
                    } else {
                        self.emit_assign_target(target, v, depth + 1)
                    }
                }
                AssignOp::AssignRef => {
                    let target = &*self.emit_target_parts(target, depth)?;
                    let r = self.emit_lvalue_ref(value, depth + 1)?;
                    self.emit_assign_ref_target(target, r, depth + 1)?;
                    self.helper("deref", &[r])
                }
                AssignOp::Coalesce => {
                    let target = &*self.emit_target_parts(target, depth)?;
                    let dst = self.alloc()?;
                    match &target.kind {
                        ExprKind::Var(name) => {
                            let cur = self.load_var(name, true)?;
                            let n = self.null()?;
                            let ok = self.alloc()?;
                            self.emit(Instr::Ne { dst: ok, a: cur, b: n })?;
                            let do_assign = self.jump_if_false(ok)?;
                            self.emit(Instr::Move { dst, src: cur })?;
                            let done = self.jump()?;
                            let a_at = self.here();
                            self.patch(do_assign, a_at)?;
                            let v = self.emit_expr(value, depth + 1)?;
                            let stored = if is_fresh_owned(value) {
                                self.store_var_owned(name, v)?
                            } else {
                                self.store_var(name, v)?
                            };
                            self.emit(Instr::Move { dst, src: stored })?;
                            let end = self.here();
                            self.patch(done, end)?;
                            Ok(dst)
                        }
                        ExprKind::Index {
                            target: base,
                            index: Some(idx),
                        } if matches!(&base.kind, ExprKind::Var(v) if v == "GLOBALS") => {
                            let k = self.emit_expr(idx, depth + 1)?;
                            let q = self.boolean(true)?;
                            let cur = self.helper("gget", &[k, q])?;
                            let n = self.null()?;
                            let ok = self.alloc()?;
                            self.emit(Instr::Ne { dst: ok, a: cur, b: n })?;
                            let do_assign = self.jump_if_false(ok)?;
                            self.emit(Instr::Move { dst, src: cur })?;
                            let done = self.jump()?;
                            let a_at = self.here();
                            self.patch(do_assign, a_at)?;
                            let v = self.emit_expr(value, depth + 1)?;
                            let stored = self.helper(
                                if is_fresh_owned(value) { "gsetOwned" } else { "gset" },
                                &[k, v],
                            )?;
                            self.emit(Instr::Move { dst, src: stored })?;
                            let end = self.here();
                            self.patch(done, end)?;
                            Ok(dst)
                        }
                        ExprKind::Index {
                            target: base,
                            index: Some(idx),
                        } if matches!(&base.kind, ExprKind::Var(v) if v != "GLOBALS") => {
                            let vname = match &base.kind {
                                ExprKind::Var(v) => v.as_str(),
                                _ => unreachable!(),
                            };
                            let t = self.load_var(vname, true)?;
                            let k = self.emit_expr(idx, depth + 1)?;
                            let is_set = self.helper("idxIsset", &[t, k])?;
                            let do_assign1 = self.jump_if_false(is_set)?;
                            let q = self.boolean(true)?;
                            let cur = self.helper("idxGet", &[t, k, q])?;
                            let n = self.null()?;
                            let ok = self.alloc()?;
                            self.emit(Instr::Ne { dst: ok, a: cur, b: n })?;
                            let do_assign2 = self.jump_if_false(ok)?;
                            self.emit(Instr::Move { dst, src: cur })?;
                            let done = self.jump()?;
                            let a_at = self.here();
                            self.patch(do_assign1, a_at)?;
                            self.patch(do_assign2, a_at)?;
                            let v = self.emit_expr(value, depth + 1)?;
                            let t2 = self.load_var(vname, true)?;
                            let updated = self.helper("idxSet", &[t2, k, v])?;
                            self.store_var_owned(vname, updated)?;
                            self.emit(Instr::Move { dst, src: v })?;
                            let end = self.here();
                            self.patch(done, end)?;
                            Ok(dst)
                        }
                        _ => {
                            let cur = self.emit_expr_quiet(target, depth + 1)?;
                            let n = self.null()?;
                            let ok = self.alloc()?;
                            self.emit(Instr::Ne { dst: ok, a: cur, b: n })?;
                            let do_assign = self.jump_if_false(ok)?;
                            self.emit(Instr::Move { dst, src: cur })?;
                            let done = self.jump()?;
                            let a_at = self.here();
                            self.patch(do_assign, a_at)?;
                            let v = self.emit_expr(value, depth + 1)?;
                            let stored = if is_fresh_owned(value) {
                                self.emit_assign_target_owned(target, v, depth + 1)?
                            } else {
                                self.emit_assign_target(target, v, depth + 1)?
                            };
                            self.emit(Instr::Move { dst, src: stored })?;
                            let end = self.here();
                            self.patch(done, end)?;
                            Ok(dst)
                        }
                    }
                }
                // A compound assignment reads its target after the right side is evaluated.
                AssignOp::Add | AssignOp::Sub | AssignOp::Mul | AssignOp::Div => {
                    let target = &*self.emit_target_parts(target, depth)?;
                    let bop = match op {
                        AssignOp::Add => BinOp::Add,
                        AssignOp::Sub => BinOp::Sub,
                        AssignOp::Mul => BinOp::Mul,
                        _ => BinOp::Div,
                    };
                    let next = if let Some(imm) = small_step(bop, value) {
                        let cur = self.emit_expr(target, depth + 1)?;
                        self.emit_add_imm(NumOperand::any(cur), imm)?
                    } else {
                        let rhs = self.emit_expr(value, depth + 1)?;
                        let cur = self.emit_expr(target, depth + 1)?;
                        self.emit_num_op(bop, NumOperand::any(cur), NumOperand::new(rhs, value))?
                    };
                    // `R.add`/`R.sub`/`R.mul` always produce a scalar or fresh array union -> owned!
                    self.emit_assign_target_owned(target, next, depth + 1)
                }
                AssignOp::Concat => {
                    let target = &*self.emit_target_parts(target, depth)?;
                    let rhs = self.emit_expr(value, depth + 1)?;
                    let cur = self.emit_expr(target, depth + 1)?;
                    let r_str = matches!(value.kind, ExprKind::String(_) | ExprKind::InterpString(_));
                    let r_int = matches!(value.kind, ExprKind::Int(_));
                    let next = self.emit_fast_concat(cur, false, rhs, r_str, r_int)?;
                    self.emit_assign_target_owned(target, next, depth + 1)
                }
                _ => {
                    let target = &*self.emit_target_parts(target, depth)?;
                    let rhs = self.emit_expr(value, depth + 1)?;
                    let cur = self.emit_expr(target, depth + 1)?;
                    let bop = match op {
                        AssignOp::Mod => BinOp::Mod,
                        AssignOp::BitAnd => BinOp::BitAnd,
                        AssignOp::BitOr => BinOp::BitOr,
                        AssignOp::BitXor => BinOp::BitXor,
                        AssignOp::Shr => BinOp::Shr,
                        AssignOp::Pow => BinOp::Pow,
                        AssignOp::Shl => BinOp::Shl,
                        _ => unreachable!(),
                    };
                    let next = match bop {
                        BinOp::Pow => self.helper("pow", &[cur, rhs])?,
                        BinOp::Shl => self.helper("shl", &[cur, rhs])?,
                        _ => self.emit_int_op(bop, target, cur, value, rhs)?,
                    };
                    self.emit_assign_target_owned(target, next, depth + 1)
                }
            },
            ExprKind::Index { target, index } => {
                let Some(idx_expr) = index else {
                    return Err("PHP: cannot use [] for reading".into());
                };
                if matches!(&target.kind, ExprKind::Var(v) if v == "GLOBALS") {
                    let k = self.emit_expr(idx_expr, depth + 1)?;
                    let q = self.boolean(false)?;
                    return self.helper("gget", &[k, q]);
                }
                let t = self.emit_chain_target(target, depth + 1)?;
                let k = self.emit_expr(idx_expr, depth + 1)?;
                if is_static_canonical_key(idx_expr) {
                    return self.emit_fast_arr_get(t, k, false);
                }
                let q = self.boolean(false)?;
                self.helper("idxGet", &[t, k, q])
            }
            ExprKind::Prop {
                target,
                prop,
                nullsafe,
            } => {
                if let (true, false, PropName::Ident(name)) = (is_this(target), *nullsafe, prop) {
                    return self.emit_prop_get(None, name, PropRead::Plain);
                }
                let obj = self.emit_chain_target(target, depth + 1)?;
                if *nullsafe {
                    self.emit_nullsafe_exit(obj)?;
                }
                if let PropName::Ident(name) = prop {
                    return self.emit_prop_get(Some(obj), name, PropRead::Plain);
                }
                let pn = self.emit_prop_name(prop, depth + 1)?;
                let ns = self.boolean(*nullsafe)?;
                let sc = self.scope_cls_reg()?;
                let q = self.boolean(false)?;
                self.helper("propGet", &[obj, pn, ns, sc, q])
            }
            ExprKind::StaticProp { class, prop } => {
                let cr = self.emit_chain_class(class, depth + 1)?;
                let pn = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("staticGet", &[cr, pn, sc, REG_CALLED])
            }
            ExprKind::ClassConst { class, name } => {
                let cr = self.emit_chain_class(class, depth + 1)?;
                let nr = self.emit_prop_name(name, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("staticConst", &[cr, nr, sc, REG_CALLED])
            }
            ExprKind::Call { callee, args } => {
                // Scope-aware special builtins: `compact`, `extract`, `get_defined_vars`
                if let Callee::Name(n) = callee {
                    if n.parts.len() == 1 {
                        let lo = n.parts[0].to_ascii_lowercase();
                        if lo == "compact" {
                            if let CallArgs::Normal(list) = args {
                                let scope = self.scope_map_reg()?;
                                let mut nregs = Vec::new();
                                for a in list {
                                    nregs.push(self.emit_expr(&a.value, depth + 1)?);
                                }
                                let arr = self.js_array(&nregs)?;
                                return self.helper("compact", &[scope, arr]);
                            }
                        } else if lo == "extract" {
                            if let CallArgs::Normal(list) = args {
                                if let Some(first) = list.first() {
                                    let mut regs = vec![self.scope_map_reg()?];
                                    regs.push(match &first.value.kind {
                                        ExprKind::Var(v) if list.len() > 1 && v != "this" => {
                                            self.load_var_ref(v)?
                                        }
                                        _ => self.emit_expr(&first.value, depth + 1)?,
                                    });
                                    for a in &list[1..] {
                                        regs.push(self.emit_expr(&a.value, depth + 1)?);
                                    }
                                    return self.helper("extract", &regs);
                                }
                            }
                        } else if lo == "get_defined_vars" {
                            let scope = self.scope_map_reg()?;
                            return self.helper("getDefinedVars", &[scope]);
                        } else if lo == "func_get_args" {
                            return self.helper("funcGetArgs", &[REG_ARGS]);
                        } else if lo == "func_num_args" {
                            return self.helper("funcNumArgs", &[REG_ARGS]);
                        } else if lo == "func_get_arg" {
                            if let CallArgs::Normal(list) = args {
                                if let Some(first) = list.first() {
                                    let idx = self.emit_expr(&first.value, depth + 1)?;
                                    return self.helper("funcGetArg", &[REG_ARGS, idx]);
                                }
                            }
                        } else if lo == "get_called_class" {
                            return self.helper("calledClassName", &[REG_CALLED]);
                        }
                    }
                    // Direct bytecode intrinsics for hot global builtins (only when statically guaranteed global!).
                    if let CallArgs::Normal(list) = args {
                        if (1..=2).contains(&list.len()) && list.iter().all(|a| !a.unpack && a.name.is_none()) {
                            let (fqn, fb) = self.ns.resolve_function(n);
                            if fb.is_none() && fqn.eq_ignore_ascii_case("trim") {
                                // PHP's trim opcode reads a plain variable when the opcode
                                // executes, after evaluating the character mask.
                                if list.len() == 2 && matches!(list[0].value.kind, ExprKind::Var(_)) {
                                    let chars = self.emit_expr(&list[1].value, depth + 1)?;
                                    let s = self.emit_expr(&list[0].value, depth + 1)?;
                                    return self.helper("trim", &[s, chars]);
                                }
                                let s = self.emit_expr(&list[0].value, depth + 1)?;
                                if list.len() == 1 {
                                    return self.helper("trim", &[s]);
                                }
                                let chars = self.emit_expr(&list[1].value, depth + 1)?;
                                return self.helper("trim", &[s, chars]);
                            }
                        }
                        if list.len() == 1 && !list[0].unpack && list[0].name.is_none() {
                            let (fqn, fb) = self.ns.resolve_function(n);
                            if fb.is_none() && !fqn.contains('\\') {
                                match fqn.to_ascii_lowercase().as_str() {
                                    "is_int" | "is_integer" | "is_long" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.type_of_is(v, TY_BIGINT, false);
                                    }
                                    "is_string" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.type_of_is(v, TY_STRING, false);
                                    }
                                    "is_bool" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.type_of_is(v, TY_BOOL, false);
                                    }
                                    "is_float" | "is_double" | "is_real" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.type_of_is(v, TY_NUMBER, false);
                                    }
                                    "is_null" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        let nr = self.null()?;
                                        let dst = self.alloc()?;
                                        self.emit(Instr::Eq { dst, a: v, b: nr })?;
                                        return Ok(dst);
                                    }
                                    "is_array" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.helper("isArr", &[v]);
                                    }
                                    "strlen" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.emit_strlen(v);
                                    }
                                    "count" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.emit_count(v, "count");
                                    }
                                    "sizeof" => {
                                        let v = self.emit_expr(&list[0].value, depth + 1)?;
                                        return self.emit_count(v, "sizeof");
                                    }
                                    _ => {}
                                }
                            }
                        }
                        // Direct Rust VM native intrinsics for hot multi-arg global builtins
                        // (zero JS wrapper frame on hit; falls back to `R.callName*` on `undefined`!).
                        if RUST_NATIVES
                            && !list.is_empty()
                            && list.len() <= 8
                            && list.iter().all(|a| !a.unpack && a.name.is_none())
                        {
                            let (fqn, fb) = self.ns.resolve_function(n);
                            if fb.is_none() && !fqn.contains('\\') {
                                let lo = fqn.to_ascii_lowercase();
                                let native_spec: Option<(&str, u32, usize, usize)> = match lo.as_str() {
                                    "unpack" => Some(("__nUnpack", 0, 2, 3)),
                                    "json_encode" => Some(("__nJsonEnc", 0, 1, 2)),
                                    "json_decode" => Some(("__nJsonDec", 0, 1, 4)),
                                    "str_replace" => Some(("__nStrRep", 8, 3, 4)),
                                    "preg_match" => Some(("__nPregMatch", 4, 2, 5)),
                                    "openssl_encrypt" => Some(("__nOsslEnc", 32, 3, 8)),
                                    "openssl_decrypt" => Some(("__nOsslDec", 0, 3, 7)),
                                    _ => None,
                                };
                                if let Some((hname, ref_mask, min_a, max_a)) = native_spec {
                                    if list.len() >= min_a && list.len() <= max_a {
                                        let mode = ArgMode::Builtin { ref_mask, calls_back: false };
                                        let mut aregs = Vec::with_capacity(list.len());
                                        for i in 0..list.len() {
                                            aregs.push(self.emit_one_call_arg(list, i, &mode, depth + 1)?);
                                        }
                                        let dst = self.helper(hname, &aregs)?;
                                        let is_u = self.type_of_is(dst, TY_UNDEFINED, false)?;
                                        let j_ok = self.jump_if_false(is_u)?;
                                        // Slow path: reuse already-evaluated `aregs` (no double eval!).
                                        let sc = self.scope_cls_reg()?;
                                        let st = self.boolean(self.file.strict_types)?;
                                        let fr = self.string(&lo)?;
                                        let fbr = self.null()?;
                                        let slow = match aregs.len() {
                                            1 => self.helper("callName1", &[fr, fbr, aregs[0], sc, st])?,
                                            2 => self.helper("callName2", &[fr, fbr, aregs[0], aregs[1], sc, st])?,
                                            3 => self.helper("callName3", &[fr, fbr, aregs[0], aregs[1], aregs[2], sc, st])?,
                                            _ => {
                                                let pos = self.js_array(&aregs)?;
                                                let named = self.null()?;
                                                self.helper("callName", &[fr, fbr, pos, named, sc, st])?
                                            }
                                        };
                                        self.emit(Instr::Move { dst, src: slow })?;
                                        let end = self.here();
                                        self.patch(j_ok, end)?;
                                        return Ok(dst);
                                    }
                                }
                            }
                        }
                    }
                }
                let sc = self.scope_cls_reg()?;
                let st = self.boolean(self.file.strict_types)?;
                match args {
                    CallArgs::FirstClassCallable => {
                        let target = match callee {
                            Callee::Name(n) => {
                                let (fqn, _) = self.ns.resolve_function(n);
                                self.string(&fqn)?
                            }
                            Callee::Expr(e) => self.emit_expr(e, depth + 1)?,
                        };
                        let none = self.null()?;
                        let is_st = self.boolean(false)?;
                        self.helper("firstClass", &[target, none, is_st, REG_CALLED, sc])
                    }
                    CallArgs::Normal(list) => {
                        let ref_mask = match callee {
                            Callee::Name(n) if n.parts.len() == 1 => known_ref_arg_mask(&n.parts[0]),
                            _ => 0,
                        };
                        let is_builtin = ref_mask != 0
                            || matches!(
                                callee,
                                Callee::Name(n) if n.parts.len() == 1 && is_known_by_val_builtin(&n.parts[0])
                            );
                        let simple_pos = list.len() <= 3
                            && list.iter().all(|a| !a.unpack && a.name.is_none());
                        match callee {
                            Callee::Name(n) => {
                                let (fqn, fb) = self.ns.resolve_function(n);
                                let shown = fqn.trim_start_matches('\\');
                                let lo_fqn = shown.to_ascii_lowercase();
                                let fr = self.string(&lo_fqn)?;
                                let fbr = match fb {
                                    Some(g) => {
                                        let lo_g = g.trim_start_matches('\\').to_ascii_lowercase();
                                        self.string(&lo_g)?
                                    }
                                    None => self.null()?,
                                };
                                let short = lo_fqn.rsplit('\\').next().unwrap_or_default().to_owned();
                                let mode = if is_builtin {
                                    ArgMode::Builtin { ref_mask, calls_back: calls_back(&short) }
                                } else {
                                    ArgMode::Call(CalleeRef { kind: BY_NAME, name: Some(short), a: fr, b: fbr })
                                };
                                if !simple_pos {
                                    let (pos_arr, named_obj) = self.emit_call_args_pair(list, &mode, depth + 1)?;
                                    let fr = self.string(shown)?;
                                    return self.helper("callName", &[fr, fbr, pos_arr, named_obj, sc, st]);
                                }
                                let mut regs = vec![fr, fbr];
                                for i in 0..list.len() {
                                    regs.push(self.emit_one_call_arg(list, i, &mode, depth + 1)?);
                                }
                                regs.extend([sc, st]);
                                if lo_fqn != shown {
                                    regs.push(self.string(shown)?);
                                }
                                self.helper(["callName0", "callName1", "callName2", "callName3"][list.len()], &regs)
                            }
                            Callee::Expr(e) => {
                                let cv = self.emit_expr(e, depth + 1)?;
                                let b = self.null()?;
                                let mode = ArgMode::Call(CalleeRef { kind: BY_VALUE, name: None, a: cv, b });
                                let (pos_arr, named_obj) = self.emit_call_args_pair(list, &mode, depth + 1)?;
                                self.helper("call", &[cv, pos_arr, named_obj, sc, st])
                            }
                        }
                    }
                }
            }
            ExprKind::MethodCall {
                target,
                method,
                nullsafe,
                args,
                ..
            } => {
                let obj = self.emit_chain_target(target, depth + 1)?;
                if *nullsafe {
                    self.emit_nullsafe_exit(obj)?;
                }
                let sc = self.scope_cls_reg()?;
                match args {
                    CallArgs::FirstClassCallable => {
                        let mn = self.emit_prop_name(method, depth + 1)?;
                        let is_st = self.boolean(false)?;
                        self.helper("firstClass", &[obj, mn, is_st, REG_CALLED, sc])
                    }
                    CallArgs::Normal(list) => {
                        let st = self.boolean(self.file.strict_types)?;
                        if let PropName::Ident(mname) = method {
                            let simple_pos = list.len() <= 2
                                && list.iter().all(|a| !a.unpack && a.name.is_none());
                            let lo = mname.to_ascii_lowercase();
                            let lo_r = self.string(&lo)?;
                            let mode = ArgMode::Call(CalleeRef {
                                kind: BY_METHOD,
                                name: Some(lo.clone()),
                                a: obj,
                                b: lo_r,
                            });
                            if simple_pos {
                                // The name as written, for __call and error messages.
                                let shown = if lo == *mname { None } else { Some(mname) };
                                let can_inline_call = self.class_name.is_none()
                                    || !self.class_private_methods.contains(&lo);
                                match list.len() {
                                    0 if can_inline_call => {
                                        // Inline monomorphic call-site fast path for 0-arg public direct methods (`m.f0`)
                                        let dst = self.alloc()?;
                                        let j_s0 = self.jump_if_false(obj)?;
                                        let is_obj = self.type_of_is(obj, TY_OBJECT, false)?;
                                        let j_s1 = self.jump_if_false(is_obj)?;
                                        let cls = self.prop(obj, "cls")?;
                                        let j_s2 = self.jump_if_false(cls)?;
                                        let mobj = self.prop(cls, "mObj")?;
                                        let j_s3 = self.jump_if_false(mobj)?;
                                        let m = self.prop(mobj, &lo)?;
                                        let j_s4 = self.jump_if_false(m)?;
                                        let f0 = self.prop(m, "f0")?;
                                        let j_s5 = self.jump_if_false(f0)?;
                                        let base = self.block(3)?;
                                        self.emit(Instr::LoadNull { dst: base })?;
                                        self.emit(Instr::Move { dst: base + 1, src: obj })?;
                                        self.emit(Instr::Move { dst: base + 2, src: cls })?;
                                        self.emit(Instr::CallWithThis {
                                            dst,
                                            callee: f0,
                                            this_v: m,
                                            arg_base: base,
                                            argc: 3,
                                            name: crate::bytecode::NO_NAME,
                                        })?;
                                        let j_done = self.jump()?;
                                        let slow = self.here();
                                        for j in [j_s0, j_s1, j_s2, j_s3, j_s4, j_s5] {
                                            self.patch(j, slow)?;
                                        }
                                        let sr = self.emit_method_helper("mCall0", &[obj, lo_r, sc, st], shown)?;
                                        self.emit(Instr::Move { dst, src: sr })?;
                                        let end = self.here();
                                        self.patch(j_done, end)?;
                                        Ok(dst)
                                    }
                                    0 => self.emit_method_helper("mCall0", &[obj, lo_r, sc, st], shown),
                                    1 if can_inline_call => {
                                        // Inline monomorphic call-site fast path for 1-arg `int -> int` public direct methods (`m.fi1`)
                                        let a0_is_ref_var = matches!(
                                            &list[0].value.kind,
                                            ExprKind::Var(v) if v != "this" && matches!(self.vars.get(v), Some(super::emitter::VarSlot::Ref(_)))
                                        );
                                        let a0_raw = self.emit_one_call_arg(list, 0, &mode, depth + 1)?;
                                        let dst = self.alloc()?;
                                        let j_s0 = self.jump_if_false(obj)?;
                                        let is_obj = self.type_of_is(obj, TY_OBJECT, false)?;
                                        let j_s1 = self.jump_if_false(is_obj)?;
                                        let cls = self.prop(obj, "cls")?;
                                        let j_s2 = self.jump_if_false(cls)?;
                                        let mobj = self.prop(cls, "mObj")?;
                                        let j_s3 = self.jump_if_false(mobj)?;
                                        let m = self.prop(mobj, &lo)?;
                                        let j_s4 = self.jump_if_false(m)?;
                                        let fi1 = self.prop(m, "fi1")?;
                                        let j_s5 = self.jump_if_false(fi1)?;
                                        let a0_val = if a0_is_ref_var {
                                            self.prop(a0_raw, "v")?
                                        } else {
                                            a0_raw
                                        };
                                        let is_bi = self.type_of_is(a0_val, TY_BIGINT, false)?;
                                        let j_s6 = self.jump_if_false(is_bi)?;
                                        let base = self.block(3)?;
                                        self.emit(Instr::Move { dst: base, src: a0_val })?;
                                        self.emit(Instr::Move { dst: base + 1, src: obj })?;
                                        self.emit(Instr::Move { dst: base + 2, src: cls })?;
                                        self.emit(Instr::CallWithThis {
                                            dst,
                                            callee: fi1,
                                            this_v: m,
                                            arg_base: base,
                                            argc: 3,
                                            name: crate::bytecode::NO_NAME,
                                        })?;
                                        let ret_bi = self.type_of_is(dst, TY_BIGINT, false)?;
                                        let j_ok = self.jump_if_true(ret_bi)?;
                                        let checked = self.helper("checkRet", &[dst, m, cls])?;
                                        self.emit(Instr::Move { dst, src: checked })?;
                                        let j_done = self.jump()?;
                                        let slow = self.here();
                                        for j in [j_s0, j_s1, j_s2, j_s3, j_s4, j_s5, j_s6] {
                                            self.patch(j, slow)?;
                                        }
                                        let sr = self.emit_method_helper("mCall1", &[obj, lo_r, a0_raw, sc, st], shown)?;
                                        self.emit(Instr::Move { dst, src: sr })?;
                                        let end = self.here();
                                        self.patch(j_ok, end)?;
                                        self.patch(j_done, end)?;
                                        Ok(dst)
                                    }
                                    1 => {
                                        let a0 = self.emit_one_call_arg(list, 0, &mode, depth + 1)?;
                                        self.emit_method_helper("mCall1", &[obj, lo_r, a0, sc, st], shown)
                                    }
                                    2 => {
                                        let a0 = self.emit_one_call_arg(list, 0, &mode, depth + 1)?;
                                        let a1 = self.emit_one_call_arg(list, 1, &mode, depth + 1)?;
                                        self.emit_method_helper("mCall2", &[obj, lo_r, a0, a1, sc, st], shown)
                                    }
                                    _ => unreachable!(),
                                }
                            } else {
                                let mn = self.string(mname)?;
                                let ns = self.boolean(false)?;
                                let (pos_arr, named_obj) = self.emit_call_args_pair(list, &mode, depth + 1)?;
                                self.helper("methodCall", &[obj, mn, ns, pos_arr, named_obj, sc, st])
                            }
                        } else {
                            let mn = self.emit_prop_name(method, depth + 1)?;
                            let ns = self.boolean(false)?;
                            let mode = ArgMode::Call(CalleeRef { kind: BY_METHOD, name: None, a: obj, b: mn });
                            let (pos_arr, named_obj) = self.emit_call_args_pair(list, &mode, depth + 1)?;
                            self.helper("methodCall", &[obj, mn, ns, pos_arr, named_obj, sc, st])
                        }
                    }
                }
            }
            ExprKind::StaticCall {
                class,
                method,
                args,
            } => {
                let cr = self.emit_chain_class(class, depth + 1)?;
                let mn = self.emit_prop_name(method, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                match args {
                    CallArgs::FirstClassCallable => {
                        let is_st = self.boolean(true)?;
                        self.helper("firstClass", &[cr, mn, is_st, REG_CALLED, sc])
                    }
                    CallArgs::Normal(list) => {
                        let name = match method {
                            PropName::Ident(n) => Some(n.to_ascii_lowercase()),
                            PropName::Expr(_) => None,
                        };
                        let mode = ArgMode::Call(CalleeRef { kind: BY_STATIC, name, a: cr, b: mn });
                        let (pos_arr, named_obj) = self.emit_call_args_pair(list, &mode, depth + 1)?;
                        let st = self.boolean(self.file.strict_types)?;
                        self.helper(
                            "staticCall",
                            &[cr, mn, pos_arr, named_obj, REG_THIS, sc, REG_CALLED, st],
                        )
                    }
                }
            }
            ExprKind::New { class, args } => {
                let cr = self.emit_class_ref(class, depth + 1)?;
                self.emit_new(cr, args, depth)
            }
            ExprKind::AnonClass {
                is_readonly,
                extends,
                implements,
                args,
                members,
            } => {
                let base = match extends.as_ref().or(implements.first()) {
                    Some(n) => self.ns.resolve_class(n),
                    None => "class".to_owned(),
                };
                let cname = format!(
                    "{base}@anonymous\0{}:{}${:x}",
                    self.file.file,
                    self.file.line_of(expr.span.start),
                    self.file.stamp.wrapping_add(expr.span.start)
                );
                // The expression declares its class the first time it runs.
                let known = self.string(&cname)?;
                let known = self.helper("anonClass", &[known])?;
                let cls_meta = self.alloc()?;
                self.emit(Instr::Move { dst: cls_meta, src: known })?;
                let declared = self.jump_if_true(cls_meta)?;
                let spec = self.emit_class_spec(
                    "class",
                    &cname,
                    false,
                    false,
                    *is_readonly,
                    None,
                    extends.as_ref(),
                    &[],
                    implements,
                    &[],
                    members,
                    &[],
                    depth + 1,
                )?;
                let made = self.helper("defClass", &[spec])?;
                self.emit(Instr::Move { dst: cls_meta, src: made })?;
                let end = self.here();
                self.patch(declared, end)?;
                self.emit_new(cls_meta, args, depth)
            }
            ExprKind::Clone(inner) => {
                let v = self.emit_expr(inner, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("cloneObj", &[v, sc])
            }
            ExprKind::InstanceOf { expr: inner, class } => {
                let v = self.emit_expr(inner, depth + 1)?;
                let cr = self.emit_class_ref(class, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("instanceOf", &[v, cr, sc, REG_CALLED])
            }
            ExprKind::Closure {
                is_static,
                by_ref,
                params,
                uses,
                return_type,
                body,
                ..
            } => {
                let name = self.closure_name(expr.span.start);
                let sig = FnSig::closure(*by_ref, return_type.as_ref(), expr.span.start);
                let (fid, is_gen, has_func_args, is_direct) = self.compile_php_function(
                    "{closure}",
                    params,
                    uses,
                    body,
                    self.class_name.clone(),
                    self.trait_name.clone(),
                    name.clone(),
                    &[],
                    sig,
                )?;
                let code = self.alloc()?;
                self.emit(Instr::MakeFunc {
                    dst: code,
                    func_id: fid,
                })?;
                let meta = self.new_js_obj()?;
                let pm = self.emit_params_meta(params)?;
                self.set_prop(meta, "params", pm)?;
                let br = self.boolean(*by_ref)?;
                self.set_prop(meta, "byRef", br)?;
                let ist = self.boolean(*is_static)?;
                self.set_prop(meta, "isStatic", ist)?;
                let ig = self.boolean(is_gen)?;
                self.set_prop(meta, "isGen", ig)?;
                if has_func_args {
                    let hfa = self.boolean(true)?;
                    self.set_prop(meta, "hasFuncArgs", hfa)?;
                }
                if is_direct {
                    let dr = self.boolean(true)?;
                    self.set_prop(meta, "direct", dr)?;
                }
                let st = self.boolean(self.file.strict_types)?;
                self.set_prop(meta, "strict", st)?;
                if let Some(rt) = return_type {
                    let ts = self.ns.format_type(rt);
                    let tr = self.string(&ts)?;
                    self.set_prop(meta, "retType", tr)?;
                }
                let mut cap_regs = Vec::with_capacity(uses.len());
                for u in uses {
                    if u.by_ref {
                        cap_regs.push(self.load_var_ref(&u.name)?);
                    } else {
                        let v = self.load_var(&u.name, false)?;
                        cap_regs.push(self.helper("share", &[v])?);
                    }
                }
                self.emit_make_closure(code, meta, &cap_regs, &name)
            }
            ExprKind::ArrowFn {
                is_static,
                by_ref,
                params,
                return_type,
                body,
                ..
            } => {
                let caps = arrow_captures(params, body);
                let uses: Vec<ClosureUse> = caps
                    .iter()
                    .map(|n| ClosureUse {
                        name: n.clone(),
                        by_ref: false,
                        span: expr.span,
                    })
                    .collect();
                let ret_stmt = Stmt {
                    kind: StmtKind::Return(Some((**body).clone())),
                    span: body.span,
                };
                let name = self.closure_name(expr.span.start);
                let sig = FnSig::closure(*by_ref, return_type.as_ref(), expr.span.start);
                let (fid, is_gen, has_func_args, is_direct) = self.compile_php_function(
                    "{closure}",
                    params,
                    &uses,
                    &[ret_stmt],
                    self.class_name.clone(),
                    self.trait_name.clone(),
                    name.clone(),
                    &[],
                    sig,
                )?;
                let code = self.alloc()?;
                self.emit(Instr::MakeFunc {
                    dst: code,
                    func_id: fid,
                })?;
                let meta = self.new_js_obj()?;
                let pm = self.emit_params_meta(params)?;
                self.set_prop(meta, "params", pm)?;
                let br = self.boolean(*by_ref)?;
                self.set_prop(meta, "byRef", br)?;
                let ist = self.boolean(*is_static)?;
                self.set_prop(meta, "isStatic", ist)?;
                let ig = self.boolean(is_gen)?;
                self.set_prop(meta, "isGen", ig)?;
                if has_func_args {
                    let hfa = self.boolean(true)?;
                    self.set_prop(meta, "hasFuncArgs", hfa)?;
                }
                if is_direct {
                    let dr = self.boolean(true)?;
                    self.set_prop(meta, "direct", dr)?;
                }
                let st = self.boolean(self.file.strict_types)?;
                self.set_prop(meta, "strict", st)?;
                if let Some(rt) = return_type {
                    let ts = self.ns.format_type(rt);
                    let tr = self.string(&ts)?;
                    self.set_prop(meta, "retType", tr)?;
                }
                let mut cap_regs = Vec::with_capacity(caps.len());
                for c in &caps {
                    let v = self.load_var(c, true)?;
                    cap_regs.push(self.helper("share", &[v])?);
                }
                self.emit_make_closure(code, meta, &cap_regs, &name)
            }
            ExprKind::Match { cond, arms } => {
                let subj = self.emit_expr(cond, depth + 1)?;
                let dst = self.alloc()?;
                let mut done_jumps = Vec::new();
                let mut default_arm: Option<&Expr> = None;
                for arm in arms {
                    let Some(conds) = &arm.conds else {
                        default_arm = Some(&arm.body);
                        continue;
                    };
                    let mut hit_jumps = Vec::new();
                    for ce in conds {
                        let cv = self.emit_expr(ce, depth + 1)?;
                        let eq = self.helper("seq", &[subj, cv])?;
                        hit_jumps.push(self.jump_if_true(eq)?);
                    }
                    let miss = self.jump()?;
                    let body_at = self.here();
                    for hj in hit_jumps {
                        self.patch(hj, body_at)?;
                    }
                    let bv = self.emit_expr(&arm.body, depth + 1)?;
                    self.emit(Instr::Move { dst, src: bv })?;
                    done_jumps.push(self.jump()?);
                    let after = self.here();
                    self.patch(miss, after)?;
                }
                if let Some(def) = default_arm {
                    let bv = self.emit_expr(def, depth + 1)?;
                    self.emit(Instr::Move { dst, src: bv })?;
                } else {
                    self.helper("matchErr", &[subj])?;
                }
                let end = self.here();
                for dj in done_jumps {
                    self.patch(dj, end)?;
                }
                Ok(dst)
            }
            ExprKind::Throw(inner) => {
                let v = self.emit_expr(inner, depth + 1)?;
                self.helper("throwVal", &[v])?;
                self.null()
            }
            ExprKind::Yield { key, value } => {
                let (hk, kr) = match key {
                    Some(k) => (self.boolean(true)?, self.emit_expr(k, depth + 1)?),
                    None => (self.boolean(false)?, self.null()?),
                };
                let pair = match value {
                    Some(v) if self.yields_ref => {
                        let cell = self.emit_lvalue_ref(v, depth + 1)?;
                        self.helper("yieldRef", &[hk, kr, cell])?
                    }
                    Some(v) => {
                        let vr = self.emit_expr(v, depth + 1)?;
                        self.helper("yieldVal", &[hk, kr, vr])?
                    }
                    None => {
                        let vr = self.null()?;
                        self.helper("yieldVal", &[hk, kr, vr])?
                    }
                };
                let dst = self.alloc()?;
                self.emit(Instr::Yield { dst, val: pair })?;
                Ok(dst)
            }
            ExprKind::YieldFrom(inner) => {
                // Pass on each value of the source, and give a generator back what was sent.
                let src = self.emit_expr(inner, depth + 1)?;
                let from = self.helper("yieldFromStart", &[src])?;
                let sent = self.alloc()?;
                self.emit(Instr::LoadUndefined { dst: sent })?;
                let head = self.here();
                let step = self.helper("yieldFromNext", &[from, sent])?;
                let exit = self.jump_if_false(step)?;
                self.emit(Instr::Yield { dst: sent, val: step })?;
                let back = self.jump()?;
                self.patch(back, head)?;
                self.patch(exit, self.here())?;
                self.prop(from, "ret")
            }
            ExprKind::Isset(list) => {
                let dst = self.alloc()?;
                let mut fail_jumps = Vec::new();
                for item in list {
                    let ok = self.emit_isset_one(item, depth + 1)?;
                    fail_jumps.push(self.jump_if_false(ok)?);
                }
                let t = self.boolean(true)?;
                self.emit(Instr::Move { dst, src: t })?;
                let done = self.jump()?;
                let fail_at = self.here();
                for fj in fail_jumps {
                    self.patch(fj, fail_at)?;
                }
                let f = self.boolean(false)?;
                self.emit(Instr::Move { dst, src: f })?;
                let end = self.here();
                self.patch(done, end)?;
                Ok(dst)
            }
            ExprKind::Empty(inner) => {
                let v = match &inner.kind {
                    ExprKind::Prop { target, prop: PropName::Ident(name), .. } => {
                        let obj = if is_this(target) { None } else { Some(self.emit_expr_quiet(target, depth + 1)?) };
                        self.emit_prop_get(obj, name, PropRead::Empty)?
                    }
                    _ => self.emit_expr_quiet(inner, depth + 1)?,
                };
                self.helper("empty", &[v])
            }
            ExprKind::Print(inner) => {
                let v = self.emit_expr(inner, depth + 1)?;
                self.helper("print", &[v])
            }
            ExprKind::Include { kind, expr: inner } => {
                let k = self.small_int(match kind {
                    IncludeKind::Include => 0,
                    IncludeKind::IncludeOnce => 1,
                    IncludeKind::Require => 2,
                    IncludeKind::RequireOnce => 3,
                })?;
                let path = self.emit_expr(inner, depth + 1)?;
                let cf = self.file.file.clone();
                let cd = self.file.dir.clone();
                let cfr = self.string(&cf)?;
                let cdr = self.string(&cd)?;
                let scope = self.scope_map_reg()?;
                let sc = self.scope_cls_reg()?;
                self.helper("include", &[k, path, cfr, cdr, scope, REG_THIS, REG_CALLED, sc])
            }
            ExprKind::Exit(opt) => {
                let v = match opt {
                    Some(e) => self.emit_expr(e, depth + 1)?,
                    None => self.null()?,
                };
                self.helper("exit", &[v])
            }
            ExprKind::Eval(inner) => {
                let code = self.emit_expr(inner, depth + 1)?;
                let cd = self.file.dir.clone();
                let cdr = self.string(&cd)?;
                let scope = self.scope_map_reg()?;
                let sc = self.scope_cls_reg()?;
                self.helper("evalCode", &[code, cdr, scope, REG_THIS, REG_CALLED, sc])
            }
        }
    }

    /// Quiet expression read (used by `isset`/`empty`/`??` to avoid warnings on missing keys/vars).
    fn emit_expr_quiet(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        match &expr.kind {
            ExprKind::Var(name) => self.load_var(name, true),
            ExprKind::Index {
                target,
                index: Some(idx),
            } => {
                if matches!(&target.kind, ExprKind::Var(v) if v == "GLOBALS") {
                    let k = self.emit_expr(idx, depth + 1)?;
                    let q = self.boolean(true)?;
                    return self.helper("gget", &[k, q]);
                }
                let t = self.emit_expr_quiet(target, depth + 1)?;
                let k = self.emit_expr(idx, depth + 1)?;
                if is_static_canonical_key(idx) {
                    return self.emit_fast_arr_get(t, k, true);
                }
                self.helper("idxPeek", &[t, k])
            }
            ExprKind::Prop {
                target,
                prop,
                nullsafe,
            } => {
                let obj = if is_this(target) { None } else { Some(self.emit_expr_quiet(target, depth + 1)?) };
                let pn = match prop {
                    PropName::Ident(name) => return self.emit_prop_get(obj, name, PropRead::Quiet),
                    PropName::Expr(_) => self.emit_prop_name(prop, depth + 1)?,
                };
                let obj = match obj {
                    Some(r) => r,
                    None => self.load_var("this", true)?,
                };
                let ns = self.boolean(*nullsafe)?;
                let sc = self.scope_cls_reg()?;
                let q = self.boolean(true)?;
                self.helper("propGet", &[obj, pn, ns, sc, q])
            }
            _ => self.emit_expr(expr, depth),
        }
    }

    fn emit_isset_one(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        match &expr.kind {
            ExprKind::Index {
                target,
                index: Some(idx),
            } => {
                if matches!(&target.kind, ExprKind::Var(v) if v == "GLOBALS") {
                    let k = self.emit_expr(idx, depth + 1)?;
                    return self.helper("gisset", &[k]);
                }
                let t = self.emit_expr_quiet(target, depth + 1)?;
                let k = self.emit_expr(idx, depth + 1)?;
                if is_static_canonical_key(idx) {
                    return self.emit_fast_arr_isset(t, k);
                }
                self.helper("idxIsset", &[t, k])
            }
            ExprKind::Prop { target, prop: PropName::Ident(name), .. } => {
                let obj = if is_this(target) { None } else { Some(self.emit_expr_quiet(target, depth + 1)?) };
                self.emit_prop_isset(obj, name)
            }
            ExprKind::Prop { target, prop, .. } => {
                let obj = self.emit_expr_quiet(target, depth + 1)?;
                let pn = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("propIsset", &[obj, pn, sc])
            }
            _ => {
                let v = self.emit_expr_quiet(expr, depth + 1)?;
                let n = self.null()?;
                let dst = self.alloc()?;
                self.emit(Instr::Ne { dst, a: v, b: n })?;
                Ok(dst)
            }
        }
    }

    pub fn emit_prop_name(&mut self, prop: &PropName, depth: usize) -> R<Reg> {
        match prop {
            PropName::Ident(s) => self.string(s),
            PropName::Expr(e) => self.emit_expr(e, depth),
        }
    }

    pub fn emit_class_ref(&mut self, class: &ClassRef, depth: usize) -> R<Reg> {
        match class {
            ClassRef::Name(n) => {
                let resolved = self.ns.resolve_class(n);
                self.string(&resolved)
            }
            ClassRef::Expr(e) => self.emit_expr(e, depth),
        }
    }

    /// The class before a `::` that may continue a chain with a `?->`.
    fn emit_chain_class(&mut self, class: &ClassRef, depth: usize) -> R<Reg> {
        match class {
            ClassRef::Expr(e) => self.emit_chain_target(e, depth),
            ClassRef::Name(_) => self.emit_class_ref(class, depth),
        }
    }

    fn emit_new(&mut self, class: Reg, args: &[Arg], depth: usize) -> R<Reg> {
        let none = self.null()?;
        let ctor = CalleeRef { kind: BY_NEW, name: Some("__construct".to_owned()), a: class, b: none };
        let (pos, named) = self.emit_call_args_pair(args, &ArgMode::Call(ctor), depth + 1)?;
        let sc = self.scope_cls_reg()?;
        let st = self.boolean(self.file.strict_types)?;
        let (path, line) = self.position_args()?;
        self.helper("newObj", &[class, pos, named, sc, REG_CALLED, st, path, line])
    }

    fn emit_make_closure(&mut self, code: Reg, meta: Reg, captures: &[Reg], name: &str) -> R<Reg> {
        let uses = self.js_array(captures)?;
        let sc = self.scope_cls_reg()?;
        let name = self.string(name)?;
        let (path, line) = self.position_args()?;
        self.helper("mkClosure", &[code, meta, uses, REG_THIS, sc, REG_CALLED, name, path, line])
    }

    /// Call `mCallN`, with the method's name as written if it is not all lower-case.
    fn emit_method_helper(&mut self, name: &str, args: &[Reg], shown: Option<&String>) -> R<Reg> {
        let mut args = args.to_vec();
        if let Some(shown) = shown {
            args.push(self.string(shown)?);
        }
        self.helper(name, &args)
    }

    fn scope_map_reg(&mut self) -> R<Reg> {
        match self.r_scope {
            Some(r) => Ok(r),
            None => self.null(),
        }
    }

    /// Emit argument `idx` of a call: the cell of a variable, element or property that the
    /// function takes by reference, otherwise a value. The cell of a plain variable is passed to
    /// any function that is not known here, and the runtime reads its value when it binds it.
    fn emit_one_call_arg(&mut self, args: &[Arg], idx: usize, mode: &ArgMode, depth: usize) -> R<Reg> {
        let a = &args[idx];
        let var = match &a.value.kind {
            ExprKind::Var(n) if n != "this" => Some(n),
            _ => None,
        };
        let is_place = matches!(
            a.value.kind,
            ExprKind::DynamicVar(_)
                | ExprKind::Index { .. }
                | ExprKind::Prop { .. }
                | ExprKind::StaticProp { .. }
        ) && !chain_has_nullsafe(&a.value);
        match mode {
            ArgMode::Builtin { ref_mask, calls_back } => {
                // The runtime finds the position of a named argument.
                if let (Some(name), Some(_), true) = (var, &a.name, *ref_mask != 0) {
                    return self.load_var_ref(name);
                }
                if (var.is_some() || is_place) && a.name.is_none() && idx < 32 && ref_mask & (1 << idx) != 0 {
                    let hold = if *calls_back { PropHold::Bind } else { PropHold::Lend };
                    return self.emit_held_ref(&a.value, hold, depth);
                }
            }
            ArgMode::Call(callee) => {
                if let Some(name) = var {
                    // A later argument may assign to the variable, which must not change this one.
                    if args[idx + 1..].iter().all(|b| is_pure(&b.value)) {
                        return self.load_var_ref(name);
                    }
                }
                if var.is_some() || is_place {
                    return self.emit_ref_or_value(a, idx, callee, depth);
                }
            }
        }
        self.emit_expr(&a.value, depth)
    }

    /// Pass a variable, element or property by reference if the function that the call reaches
    /// takes that argument by reference, and its value otherwise.
    fn emit_ref_or_value(&mut self, a: &Arg, idx: usize, callee: &CalleeRef, depth: usize) -> R<Reg> {
        let place = &*self.emit_target_parts(&a.value, depth)?;
        let dst = self.alloc()?;
        let held = self.held.len();
        let mut to_value = Vec::new();
        if let Some(name) = &callee.name {
            let names = self.prop(self.r_rt, "refNames")?;
            let named = self.prop(names, name)?;
            to_value.push(self.jump_if_false(named)?);
        }
        let which = match &a.name {
            Some(n) => self.string(n)?,
            None => self.small_int(idx as i32)?,
        };
        let kind = self.small_int(callee.kind)?;
        let sc = self.scope_cls_reg()?;
        let by_ref = self.helper("argByRef", &[which, kind, callee.a, callee.b, sc, REG_CALLED])?;
        to_value.push(self.jump_if_false(by_ref)?);
        let cell = self.emit_held_ref(place, PropHold::Bind, depth)?;
        self.emit(Instr::Move { dst, src: cell })?;
        let done = self.jump()?;
        for j in to_value {
            self.patch(j, self.here())?;
        }
        // A held property is released after the call only if this branch was not taken.
        for i in held..self.held.len() {
            let cell = self.held[i].cell;
            self.emit(Instr::LoadNull { dst: cell })?;
        }
        let v = match &place.kind {
            ExprKind::Index { index: None, .. } => self.helper("noReadIndex", &[])?,
            _ => self.emit_expr(place, depth)?,
        };
        self.emit(Instr::Move { dst, src: v })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }

    /// The cell of a place for a by-reference argument or loop. A property only shares it until
    /// `emit_settle`, so that reading the object's properties stays fast.
    pub fn emit_held_ref(&mut self, place: &Expr, hold: PropHold, depth: usize) -> R<Reg> {
        let ExprKind::Prop { target, prop, nullsafe: false } = &place.kind else {
            return self.emit_lvalue_ref(place, depth);
        };
        let obj = self.emit_expr(target, depth + 1)?;
        let name = self.emit_prop_name(prop, depth + 1)?;
        let sc = self.scope_cls_reg()?;
        let h = match hold {
            PropHold::Bind => "propHold",
            PropHold::Lend => "propLend",
        };
        let cell = self.helper(h, &[obj, name, sc])?;
        self.held.push(HeldProp { obj, name, cell, hold });
        Ok(cell)
    }

    /// Give back the properties that were held for a call or loop.
    pub fn emit_settle(&mut self, held: &[HeldProp]) -> R<()> {
        for h in held {
            let sc = self.scope_cls_reg()?;
            let skip = self.jump_if_false(h.cell)?;
            let settle = match h.hold {
                PropHold::Bind => "propSettle",
                PropHold::Lend => "propTake",
            };
            self.helper(settle, &[h.obj, h.name, h.cell, sc])?;
            self.patch(skip, self.here())?;
        }
        Ok(())
    }

    /// Build `(posArgsArray, namedArgsObjOrNull)` for a call argument list.
    fn emit_call_args_pair(&mut self, args: &[Arg], mode: &ArgMode, depth: usize) -> R<(Reg, Reg)> {
        let has_spread = args.iter().any(|a| a.unpack);
        let has_named = args.iter().any(|a| a.name.is_some());

        if !has_spread && !has_named {
            let mut regs = Vec::with_capacity(args.len());
            for i in 0..args.len() {
                regs.push(self.emit_one_call_arg(args, i, mode, depth)?);
            }
            let pos = self.js_array(&regs)?;
            let named = self.null()?;
            return Ok((pos, named));
        }

        let pos = self.js_array(&[])?;
        let named = self.new_js_obj()?;
        for (i, a) in args.iter().enumerate() {
            if a.unpack {
                let v = self.emit_expr(&a.value, depth)?;
                self.helper("spreadCallArgs", &[pos, named, v])?;
            } else if let Some(k) = &a.name {
                let v = self.emit_one_call_arg(args, i, mode, depth)?;
                self.set_prop(named, k, v)?;
            } else {
                let v = self.emit_one_call_arg(args, i, mode, depth)?;
                let push_fn = self.prop(pos, "push")?;
                let base = self.block(1)?;
                self.emit(Instr::Move { dst: base, src: v })?;
                let tmp = self.alloc()?;
                self.emit(Instr::CallWithThis {
                    dst: tmp,
                    callee: push_fn,
                    this_v: pos,
                    arg_base: base,
                    argc: 1,
                    name: crate::bytecode::NO_NAME,
                })?;
            }
        }
        Ok((pos, named))
    }

    /// Obtain a live `PhpRef` for an lvalue (`&$x`, `&$a['k']`, `&$o->p`, `&Cls::$p`).
    pub fn emit_lvalue_ref(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        match &expr.kind {
            ExprKind::Var(name) => self.load_var_ref(name),
            ExprKind::DynamicVar(inner) => {
                let n = self.emit_expr(inner, depth + 1)?;
                let scope = self.scope_map_reg()?;
                self.helper("sref", &[scope, n])
            }
            ExprKind::Index { .. } => {
                let (root, keys) = peel_index_chain(expr);
                if matches!(&root.kind, ExprKind::Var(v) if v == "GLOBALS") {
                    let Some(k0_expr) = keys[0] else {
                        return Err("PHP: cannot append to $GLOBALS".into());
                    };
                    let k0 = self.emit_expr(k0_expr, depth + 1)?;
                    let root_ref = self.helper("gref", &[k0])?;
                    if keys.len() == 1 {
                        return Ok(root_ref);
                    }
                    let mut kregs = Vec::with_capacity(keys.len() - 1);
                    for k in &keys[1..] {
                        match k {
                            Some(ke) => kregs.push(self.emit_expr(ke, depth + 1)?),
                            None => kregs.push(self.undefined()?),
                        }
                    }
                    let karr = self.js_array(&kregs)?;
                    return self.helper("idxRefPath", &[root_ref, karr]);
                }
                if let ExprKind::Prop { target, prop, .. } = &root.kind {
                    // The array stays a plain value of the property.
                    let obj = self.emit_expr(target, depth + 1)?;
                    let name = self.emit_prop_name(prop, depth + 1)?;
                    let path = self.emit_key_path(&keys, depth)?;
                    let sc = self.scope_cls_reg()?;
                    let root_ref = self.helper("propLend", &[obj, name, sc])?;
                    let cell = self.helper("idxRefPath", &[root_ref, path])?;
                    self.helper("propTake", &[obj, name, root_ref, sc])?;
                    return Ok(cell);
                }
                let root_ref = self.emit_lvalue_ref(root, depth + 1)?;
                let path = self.emit_key_path(&keys, depth)?;
                let cell = self.helper("idxRefPath", &[root_ref, path])?;
                if let ExprKind::Var(name) = &root.kind {
                    // A variable in a register is lent out as a cell of its own.
                    if let Some(VarSlot::Plain(reg)) = self.vars.get(name).copied() {
                        let updated = self.prop(root_ref, "v")?;
                        self.emit(Instr::Move { dst: reg, src: updated })?;
                    }
                }
                Ok(cell)
            }
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::StaticCall { .. } => {
                // A function declared with `&` leaves its cell with the runtime.
                self.helper("dropRef", &[])?;
                let v = self.emit_expr(expr, depth + 1)?;
                self.helper("takeRef", &[v])
            }
            ExprKind::Prop { target, prop, .. } => {
                let obj = self.emit_expr(target, depth + 1)?;
                let pn = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("propRef", &[obj, pn, sc])
            }
            ExprKind::StaticProp { class, prop } => {
                let cr = self.emit_class_ref(class, depth + 1)?;
                let pn = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("staticRef", &[cr, pn, sc, REG_CALLED])
            }
            _ => {
                let v = self.emit_expr(expr, depth + 1)?;
                self.helper("ref", &[v])
            }
        }
    }

    /// Assign a value `val` to an lvalue target (marks `PhpArray` as shared unless `owned == true`).
    pub fn emit_assign_target(&mut self, target: &Expr, val: Reg, depth: usize) -> R<Reg> {
        self.emit_assign_target_ex(target, val, false, depth)
    }

    /// Assign an already-owned value (known scalar, fresh array literal, or CoW write-back)
    /// without calling `R.share()`, preserving O(1) in-place CoW mutations!
    pub fn emit_assign_target_owned(&mut self, target: &Expr, val: Reg, depth: usize) -> R<Reg> {
        self.emit_assign_target_ex(target, val, true, depth)
    }

    fn emit_assign_target_ex(
        &mut self,
        target: &Expr,
        val: Reg,
        owned: bool,
        depth: usize,
    ) -> R<Reg> {
        match &target.kind {
            ExprKind::Var(name) => {
                if owned {
                    self.store_var_owned(name, val)
                } else {
                    self.store_var(name, val)
                }
            }
            ExprKind::DynamicVar(inner) => {
                let n = self.emit_expr(inner, depth + 1)?;
                let scope = self.scope_map_reg()?;
                self.helper(if owned { "ssetOwned" } else { "sset" }, &[scope, n, val])
            }
            ExprKind::Index { .. } => {
                let (root, keys) = peel_index_chain(target);
                if matches!(&root.kind, ExprKind::Var(v) if v == "GLOBALS") {
                    let Some(k0_expr) = keys[0] else {
                        return Err("PHP: cannot append to $GLOBALS".into());
                    };
                    let k0 = self.emit_expr(k0_expr, depth + 1)?;
                    if keys.len() == 1 {
                        return self.helper(if owned { "gsetOwned" } else { "gset" }, &[k0, val]);
                    }
                    let q = self.boolean(true)?;
                    let cur_val = self.helper("gget", &[k0, q])?;
                    let updated = if keys.len() == 2 {
                        match keys[1] {
                            Some(ke) => {
                                let k = self.emit_expr(ke, depth + 1)?;
                                self.helper("idxSet", &[cur_val, k, val])?
                            }
                            None => self.helper("idxPush", &[cur_val, val])?,
                        }
                    } else {
                        let mut kregs = Vec::with_capacity(keys.len() - 1);
                        for k in &keys[1..] {
                            match k {
                                Some(ke) => kregs.push(self.emit_expr(ke, depth + 1)?),
                                None => kregs.push(self.undefined()?),
                            }
                        }
                        let karr = self.js_array(&kregs)?;
                        self.helper("idxSetPath", &[cur_val, karr, val])?
                    };
                    self.helper("gsetOwned", &[k0, updated])?;
                    return Ok(val);
                }
                // The runtime changes a property's array in place. Read out and stored back, it
                // would count as shared, and each append would copy it.
                match &root.kind {
                    ExprKind::Prop { target: obj, prop, .. } => {
                        return self.emit_prop_elem_set(obj, prop, &keys, val, depth);
                    }
                    ExprKind::StaticProp { class, prop } => {
                        let cls = self.emit_class_ref(class, depth + 1)?;
                        let name = self.emit_prop_name(prop, depth + 1)?;
                        let (h, key) = self.emit_elem_key("staticIdxSet", "staticPathSet", &keys, depth)?;
                        let sc = self.scope_cls_reg()?;
                        self.helper(h, &[cls, name, key, val, sc, REG_CALLED])?;
                        return Ok(val);
                    }
                    _ => {}
                }
                let root_val = self.emit_expr_quiet(root, depth + 1)?;
                // Fast 1-level `$a[$k] = $v` / `$a[] = $v`: avoids allocating `karr` and `idxSetPath`'s recursive closure!
                let updated = if keys.len() == 1 {
                    match keys[0] {
                        Some(ke) => {
                            let k = self.emit_expr(ke, depth + 1)?;
                            self.helper("idxSet", &[root_val, k, val])?
                        }
                        None => self.helper("idxPush", &[root_val, val])?,
                    }
                } else {
                    let mut kregs = Vec::with_capacity(keys.len());
                    for k in keys {
                        match k {
                            Some(ke) => kregs.push(self.emit_expr(ke, depth + 1)?),
                            None => kregs.push(self.undefined()?),
                        }
                    }
                    let karr = self.js_array(&kregs)?;
                    self.helper("idxSetPath", &[root_val, karr, val])?
                };
                // Write back using `owned = true` so `updated` keeps `shared == false` (fixes O(N^2) CoW cloning!).
                if matches!(root.kind, ExprKind::Var(_) | ExprKind::DynamicVar(_)) {
                    self.emit_assign_target_owned(root, updated, depth + 1)?;
                }
                Ok(val)
            }
            ExprKind::Prop { target: obj_e, prop, .. } => {
                let obj = if is_this(obj_e) { None } else { Some(self.emit_expr(obj_e, depth + 1)?) };
                let pn = match prop {
                    PropName::Ident(name) => return self.emit_prop_assign(obj, name, val),
                    PropName::Expr(_) => self.emit_prop_name(prop, depth + 1)?,
                };
                let obj = match obj {
                    Some(r) => r,
                    None => self.load_var("this", false)?,
                };
                self.emit_prop_set(obj, pn, val)
            }
            ExprKind::StaticProp { class, prop } => {
                let cr = self.emit_class_ref(class, depth + 1)?;
                let pn = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                let mut args = vec![cr, pn, val, sc, REG_CALLED];
                if self.file.strict_types {
                    args.push(self.boolean(true)?);
                }
                self.helper("staticSet", &args)
            }
            ExprKind::Array(items) | ExprKind::List(items) => {
                let keyed = items.iter().filter(|it| it.key.is_some()).count();
                if keyed != 0 && keyed != items.len() {
                    return Err(format!(
                        "PHP: Cannot mix keyed and unkeyed array entries in assignments at {}:{}",
                        self.file.file,
                        self.file.line_of(target.span.start)
                    ));
                }
                let q = self.boolean(true)?;
                for (i, it) in items.iter().enumerate() {
                    if matches!(it.value.kind, ExprKind::Null) && it.key.is_none() {
                        continue; // empty slot `[, $b] = $arr`
                    }
                    let k = match &it.key {
                        Some(ke) => self.emit_expr(ke, depth + 1)?,
                        None => self.int64(i as i64)?,
                    };
                    let elem = self.helper("idxGet", &[val, k, q])?;
                    self.emit_assign_target(&it.value, elem, depth + 1)?;
                }
                Ok(val)
            }
            _ => Err(format!(
                "PHP: invalid assignment target at {}:{}",
                self.file.file,
                self.file.line_of(target.span.start)
            )),
        }
    }

    // ---- Inline fast bytecode helpers (pure base Instr, exact PHP 8.4 semantics) ----

    /// Evaluate `expr` as a JS boolean, skipping `R.truthy` whenever JS truthiness
    /// is statically guaranteed to match PHP truthiness (`bool` or `int | bool` builtins!).
    pub fn emit_cond_bool(&mut self, expr: &Expr, depth: usize) -> R<Reg> {
        let v = self.emit_expr(expr, depth)?;
        if is_known_bool(expr) || self.is_js_truthy_exact(expr) {
            Ok(v)
        } else {
            self.truthy(v)
        }
    }

    fn is_js_truthy_exact(&self, expr: &Expr) -> bool {
        if let ExprKind::Call {
            callee: Callee::Name(n),
            ..
        } = &expr.kind
        {
            let (fqn, fb) = self.ns.resolve_function(n);
            if fb.is_none() && !fqn.contains('\\') {
                return matches!(
                    fqn.to_ascii_lowercase().as_str(),
                    "preg_match" | "preg_match_all" | "count" | "sizeof" | "strlen"
                );
            }
        }
        false
    }

    fn emit_array_literal_fresh(&mut self, items: &[ArrayItem], depth: usize) -> R<Reg> {
        if items.len() >= 2 && items.iter().all(|it| !it.unpack && !it.by_ref) {
            if items.iter().all(|it| it.key.is_none()) {
                let mut vregs = Vec::with_capacity(items.len());
                for it in items {
                    vregs.push(self.emit_expr(&it.value, depth + 1)?);
                }
                if vregs.len() <= 16 {
                    // Variadic flat native call (ZERO intermediate JS Array allocation!).
                    return self.helper("__nArrLit", &vregs);
                }
                let varr = self.js_array(&vregs)?;
                return self.helper("arrLit", &[varr]);
            }
            if items.iter().all(|it| matches!(&it.key, Some(Expr { kind: ExprKind::String(s), .. }) if !is_php_canonical_int_key(s))) {
                if items.len() <= 8 {
                    let mut flat = Vec::with_capacity(items.len() * 2);
                    for it in items {
                        let Some(Expr { kind: ExprKind::String(s), .. }) = &it.key else { unreachable!() };
                        flat.push(self.string(s)?);
                        flat.push(self.emit_expr(&it.value, depth + 1)?);
                    }
                    // Variadic flat native call (ZERO intermediate JS Array allocations!).
                    return self.helper("__nArrMapLit", &flat);
                }
                let mut kregs = Vec::with_capacity(items.len());
                let mut vregs = Vec::with_capacity(items.len());
                for it in items {
                    let Some(Expr { kind: ExprKind::String(s), .. }) = &it.key else { unreachable!() };
                    kregs.push(self.string(s)?);
                    vregs.push(self.emit_expr(&it.value, depth + 1)?);
                }
                let karr = self.js_array(&kregs)?;
                let varr = self.js_array(&vregs)?;
                return self.helper("arrMapLit", &[karr, varr]);
            }
        }
        let arr = self.helper("arr", &[])?;
        for it in items {
            let mark = self.mark();
            if it.unpack {
                let v = self.emit_expr(&it.value, depth + 1)?;
                self.helper("arrSpread", &[arr, v])?;
            } else if it.by_ref {
                let k = match &it.key {
                    Some(ke) => self.emit_expr(ke, depth + 1)?,
                    None => self.undefined()?,
                };
                let r = self.emit_lvalue_ref(&it.value, depth + 1)?;
                self.helper("arrRefLit", &[arr, k, r])?;
            } else if let Some(ke) = &it.key {
                let k = self.emit_expr(ke, depth + 1)?;
                let v = self.emit_expr(&it.value, depth + 1)?;
                self.helper("arrSetLit", &[arr, k, v])?;
            } else {
                let v = self.emit_expr(&it.value, depth + 1)?;
                self.helper("arrPush", &[arr, v])?;
            }
            self.release(mark);
        }
        Ok(arr)
    }

    /// Fast inline `===` / `!==`: when `lv` is not an object (`typeof lv !== "object"`), JS `Eq`/`Ne` is exact PHP!
    fn emit_fast_strict_eq(&mut self, lv: Reg, rv: Reg, is_eq: bool) -> R<Reg> {
        let dst = self.alloc()?;
        let not_obj = self.type_of_is(lv, TY_OBJECT, true)?;
        let j_slow = self.jump_if_false(not_obj)?;
        self.emit(if is_eq {
            Instr::Eq { dst, a: lv, b: rv }
        } else {
            Instr::Ne { dst, a: lv, b: rv }
        })?;
        let j_done = self.jump()?;
        let slow_at = self.here();
        self.patch(j_slow, slow_at)?;
        let s = self.helper(if is_eq { "seq" } else { "sneq" }, &[lv, rv])?;
        self.emit(Instr::Move { dst, src: s })?;
        let end = self.here();
        self.patch(j_done, end)?;
        Ok(dst)
    }

    /// Fast inline string concatenation: `string + (string | bigint)` uses JS `Instr::Add` (O(1) rope + fast BigInt decimal!).
    fn emit_fast_concat(
        &mut self,
        lv: Reg,
        l_str: bool,
        rv: Reg,
        r_str: bool,
        r_int: bool,
    ) -> R<Reg> {
        let dst = self.alloc()?;
        let jl = if l_str {
            None
        } else {
            let t = self.type_of_is(lv, TY_STRING, false)?;
            Some(self.jump_if_false(t)?)
        };
        let mut j_slow_r = None;
        if !r_str && !r_int {
            let is_s = self.type_of_is(rv, TY_STRING, false)?;
            let j_ok = self.jump_if_true(is_s)?;
            let is_bi = self.type_of_is(rv, TY_BIGINT, false)?;
            j_slow_r = Some(self.jump_if_false(is_bi)?);
            let fast_at = self.here();
            self.patch(j_ok, fast_at)?;
        }
        self.emit(Instr::Add { dst, a: lv, b: rv })?;
        let j_done = self.jump()?;
        let slow_at = self.here();
        if let Some(j) = jl {
            self.patch(j, slow_at)?;
        }
        if let Some(j) = j_slow_r {
            self.patch(j, slow_at)?;
        }
        let s = self.helper("concat", &[lv, rv])?;
        self.emit(Instr::Move { dst, src: s })?;
        let end = self.here();
        self.patch(j_done, end)?;
        Ok(dst)
    }

    /// Fast inline `PhpArray` lookup via direct `t.m.get(k)` (zero JS helper frame!).
    /// Requires `k` to already be a canonical PHP array key (non-numeric string literal or `Int`).
    fn emit_fast_arr_raw(&mut self, t: Reg, k: Reg) -> R<(Reg, Vec<usize>)> {
        let j0 = self.jump_if_false(t)?;
        let is_obj = self.type_of_is(t, TY_OBJECT, false)?;
        let j1 = self.jump_if_false(is_obj)?;
        let tag = self.prop(t, "__php")?;
        let one = self.small_int(1)?;
        let is_arr = self.alloc()?;
        self.emit(Instr::Eq { dst: is_arr, a: tag, b: one })?;
        let j2 = self.jump_if_false(is_arr)?;
        let hr = self.prop(t, "hasRefs")?;
        let j3 = self.jump_if_true(hr)?;
        let m = self.prop(t, "m")?;
        let get_fn = self.prop(m, "get")?;
        let base = self.block(1)?;
        self.emit(Instr::Move { dst: base, src: k })?;
        let raw = self.alloc()?;
        self.emit(Instr::CallWithThis {
            dst: raw,
            callee: get_fn,
            this_v: m,
            arg_base: base,
            argc: 1,
            name: crate::bytecode::NO_NAME,
        })?;
        Ok((raw, vec![j0, j1, j2, j3]))
    }

    fn emit_fast_arr_get(&mut self, t: Reg, k: Reg, quiet: bool) -> R<Reg> {
        // With the Rust natives one call replaces 15 interpreted instructions and the
        // `Map.prototype.get` lookup. Either way `undefined` leaves the rest to `R.idxGet`.
        let (dst, mut slow) = if RUST_NATIVES {
            (self.helper("__nArrGet", &[t, k])?, Vec::new())
        } else {
            self.emit_fast_arr_raw(t, k)?
        };
        let is_u = self.type_of_is(dst, TY_UNDEFINED, false)?;
        let j_ok = self.jump_if_false(is_u)?;
        for j in slow.drain(..) {
            self.patch(j, self.here())?;
        }
        let sv = if quiet {
            self.helper("idxPeek", &[t, k])?
        } else {
            let q = self.boolean(false)?;
            self.helper("idxGet", &[t, k, q])?
        };
        self.emit(Instr::Move { dst, src: sv })?;
        let end = self.here();
        self.patch(j_ok, end)?;
        Ok(dst)
    }

    /// The `int` of a length, which is in `len`. `R.ints` has the small ones, and `slow` are the
    /// jumps to a call of `helper` with `v`.
    fn emit_len_int(&mut self, len: Reg, v: Reg, helper: &'static str, slow: Vec<usize>) -> R<Reg> {
        let ints = self.prop(self.r_rt, "ints")?;
        let dst = self.alloc()?;
        self.emit(Instr::GetIndex { dst, obj: ints, key: len })?;
        let is_u = self.type_of_is(dst, TY_UNDEFINED, false)?;
        let j_ok = self.jump_if_false(is_u)?;
        for j in slow {
            self.patch(j, self.here())?;
        }
        let got = self.helper(helper, &[v])?;
        self.emit(Instr::Move { dst, src: got })?;
        self.patch(j_ok, self.here())?;
        Ok(dst)
    }

    /// `strlen($v)`.
    fn emit_strlen(&mut self, v: Reg) -> R<Reg> {
        if RUST_NATIVES {
            return self.emit_native_or("__nStrlen", "strlen", v);
        }
        let is = self.type_of_is(v, TY_STRING, false)?;
        let slow = vec![self.jump_if_false(is)?];
        let len = self.alloc()?;
        self.emit(Instr::LenOf { dst: len, obj: v })?;
        self.emit_len_int(len, v, "strlen", slow)
    }

    /// `count($v)`, or `sizeof($v)`: `name` is the function that the program calls.
    fn emit_count(&mut self, v: Reg, name: &'static str) -> R<Reg> {
        if RUST_NATIVES {
            return self.emit_native_or("__nCount", name, v);
        }
        let mut slow = vec![self.jump_if_false(v)?];
        let tag = self.prop(v, "__php")?;
        let one = self.small_int(1)?;
        let is = self.alloc()?;
        self.emit(Instr::Eq { dst: is, a: tag, b: one })?;
        slow.push(self.jump_if_false(is)?);
        let dst = self.alloc()?;
        // The next key of a list is its length.
        let list = self.prop(v, "_list")?;
        let not_list = self.jump_if_false(list)?;
        let next = self.prop(v, "next")?;
        self.emit(Instr::Move { dst, src: next })?;
        let done = self.jump()?;
        self.patch(not_list, self.here())?;
        let m = self.prop(v, "m")?;
        let len = self.prop(m, "size")?;
        let n = self.emit_len_int(len, v, name, slow)?;
        self.emit(Instr::Move { dst, src: n })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }

    /// `native($v)`, or `helper($v)` if it gives `undefined`.
    fn emit_native_or(&mut self, native: &'static str, helper: &'static str, v: Reg) -> R<Reg> {
        let dst = self.helper(native, &[v])?;
        let is_u = self.type_of_is(dst, TY_UNDEFINED, false)?;
        let j_ok = self.jump_if_false(is_u)?;
        let got = self.helper(helper, &[v])?;
        self.emit(Instr::Move { dst, src: got })?;
        self.patch(j_ok, self.here())?;
        Ok(dst)
    }

    fn emit_fast_arr_isset(&mut self, t: Reg, k: Reg) -> R<Reg> {
        let dst = self.alloc()?;
        let (raw, slow_jumps) = self.emit_fast_arr_raw(t, k)?;
        let is_u = self.type_of_is(raw, TY_UNDEFINED, false)?;
        let j_false = self.jump_if_true(is_u)?;
        let n = self.null()?;
        self.emit(Instr::Ne { dst, a: raw, b: n })?;
        let j_done1 = self.jump()?;
        let false_at = self.here();
        self.patch(j_false, false_at)?;
        let f = self.boolean(false)?;
        self.emit(Instr::Move { dst, src: f })?;
        let j_done2 = self.jump()?;
        let slow_at = self.here();
        for j in slow_jumps {
            self.patch(j, slow_at)?;
        }
        let sv = self.helper("idxIsset", &[t, k])?;
        self.emit(Instr::Move { dst, src: sv })?;
        let end = self.here();
        self.patch(j_done1, end)?;
        self.patch(j_done2, end)?;
        Ok(dst)
    }

    /// Returns value if set and non-null, else JS `undefined` sentinel.
    fn emit_fast_arr_coalesce(&mut self, t: Reg, k: Reg) -> R<Reg> {
        let dst = self.alloc()?;
        let (raw, slow_jumps) = self.emit_fast_arr_raw(t, k)?;
        let n = self.null()?;
        let is_null = self.alloc()?;
        self.emit(Instr::Eq { dst: is_null, a: raw, b: n })?;
        let j_null = self.jump_if_true(is_null)?;
        self.emit(Instr::Move { dst, src: raw })?;
        let j_done1 = self.jump()?;
        let null_at = self.here();
        self.patch(j_null, null_at)?;
        let u = self.undefined()?;
        self.emit(Instr::Move { dst, src: u })?;
        let j_done2 = self.jump()?;
        let slow_at = self.here();
        for j in slow_jumps {
            self.patch(j, slow_at)?;
        }
        let sv = self.helper("idxCoalesce", &[t, k])?;
        self.emit(Instr::Move { dst, src: sv })?;
        let end = self.here();
        self.patch(j_done1, end)?;
        self.patch(j_done2, end)?;
        Ok(dst)
    }

    pub fn emit_assign_ref_target(&mut self, target: &Expr, ref_reg: Reg, depth: usize) -> R<()> {
        match &target.kind {
            ExprKind::Var(name) => self.bind_var_ref(name, ref_reg),
            ExprKind::DynamicVar(inner) => {
                let n = self.emit_expr(inner, depth + 1)?;
                let scope = self.scope_map_reg()?;
                self.helper("sbind", &[scope, n, ref_reg])?;
                Ok(())
            }
            ExprKind::Index {
                target: base,
                index: Some(ke),
            } if matches!(&base.kind, ExprKind::Var(v) if v == "GLOBALS") => {
                let k = self.emit_expr(ke, depth + 1)?;
                self.helper("gbind", &[k, ref_reg])?;
                Ok(())
            }
            ExprKind::Index { .. } => {
                let (root, keys) = peel_index_chain(target);
                match &root.kind {
                    ExprKind::Var(v) if v == "GLOBALS" => {
                        let Some(name) = keys[0] else {
                            return Err("PHP: cannot append to $GLOBALS".into());
                        };
                        let name = self.emit_expr(name, depth + 1)?;
                        let cell = self.helper("gref", &[name])?;
                        let path = self.emit_key_path(&keys[1..], depth)?;
                        let cur = self.prop(cell, "v")?;
                        let updated = self.helper("idxBindPath", &[cur, path, ref_reg])?;
                        self.set_prop(cell, "v", updated)?;
                    }
                    ExprKind::Prop { target: obj, prop, .. } => {
                        let obj = self.emit_expr(obj, depth + 1)?;
                        let name = self.emit_prop_name(prop, depth + 1)?;
                        let path = self.emit_key_path(&keys, depth)?;
                        let sc = self.scope_cls_reg()?;
                        self.helper("propPathBind", &[obj, name, path, ref_reg, sc])?;
                    }
                    ExprKind::StaticProp { class, prop } => {
                        let cls = self.emit_class_ref(class, depth + 1)?;
                        let name = self.emit_prop_name(prop, depth + 1)?;
                        let path = self.emit_key_path(&keys, depth)?;
                        let sc = self.scope_cls_reg()?;
                        self.helper("staticPathBind", &[cls, name, path, ref_reg, sc, REG_CALLED])?;
                    }
                    _ => {
                        let path = self.emit_key_path(&keys, depth)?;
                        let cur = self.emit_expr_quiet(root, depth + 1)?;
                        let updated = self.helper("idxBindPath", &[cur, path, ref_reg])?;
                        if matches!(root.kind, ExprKind::Var(_) | ExprKind::DynamicVar(_)) {
                            self.emit_assign_target_owned(root, updated, depth + 1)?;
                        }
                    }
                }
                Ok(())
            }
            ExprKind::Prop { target: obj, prop, .. } => {
                let obj = self.emit_expr(obj, depth + 1)?;
                let name = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                let strict = self.boolean(self.file.strict_types)?;
                self.helper("propBind", &[obj, name, ref_reg, sc, strict])?;
                Ok(())
            }
            ExprKind::StaticProp { class, prop } => {
                let cls = self.emit_class_ref(class, depth + 1)?;
                let name = self.emit_prop_name(prop, depth + 1)?;
                let sc = self.scope_cls_reg()?;
                self.helper("staticBind", &[cls, name, ref_reg, sc, REG_CALLED])?;
                Ok(())
            }
            ExprKind::Array(_) | ExprKind::List(_) => self.emit_list_refs(target, ref_reg, depth),
            _ => {
                let v = self.helper("deref", &[ref_reg])?;
                self.emit_assign_target(target, v, depth)?;
                Ok(())
            }
        }
    }

    /// `[&$a, $b] = $list`, where `list` is the cell of the variable that holds the list.
    fn emit_list_refs(&mut self, target: &Expr, list: Reg, depth: usize) -> R<()> {
        let (ExprKind::Array(items) | ExprKind::List(items)) = &target.kind else {
            return self.emit_assign_ref_target(target, list, depth);
        };
        for (i, it) in items.iter().enumerate() {
            if matches!(it.value.kind, ExprKind::Null) && it.key.is_none() {
                continue;
            }
            let k = match &it.key {
                Some(ke) => self.emit_expr(ke, depth + 1)?,
                None => self.int64(i as i64)?,
            };
            if it.by_ref || list_has_refs(&it.value) {
                let path = self.js_array(&[k])?;
                let cell = self.helper("idxRefPath", &[list, path])?;
                self.emit_assign_ref_target(&it.value, cell, depth + 1)?;
            } else {
                let cur = self.prop(list, "v")?;
                let q = self.boolean(true)?;
                let elem = self.helper("idxGet", &[cur, k, q])?;
                self.emit_assign_target(&it.value, elem, depth + 1)?;
            }
        }
        Ok(())
    }

    /// The keys of `$x[..][..]` as a list, with undefined for an empty `[]`.
    pub fn emit_key_path(&mut self, keys: &[Option<&Expr>], depth: usize) -> R<Reg> {
        let mut regs = Vec::with_capacity(keys.len());
        for k in keys {
            regs.push(match k {
                Some(ke) => self.emit_expr(ke, depth + 1)?,
                None => self.undefined()?,
            });
        }
        self.js_array(&regs)
    }

    /// The runtime function for a write to an element, by the number of keys, and its key argument:
    /// `one` takes the key (undefined for `[]`), and `path` takes the list of keys.
    fn emit_elem_key(
        &mut self,
        one: &'static str,
        path: &'static str,
        keys: &[Option<&Expr>],
        depth: usize,
    ) -> R<(&'static str, Reg)> {
        match keys {
            [Some(k)] => Ok((one, self.emit_expr(k, depth + 1)?)),
            [None] => Ok((one, self.undefined()?)),
            _ => Ok((path, self.emit_key_path(keys, depth)?)),
        }
    }

    /// `$obj->prop[$key] = $val`, or a longer path.
    fn emit_prop_elem_set(
        &mut self,
        obj: &Expr,
        prop: &PropName,
        keys: &[Option<&Expr>],
        val: Reg,
        depth: usize,
    ) -> R<Reg> {
        if let (PropName::Ident(name), [key], true) = (prop, keys, is_this(obj)) {
            let key = match key {
                Some(k) => Some(self.emit_expr(k, depth + 1)?),
                None => None,
            };
            return self.emit_this_elem_set(name, key, val);
        }
        let obj = self.emit_expr(obj, depth + 1)?;
        let name = self.emit_prop_name(prop, depth + 1)?;
        let (h, key) = self.emit_elem_key("propIdxSet", "propPathSet", keys, depth)?;
        let sc = self.scope_cls_reg()?;
        self.helper(h, &[obj, name, key, val, sc])?;
        Ok(val)
    }

    pub(super) fn emit_prop_set(&mut self, obj: Reg, name: Reg, val: Reg) -> R<Reg> {
        let mut args = vec![obj, name, val, self.scope_cls_reg()?];
        if self.file.strict_types {
            args.push(self.boolean(true)?);
        }
        self.helper("propSet", &args)
    }

    /// Evaluate the computed parts of an assignment target once, in source order. The result
    /// reads them from temporaries.
    fn emit_target_parts<'t>(&mut self, target: &'t Expr, depth: usize) -> R<Cow<'t, Expr>> {
        let mut parts = Vec::new();
        target_parts(target, &mut parts);
        if parts.is_empty() {
            return Ok(Cow::Borrowed(target));
        }
        let mut target = target.clone();
        self.settle_target(&mut target, depth)?;
        Ok(Cow::Owned(target))
    }

    fn settle_target(&mut self, target: &mut Expr, depth: usize) -> R<()> {
        match &mut target.kind {
            ExprKind::Var(_) | ExprKind::Array(_) | ExprKind::List(_) => Ok(()),
            ExprKind::DynamicVar(e) => self.settle_part(e, depth),
            ExprKind::Index { target, index } => {
                self.settle_target(target, depth)?;
                match index {
                    Some(e) => self.settle_part(e, depth),
                    None => Ok(()),
                }
            }
            ExprKind::Prop { target, prop, .. } => {
                self.settle_target(target, depth)?;
                match prop {
                    PropName::Expr(e) => self.settle_part(e, depth),
                    PropName::Ident(_) => Ok(()),
                }
            }
            ExprKind::StaticProp { class, prop } => {
                if let ClassRef::Expr(e) = class {
                    self.settle_part(e, depth)?;
                }
                match prop {
                    PropName::Expr(e) => self.settle_part(e, depth),
                    PropName::Ident(_) => Ok(()),
                }
            }
            _ => self.settle_part(target, depth),
        }
    }

    fn settle_part(&mut self, part: &mut Expr, depth: usize) -> R<()> {
        if !is_settled(part) {
            let v = self.emit_expr(part, depth + 1)?;
            // The register of an assignment's value may be the variable's own.
            let kept = self.alloc()?;
            self.emit(Instr::Move { dst: kept, src: v })?;
            part.kind = ExprKind::Var(self.temp_var(kept));
        }
        Ok(())
    }
}

#[allow(dead_code)]
fn _keep_scope() {
    let _ = REG_SCOPE;
}

fn is_php_canonical_int_key(s: &str) -> bool {
    if s.is_empty() || s.len() > 20 {
        return false;
    }
    if s == "0" {
        return true;
    }
    let bytes = s.as_bytes();
    let start = if bytes[0] == b'-' { 1 } else { 0 };
    if start >= bytes.len() || !(b'1'..=b'9').contains(&bytes[start]) {
        return false;
    }
    bytes[start + 1..].iter().all(|b| b.is_ascii_digit()) && s.parse::<i64>().is_ok()
}

fn is_static_canonical_key(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Int(_) => true,
        ExprKind::String(s) => !is_php_canonical_int_key(s),
        _ => false,
    }
}

fn is_pure_const_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Null | ExprKind::Bool(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::String(_) => true,
        ExprKind::Array(items) => is_pure_const_array(items),
        _ => false,
    }
}

fn is_pure_const_array(items: &[ArrayItem]) -> bool {
    items.iter().all(|it| {
        !it.unpack
            && !it.by_ref
            && it.key.as_ref().is_none_or(is_pure_const_expr)
            && is_pure_const_expr(&it.value)
    })
}
