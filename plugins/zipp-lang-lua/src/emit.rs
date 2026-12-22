//! Writes a chunk as JavaScript for the runtime in `runtime/`.
//!
//! A Lua value is a JavaScript value (nil is `undefined`; see
//! `runtime/core.js` for numbers and tables). A call gives one value, or an
//! array of any other number of them. The common case of every operation is
//! written out in place, with the runtime's function for the rest behind a
//! check; the kinds from [`crate::infer`] remove the checks that cannot fail.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ast::*;
use crate::infer::*;
use crate::lexer::LexError;

type R<T> = Result<T, LexError>;

const MAX: &str = "9007199254740991";

/// Names every JavaScript object already has. A table keeps such a field
/// under the name with `\u{100}` added, which no Lua string contains.
const OBJECT_NAMES: &[&str] = &[
    "hasOwnProperty",
    "propertyIsEnumerable",
    "isPrototypeOf",
    "valueOf",
    "toString",
    "toLocaleString",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "__proto__",
    "constructor",
];

/// Names that strings, functions and numbers have in JavaScript.
const PRIMITIVE_NAMES: &[&str] = &[
    "anchor", "apply", "arguments", "at", "big", "bind", "blink", "bold", "call", "caller", "charAt",
    "charCodeAt", "codePointAt", "concat", "description", "endsWith", "fixed", "fontcolor", "fontsize",
    "includes", "indexOf", "isWellFormed", "italics", "lastIndexOf", "length", "link", "localeCompare",
    "match", "matchAll", "name", "normalize", "padEnd", "padStart", "prototype", "repeat", "replace",
    "replaceAll", "search", "slice", "small", "split", "startsWith", "strike", "sub", "substr",
    "substring", "sup", "toExponential", "toFixed", "toLocaleLowerCase", "toLocaleUpperCase",
    "toLowerCase", "toPrecision", "toUpperCase", "toWellFormed", "trim", "trimEnd", "trimLeft",
    "trimRight", "trimStart",
];

const STRING_METHODS: &[&str] = &[
    "byte", "char", "dump", "find", "format", "gmatch", "gsub", "len", "lower", "match", "pack",
    "packsize", "rep", "reverse", "sub", "unpack", "upper",
];

/// Library functions that never fail, so need no position.
const QUIET: &[&str] = &["type", "print", "rawequal", "os.clock", "os.time", "math.type"];

/// How many copies of a nested function a program with coroutines may hold
/// before its functions are written as generators only.
const MAX_COPIES: u32 = 4;

pub struct Options {
    /// First number for this chunk's positions.
    pub base: u64,
    /// Write functions so that they can be suspended.
    pub coroutines: bool,
}

/// An expression: its text, and what it gives. A [`Kind::Float`] is a plain
/// number, every other kind a Lua value.
#[derive(Clone)]
struct Val {
    js: String,
    kind: Kind,
    /// `js` is undefined instead of the value when only this can find it: a
    /// read that may need a metamethod, where a test for a number follows.
    otherwise: Option<String>,
}

fn val(js: impl Into<String>, kind: Kind) -> Val {
    Val { js: js.into(), kind, otherwise: None }
}

enum Open {
    /// `name:{`, up to the label at this index.
    Forward(usize),
    /// `name:while(true){`
    Loop(String),
    /// `try{`, to close this variable.
    Try(String),
}

/// A last argument that may be any number of values, and variables kept free
/// for what comes before it.
struct Several {
    js: String,
    held: Vec<String>,
}

/// What an expression computed in one go needs around it.
#[derive(Default)]
struct Fused {
    /// Run first, to have the operands in variables.
    pre: Vec<String>,
    /// Must hold, in this order.
    checks: Vec<String>,
    /// Hold when all the operands are small integers.
    small: Vec<String>,
    /// The result may be a negative zero.
    product: bool,
    /// The variable with the result then, and the text for when they do not.
    result: String,
    slow: String,
}

struct Labels {
    /// Name, statement index, number used in the output.
    at: Vec<(String, usize, u32)>,
    cur: usize,
    /// The variable that holds the next state, for jumps that cross.
    state: Option<String>,
}

struct LoopFrame {
    id: u32,
    /// Constructs inside the loop that a plain `break` would leave instead.
    inner: u32,
    named: bool,
}

pub struct Emit<'a> {
    c: &'a Chunk,
    f: &'a Facts,
    o: &'a Options,
    func: FuncId,
    /// Writing the body of a generator.
    gen: bool,
    copies: u32,
    tmp: u32,
    tmp_max: u32,
    sites: Vec<String>,
    site_ids: HashMap<String, u64>,
    consts: Vec<(u64, String)>,
    globals: Vec<String>,
    global_set: HashSet<String>,
    labels: Vec<Labels>,
    loops: Vec<LoopFrame>,
    ids: u32,
    hoisted: HashSet<VarId>,
    /// Those of them that functions capture. Each is a field `v` of an object
    /// made where it is declared, which a function gets when it is made.
    cells: HashSet<VarId>,
    /// Field names to give a new table at once: those stored later through
    /// the variable it is assigned to.
    shape: Vec<String>,
}

fn quote(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() + 2);
    s.push('"');
    for &c in b {
        match c {
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            b'\n' => s.push_str("\\n"),
            32..=126 => s.push(c as char),
            _ => {
                let _ = write!(s, "\\x{c:02x}");
            }
        }
    }
    s.push('"');
    s
}

fn is_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && !b[0].is_ascii_digit() && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// `.name` or `["name"]`, to follow `o` or `o?.`.
fn prop(name: &[u8], optional: bool) -> String {
    let dot = if optional { "?." } else { "." };
    match std::str::from_utf8(name) {
        Ok(n) if OBJECT_NAMES.contains(&n) => format!("{dot}{n}\u{100}"),
        Ok(n) if is_ident(n) => format!("{dot}{n}"),
        _ => format!("{}[{}]", if optional { "?." } else { "" }, quote(name)),
    }
}

fn number(n: f64) -> String {
    if n.is_infinite() {
        if n > 0.0 { "Infinity" } else { "(-Infinity)" }.into()
    } else if n.is_sign_negative() {
        format!("({n:?})")
    } else {
        format!("{n:?}")
    }
}

fn integer(v: i64) -> String {
    match v {
        0..=SAFE => v.to_string(),
        _ if v > SAFE => format!("{v}n"),
        _ if v >= -SAFE => format!("({v})"),
        _ => format!("({v}n)"),
    }
}

fn in_i32(k: Kind) -> bool {
    matches!(k, Kind::Int(lo, hi) if lo >= i32::MIN as i64 && hi <= i32::MAX as i64)
}

/// Whether the number `t` surely has a fraction, and so is a float. Larger
/// ones are left to the runtime.
fn fraction(t: &str) -> String {
    format!("({t}|0)!=={t}&&{t}<2147483648&&{t}>-2147483648")
}

/// Whether `s` holds a `goto name` that leaves it.
fn jumps_to(s: &Stmt, name: &str) -> bool {
    let inside = |b: &Block| {
        !b.stmts.iter().any(|s| matches!(s, Stmt::Label(n) if n == name))
            && b.stmts.iter().any(|s| jumps_to(s, name))
    };
    match s {
        Stmt::Goto(n, _) => n == name,
        Stmt::Do(b) | Stmt::While(_, b) | Stmt::Repeat(b, _) => inside(b),
        Stmt::NumFor { body, .. } | Stmt::GenFor { body, .. } => inside(body),
        Stmt::If(arms, other) => arms.iter().any(|(_, b)| inside(b)) || other.as_ref().is_some_and(inside),
        _ => false,
    }
}

fn js_op(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::BAnd => "&",
        BinOp::BOr => "|",
        BinOp::BXor => "^",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        _ => "",
    }
}

fn helper(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "$add",
        BinOp::Sub => "$sub",
        BinOp::Mul => "$mul",
        BinOp::Div => "$div",
        BinOp::Mod => "$mod",
        BinOp::IDiv => "$idiv",
        BinOp::Pow => "$pow",
        BinOp::BAnd => "$band",
        BinOp::BOr => "$bor",
        BinOp::BXor => "$bxor",
        BinOp::Shl => "$shl",
        BinOp::Shr => "$shr",
        _ => "",
    }
}

fn seq(pre: Vec<String>, main: String) -> String {
    if pre.is_empty() {
        main
    } else {
        format!("({},{main})", pre.join(","))
    }
}

impl<'a> Emit<'a> {
    // ---- names, positions, temporaries ----

    fn name(&self, v: VarId) -> String {
        format!("{}${v}{}", self.c.vars[v].name, if self.cells.contains(&v) { ".v" } else { "" })
    }

    fn global(&mut self, n: &str) -> String {
        if !self.global_set.contains(n) {
            self.global_set.insert(n.to_owned());
            self.globals.push(n.to_owned());
        }
        format!("{n}$g")
    }

    fn describe(&self, e: &Expr) -> String {
        let clean = |s: &str| s.replace(['\n', '|'], "?");
        match strip(e) {
            Expr::Local(v) => {
                let v = &self.c.vars[*v];
                let what = if v.func == self.func { "local" } else { "upvalue" };
                format!("{what} '{}'", v.name)
            }
            Expr::Global(n, _) => format!("global '{n}'"),
            Expr::Index(o, k, _) if matches!(strip(o), Expr::Local(v) if self.c.vars[*v].name == "_ENV") => {
                format!("global '{}'", field(k).map_or("?".into(), clean))
            }
            Expr::Index(_, k, _) => format!("field '{}'", field(k).map_or("?".into(), clean)),
            Expr::Method(_, m, ..) => format!("method '{m}'"),
            Expr::Str(s) => format!("constant '{}'", clean(&String::from_utf8_lossy(s))),
            _ => String::new(),
        }
    }

    /// A number that stands for a line and the operands messages may name.
    fn site(&mut self, line: u32, about: &[&Expr]) -> u64 {
        let mut s = line.to_string();
        for e in about {
            s.push('|');
            s.push_str(&self.describe(e));
        }
        self.site_text(s)
    }

    /// The position of a call: also how many arguments it has, and `+` when
    /// the last may be several.
    fn call_site(&mut self, line: u32, callee: String, args: &[Expr]) -> u64 {
        let more = if args.last().is_some_and(is_multi) { "+" } else { "" };
        self.site_text(format!("{line}|{callee}|#{}{more}", args.len()))
    }

    fn site_text(&mut self, s: String) -> u64 {
        let next = self.o.base + self.sites.len() as u64;
        if let Some(&id) = self.site_ids.get(&s) {
            return id;
        }
        self.sites.push(s.clone());
        self.site_ids.insert(s, next);
        next
    }

    fn temp(&mut self) -> String {
        self.tmp += 1;
        self.tmp_max = self.tmp_max.max(self.tmp);
        format!("_{}", self.tmp)
    }

    fn id(&mut self) -> u32 {
        self.ids += 1;
        self.ids
    }

    // ---- representation ----

    /// `v` as a Lua value.
    fn boxed(&mut self, v: Val) -> String {
        if let Some(other) = v.otherwise {
            return format!("({}??{other})", v.js);
        }
        if v.kind != Kind::Float {
            return v.js;
        }
        if let Ok(n) = v.js.trim_matches(|c| c == '(' || c == ')').parse::<f64>() {
            if n.fract() != 0.0 || n.abs() > SAFE as f64 {
                return v.js;
            }
            let bits = n.to_bits();
            if let Some((_, name)) = self.consts.iter().find(|(b, _)| *b == bits) {
                return name.clone();
            }
            let name = format!("$c{}", self.consts.len());
            self.consts.push((bits, name.clone()));
            return name;
        }
        let t = self.temp();
        self.tmp -= 1;
        format!("(({t}={},{})?{t}:$bx({t}))", v.js, fraction(&t))
    }

    /// The largest integer not above the number `js`, for `fits` when that is
    /// known to be a small one. (`Math.floor` keeps the JIT from compiling a
    /// loop well.)
    fn floor(&mut self, js: &str, fits: bool) -> String {
        let (t, u) = (self.temp(), self.temp());
        self.tmp -= 2;
        let whole = format!("({u}={t}|0)>{t}?{u}-1:{u}");
        if fits {
            format!("({t}={js},{whole})")
        } else {
            format!("(({t}={js})<2147483648&&{t}>=-2147483648?{whole}:$floor({t}))")
        }
    }

    /// `v`, whose kind is a number, as a plain JavaScript number.
    fn raw(&mut self, v: Val) -> String {
        match v.kind {
            Kind::Float | Kind::Int(..) => v.js,
            _ => {
                let t = self.temp();
                self.tmp -= 1;
                format!("(typeof({t}={})===\"number\"?{t}:$raw({t}))", v.js)
            }
        }
    }

    /// One Lua value.
    fn value(&mut self, e: &Expr) -> R<String> {
        let v = self.expr(e)?;
        Ok(self.boxed(v))
    }

    /// `e` as the contents of a variable or result of kind `k`.
    fn value_as(&mut self, e: &Expr, k: Kind) -> R<String> {
        let v = self.expr(e)?;
        Ok(if k == Kind::Float { self.raw(v) } else { self.boxed(v) })
    }

    /// `e` as text that can be repeated. What it takes to compute goes to
    /// `pre`; the temporaries it uses stay taken.
    fn atom(&mut self, e: &Expr, pre: &mut Vec<String>) -> R<Val> {
        let v = self.expr(e)?;
        if matches!(strip(e), Expr::Local(_) | Expr::Int(_) | Expr::Num(_) | Expr::Str(_) | Expr::Nil | Expr::True | Expr::False)
        {
            return Ok(v);
        }
        Ok(self.hold(v, pre))
    }

    fn hold(&mut self, v: Val, pre: &mut Vec<String>) -> Val {
        let t = self.temp();
        pre.push(format!("{t}={}", v.js));
        val(t, v.kind)
    }

    /// `e` as repeatable text of a Lua value.
    fn atom_value(&mut self, e: &Expr, pre: &mut Vec<String>) -> R<String> {
        let v = self.atom(e, pre)?;
        Ok(self.repeatable(v, e, pre))
    }

    fn repeatable(&mut self, v: Val, e: &Expr, pre: &mut Vec<String>) -> String {
        if v.kind == Kind::Float && !matches!(strip(e), Expr::Num(_)) {
            let b = self.boxed(v);
            return self.hold(val(b, Kind::Num), pre).js;
        }
        self.boxed(v)
    }

    /// The first of two operands. Calls in the second may assign a variable:
    /// one of this very function is read after them, as its register would be,
    /// and any other before.
    fn first_atom(&mut self, e: &Expr, second: &Expr, pre: &mut Vec<String>) -> R<Val> {
        self.first(e, second, pre, Self::atom)
    }

    fn first(&mut self, e: &Expr, second: &Expr, pre: &mut Vec<String>, get: fn(&mut Self, &Expr, &mut Vec<String>) -> R<Val>) -> R<Val> {
        // A read cannot be finished after a call.
        let v = if self.has_call(second) { self.atom(e, pre)? } else { get(self, e, pre)? };
        Ok(match strip(e) {
            Expr::Local(id) if self.c.vars[*id].func != self.func && self.changes(*id) && self.has_call(second) => {
                self.hold(v, pre)
            }
            _ => v,
        })
    }

    /// Whether `e` calls anything that may change a variable or a table.
    /// (Metamethods are not looked for.)
    fn has_call(&self, e: &Expr) -> bool {
        match e {
            Expr::Call(f, args, _) => {
                !self.f.builtin(&self.c.vars, f).is_some_and(|b| b.starts_with("math."))
                    || args.iter().any(|a| self.has_call(a))
            }
            Expr::Method(..) => true,
            Expr::Index(a, b, _) | Expr::Bin(_, a, b, _) => self.has_call(a) || self.has_call(b),
            Expr::Un(_, a, _) | Expr::Paren(a) => self.has_call(a),
            Expr::Table(items, _) => items.iter().any(|i| match i {
                Item::Pos(v) => self.has_call(v),
                Item::Named(k, v) => self.has_call(k) || self.has_call(v),
            }),
            _ => false,
        }
    }

    /// Whether a call may assign `v`.
    fn changes(&self, v: VarId) -> bool {
        self.c.vars[v].assigned && self.c.vars[v].captured
    }

    /// `e` as repeatable text that a `.` may follow.
    fn object(&mut self, e: &Expr, pre: &mut Vec<String>) -> R<String> {
        let v = self.atom(e, pre)?;
        Ok(self.dotted(v, e, pre))
    }

    fn dotted(&mut self, v: Val, e: &Expr, pre: &mut Vec<String>) -> String {
        let js = self.repeatable(v, e, pre);
        if js.starts_with(|c: char| c.is_ascii_digit()) { format!("({js})") } else { js }
    }

    // ---- expressions ----

    fn expr(&mut self, e: &Expr) -> R<Val> {
        let kind = self.f.kind(self.c, e);
        Ok(match e {
            Expr::Nil => val("undefined", kind),
            Expr::True => val("true", kind),
            Expr::False => val("false", kind),
            Expr::Int(v) => val(integer(*v), kind),
            Expr::Num(n) => val(number(*n), kind),
            Expr::Str(s) => val(quote(s), kind),
            Expr::Vararg => val("$va[0]", Kind::Any),
            Expr::Local(v) => match self.c.vars[*v].builtin {
                Some(b) => self.library_value(b),
                None => val(self.name(*v), kind),
            },
            Expr::Global(n, line) => self.global_value(e, n, *line),
            Expr::Paren(e) => self.expr(e)?,
            Expr::Func(id) => val(self.function(*id)?, Kind::Func),
            Expr::Table(items, line) => val(self.table(items, *line, "$M0")?, Kind::Table),
            Expr::Index(o, k, line) => match self.f.builtin(&self.c.vars, e) {
                Some(b) => self.library_value(b),
                None => val(self.index(o, k, *line)?, Kind::Any),
            },
            Expr::Un(op, a, line) => self.unary(*op, a, *line, e)?,
            Expr::Bin(op, a, b, line) => self.binary(*op, a, b, *line, e)?,
            Expr::Call(f, args, _) => {
                if let Some(v) = self.inline(f, args, e)? {
                    return Ok(v);
                }
                let single = self.f.single(self.c, f, args.len());
                let js = self.call(e)?;
                if single {
                    // The library's own functions give whole floats boxed.
                    if kind == Kind::Float && self.f.builtin(&self.c.vars, f).is_some() {
                        return Ok(val(format!("$raw({js})"), kind));
                    }
                    return Ok(val(js, kind));
                }
                val(self.one(js), kind)
            }
            Expr::Method(..) => {
                let js = self.call(e)?;
                val(self.one(js), kind)
            }
        })
    }

    /// The first value of a call's result.
    fn one(&mut self, js: String) -> String {
        let t = self.temp();
        self.tmp -= 1;
        format!("(typeof({t}={js})===\"object\"&&Array.isArray({t})?{t}[0]:{t})")
    }

    fn library_value(&mut self, b: &str) -> Val {
        match b {
            "math.pi" => val("3.141592653589793", Kind::Float),
            "math.huge" => val("Infinity", Kind::Float),
            "math.maxinteger" => val(integer(i64::MAX), Kind::Integer),
            "math.mininteger" => val(integer(i64::MIN), Kind::Integer),
            _ if LIBS.contains(&b) => val(format!("$G.{b}"), Kind::Any),
            _ => val(format!("${}", b.replace('.', "_")), Kind::Any),
        }
    }

    fn global_value(&mut self, e: &Expr, n: &str, line: u32) -> Val {
        if self.f.closed {
            return match self.f.builtin(&self.c.vars, e) {
                Some(b) => self.library_value(b),
                None => val(self.global(n), Kind::Any),
            };
        }
        if n == "_ENV" {
            return val("$G", Kind::Any);
        }
        let s = self.site(line, &[]);
        let p = prop(n.as_bytes(), false);
        let q = quote(n.as_bytes());
        val(format!("($G{p}??$index($G,{q},{s}))"), Kind::Any)
    }

    fn index(&mut self, o: &Expr, k: &Expr, line: u32) -> R<String> {
        let save = self.tmp;
        let mut pre = Vec::new();
        let v = self.read(o, k, line, &mut pre)?;
        self.tmp = save;
        let js = self.boxed(v);
        Ok(seq(pre, js))
    }

    /// `o[k]`, whose text may be undefined for want of a metamethod.
    fn read(&mut self, o: &Expr, k: &Expr, line: u32, pre: &mut Vec<String>) -> R<Val> {
        let s = self.site(line, &[o]);
        let table = self.f.kind(self.c, o) == Kind::Table;
        let t = self.first_atom(o, k, pre)?;
        let t = self.dotted(t, o, pre);
        let mut v = val("", Kind::Any);
        if let Expr::Str(name) = strip(k) {
            v.js = if !table && std::str::from_utf8(name).is_ok_and(|n| PRIMITIVE_NAMES.contains(&n)) {
                format!("(typeof {t}===\"object\"?{t}{}:undefined)", prop(name, false))
            } else {
                format!("{t}{}", prop(name, !table))
            };
            v.otherwise = Some(format!("$index({t},{},{s})", quote(name)));
            return Ok(v);
        }
        let k = match strip(k) {
            Expr::Num(n) if n.fract() == 0.0 && n.abs() < SAFE as f64 => {
                val(integer(*n as i64), Kind::Int(*n as i64, *n as i64))
            }
            k => self.atom(k, pre)?,
        };
        let array = if table { format!("{t}.\u{1d00}[{}]", k.js) } else { format!("{t}?.\u{1d00}?.[{}]", k.js) };
        match k.kind {
            Kind::Int(..) => v.js = array,
            Kind::Str | Kind::Bool | Kind::Float | Kind::Table | Kind::Func | Kind::Nil => {
                let k = self.boxed(k);
                v.js = format!("$index({t},{k},{s})");
                return Ok(v);
            }
            _ => v.js = format!("(typeof {}===\"number\"?{array}:undefined)", k.js),
        }
        v.otherwise = Some(format!("$index({t},{},{s})", k.js));
        Ok(v)
    }

    /// An operand of arithmetic or an order comparison, as repeatable text.
    /// Those test for a number first, so a plain read is enough before that.
    fn operand(&mut self, e: &Expr, pre: &mut Vec<String>) -> R<Val> {
        match strip(e) {
            Expr::Index(o, k, line) if self.f.builtin(&self.c.vars, e).is_none() => {
                let v = self.read(o, k, *line, pre)?;
                let mut held = self.hold(val(v.js, v.kind), pre);
                held.otherwise = v.otherwise;
                Ok(held)
            }
            _ => self.atom(e, pre),
        }
    }

    fn unary(&mut self, op: UnOp, a: &Expr, line: u32, e: &Expr) -> R<Val> {
        let save = self.tmp;
        let kind = self.f.kind(self.c, e);
        let mut pre = Vec::new();
        let js = match op {
            UnOp::Not => return Ok(val(format!("(!{})", self.cond(a)?), Kind::Bool)),
            UnOp::Len => {
                let ka = self.f.kind(self.c, a);
                if ka == Kind::Str {
                    let v = self.value(a)?;
                    return Ok(val(format!("{v}.length"), kind));
                }
                let s = self.site(line, &[a]);
                let t = self.object(a, &mut pre)?;
                format!("({t}?.\u{1d0d}===$M0?{t}.\u{1d00}.length-1:$len({t},{s}))")
            }
            UnOp::Neg => {
                if matches!(kind, Kind::Any | Kind::Num) {
                    return self.fused(e);
                }
                let s = self.site(line, &[a]);
                let v = self.atom(a, &mut pre)?;
                match v.kind {
                    Kind::Float => format!("(-{})", v.js),
                    Kind::Int(lo, hi) if lo > 0 || hi < 0 => format!("(-{})", v.js),
                    Kind::Int(..) => format!("(0-{})", v.js),
                    _ => format!("(typeof {0}===\"number\"&&({0}|0)==={0}?0-{0}:$unm({0},{s}))", v.js),
                }
            }
            UnOp::BNot => {
                let s = self.site(line, &[a]);
                let v = self.atom_value(a, &mut pre)?;
                format!("(typeof {v}===\"number\"&&({v}|0)==={v}?~{v}:$bnot({v},{s}))")
            }
        };
        self.tmp = save;
        Ok(val(seq(pre, js), kind))
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, line: u32, e: &Expr) -> R<Val> {
        use BinOp::*;
        let save = self.tmp;
        let kind = self.f.kind(self.c, e);
        let js = match op {
            Eq | Ne | Lt | Le | Gt | Ge => return Ok(val(self.compare(op, a, b, line)?, Kind::Bool)),
            And | Or => {
                let to = if kind == Kind::Float { kind } else { Kind::Any };
                // `x and y or z` with `y` never false: a plain choice.
                if let (Or, Expr::Bin(And, x, y, _)) = (op, strip(a)) {
                    if self.f.kind(self.c, y).truthy() {
                        let c = self.cond(x)?;
                        let y = self.value_as(y, to)?;
                        let z = self.value_as(b, to)?;
                        return Ok(val(format!("({c}?{y}:{z})"), kind));
                    }
                }
                let left = self.expr(a)?;
                if left.kind.truthy() || left.kind == Kind::Nil {
                    // Only one side can be the value.
                    if (op == Or) == left.kind.truthy() {
                        return Ok(left);
                    }
                    let right = self.expr(b)?;
                    return Ok(val(format!("({},{})", left.js, right.js), right.kind));
                }
                if left.kind == Kind::Bool {
                    let right = self.value(b)?;
                    return Ok(val(format!("({}{}{right})", left.js, if op == And { "&&" } else { "||" }), kind));
                }
                let mut pre = Vec::new();
                let t = match strip(a) {
                    Expr::Local(_) => left.js,
                    _ => self.hold(left, &mut pre).js,
                };
                let right = self.value(b)?;
                let none = format!("{t}===undefined||{t}===false");
                seq(pre, if op == And { format!("({none}?{t}:{right})") } else { format!("({none}?{right}:{t})") })
            }
            Concat => self.concat(e, line)?,
            _ => {
                if matches!(kind, Kind::Any | Kind::Num) && matches!(op, Add | Sub | Mul | Div | Pow) {
                    return self.fused(e);
                }
                let s = self.site(line, &[a, b]);
                let mut pre = Vec::new();
                let x = self.first(a, b, &mut pre, Self::operand)?;
                let y = self.operand(b, &mut pre)?;
                let js = self.arith(op, x, y, s, kind);
                seq(pre, js)
            }
        };
        self.tmp = save;
        Ok(val(js, kind))
    }

    /// `x op y` for repeatable operands.
    fn arith(&mut self, op: BinOp, x: Val, y: Val, s: u64, kind: Kind) -> String {
        use BinOp::*;
        let j = js_op(op);
        let zero = |k: Kind| !matches!(k, Kind::Int(lo, hi) if lo > 0 || hi < 0);
        let neg = |k: Kind| !matches!(k, Kind::Int(lo, _) if lo >= 0);
        if kind == Kind::Float {
            let (a, b) = (self.raw(x), self.raw(y));
            return match op {
                Pow if b == "2.0" || b == "2" => format!("({a}*{a})"),
                Pow => format!("Math.pow({a},{b})"),
                Mod => format!("$fmod({a},{b})"),
                IDiv => format!("$floor({a}/{b})"),
                _ => format!("({a}{j}{b})"),
            };
        }
        // A product or remainder of integers must not be a negative zero.
        let plus = match op {
            Mul if (zero(x.kind) && neg(y.kind)) || (zero(y.kind) && neg(x.kind)) => "+0",
            _ => "",
        };
        if let (Kind::Int(..), Kind::Int(xl, _), Kind::Int(yl, yh)) = (kind, x.kind, y.kind) {
            match op {
                Add | Sub | Mul => return format!("({}{j}{}{plus})", x.js, y.js),
                Mod if xl >= 0 && yl > 0 => return format!("({}%{})", x.js, y.js),
                IDiv if yl > 0 && xl >= 0 && in_i32(x.kind) => return format!("({}/{}|0)", x.js, y.js),
                IDiv if yl > 0 => return self.floor(&format!("{}/{}", x.js, y.js), in_i32(x.kind)),
                BAnd if in_i32(x.kind) && in_i32(y.kind) => return format!("({}&{})", x.js, y.js),
                Shr if in_i32(x.kind) && xl >= 0 && yl >= 0 && yh < 32 => return format!("({}>>>{})", x.js, y.js),
                _ => {}
            }
        }
        // The checks under which plain arithmetic is right.
        let mut checks = Vec::new();
        let mut wide = false;
        let bits = matches!(op, BAnd | BOr | BXor | Shl | Shr);
        let small = bits || matches!(op, Mod | IDiv);
        if small && (x.kind == Kind::Float || y.kind == Kind::Float) {
            let (x, y) = (self.boxed(x), self.boxed(y));
            return format!("{}({x},{y},{s})", helper(op));
        }
        for v in [&x, &y] {
            match v.kind {
                k if in_i32(k) => {}
                Kind::Int(..) if !small => wide = true,
                Kind::Integer if !small => {
                    wide = true;
                    checks.push(format!("typeof {}===\"number\"", v.js));
                }
                Kind::Int(..) => checks.push(format!("({0}|0)==={0}", v.js)),
                _ => checks.push(format!("typeof {0}===\"number\"&&({0}|0)==={0}", v.js)),
            }
        }
        let (a, b) = (x.js.clone(), y.js.clone());
        let t = self.temp();
        let fast = match op {
            Add | Sub if !wide => format!("{a}{j}{b}"),
            Add | Sub | Mul => {
                let tiny = |k: Kind| matches!(k, Kind::Int(lo, hi) if lo > -(1 << 21) && hi < 1 << 21);
                if op == Mul && !wide && (tiny(x.kind) || tiny(y.kind)) {
                    format!("{a}*{b}{plus}")
                } else {
                    // Which way the result may leave the range of exact numbers.
                    let up = matches!((op, y.kind), (Add, Kind::Int(lo, _)) if lo >= 0) || matches!((op, y.kind), (Sub, Kind::Int(_, hi)) if hi <= 0);
                    let down = matches!((op, y.kind), (Sub, Kind::Int(lo, _)) if lo >= 0) || matches!((op, y.kind), (Add, Kind::Int(_, hi)) if hi <= 0);
                    checks.push(match (up, down) {
                        (true, _) => format!("({t}={a}{j}{b})<={MAX}"),
                        (_, true) => format!("({t}={a}{j}{b})>=-{MAX}"),
                        _ => format!("({t}={a}{j}{b}{plus})<={MAX}&&{t}>=-{MAX}"),
                    });
                    t.clone()
                }
            }
            Mod | IDiv => {
                if !matches!(y.kind, Kind::Int(lo, _) if lo > 0) {
                    checks.push(format!("{b}>0"));
                }
                if op == IDiv {
                    self.floor(&format!("{a}/{b}"), true)
                } else {
                    format!("(({t}={a}%{b})<0?{t}+{b}:{t}+0)")
                }
            }
            BAnd | BOr | BXor => format!("{a}{j}{b}"),
            Shr => {
                checks.push(format!("{a}>=0&&{b}>=0&&{b}<32"));
                format!("{a}>>>{b}")
            }
            Shl => {
                checks.push(format!("{a}>=0&&{b}>=0&&{b}<22"));
                format!("{a}*(1<<{b})")
            }
            _ => String::new(),
        };
        self.tmp -= 1;
        let (x, y) = (self.boxed(x), self.boxed(y));
        let slow = format!("{}({x},{y},{s})", helper(op));
        if fast.is_empty() {
            return slow;
        }
        if checks.is_empty() {
            return format!("({fast})");
        }
        format!("({}?{fast}:{slow})", checks.join("&&"))
    }

    /// `+ - * / ^` on numbers of any kind. Nested ones are one computation in
    /// plain numbers with one check at the end: a fraction can only come from
    /// floats, and small integers that stay in range give an integer. Anything
    /// else is done again step by step.
    fn fused(&mut self, e: &Expr) -> R<Val> {
        let save = self.tmp;
        let m = self.fuse_all(e)?;
        self.tmp = save;
        let js = format!("({}?{}:{})", m.checks.join("&&"), m.result, m.slow);
        Ok(val(seq(m.pre, js), self.f.kind(self.c, e)))
    }

    fn fuse_all(&mut self, e: &Expr) -> R<Fused> {
        let mut m = Fused::default();
        let (raw, slow, float) = self.fuse(e, 0, &mut m)?;
        let t = self.temp();
        let plus = if m.product { "+0" } else { "" };
        let test = if float {
            fraction(&t)
        } else {
            if m.product {
                m.small.push(format!("{t}<={MAX}&&{t}>=-{MAX}"));
            }
            let small = if m.small.is_empty() { "true".into() } else { m.small.join("&&") };
            format!("({}||{small})", fraction(&t))
        };
        m.checks.push(format!("({t}={raw}{plus},{test})"));
        m.result = t;
        m.slow = slow;
        Ok(m)
    }

    /// The fast text, the slow text, and whether the value must be a float.
    /// `depth` is 0 for the whole, 1 for a term of it, 2 further in.
    fn fuse(&mut self, e: &Expr, depth: u32, m: &mut Fused) -> R<(String, String, bool)> {
        use BinOp::*;
        let kind = self.f.kind(self.c, e);
        let open = matches!(kind, Kind::Any | Kind::Num);
        let before = std::mem::take(&mut m.product);
        let (raw, slow, float) = match e {
            Expr::Paren(i) if !is_multi(i) => {
                m.product = before;
                return self.fuse(i, depth, m);
            }
            Expr::Bin(op @ (Add | Sub | Mul | Div | Pow), a, b, line) if open => {
                let s = self.site(*line, &[a, b]);
                let below = if depth == 0 && matches!(op, Add | Sub) { 1 } else { 2 };
                // The operands are read before any operation runs. A call in
                // the second must find the first complete.
                let ((ra, sa, fa), (rb, sb, fb)) = if self.has_call(b) {
                    let x = self.first_atom(a, b, &mut m.pre)?;
                    (self.leaf(x, m), self.leaf_of(b, m)?)
                } else {
                    (self.fuse(a, below, m)?, self.fuse(b, below, m)?)
                };
                let slow = format!("{}({sa},{sb},{s})", helper(*op));
                if *op == Pow {
                    let square = rb == "2" && !ra.contains(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'));
                    let raw = if square { format!("({ra}*{ra})") } else { format!("Math.pow({ra},{rb})") };
                    m.product = before;
                    return Ok((raw, slow, true));
                }
                m.product |= *op == Mul;
                (format!("({ra}{}{rb})", js_op(*op)), slow, fa || fb || *op == Div)
            }
            Expr::Un(UnOp::Neg, a, line) if open => {
                let s = self.site(*line, &[a]);
                let (ra, sa, fa) = self.fuse(a, depth, m)?;
                m.product = true;
                return Ok((format!("(-{ra})"), format!("$unm({sa},{s})"), fa));
            }
            _ => {
                m.product = before;
                return self.leaf_of(e, m);
            }
        };
        let product = m.product;
        m.product |= before;
        if depth == 0 || float {
            return Ok((raw, slow, float));
        }
        // Integers may meet here, and theirs wrap around. When the whole has
        // a fraction, neither of its terms can be that large.
        if depth == 1 && !product {
            return Ok((raw, slow, false));
        }
        let t = self.temp();
        if depth == 1 {
            m.small.push(format!("{t}<={MAX}&&{t}>=-{MAX}"));
            return Ok((format!("({t}={raw})"), slow, false));
        }
        m.checks.push(format!("({t}={raw})<={MAX}&&{t}>=-{MAX}"));
        Ok((t, slow, false))
    }

    fn leaf_of(&mut self, e: &Expr, m: &mut Fused) -> R<(String, String, bool)> {
        let v = self.operand(e, &mut m.pre)?;
        Ok(self.leaf(v, m))
    }

    fn leaf(&mut self, v: Val, m: &mut Fused) -> (String, String, bool) {
        if !matches!(v.kind, Kind::Int(..) | Kind::Float) {
            let test = format!("typeof {}===\"number\"", v.js);
            if !m.checks.contains(&test) {
                m.checks.push(test);
            }
        }
        if !in_i32(v.kind) {
            let test = format!("({0}|0)==={0}", v.js);
            if !m.small.contains(&test) {
                m.small.push(test);
            }
        }
        (v.js.clone(), self.boxed(v.clone()), v.kind == Kind::Float)
    }

    fn compare(&mut self, op: BinOp, a: &Expr, b: &Expr, line: u32) -> R<String> {
        use BinOp::*;
        let save = self.tmp;
        let (ka, kb) = (self.f.kind(self.c, a), self.f.kind(self.c, b));
        let plain = |k: Kind| matches!(k, Kind::Int(..) | Kind::Float);
        let mut pre = Vec::new();
        let js = if matches!(op, Eq | Ne) {
            let not = op == Ne;
            if let Some(js) = self.type_test(a, b)?.or(self.type_test(b, a)?) {
                return Ok(if not { format!("(!{js})") } else { js });
            }
            let same = |k: Kind| matches!(k, Kind::Nil | Kind::Bool | Kind::Str | Kind::Func);
            if same(ka) || same(kb) || (plain(ka) && plain(kb)) {
                let (x, y) = (self.expr(a)?, self.expr(b)?);
                let (x, y) = if plain(ka) && plain(kb) { (x.js, y.js) } else { (self.boxed(x), self.boxed(y)) };
                return Ok(format!("({x}{}{y})", if not { "!==" } else { "===" }));
            }
            let x = self.first_atom(a, b, &mut pre)?;
            let x = self.repeatable(x, a, &mut pre);
            let y = self.atom_value(b, &mut pre)?;
            let test = match (ka, kb) {
                (Kind::Int(..), _) => format!("{x}==={y}||typeof {y}===\"object\"&&$eq({x},{y})"),
                (_, Kind::Int(..)) => format!("{x}==={y}||typeof {x}===\"object\"&&$eq({x},{y})"),
                _ => format!("{x}==={y}||(typeof {x}===\"object\"||typeof {x}!==typeof {y})&&$eq({x},{y})"),
            };
            format!("({}({test}))", if not { "!" } else { "" })
        } else {
            let s = self.site(line, &[]);
            let x = self.first(a, b, &mut pre, Self::operand)?;
            let y = self.operand(b, &mut pre)?;
            let checks: Vec<String> =
                [&x, &y].iter().filter(|v| !plain(v.kind)).map(|v| format!("typeof {}===\"number\"", v.js)).collect();
            let fast = format!("{}{}{}", x.js, js_op(op), y.js);
            if checks.is_empty() {
                format!("({fast})")
            } else {
                let (x, y) = (self.boxed(x), self.boxed(y));
                let slow = match op {
                    Lt => format!("$lt({x},{y},{s})"),
                    Le => format!("$le({x},{y},{s})"),
                    Gt => format!("$lt({y},{x},{s})"),
                    _ => format!("$le({y},{x},{s})"),
                };
                format!("({}?{fast}:{slow})", checks.join("&&"))
            }
        };
        self.tmp = save;
        Ok(seq(pre, js))
    }

    /// `type(x) == "name"`
    fn type_test(&mut self, call: &Expr, name: &Expr) -> R<Option<String>> {
        let (Expr::Call(f, args, _), Some(name)) = (strip(call), field(name)) else { return Ok(None) };
        if args.len() != 1 || is_multi(&args[0]) || self.f.builtin(&self.c.vars, f) != Some("type") {
            return Ok(None);
        }
        let save = self.tmp;
        let mut pre = Vec::new();
        let x = self.atom_value(&args[0], &mut pre)?;
        let js = match name {
            "nil" => format!("({x}===undefined)"),
            "string" | "function" | "boolean" => format!("(typeof {x}===\"{name}\")"),
            "number" => format!("(typeof {x}===\"number\"||typeof {x}!==\"string\"&&$type({x})===\"number\")"),
            "table" => format!("(typeof {x}===\"object\"&&{x}.\u{1d00}!==undefined)"),
            _ => format!("($type({x})==={})", quote(name.as_bytes())),
        };
        self.tmp = save;
        Ok(Some(seq(pre, js)))
    }

    fn concat(&mut self, e: &Expr, line: u32) -> R<String> {
        fn chain<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
            match e {
                Expr::Bin(BinOp::Concat, a, b, _) => {
                    out.push(a);
                    chain(b, out);
                }
                e => out.push(e),
            }
        }
        let save = self.tmp;
        let mut parts = Vec::new();
        chain(e, &mut parts);
        let s = self.site(line, &parts);
        let mut pre = Vec::new();
        let (mut checks, mut fast, mut slow) = (Vec::new(), Vec::new(), Vec::new());
        let last_call = parts.iter().rposition(|p| self.has_call(p)).unwrap_or(0);
        for (i, p) in parts.into_iter().enumerate() {
            let mut v = self.atom_value(p, &mut pre)?;
            // All are read in order.
            if matches!(strip(p), Expr::Local(id) if i < last_call && self.changes(*id)) {
                v = self.hold(val(v, Kind::Any), &mut pre).js;
            }
            match self.f.kind(self.c, p) {
                Kind::Str => fast.push(v.clone()),
                Kind::Int(..) => fast.push(format!("(\"\"+{v})")),
                Kind::Float | Kind::Num | Kind::Integer => fast.push(format!("$nstr({v})")),
                _ => {
                    checks.push(format!("(typeof {v}===\"string\"||typeof {v}===\"number\")"));
                    fast.push(format!("(typeof {v}===\"string\"?{v}:$nstr({v}))"));
                }
            }
            slow.push(v);
        }
        self.tmp = save;
        let fast = fast.join("+");
        let js = if checks.is_empty() {
            format!("({fast})")
        } else {
            format!("({}?{fast}:$concat([{}],{s}))", checks.join("&&"), slow.join(","))
        };
        Ok(seq(pre, js))
    }

    /// `e` as a JavaScript condition.
    fn cond(&mut self, e: &Expr) -> R<String> {
        match strip(e) {
            Expr::Nil | Expr::False => return Ok("false".into()),
            Expr::True | Expr::Int(_) | Expr::Num(_) | Expr::Str(_) => return Ok("true".into()),
            Expr::Un(UnOp::Not, a, _) => return Ok(format!("(!{})", self.cond(a)?)),
            Expr::Bin(op @ (BinOp::And | BinOp::Or), a, b, _) => {
                let (a, b) = (self.cond(a)?, self.cond(b)?);
                return Ok(format!("({a}{}{b})", if *op == BinOp::And { "&&" } else { "||" }));
            }
            _ => {}
        }
        let v = self.expr(e)?;
        if v.kind == Kind::Bool {
            return Ok(v.js);
        }
        if v.kind.truthy() {
            return Ok(format!("({},true)", v.js));
        }
        if matches!(strip(e), Expr::Local(_)) {
            return Ok(format!("({0}!==undefined&&{0}!==false)", v.js));
        }
        let t = self.temp();
        self.tmp -= 1;
        Ok(format!("(({t}={})!==undefined&&{t}!==false)", v.js))
    }

    /// A table constructor whose metatable record is `meta`.
    fn table(&mut self, items: &[Item], line: u32, meta: &str) -> R<String> {
        let shape = std::mem::take(&mut self.shape);
        let mut array = Vec::new();
        let mut named = String::new();
        let mut keyed = Vec::new();
        let mut have = HashSet::new();
        let mut open = None;
        let mut tail_nil = false;
        for (i, item) in items.iter().enumerate() {
            match item {
                Item::Pos(v) if i + 1 == items.len() && is_multi(v) => open = Some(self.multi(v)?),
                Item::Pos(v) => {
                    let k = self.f.kind(self.c, v);
                    tail_nil = !(k.truthy() || k == Kind::Bool);
                    array.push(self.value(v)?);
                }
                Item::Named(k, v) => match strip(k) {
                    Expr::Str(k) => {
                        // Two fields of one name cannot share an object.
                        let v = self.value(v)?;
                        have.insert(k.clone());
                        let _ = write!(named, ",{}:{v}", Self::key(k));
                    }
                    k => {
                        let (k, v) = (self.value(k)?, self.value(v)?);
                        keyed.push(format!("{k},{v}"));
                    }
                },
            }
        }
        for n in shape {
            if !have.contains(n.as_bytes()) {
                let _ = write!(named, ",{}:undefined", Self::key(n.as_bytes()));
            }
        }
        let array = match (&open, array.is_empty()) {
            (None, true) => "$E".to_owned(),
            _ => {
                array.insert(0, "undefined".into());
                let a = format!("[{}]", array.join(","));
                match open {
                    Some(m) => format!("$app({a},{m})"),
                    None if tail_nil => format!("$trim({a})"),
                    None => a,
                }
            }
        };
        let t = format!("{{\u{1d00}:{array},\u{29c}:null,\u{1d0d}:{meta}{named}}}");
        if keyed.is_empty() {
            return Ok(format!("({t})"));
        }
        let s = self.site(line, &[]);
        Ok(format!("$keyed({t},[{}],{s})", keyed.join(",")))
    }

    /// A field name in an object literal.
    fn key(name: &[u8]) -> String {
        match prop(name, false) {
            p if p.starts_with('.') => p[1..].to_owned(),
            _ => quote(name),
        }
    }

    // ---- calls ----

    /// All values of `e`: one value, or an array.
    fn multi(&mut self, e: &Expr) -> R<String> {
        match e {
            Expr::Vararg => Ok("$va".into()),
            Expr::Call(f, ..) => {
                let js = self.call(e)?;
                // A function whose callers are all known may give a plain number.
                if self.f.kind(self.c, e) == Kind::Float && self.f.builtin(&self.c.vars, f).is_none() {
                    return Ok(self.boxed(val(js, Kind::Float)));
                }
                Ok(js)
            }
            Expr::Method(..) => self.call(e),
            e => self.value(e),
        }
    }

    /// The arguments of a call, as texts, and the open last one apart.
    /// `fixed` is the number of parameters of a known function.
    fn args(&mut self, args: &[Expr], kinds: &[Kind], fixed: Option<usize>) -> R<(Vec<String>, Option<Several>)> {
        let mut out = Vec::new();
        let held = match args.last() {
            Some(Expr::Call(..) | Expr::Method(..)) => (0..args.len() + 2).map(|_| self.temp()).collect(),
            _ => Vec::new(),
        };
        for (i, a) in args.iter().enumerate() {
            let last = i + 1 == args.len();
            if last && is_multi(a) && !fixed.is_some_and(|n| i + 1 >= n) {
                if let Expr::Call(f, x, _) = a {
                    if self.f.single(self.c, f, x.len()) {
                        out.push(self.value(a)?);
                        continue;
                    }
                }
                return Ok((out, Some(Several { js: self.multi(a)?, held })));
            }
            let k = kinds.get(i).copied().unwrap_or(Kind::Any);
            out.push(self.value_as(a, k)?);
        }
        Ok((out, None))
    }

    /// Writes a call with the position set after the arguments are computed.
    fn invoke(&mut self, callee: &str, mut args: Vec<String>, open: Option<Several>, site: Option<u64>, quiet_args: bool) -> String {
        if let Some(m) = open {
            if m.js != "$va" {
                let mut out = Vec::new();
                let (f, t) = self.spread(callee, &mut args, m, site, &mut out);
                let more = args.iter().map(|a| format!("{a},")).collect::<String>();
                return format!("({},Array.isArray({t})?{f}({more}...{t}):{f}({more}{t}))", out.join(","));
            }
            args.push("...$va".into());
            if let (Some(s), false) = (site, quiet_args) {
                *args.last_mut().unwrap() = format!("...($L={s},$va)");
                return format!("{callee}({})", args.join(","));
            }
        }
        let Some(s) = site else { return format!("{callee}({})", args.join(",")) };
        if let (Some(last), false) = (args.last_mut(), quiet_args) {
            let t = self.temp();
            self.tmp -= 1;
            *last = format!("({t}={last},$L={s},{t})");
            return format!("{callee}({})", args.join(","));
        }
        format!("($L={s},{callee}({}))", args.join(","))
    }

    /// Puts the parts of a call with an open last argument in variables, as
    /// that is usually one value and spreading it would cost an array.
    fn spread(&mut self, callee: &str, args: &mut [String], m: Several, site: Option<u64>, out: &mut Vec<String>) -> (String, String) {
        let mut held = m.held.into_iter();
        let mut keep = |js: &str, plain: bool| {
            if plain {
                return js.to_owned();
            }
            let t = held.next().unwrap();
            out.push(format!("{t}={js}"));
            t
        };
        let name = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '.';
        let f = keep(callee, callee.contains('$') && callee.chars().all(name));
        for a in args.iter_mut() {
            *a = keep(a, a.starts_with(|c: char| c == '"' || c.is_ascii_digit()) && !a.contains('('));
        }
        let t = held.next().unwrap();
        out.push(format!("{t}={}", m.js));
        out.extend(site.map(|s| format!("$L={s}")));
        (f, t)
    }

    /// The function a call reaches, as text to call. `None` for the position
    /// when it is not needed.
    fn call(&mut self, e: &Expr) -> R<String> {
        self.call_from(e, None)
    }

    /// With `tail`, the call is the value of a `return`: what comes before it
    /// is written there, and the text is a plain call of a variable, which
    /// the engine makes in the frame of the caller.
    fn call_from(&mut self, e: &Expr, tail: Option<&mut String>) -> R<String> {
        let save = self.tmp;
        let tail = if self.gen { None } else { tail };
        let js = match e {
            Expr::Method(o, m, args, line) => self.method(o, m, args, *line, tail)?,
            Expr::Call(f, args, line) => self.plain_call(f, args, *line, tail)?,
            _ => unreachable!("not a call"),
        };
        self.tmp = save;
        Ok(js)
    }

    /// Writes `return callee(args)` up to the call itself.
    fn tail_call(&mut self, out: &mut String, callee: String, args: Vec<String>, open: Option<Several>, at: Option<u64>, quiet: bool) -> String {
        if open.as_ref().is_some_and(|m| m.js != "$va") {
            let (mut args, mut parts) = (args, Vec::new());
            let (f, t) = self.spread(&callee, &mut args, open.unwrap(), at, &mut parts);
            let more = args.iter().map(|a| format!("{a},")).collect::<String>();
            let _ = write!(out, "{};if(Array.isArray({t}))return {f}({more}...{t});", parts.join(";"));
            return format!("{f}({more}{t})");
        }
        let t = self.temp();
        let _ = write!(out, "{t}={callee};");
        match at {
            Some(s) if quiet && open.is_none() => {
                let _ = write!(out, "$L={s};");
                self.invoke(&t, args, open, None, true)
            }
            at => self.invoke(&t, args, open, at, quiet),
        }
    }

    fn plain_call(&mut self, f: &Expr, args: &[Expr], line: u32, tail: Option<&mut String>) -> R<String> {
        let quiet = !args.iter().any(|a| self.has_call(a));
        if let Some(b) = self.f.builtin(&self.c.vars, f) {
            if !LIBS.contains(&b) && !b.starts_with("math.pi") && library(b).is_some() {
                return self.library_call(b, args, line, quiet);
            }
        }
        let what = self.describe(f);
        let s = self.call_site(line, what, args);
        if let Some(id) = self.f.fixed(self.c, f) {
            let target = &self.c.funcs[id];
            let kinds: Vec<Kind> = target.params.iter().map(|p| self.c.vars[*p].kind).collect();
            let count = (!target.vararg).then_some(target.params.len());
            let at = target.blames_caller.then_some(s);
            let callee = match strip(f) {
                Expr::Global(n, _) => {
                    let g = self.global(n);
                    format!("(typeof {g}===\"function\"?{g}:$callable({g},{s}))")
                }
                Expr::Local(v) => self.name(*v),
                f => format!("({})", self.value(f)?),
            };
            let (args, open) = self.args(args, &kinds, count)?;
            if self.gen && target.yields {
                return Ok(format!("(yield*{})", self.invoke(&format!("{callee}.\u{262}"), args, open, at, quiet)));
            }
            return Ok(match tail {
                Some(out) if callee.starts_with('(') => self.tail_call(out, callee, args, open, at, quiet),
                _ => self.invoke(&callee, args, open, at, quiet),
            });
        }
        let mut pre = Vec::new();
        if self.c.funcs[self.func].blames_caller && names_error(self.c, f) {
            pre.push("$B=$C".into());
        }
        let v = self.expr(f)?;
        let t = match strip(f) {
            Expr::Local(_) => {
                if !pre.is_empty() {
                    // What is tested is the last of them.
                    pre.push(v.js.clone());
                }
                v.js
            }
            _ => self.hold(v, &mut pre).js,
        };
        if self.gen {
            return self.suspendable(t, pre, vec![], args, s);
        }
        let callee = match (!pre.is_empty()).then(|| pre.join(",")) {
            Some(p) => format!("(typeof({p})===\"function\"?{t}:$callable({t},{s}))"),
            None => format!("(typeof {t}===\"function\"?{t}:$callable({t},{s}))"),
        };
        if let Some(out) = tail {
            // The callee is found before the arguments are computed.
            let t = self.temp();
            let _ = write!(out, "{t}={callee};");
            let (args, open) = self.args(args, &[], None)?;
            return Ok(self.tail_call(out, t, args, open, Some(s), quiet));
        }
        let (args, open) = self.args(args, &[], None)?;
        Ok(self.invoke(&callee, args, open, Some(s), quiet))
    }

    /// A call inside a generator of a function that may suspend it.
    fn suspendable(&mut self, f: String, mut pre: Vec<String>, first: Vec<String>, args: &[Expr], s: u64) -> R<String> {
        let mut list = first;
        for (i, a) in args.iter().enumerate() {
            if i + 1 == args.len() && is_multi(a) {
                let m = self.multi(a)?;
                let t = self.hold(val(m, Kind::Any), &mut pre).js;
                pre.push(format!("Array.isArray({t})||({t}=[{t}])"));
                list.push(format!("...{t}"));
            } else {
                let v = self.value(a)?;
                list.push(self.hold(val(v, Kind::Any), &mut pre).js);
            }
        }
        let list = list.join(",");
        let g = self.temp();
        pre.push(format!("{g}=typeof {f}===\"function\"?{f}:$callable({f},{s}),$L={s}"));
        Ok(seq(pre, format!("({g}.\u{262}===undefined?{g}({list}):yield*{g}.\u{262}({list}))")))
    }

    fn method(&mut self, o: &Expr, m: &str, args: &[Expr], line: u32, tail: Option<&mut String>) -> R<String> {
        let what = format!("{}|method '{m}'", self.describe(o));
        let s = self.call_site(line, what, args);
        let quiet = !args.iter().any(|a| self.has_call(a));
        let mut pre = Vec::new();
        let o = self.object(o, &mut pre)?;
        let f = self.temp();
        let p = prop(m.as_bytes(), false);
        let q = prop(m.as_bytes(), true);
        let found = if PRIMITIVE_NAMES.contains(&m) {
            format!("typeof {o}===\"object\"?{o}{p}??{o}.\u{1d0d}?.\u{26a}{p}:undefined")
        } else {
            format!("{o}{q}??{o}?.\u{1d0d}?.\u{26a}{p}")
        };
        let mut callee = format!("(typeof({f}={found})===\"function\"?{f}:$method({o},{},{s}))", quote(m.as_bytes()));
        if STRING_METHODS.contains(&m) {
            let on_string = if self.f.closed && !self.f.is_escaped("string") {
                format!("$string_{m}")
            } else {
                format!("$S.{m}")
            };
            callee = format!("(typeof {o}===\"string\"?{on_string}:{callee})");
        }
        if self.gen {
            pre.push(format!("{f}={callee}"));
            return self.suspendable(f, pre, vec![o], args, s);
        }
        if let Some(out) = tail {
            for p in std::mem::take(&mut pre) {
                let _ = write!(out, "{p};");
            }
            let _ = write!(out, "{f}={callee};");
            callee = f;
        }
        let (rest, open) = self.args(args, &[], None)?;
        let alone = rest.is_empty();
        let mut list = vec![o];
        list.extend(rest);
        let js = self.invoke(&callee, list, open, Some(s), quiet || alone);
        Ok(seq(pre, js))
    }

    fn library_call(&mut self, b: &'static str, args: &[Expr], line: u32, quiet: bool) -> R<String> {
        let name = format!("${}", b.replace('.', "_"));
        if self.gen {
            match b {
                "coroutine.yield" => {
                    let v = match args {
                        [] => "$0".to_owned(),
                        [a] => self.multi(a)?,
                        _ => self.list(args)?,
                    };
                    return Ok(format!("(yield {v})"));
                }
                "coroutine.isyieldable" if args.is_empty() => return Ok("($running!==null&&!$driven)".into()),
                "pcall" | "xpcall" => {
                    let s = self.call_site(line, String::new(), args);
                    let (args, open) = self.args(args, &[], None)?;
                    return Ok(format!("(yield*{})", self.invoke(&format!("{name}.\u{262}"), args, open, Some(s), quiet)));
                }
                _ => {}
            }
        }
        let s = self.call_site(line, String::new(), args);
        match (b, args) {
            ("error", [_] | [_, _]) if !args.iter().any(is_multi) => {
                let v = self.value(&args[0])?;
                let level = match args.get(1) {
                    Some(l) => self.value(l)?,
                    None => "1".into(),
                };
                let caller = if self.c.funcs[self.func].blames_caller { "$C" } else { "-1" };
                return Ok(format!("$fail({v},{level},{s},{caller})"));
            }
            ("table.insert", [t, v]) if !is_multi(v) => {
                let (t, v) = (self.value(t)?, self.value(v)?);
                return Ok(format!("$insert({t},{v},{s})"));
            }
            ("select", [n, Expr::Vararg]) => {
                if field(n) == Some("#") {
                    return Ok("$va.length".into());
                }
                let n = self.value(n)?;
                return Ok(format!("($L={s},$rest({n},$va))"));
            }
            _ => {}
        }
        let at = (!QUIET.contains(&b)).then_some(s);
        let (args, open) = self.args(args, &[], None)?;
        Ok(self.invoke(&name, args, open, at, quiet))
    }

    /// Library functions with a shorter form when one value is wanted.
    fn inline(&mut self, f: &Expr, args: &[Expr], e: &Expr) -> R<Option<Val>> {
        let Some(b) = self.f.builtin(&self.c.vars, f) else { return Ok(None) };
        let kind = self.f.kind(self.c, e);
        if args.is_empty() {
            return Ok((b == "math.random").then(|| val("$random()", Kind::Float)));
        }
        let Expr::Call(_, _, line) = e else { return Ok(None) };
        let save = self.tmp;
        let mut pre = Vec::new();
        let s = self.call_site(*line, String::new(), args);
        let js = match (b, args.len()) {
            ("math.floor" | "math.ceil", 1) => {
                let v = self.atom(&args[0], &mut pre)?;
                if matches!(v.kind, Kind::Int(..)) {
                    v.js
                } else {
                    let t = self.temp();
                    let check = if v.kind == Kind::Float { String::new() } else { format!("typeof {}===\"number\"&&", v.js) };
                    let x = v.js.clone();
                    let slow = self.boxed(v);
                    let name = b.replace('.', "_");
                    let step = if b == "math.floor" { format!(">{x}?{t}-1") } else { format!("<{x}?{t}+1") };
                    format!("({check}{x}<2147483647&&{x}>=-2147483648?({t}={x}|0){step}:{t}:($L={s},${name}({slow})))")
                }
            }
            ("math.abs", 1) => {
                let v = self.atom(&args[0], &mut pre)?;
                match v.kind {
                    Kind::Int(..) | Kind::Float => format!("Math.abs({})", v.js),
                    _ => format!("(typeof {0}===\"number\"?Math.abs({0}):($L={s},$math_abs({0})))", v.js),
                }
            }
            ("math.sqrt" | "math.sin" | "math.cos" | "math.tan" | "math.exp" | "math.log" | "math.asin" | "math.acos", 1) => {
                let short = &b[5..];
                let v = self.atom(&args[0], &mut pre)?;
                match v.kind {
                    Kind::Int(..) | Kind::Float => format!("Math.{short}({})", v.js),
                    _ => format!("Math.{short}(typeof {0}===\"number\"?{0}:$real({0},\"{short}\",{s}))", v.js),
                }
            }
            ("math.max" | "math.min", 2) => {
                let a = self.atom(&args[0], &mut pre)?;
                let b2 = self.atom(&args[1], &mut pre)?;
                let test = if b == "math.max" { format!("{}<{}", a.js, b2.js) } else { format!("{1}<{0}", a.js, b2.js) };
                let plain = |k: Kind| matches!(k, Kind::Int(..) | Kind::Float);
                let checks: Vec<String> = [&a, &b2]
                    .iter()
                    .filter(|v| !plain(v.kind))
                    .map(|v| format!("typeof {}===\"number\"", v.js))
                    .collect();
                let (x, y) = if kind == Kind::Float { (a.js, b2.js) } else { (self.boxed(a), self.boxed(b2)) };
                if checks.is_empty() {
                    format!("({test}?{y}:{x})")
                } else {
                    let name = b.replace('.', "_");
                    format!("({}?{test}?{y}:{x}:($L={s},${name}({x},{y})))", checks.join("&&"))
                }
            }
            ("tostring", 1) => {
                let v = self.atom_value(&args[0], &mut pre)?;
                match self.f.kind(self.c, &args[0]) {
                    Kind::Str => v,
                    Kind::Int(..) => format!("(\"\"+{v})"),
                    _ => format!("(typeof {v}===\"string\"?{v}:$tostring({v}))"),
                }
            }
            ("select", 2) if matches!(args[1], Expr::Vararg) => match &args[0] {
                Expr::Int(n) if *n > 0 => format!("$va[{}]", n - 1),
                n if field(n) == Some("#") => "$va.length".into(),
                n => {
                    let n = self.value(n)?;
                    format!("$rest1({n},$va,{s})")
                }
            },
            ("assert", n) if !is_multi(&args[n - 1]) && n < 3 => {
                let x = self.atom_value(&args[0], &mut pre)?;
                let m = match args.get(1) {
                    Some(m) => format!(",{}", self.atom_value(m, &mut pre)?),
                    None => String::new(),
                };
                format!("({x}!==undefined&&{x}!==false?{x}:$assert({x}{m}))")
            }
            ("setmetatable", 2) => match (strip(&args[0]), strip(&args[1])) {
                (Expr::Table(items, line), mt @ (Expr::Local(_) | Expr::Global(..))) => {
                    let mt = self.value(mt)?;
                    self.table(items, *line, &format!("({mt}?.\u{1d18}??$record({mt},{s}))"))?
                }
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        self.tmp = save;
        Ok(Some(val(seq(pre, js), kind)))
    }

    /// The values of `list` as one array.
    fn list(&mut self, list: &[Expr]) -> R<String> {
        let (args, open) = self.args(list, &[], None)?;
        Ok(match open {
            Some(m) if args.is_empty() => format!("$arr({})", m.js),
            Some(m) => format!("$app([{}],{})", args.join(","), m.js),
            None => format!("[{}]", args.join(",")),
        })
    }

    // ---- functions ----

    fn function(&mut self, id: FuncId) -> R<String> {
        let c = self.c;
        let js = self.closure(id)?;
        let cells = c.funcs[id].free.iter().filter(|v| self.cells.contains(v) && c.vars[**v].func == self.func);
        let cells = cells.map(|v| format!("{}${v}", c.vars[*v].name)).collect::<Vec<_>>().join(",");
        Ok(if cells.is_empty() { js } else { format!("(({cells})=>{js})({cells})") })
    }

    fn closure(&mut self, id: FuncId) -> R<String> {
        let both = self.o.coroutines && self.c.funcs[id].yields;
        if !both {
            return self.body(id, false);
        }
        if self.copies * 2 > MAX_COPIES {
            return Ok(format!("$drive({})", self.body(id, true)?));
        }
        self.copies *= 2;
        let plain = self.body(id, false);
        let gen = self.body(id, true);
        self.copies /= 2;
        Ok(format!("$both({},{})", plain?, gen?))
    }

    fn body(&mut self, id: FuncId, gen: bool) -> R<String> {
        let f = &self.c.funcs[id];
        let func = std::mem::replace(&mut self.func, id);
        let was_gen = std::mem::replace(&mut self.gen, gen);
        let tmp = (std::mem::take(&mut self.tmp), std::mem::take(&mut self.tmp_max));
        let labels = std::mem::take(&mut self.labels);
        let loops = std::mem::take(&mut self.loops);
        let shape = std::mem::take(&mut self.shape);
        let mut out = String::new();
        let done = self.block(&f.body, &mut out);
        let mut params: Vec<String> = f.params.iter().map(|p| self.name(*p)).collect();
        if f.vararg {
            params.push("...$va".into());
        }
        let mut head = String::new();
        if self.tmp_max > 0 {
            let names: Vec<String> = (1..=self.tmp_max).map(|i| format!("_{i}")).collect();
            let _ = write!(head, "let {};", names.join(","));
        }
        if f.blames_caller {
            head.push_str("const $C=$L;");
        }
        let end = if matches!(f.body.stmts.last(), Some(Stmt::Return(..))) { "" } else { "return $0;" };
        self.func = func;
        self.gen = was_gen;
        (self.tmp, self.tmp_max) = tmp;
        self.labels = labels;
        self.loops = loops;
        self.shape = shape;
        done?;
        Ok(format!("(function{}({}){{{head}{out}{end}}})", if gen { "*" } else { "" }, params.join(",")))
    }

    // ---- statements ----

    fn block(&mut self, b: &Block, out: &mut String) -> R<()> {
        self.sequence(b, false, &mut |_, _| Ok(()), out)
    }

    /// The statements of `b`; `tail` writes what still sees its variables:
    /// the condition after `until`.
    fn sequence(&mut self, b: &Block, until: bool, tail: &mut dyn FnMut(&mut Self, &mut String) -> R<()>, out: &mut String) -> R<()> {
        let list = &b.stmts;
        let mut at = Vec::new();
        for (i, s) in list.iter().enumerate() {
            if let Stmt::Label(n) = s {
                at.push((n.clone(), i, self.id()));
            }
        }
        // Where each forward block starts, and which labels are loops.
        let mut starts: Vec<(usize, usize)> = Vec::new();
        let mut back = Vec::new();
        for (n, i, _) in &at {
            if let Some(from) = (0..*i).find(|&k| jumps_to(&list[k], n)) {
                if until || !list[*i..].iter().all(|s| matches!(s, Stmt::Label(..))) {
                    self.check_scope(list, from, *i, n)?;
                }
                starts.push((from, *i));
            }
            if (*i..list.len()).any(|k| jumps_to(&list[k], n)) {
                back.push(*i);
            }
        }
        // A block that starts inside another and ends after it starts with it.
        for a in 0..starts.len() {
            for b in 0..starts.len() {
                let (f, t) = starts[a];
                if f < starts[b].0 && starts[b].0 < t && t < starts[b].1 {
                    starts[b].0 = f;
                }
            }
        }
        if starts.iter().any(|&(f, t)| back.iter().any(|&b| f < b && b < t)) {
            return self.states(b, at, tail, out);
        }
        let ids: HashMap<usize, u32> = at.iter().map(|(_, i, n)| (*i, *n)).collect();
        self.labels.push(Labels { at, cur: 0, state: None });
        let mut open: Vec<Open> = Vec::new();
        for (i, s) in list.iter().enumerate() {
            self.labels.last_mut().unwrap().cur = i;
            if matches!(s, Stmt::Label(..)) {
                if starts.iter().any(|&(_, t)| t == i) {
                    while let Some(o) = open.pop() {
                        let done = matches!(o, Open::Forward(t) if t == i);
                        self.close(o, out);
                        if done {
                            break;
                        }
                    }
                }
                if back.contains(&i) {
                    let name = format!("$b{}", ids[&i]);
                    let _ = write!(out, "{name}:while(true){{");
                    open.push(Open::Loop(name));
                    if let Some(l) = self.loops.last_mut() {
                        l.inner += 1;
                    }
                }
                continue;
            }
            let mut here: Vec<usize> = starts.iter().filter(|(f, _)| *f == i).map(|(_, t)| *t).collect();
            here.sort_unstable_by(|a, b| b.cmp(a));
            for t in here {
                let _ = write!(out, "$f{}:{{", ids[&t]);
                open.push(Open::Forward(t));
            }
            let rest = &list[i + 1..];
            if let Some(v) = self.statement(s, rest, out)? {
                open.push(Open::Try(v));
            }
        }
        tail(self, out)?;
        while let Some(o) = open.pop() {
            self.close(o, out);
        }
        self.labels.pop();
        Ok(())
    }

    fn closing(&self) -> &'static str {
        if self.gen {
            "yield*$close.\u{262}"
        } else {
            "$close"
        }
    }

    fn close(&mut self, o: Open, out: &mut String) {
        match o {
            Open::Forward(_) => out.push('}'),
            Open::Loop(name) => {
                let _ = write!(out, "break {name};}}");
                if let Some(l) = self.loops.last_mut() {
                    l.inner -= 1;
                }
            }
            Open::Try(v) => {
                let close = self.closing();
                let _ = write!(out, "}}catch(e){{$h=true;$e=e;throw e;}}finally{{{close}({v},$h,$e);}}}}");
            }
        }
    }

    /// "jumps into the scope of local" (§3.3.4). The scope of a local ends
    /// before the labels at the end of its block.
    fn check_scope(&self, list: &[Stmt], from: usize, to: usize, label: &str) -> R<()> {
        for s in &list[from + 1..to] {
            let v = match s {
                Stmt::Local(v, ..) => v[0],
                Stmt::LocalFunc(v, _) => *v,
                _ => continue,
            };
            let line = self.goto_line(&list[from], label);
            let msg = format!("<goto {label}> at line {line} jumps into the scope of local '{}'", self.c.vars[v].name);
            return Err(LexError { line, msg });
        }
        Ok(())
    }

    fn goto_line(&self, s: &Stmt, label: &str) -> u32 {
        let mut line = 0;
        fn look(s: &Stmt, label: &str, line: &mut u32) {
            let mut each = |b: &Block| b.stmts.iter().for_each(|s| look(s, label, line));
            match s {
                Stmt::Goto(n, l) if n == label => *line = *l,
                Stmt::Do(b) | Stmt::While(_, b) | Stmt::Repeat(b, _) => each(b),
                Stmt::NumFor { body, .. } | Stmt::GenFor { body, .. } => each(body),
                Stmt::If(arms, other) => {
                    arms.iter().for_each(|(_, b)| each(b));
                    other.iter().for_each(each);
                }
                _ => {}
            }
        }
        look(s, label, &mut line);
        line
    }

    /// A block whose jumps cross each other, as a loop over numbered parts.
    fn states(
        &mut self,
        b: &Block,
        at: Vec<(String, usize, u32)>,
        tail: &mut dyn FnMut(&mut Self, &mut String) -> R<()>,
        out: &mut String,
    ) -> R<()> {
        let id = self.id();
        // The parts share one scope outside the loop.
        for s in &b.stmts {
            let (vars, line) = match s {
                Stmt::Local(v, _, l) => (v.clone(), *l),
                Stmt::LocalFunc(v, f) => (vec![*v], self.c.funcs[*f].line),
                _ => continue,
            };
            for v in vars {
                let var = &self.c.vars[v];
                if var.attrib == Attrib::Close {
                    let msg = format!("unsupported goto: labels whose jumps cross, around to-be-closed '{}'", var.name);
                    return Err(LexError { line, msg });
                }
                self.hoisted.insert(v);
                let _ = write!(out, "let {}${v};", var.name);
                if var.captured {
                    self.cells.insert(v);
                }
            }
        }
        let state = format!("$s{id}");
        let _ = write!(out, "let {state}=0;$b{id}:while(true){{switch({state}){{case 0:");
        let at = at.into_iter().map(|(n, i, _)| (n, i, id)).collect();
        self.labels.push(Labels { at, cur: 0, state: Some(state) });
        if let Some(l) = self.loops.last_mut() {
            l.inner += 1;
        }
        for (i, s) in b.stmts.iter().enumerate() {
            self.labels.last_mut().unwrap().cur = i;
            if let Stmt::Label(..) = s {
                let _ = write!(out, "case {}:", i + 1);
                continue;
            }
            self.statement(s, &b.stmts[i + 1..], out)?;
        }
        tail(self, out)?;
        let _ = write!(out, "}}break $b{id};}}");
        if let Some(l) = self.loops.last_mut() {
            l.inner -= 1;
        }
        self.labels.pop();
        Ok(())
    }

    fn goto(&mut self, name: &str, line: u32, out: &mut String) -> R<()> {
        for l in self.labels.iter().rev() {
            if let Some((_, i, id)) = l.at.iter().find(|(n, ..)| n == name) {
                let _ = match &l.state {
                    Some(s) => write!(out, "{{{s}={};continue $b{id};}}", i + 1),
                    None if l.cur < *i => write!(out, "break $f{id};"),
                    None => write!(out, "continue $b{id};"),
                };
                return Ok(());
            }
        }
        Err(LexError { line, msg: format!("no visible label '{name}' for <goto> at line {line}") })
    }

    fn declare(&self, v: VarId, js: &str, out: &mut String) {
        let n = self.name(v);
        let _ = if let Some(cell) = n.strip_suffix(".v") {
            write!(out, "{cell}={{v:{}}};", if js.is_empty() { "undefined" } else { js })
        } else if self.hoisted.contains(&v) {
            write!(out, "{n}={};", if js.is_empty() { "undefined" } else { js })
        } else if js.is_empty() {
            write!(out, "let {n};")
        } else {
            write!(out, "{} {n}={js};", if self.c.vars[v].assigned { "let" } else { "const" })
        };
    }

    /// Field names stored through `v` in the statements after its declaration.
    fn later_fields(&self, v: VarId, rest: &[Stmt]) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for s in rest {
            let mut see = |s: &Stmt| {
                if let Stmt::Assign(ts, ..) = s {
                    for t in ts {
                        if let Expr::Index(o, k, _) = t {
                            if let (Expr::Local(u), Some(k)) = (&**o, field(k)) {
                                if *u == v && !k.starts_with("__") && is_ident(k) && !names.iter().any(|n| n == k) {
                                    names.push(k.to_owned());
                                }
                            }
                        }
                    }
                }
            };
            match s {
                Stmt::If(arms, other) => {
                    arms.iter().for_each(|(_, b)| each_stmt(b, &mut see));
                    other.iter().for_each(|b| each_stmt(b, &mut see));
                }
                s => see(s),
            }
        }
        if names.len() > 24 {
            names.clear();
        }
        names
    }

    /// Writes `s`. Gives the variable to close when `s` declares one: the
    /// rest of the block is then inside a `try`.
    fn statement(&mut self, s: &Stmt, rest: &[Stmt], out: &mut String) -> R<Option<String>> {
        let save = self.tmp;
        match s {
            Stmt::Local(vars, values, line) => {
                self.local(vars, values, rest, out)?;
                for &v in vars {
                    if self.c.vars[v].attrib == Attrib::Close {
                        let s = self.site(*line, &[&Expr::Local(v)]);
                        let n = self.name(v);
                        let _ = write!(out, "$closable({n},{s});{{let $e,$h=false;try{{");
                        self.tmp = save;
                        return Ok(Some(n));
                    }
                }
            }
            Stmt::LocalFunc(v, id) => {
                let f = self.function(*id)?;
                let n = self.name(*v);
                if self.cells.contains(v) {
                    self.declare(*v, "", out);
                    let _ = write!(out, "{n}={f};");
                } else if self.c.vars[*v].assigned && !self.hoisted.contains(v) {
                    let _ = write!(out, "let {n};{n}={f};");
                } else {
                    self.declare(*v, &f, out);
                }
            }
            Stmt::Assign(targets, values, line) => self.assign(targets, values, *line, out)?,
            Stmt::Call(e) => {
                let js = self.call_statement(e)?;
                let _ = write!(out, "{js};");
            }
            Stmt::Do(b) => {
                out.push('{');
                self.block(b, out)?;
                out.push('}');
            }
            Stmt::While(c, b) => {
                let c = self.cond(c)?;
                self.looped(&format!("while({c})"), b, "", out)?;
            }
            Stmt::Repeat(b, c) => {
                let id = self.id();
                self.loops.push(LoopFrame { id, inner: 0, named: false });
                let mut body = String::new();
                let r = self.sequence(
                    b,
                    true,
                    &mut |me, out| {
                        let c = me.cond(c)?;
                        let exit = if me.loops.last().is_some_and(|l| l.inner > 0) {
                            me.loops.last_mut().unwrap().named = true;
                            format!("break $l{id}")
                        } else {
                            "break".into()
                        };
                        let _ = write!(out, "if({c}){exit};");
                        // A label that is a loop of its own must not end here.
                        if me.loops.last().is_some_and(|l| l.inner > 0) {
                            me.loops.last_mut().unwrap().named = true;
                            let _ = write!(out, "continue $l{id};");
                        }
                        Ok(())
                    },
                    &mut body,
                );
                let l = self.loops.pop().unwrap();
                r?;
                if l.named {
                    let _ = write!(out, "$l{id}:");
                }
                let _ = write!(out, "while(true){{{body}}}");
            }
            Stmt::If(arms, other) => {
                for (i, (c, b)) in arms.iter().enumerate() {
                    let c = self.cond(c)?;
                    let _ = write!(out, "{}if({c}){{", if i > 0 { "else " } else { "" });
                    self.block(b, out)?;
                    out.push('}');
                }
                if let Some(b) = other {
                    out.push_str("else{");
                    self.block(b, out)?;
                    out.push('}');
                }
            }
            Stmt::NumFor { var, start, limit, step, body, line } => {
                self.numeric_for(*var, start, limit, step.as_ref(), body, *line, out)?;
            }
            Stmt::GenFor { vars, exprs, body, line } => self.generic_for(vars, exprs, body, *line, out)?,
            Stmt::Return(values) => self.ret(values, out)?,
            Stmt::Break => {
                let l = self.loops.last_mut().expect("checked by the parser");
                if l.inner > 0 {
                    l.named = true;
                    let _ = write!(out, "break $l{};", l.id);
                } else {
                    out.push_str("break;");
                }
            }
            Stmt::Goto(n, line) => self.goto(n, *line, out)?,
            Stmt::Label(..) => {}
        }
        self.tmp = save;
        Ok(None)
    }

    /// `head{pre body}`, labelled when something inside needs the label.
    fn looped(&mut self, head: &str, body: &Block, pre: &str, out: &mut String) -> R<()> {
        let id = self.id();
        self.loops.push(LoopFrame { id, inner: 0, named: false });
        let mut text = String::new();
        let r = self.block(body, &mut text);
        let l = self.loops.pop().unwrap();
        r?;
        if l.named {
            let _ = write!(out, "$l{id}:");
        }
        let _ = write!(out, "{head}{{{pre}{text}}}");
        Ok(())
    }

    /// A call whose results are not used.
    fn call_statement(&mut self, e: &Expr) -> R<String> {
        if let Expr::Call(f, args, _) = e {
            if self.f.builtin(&self.c.vars, f) == Some("assert") {
                if let Some(v) = self.inline(f, args, e)? {
                    return Ok(v.js);
                }
            }
        }
        self.call(e)
    }

    fn local(&mut self, vars: &[VarId], values: &[Expr], rest: &[Stmt], out: &mut String) -> R<()> {
        let kind = |me: &Self, v: VarId| me.c.vars[v].kind;
        if vars.iter().any(|v| self.c.vars[*v].builtin.is_some()) && vars.len() == values.len() {
            // The name stands for the library entry wherever it is used.
            for (v, e) in vars.iter().zip(values) {
                if self.c.vars[*v].builtin.is_none() {
                    let js = self.value_as(e, kind(self, *v))?;
                    self.declare(*v, &js, out);
                }
            }
            return Ok(());
        }
        let open = values.last().is_some_and(is_multi) && values.len() < vars.len();
        if open {
            let last = values.len() - 1;
            for (v, e) in vars.iter().zip(&values[..last]) {
                let js = self.value_as(e, kind(self, *v))?;
                self.declare(*v, &js, out);
            }
            let names = &vars[last..];
            if matches!(values[last], Expr::Vararg) {
                for (i, v) in names.iter().enumerate() {
                    self.declare(*v, &format!("$va[{i}]"), out);
                }
                return Ok(());
            }
            let m = self.multi(&values[last])?;
            let t = self.temp();
            let _ = write!(out, "{t}={m};");
            // One test for all of them.
            let n = self.temp();
            let _ = write!(out, "{n}=typeof {t}===\"object\"&&Array.isArray({t});");
            for (i, v) in names.iter().enumerate() {
                let other = if i == 0 { t.as_str() } else { "undefined" };
                self.declare(*v, &format!("{n}?{t}[{i}]:{other}"), out);
            }
            return Ok(());
        }
        for (i, v) in vars.iter().enumerate() {
            match values.get(i) {
                Some(e) => {
                    self.shape = match strip(e) {
                        Expr::Table(..) => self.later_fields(*v, rest),
                        Expr::Call(f, a, _)
                            if self.f.builtin(&self.c.vars, f) == Some("setmetatable")
                                && matches!(a.first().map(strip), Some(Expr::Table(..))) =>
                        {
                            self.later_fields(*v, rest)
                        }
                        _ => Vec::new(),
                    };
                    let js = self.value_as(e, kind(self, *v))?;
                    self.shape.clear();
                    self.declare(*v, &js, out);
                }
                None => self.declare(*v, "", out),
            }
        }
        for e in values.iter().skip(vars.len()) {
            let js = self.multi(e)?;
            let _ = write!(out, "{js};");
        }
        Ok(())
    }

    fn assign(&mut self, targets: &[Expr], values: &[Expr], line: u32, out: &mut String) -> R<()> {
        if let ([t], [e]) = (targets, values) {
            return self.assign_one(t, e, line, out);
        }
        // Tables and keys first, then all values, then the stores from the
        // last to the first.
        let assigned = |v: VarId| targets.iter().any(|t| matches!(t, Expr::Local(u) if *u == v));
        let mut places = Vec::new();
        for t in targets {
            let Expr::Index(o, k, _) = t else {
                places.push(None);
                continue;
            };
            let mut pair = Vec::new();
            for e in [&**o, &**k] {
                let mut pre = Vec::new();
                let mut v = self.atom(e, &mut pre)?;
                if v.kind == Kind::Float {
                    let b = self.boxed(v);
                    v = val(b, Kind::Num);
                }
                if matches!(strip(e), Expr::Local(u) if assigned(*u)) {
                    v = self.hold(v, &mut pre);
                }
                for p in pre {
                    let _ = write!(out, "{p};");
                }
                pair.push(v);
            }
            places.push(Some((pair[0].clone(), pair[1].clone())));
        }
        let mut got: Vec<Val> = Vec::new();
        for (i, e) in values.iter().enumerate() {
            let last = i + 1 == values.len();
            if last && is_multi(e) && targets.len() > values.len() {
                let m = self.multi(e)?;
                let t = self.temp();
                let n = self.temp();
                let _ = write!(out, "{t}={m};{n}=typeof {t}===\"object\"&&Array.isArray({t});");
                for k in 0..targets.len() - i {
                    let other = if k == 0 { t.as_str() } else { "undefined" };
                    got.push(val(format!("({n}?{t}[{k}]:{other})"), Kind::Any));
                }
                break;
            }
            let v = self.expr(e)?;
            if matches!(e, Expr::Nil | Expr::True | Expr::False | Expr::Int(_) | Expr::Num(_) | Expr::Str(_)) {
                got.push(v);
                continue;
            }
            let mut pre = Vec::new();
            let v = self.hold(v, &mut pre);
            let _ = write!(out, "{};", pre[0]);
            got.push(v);
        }
        for (i, t) in targets.iter().enumerate().rev() {
            let v = got.get(i).cloned().unwrap_or(val("undefined", Kind::Nil));
            match (t, &places[i]) {
                (Expr::Index(o, k, line), Some((oj, kj))) => {
                    let v2 = val(self.boxed(v.clone()), v.kind);
                    let v2 = if v.kind == Kind::Float {
                        let mut pre = Vec::new();
                        let h = self.hold(val(v2.js, Kind::Num), &mut pre);
                        let _ = write!(out, "{};", pre[0]);
                        h
                    } else {
                        v2
                    };
                    self.store(o, k, oj.js.clone(), kj.clone(), v2, *line, out);
                }
                (Expr::Local(u), _) => {
                    let js = if self.c.vars[*u].kind == Kind::Float { self.raw(v) } else { self.boxed(v) };
                    let _ = write!(out, "{}={js};", self.name(*u));
                }
                (Expr::Global(n, _), _) => {
                    let js = self.boxed(v);
                    self.store_global(n, js, line, out);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn assign_one(&mut self, t: &Expr, e: &Expr, line: u32, out: &mut String) -> R<()> {
        match t {
            Expr::Local(v) => {
                let js = self.value_as(e, self.c.vars[*v].kind)?;
                let _ = write!(out, "{}={js};", self.name(*v));
            }
            Expr::Global(n, _) => {
                let js = self.value(e)?;
                self.store_global(n, js, line, out);
            }
            Expr::Index(o, k, line) => {
                let mut pre = Vec::new();
                let oj = self.object(o, &mut pre)?;
                // `t[#t + 1] = v`
                if let (Expr::Local(a), Expr::Bin(BinOp::Add, l, one, _)) = (strip(o), strip(k)) {
                    if let (Expr::Un(UnOp::Len, x, _), Expr::Int(1)) = (strip(l), strip(one)) {
                        if matches!(strip(x), Expr::Local(b) if a == b) {
                            let s = self.site(*line, &[o]);
                            let v = self.value(e)?;
                            let _ = write!(out, "$push({oj},{v},{s});");
                            return Ok(());
                        }
                    }
                }
                let mut kj = self.atom(k, &mut pre)?;
                if kj.kind == Kind::Float {
                    let b = self.boxed(kj);
                    kj = val(b, Kind::Num);
                    if !matches!(strip(k), Expr::Num(_)) {
                        kj = self.hold(kj, &mut pre);
                    }
                }
                let value = strip(e);
                if let Expr::Bin(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow, ..) = value {
                    let keyed = matches!(strip(k), Expr::Str(n) if !n.starts_with(b"__"));
                    if (keyed || kj.kind.is_num()) && matches!(self.f.kind(self.c, value), Kind::Any | Kind::Num) {
                        self.store_sum(o, k, oj, kj, value, *line, pre, out)?;
                        return Ok(());
                    }
                }
                let v = self.expr(e)?;
                let kind = v.kind;
                let simple = matches!(strip(e), Expr::Local(_) | Expr::Nil | Expr::True | Expr::False | Expr::Int(_) | Expr::Str(_))
                    && kind != Kind::Float;
                let js = self.boxed(v);
                let v = val(js, if kind == Kind::Float { Kind::Num } else { kind });
                let v = if simple { v } else { self.hold(v, &mut pre) };
                for p in pre {
                    let _ = write!(out, "{p};");
                }
                self.store(o, k, oj, kj, v, *line, out);
            }
            _ => {}
        }
        Ok(())
    }

    fn store_global(&mut self, n: &str, js: String, line: u32, out: &mut String) {
        if self.f.closed {
            let g = self.global(n);
            let _ = write!(out, "{g}={js};");
        } else if n == "_ENV" {
            let _ = write!(out, "$G={js};");
        } else {
            let s = self.site(line, &[]);
            let t = self.temp();
            let _ = write!(
                out,
                "{t}={js};if($G?.\u{1d0d}?.\u{1d21})$G{}={t};else $setindex($G,{},{t},{s});",
                prop(n.as_bytes(), false),
                quote(n.as_bytes())
            );
        }
    }

    /// `o[k] = e` for arithmetic that is likely to be on plain numbers.
    #[allow(clippy::too_many_arguments)]
    fn store_sum(&mut self, o: &Expr, k: &Expr, t: String, key: Val, e: &Expr, line: u32, mut pre: Vec<String>, out: &mut String) -> R<()> {
        let s = self.site(line, &[o]);
        let table = self.f.kind(self.c, o) == Kind::Table;
        let (place, read, name) = match strip(k) {
            Expr::Str(n) => (format!("{t}{}", prop(n, false)), format!("{t}{}", prop(n, !table)), quote(n)),
            _ => {
                let place = format!("{t}.\u{1d00}[{}]", key.js);
                let read = if table { place.clone() } else { format!("{t}?.\u{1d00}?.[{}]", key.js) };
                (place, read, key.js.clone())
            }
        };
        let m = self.fuse_all(e)?;
        // `t[k] = t[k] + x`: the read has found the place.
        let same = !self.has_call(e) && m.pre.iter().any(|p| p.split_once('=').is_some_and(|(_, r)| r == read));
        pre.extend(m.pre);
        for p in pre {
            let _ = write!(out, "{p};");
        }
        let mut checks = m.checks;
        if !same {
            if !matches!(strip(k), Expr::Str(_)) {
                if !matches!(key.kind, Kind::Int(..)) {
                    checks.insert(0, format!("typeof {}===\"number\"", key.js));
                }
                checks.push(format!("{read}!==undefined"));
            } else {
                checks.push(if table { format!("{t}.\u{1d0d}.\u{1d21}") } else { format!("{t}?.\u{1d0d}?.\u{1d21}") });
            }
        }
        let _ = write!(out, "if({}){place}={};else $setindex({t},{name},{},{s});", checks.join("&&"), m.result, m.slow);
        Ok(())
    }

    /// `o[k] = v` for repeatable texts.
    #[allow(clippy::too_many_arguments)]
    fn store(&mut self, o: &Expr, k: &Expr, t: String, key: Val, v: Val, line: u32, out: &mut String) {
        let s = self.site(line, &[o]);
        let v_js = &v.js;
        if let Expr::Str(name) = strip(k) {
            let slow = format!("$setindex({t},{},{v_js},{s})", quote(name));
            // Metamethods are looked up in advance: tell the runtime.
            if name.starts_with(b"__") {
                let _ = write!(out, "{slow};");
            } else {
                let _ = write!(out, "if({t}?.\u{1d0d}?.\u{1d21}){t}{}={v_js};else {slow};", prop(name, false));
            }
            return;
        }
        let kj = &key.js;
        let slow = format!("$setindex({t},{kj},{v_js},{s})");
        let number = match key.kind {
            Kind::Int(..) => "",
            Kind::Integer | Kind::Num | Kind::Any | Kind::None => "typeof",
            _ => {
                let _ = write!(out, "{slow};");
                return;
            }
        };
        let mut checks = Vec::new();
        if !number.is_empty() {
            checks.push(format!("typeof {kj}===\"number\""));
        }
        checks.push(format!("{t}?.\u{1d00}?.[{kj}]!==undefined"));
        if !(v.kind.truthy() || v.kind == Kind::Bool) {
            checks.push(format!("{v_js}!==undefined"));
        }
        let _ = write!(out, "if({}){t}.\u{1d00}[{kj}]={v_js};else {slow};", checks.join("&&"));
    }

    fn ret(&mut self, values: &[Expr], out: &mut String) -> R<()> {
        // Two statements must not follow an `if` or label without braces, and
        // do not: every block here has its braces.
        match values {
            [] => out.push_str("return $0;"),
            [Expr::Vararg] => out.push_str("return $va;"),
            [e] => {
                let raw = self.f.return_kind(self.func) == Kind::Float;
                let float = self.f.kind(self.c, e) == Kind::Float;
                if let Expr::Call(f, args, _) = e {
                    // Without its other results, `assert` is not the same.
                    if self.f.builtin(&self.c.vars, f) != Some("assert") {
                        if let Some(v) = self.inline(f, args, e)? {
                            let js = if raw { self.raw(v) } else { self.boxed(v) };
                            let _ = write!(out, "return {js};");
                            return Ok(());
                        }
                    }
                }
                let js = if matches!(e, Expr::Call(..) | Expr::Method(..)) && raw == float {
                    self.call_from(e, Some(out))?
                } else {
                    self.value_as(e, if raw { Kind::Float } else { Kind::Any })?
                };
                let _ = write!(out, "return {js};");
            }
            list => {
                let js = self.list(list)?;
                let _ = write!(out, "return {js};");
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn numeric_for(
        &mut self,
        var: VarId,
        start: &Expr,
        limit: &Expr,
        step: Option<&Expr>,
        body: &Block,
        line: u32,
        out: &mut String,
    ) -> R<()> {
        let id = self.id();
        let s = self.site(line, &[]);
        let v = &self.c.vars[var];
        let own = v.captured || v.assigned || self.hoisted.contains(&var);
        let name = self.name(var);
        let one = Expr::Int(1);
        let step = step.unwrap_or(&one);
        let kl = self.f.kind(self.c, limit);
        out.push('{');
        match counter(self.f, self.c, start, Some(step)) {
            how @ (Counter::Int(_) | Counter::Float) => {
                let v = self.expr(start)?;
                let mut from = self.raw(v);
                if self.has_call(start) {
                    let _ = write!(out, "const $a{id}={from};");
                    from = format!("$a{id}");
                }
                let i = if own { format!("$i{id}") } else { name.clone() };
                let mut lim = match (limit, kl) {
                    (Expr::Int(_) | Expr::Num(_), _) => self.expr(limit)?.js,
                    (_, Kind::Int(..) | Kind::Float) => {
                        let v = self.expr(limit)?;
                        let _ = write!(out, "const $n{id}={};", v.js);
                        format!("$n{id}")
                    }
                    _ => {
                        let v = self.value(limit)?;
                        let _ = write!(out, "const $n{id}=$limit({v},{s});");
                        format!("$n{id}")
                    }
                };
                if lim.ends_with('n') || lim.ends_with("n)") {
                    lim = format!("Number({lim})");
                }
                let (test, by) = match (how, step) {
                    (Counter::Int(by), _) => (if by > 0 { "<=" } else { ">=" }.to_owned(), by.to_string()),
                    (_, Expr::Int(by)) if *by != 0 => (if *by > 0 { "<=" } else { ">=" }.to_owned(), by.to_string()),
                    _ => {
                        let v = self.expr(step)?;
                        let v = self.raw(v);
                        let _ = write!(out, "const $d{id}=$step({v},{s});");
                        (String::new(), format!("$d{id}"))
                    }
                };
                let test = if test.is_empty() {
                    format!("{by}>0?{i}<={lim}:{i}>={lim}")
                } else {
                    format!("{i}{test}{lim}")
                };
                let next = match by.as_str() {
                    "1" => format!("{i}++"),
                    "-1" => format!("{i}--"),
                    _ => format!("{i}+=({by})"),
                };
                let head = format!("for(let {i}={from};{test};{next})");
                let pre = if own { format!("let {name}={i};") } else { String::new() };
                self.looped(&head, body, &pre, out)?;
            }
            how => {
                // The three values are numbers only the run can tell apart.
                let (a, b) = (self.value(start)?, self.value(limit)?);
                let d = self.value(step)?;
                let _ = write!(out, "let $i{id}={a},$n{id}={b},$d{id}={d},$q{id}=null;");
                let small = |x: &str| format!("typeof {x}{id}===\"number\"&&({x}{id}|0)==={x}{id}");
                let _ = write!(
                    out,
                    "if(!({}&&{}&&{}&&$d{id}!==0)){{$q{id}=$forprep($i{id},$n{id},$d{id},{s});$i{id}=$q{id}.i;$n{id}=$q{id}.n;$d{id}=$q{id}.d;}}",
                    small("$i"),
                    small("$n"),
                    small("$d")
                );
                let up = match (how, self.f.kind(self.c, step)) {
                    (Counter::Mixed(by), _) => Some(by > 0),
                    (_, Kind::Int(lo, _)) if lo > 0 => Some(true),
                    (_, Kind::Int(_, hi)) if hi < 0 => Some(false),
                    _ => None,
                };
                // Counting past 2^53 goes up whatever the step.
                let test = match up {
                    Some(true) => format!("$i{id}<=$n{id}"),
                    _ => format!("$d{id}>0?$i{id}<=$n{id}:$i{id}>=$n{id}"),
                };
                let head = format!("for(;{test};$i{id}+=$d{id})");
                let word = if v.assigned { "let" } else { "const" };
                let pre = format!("{word} {name}=$q{id}===null?$i{id}:$q{id}.v($i{id});");
                self.looped(&head, body, &pre, out)?;
            }
        }
        out.push('}');
        Ok(())
    }

    fn generic_for(&mut self, vars: &[VarId], exprs: &[Expr], body: &Block, line: u32, out: &mut String) -> R<()> {
        let id = self.id();
        let save = self.tmp;
        let s = self.site(line, &[]);
        let names: Vec<String> = vars.iter().map(|v| self.name(*v)).collect();
        out.push('{');
        let known = match exprs {
            [Expr::Call(f, a, _)] if a.len() == 1 => match self.f.builtin(&self.c.vars, f) {
                Some(b @ ("pairs" | "ipairs")) => Some((b, &a[0])),
                _ => None,
            },
            _ => None,
        };
        match known {
            Some(("ipairs", t)) => {
                let t = self.value(t)?;
                let i = format!("$i{id}");
                let _ = write!(out, "const $t{id}=$indexable({t},{s});let $v{id};");
                let head = format!(
                    "for(let {i}=1;($v{id}=$t{id}.\u{1d00}?.[{i}]??$index($t{id},{i},{s}))!==undefined;{i}++)"
                );
                let mut pre = format!("let {}={i};", names[0]);
                if let Some(v) = names.get(1) {
                    let _ = write!(pre, "let {v}=$v{id};");
                }
                for n in names.iter().skip(2) {
                    let _ = write!(pre, "let {n};");
                }
                self.looped(&head, body, &pre, out)?;
            }
            Some((_, t)) if vars.len() <= 2 => {
                let t = self.value(t)?;
                let head = format!("for(const $p{id}=$iterate({t},{s});$p{id}.next();)");
                let mut pre = format!("let {}=$p{id}.k;", names[0]);
                if let Some(v) = names.get(1) {
                    let _ = write!(pre, "let {v}=$p{id}.v;");
                }
                self.looped(&head, body, &pre, out)?;
            }
            _ => {
                let list = self.list(exprs)?;
                let p = format!("$p{id}");
                let _ = write!(out, "const {p}=$generic({list},{s});let $r{id};");
                let call = if self.gen {
                    format!("{p}.f.\u{262}===undefined?{p}.f({p}.s,{p}.c):yield*{p}.f.\u{262}({p}.s,{p}.c)")
                } else {
                    format!("{p}.f({p}.s,{p}.c)")
                };
                let mut pre = String::new();
                let _ = write!(pre, "if({p}.b!==null){{if(!{p}.b.next())break;$r{id}=null;}}else{{$L={s};$r{id}={call};}}");
                let r = format!("$r{id}");
                let _ = write!(pre, "const $m{id}=typeof {r}===\"object\"&&Array.isArray({r});");
                let _ = write!(pre, "let {}={r}===null?{p}.b.k:$m{id}?{r}[0]:{r};", names[0]);
                let _ = write!(pre, "if({}===undefined)break;{p}.c={0};", names[0]);
                for (i, n) in names.iter().enumerate().skip(1) {
                    let builtin = if i == 1 { format!("{p}.b.v") } else { "undefined".into() };
                    let _ = write!(pre, "let {n}={r}===null?{builtin}:$m{id}?{r}[{i}]:undefined;");
                }
                let mut text = String::new();
                self.looped("while(true)", body, &pre, &mut text)?;
                // The fourth value is closed after the loop (§3.3.5).
                let closes = match exprs.last() {
                    Some(e) if exprs.len() < 4 => match strip(e) {
                        Expr::Call(f, x, _) if matches!(e, Expr::Call(..)) => !self.f.single(self.c, f, x.len()),
                        _ => is_multi(e),
                    },
                    _ => true,
                };
                if closes {
                    let close = self.closing();
                    let _ = write!(
                        out,
                        "$closable({p}.x,{s},\"'(for state)'\");let $e,$h=false;try{{{text}}}catch(e){{$h=true;$e=e;throw e;}}finally{{{close}({p}.x,$h,$e);}}"
                    );
                } else {
                    out.push_str(&text);
                }
            }
        }
        out.push('}');
        self.tmp = save;
        Ok(())
    }
}

/// The chunk as an expression: a function of the global table that gives the
/// main function.
pub fn emit(c: &Chunk, f: &Facts, o: &Options, chunk_name: &[u8]) -> Result<String, LexError> {
    let mut e = Emit {
        c,
        f,
        o,
        func: 0,
        gen: false,
        copies: 1,
        tmp: 0,
        tmp_max: 0,
        sites: Vec::new(),
        site_ids: HashMap::new(),
        consts: Vec::new(),
        globals: Vec::new(),
        global_set: HashSet::new(),
        labels: Vec::new(),
        loops: Vec::new(),
        ids: 0,
        hoisted: HashSet::new(),
        cells: HashSet::new(),
        shape: Vec::new(),
    };
    let main = if o.coroutines && o.base > 0 {
        // A loaded chunk may itself be the body of a coroutine.
        e.copies = 2;
        let plain = e.body(0, false)?;
        format!("$both({plain},{})", e.body(0, true)?)
    } else {
        e.body(0, false)?
    };
    let mut out = String::from("(function($G){\"use strict\";");
    let _ = write!(
        out,
        "$chunk({},{},{});",
        o.base,
        quote(chunk_name),
        quote(e.sites.join("\n").as_bytes())
    );
    for (bits, name) in &e.consts {
        let _ = write!(out, "const {name}=$bx({});", number(f64::from_bits(*bits)));
    }
    for n in &e.globals {
        let _ = write!(out, "let {n}$g=$G{};", prop(n.as_bytes(), false));
    }
    let _ = write!(out, "return {main};}})");
    Ok(out)
}
