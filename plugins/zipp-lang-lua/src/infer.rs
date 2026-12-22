//! What can be known before the program runs: which names always stand for a
//! library function, what each local variable holds, and what each function
//! returns. The emitter turns these facts into plain machine arithmetic.

use std::collections::{HashMap, HashSet};

use crate::ast::*;

/// Integers of at most this magnitude are exact JavaScript numbers.
pub const SAFE: i64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// Nothing known to be assigned yet.
    None,
    Nil,
    Bool,
    Str,
    /// An integer in this range, held as a plain number.
    Int(i64, i64),
    /// Any integer: a plain number, or a BigInt beyond [`SAFE`].
    Integer,
    /// A float held as a plain number even when it is a whole one. No other
    /// kind may hold one of those: see `$box` in the runtime.
    Float,
    /// An integer or a float.
    Num,
    Table,
    Func,
    Any,
}

use Kind::*;

impl Kind {
    pub fn is_num(self) -> bool {
        matches!(self, Int(..) | Integer | Float | Num)
    }

    pub fn is_int(self) -> bool {
        matches!(self, Int(..) | Integer)
    }

    /// Neither nil nor false.
    pub fn truthy(self) -> bool {
        !matches!(self, None | Nil | Bool | Any)
    }

    pub fn join(self, o: Kind) -> Kind {
        match (self, o) {
            (a, b) if a == b => a,
            (None, k) | (k, None) => k,
            (Int(a, b), Int(c, d)) => Int(a.min(c), b.max(d)),
            (a, b) if a.is_int() && b.is_int() => Integer,
            (a, b) if a.is_num() && b.is_num() => Num,
            _ => Any,
        }
    }
}

fn range(lo: i128, hi: i128) -> Kind {
    if lo < -(SAFE as i128) || hi > SAFE as i128 {
        Integer
    } else {
        Int(lo as i64, hi as i64)
    }
}

/// The kind of `a op b` for an arithmetic or bitwise operator.
pub fn arith(op: BinOp, a: Kind, b: Kind) -> Kind {
    use BinOp::*;
    if a == Kind::None || b == Kind::None {
        return Kind::None;
    }
    if !a.is_num() || !b.is_num() {
        return Any; // a metamethod or a string may decide
    }
    let bits = matches!(op, BAnd | BOr | BXor | Shl | Shr);
    if matches!(op, Div | Pow) || (!bits && (a == Float || b == Float)) {
        return Float;
    }
    if let (Int(al, ah), Int(bl, bh)) = (a, b) {
        let (al, ah, bl, bh) = (al as i128, ah as i128, bl as i128, bh as i128);
        match op {
            Add => return range(al + bl, ah + bh),
            Sub => return range(al - bh, ah - bl),
            Mul => {
                let p = [al * bl, al * bh, ah * bl, ah * bh];
                return range(*p.iter().min().unwrap(), *p.iter().max().unwrap());
            }
            IDiv if bl > 0 => return range(al.min(al.div_euclid(bl)), ah.max(0)),
            IDiv => return range(-al.abs().max(ah.abs()), al.abs().max(ah.abs())),
            Mod if bl > 0 && al >= 0 => return range(0, (bh - 1).min(ah)),
            Mod => return range((bl + 1).min(0), (bh - 1).max(0)),
            BAnd if al >= 0 || bl >= 0 => {
                let hi = if al < 0 { bh } else if bl < 0 { ah } else { ah.min(bh) };
                return range(0, hi);
            }
            Shr if al >= 0 && bl >= 0 => return range(0, ah),
            _ => return Integer,
        }
    }
    if op == BAnd {
        for k in [a, b] {
            if let Int(lo, hi) = k {
                if lo >= 0 {
                    return Int(0, hi);
                }
            }
        }
    }
    if op == Mod {
        if let (true, Int(lo, hi)) = (a.is_int(), b) {
            if lo > 0 {
                return Int(0, hi - 1);
            }
        }
    }
    if bits || (a.is_int() && b.is_int()) {
        Integer
    } else {
        Num
    }
}

pub fn negate(k: Kind) -> Kind {
    match k {
        Int(a, b) => Int(-b, -a),
        Kind::None | Integer | Float | Num => k,
        _ => Any,
    }
}

/// Library functions with one result, by what it is. `m`: any number of
/// results; `v`: one of any kind.
const LIBRARY: &[(&str, char)] = &[
    ("assert", 'm'),
    ("collectgarbage", 'm'),
    ("error", 'm'),
    ("getmetatable", 'v'),
    ("ipairs", 'm'),
    ("next", 'm'),
    ("pairs", 'm'),
    ("pcall", 'm'),
    ("print", 'm'),
    ("rawequal", 'b'),
    ("rawget", 'v'),
    ("rawlen", 'i'),
    ("rawset", 'v'),
    ("select", 'm'),
    ("setmetatable", 't'),
    ("tonumber", 'v'),
    ("tostring", 's'),
    ("type", 's'),
    ("xpcall", 'm'),
    ("math.abs", 'n'),
    ("math.acos", 'f'),
    ("math.asin", 'f'),
    ("math.atan", 'f'),
    ("math.ceil", 'n'),
    ("math.cos", 'f'),
    ("math.deg", 'f'),
    ("math.exp", 'f'),
    ("math.floor", 'n'),
    ("math.fmod", 'n'),
    ("math.log", 'f'),
    ("math.max", 'n'),
    ("math.min", 'n'),
    ("math.modf", 'm'),
    ("math.rad", 'f'),
    ("math.random", 'n'),
    ("math.randomseed", 'm'),
    ("math.sin", 'f'),
    ("math.sqrt", 'f'),
    ("math.tan", 'f'),
    ("math.tointeger", 'v'),
    ("math.type", 'v'),
    ("math.ult", 'b'),
    ("string.byte", 'm'),
    ("string.char", 's'),
    ("string.find", 'm'),
    ("string.format", 's'),
    ("string.gmatch", 'm'),
    ("string.gsub", 'm'),
    ("string.len", 'i'),
    ("string.lower", 's'),
    ("string.match", 'm'),
    ("string.pack", 's'),
    ("string.packsize", 'i'),
    ("string.rep", 's'),
    ("string.reverse", 's'),
    ("string.sub", 's'),
    ("string.unpack", 'm'),
    ("string.upper", 's'),
    ("table.concat", 's'),
    ("table.insert", 'm'),
    ("table.move", 'v'),
    ("table.pack", 't'),
    ("table.remove", 'v'),
    ("table.sort", 'm'),
    ("table.unpack", 'm'),
    ("os.clock", 'f'),
    ("os.date", 'v'),
    ("os.difftime", 'f'),
    ("os.getenv", 'v'),
    ("os.time", 'v'),
    ("io.write", 'm'),
    ("io.read", 'm'),
    ("coroutine.yield", 'm'),
    ("coroutine.create", 'v'),
    ("coroutine.wrap", 'v'),
    ("coroutine.resume", 'm'),
    ("coroutine.status", 's'),
    ("coroutine.running", 'm'),
    ("coroutine.isyieldable", 'b'),
];

pub const LIBS: &[&str] = &["math", "string", "table", "os", "io", "coroutine"];

/// Names through which a program can reach the library tables other than by
/// writing their names.
const OPENERS: &[&str] = &[
    "_G", "_ENV", "debug", "dofile", "load", "loadfile", "loadstring", "package", "require",
];

pub fn library(name: &str) -> Option<(&'static str, char)> {
    LIBRARY.iter().find(|(n, _)| *n == name).map(|&(n, c)| (n, c))
}

fn result_kind(c: char) -> Kind {
    match c {
        's' => Str,
        'f' => Float,
        'b' => Bool,
        'n' => Num,
        'i' => Int(0, 1 << 47),
        't' => Table,
        _ => Any,
    }
}

pub struct Facts {
    /// The library names never mean anything else in this program.
    pub closed: bool,
    /// The globals assigned anywhere.
    pub assigned: HashSet<String>,
    /// Library tables that are more than read by field name.
    escaped: HashSet<&'static str>,
    /// Functions used other than by calling them.
    pub leaked: HashSet<FuncId>,
    /// What each function returns, when all its callers are known.
    returns: Vec<Kind>,
    /// Globals that always stand for one function, once it is defined.
    pub global_fixed: HashMap<String, FuncId>,
    /// Functions by the last part of their name.
    by_name: HashMap<String, Vec<FuncId>>,
}

pub fn strip(e: &Expr) -> &Expr {
    match e {
        Expr::Paren(i) if !matches!(**i, Expr::Call(..) | Expr::Method(..) | Expr::Vararg) => strip(i),
        e => e,
    }
}

pub fn field(e: &Expr) -> Option<&str> {
    match strip(e) {
        Expr::Str(s) => std::str::from_utf8(s).ok(),
        _ => Option::None,
    }
}

/// Every expression directly inside `s`, then every block.
fn parts<'a>(s: &'a Stmt, e: &mut dyn FnMut(&'a Expr), b: &mut dyn FnMut(&'a Block)) {
    match s {
        Stmt::Local(_, v, _) | Stmt::Return(v) => v.iter().for_each(e),
        Stmt::Assign(t, v, _) => {
            t.iter().for_each(&mut *e);
            v.iter().for_each(e);
        }
        Stmt::Call(c) => e(c),
        Stmt::Do(x) => b(x),
        Stmt::While(c, x) => {
            e(c);
            b(x);
        }
        Stmt::Repeat(x, c) => {
            b(x);
            e(c);
        }
        Stmt::If(arms, other) => {
            for (c, x) in arms {
                e(c);
                b(x);
            }
            other.iter().for_each(b);
        }
        Stmt::NumFor { start, limit, step, body, .. } => {
            e(start);
            e(limit);
            step.iter().for_each(e);
            b(body);
        }
        Stmt::GenFor { exprs, body, .. } => {
            exprs.iter().for_each(e);
            b(body);
        }
        Stmt::LocalFunc(..) | Stmt::Break | Stmt::Goto(..) | Stmt::Label(..) => {}
    }
}

/// The operands of `x`, not looking into function bodies.
fn operands<'a>(x: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    match x {
        Expr::Index(a, b, _) | Expr::Bin(_, a, b, _) => {
            f(a);
            f(b);
        }
        Expr::Call(c, a, _) => {
            f(c);
            a.iter().for_each(f);
        }
        Expr::Method(o, _, a, _) => {
            f(o);
            a.iter().for_each(f);
        }
        Expr::Un(_, a, _) | Expr::Paren(a) => f(a),
        Expr::Table(items, _) => {
            for i in items {
                match i {
                    Item::Pos(v) => f(v),
                    Item::Named(k, v) => {
                        f(k);
                        f(v);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Every statement of a function's own body, outermost first.
pub fn each_stmt<'a>(b: &'a Block, f: &mut dyn FnMut(&'a Stmt)) {
    for s in &b.stmts {
        f(s);
        let mut inner = Vec::new();
        parts(s, &mut |_| {}, &mut |x| inner.push(x));
        for x in inner {
            each_stmt(x, f);
        }
    }
}

/// Every expression of a function's own body.
pub fn each_expr<'a>(b: &'a Block, f: &mut dyn FnMut(&'a Expr)) {
    fn walk<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
        f(e);
        operands(e, &mut |x| walk(x, f));
    }
    each_stmt(b, &mut |s| parts(s, &mut |e| walk(e, f), &mut |_| {}));
}

impl Facts {
    /// Whether the fields of this library table may have changed.
    pub fn is_escaped(&self, lib: &str) -> bool {
        self.escaped.contains(lib)
    }

    /// The library function or table `e` always stands for.
    pub fn builtin(&self, vars: &[Var], e: &Expr) -> Option<&'static str> {
        if !self.closed {
            return Option::None;
        }
        match strip(e) {
            Expr::Local(v) => vars[*v].builtin,
            Expr::Global(n, _) if !self.assigned.contains(n) => {
                if let Some(l) = LIBS.iter().find(|l| *l == n) {
                    return Some(l);
                }
                library(n).map(|(n, _)| n)
            }
            Expr::Index(o, k, _) => {
                let lib = self.builtin(vars, o)?;
                if !LIBS.contains(&lib) || self.escaped.contains(lib) {
                    return Option::None;
                }
                let k = field(k)?;
                match (lib, k) {
                    ("math", "pi") => Some("math.pi"),
                    ("math", "huge") => Some("math.huge"),
                    ("math", "maxinteger") => Some("math.maxinteger"),
                    ("math", "mininteger") => Some("math.mininteger"),
                    _ => library(&format!("{lib}.{k}")).map(|(n, _)| n),
                }
            }
            _ => Option::None,
        }
    }

    /// The function `e` always stands for.
    pub fn fixed(&self, c: &Chunk, e: &Expr) -> Option<FuncId> {
        match strip(e) {
            Expr::Local(v) => c.vars[*v].fixed,
            Expr::Global(n, _) => self.global_fixed.get(n).copied(),
            Expr::Func(f) => Some(*f),
            _ => Option::None,
        }
    }

    /// Whether a call of `callee` gives exactly one value.
    pub fn single(&self, c: &Chunk, callee: &Expr, argc: usize) -> bool {
        if let Some(b) = self.builtin(&c.vars, callee) {
            return match b {
                "string.byte" => false, // none past the end
                "select" | "math.tointeger" => false,
                "getmetatable" | "tostring" => argc > 0,
                _ => library(b).is_some_and(|(_, k)| k != 'm'),
            };
        }
        self.fixed(c, callee).is_some_and(|f| c.funcs[f].single)
    }

    pub fn return_kind(&self, f: FuncId) -> Kind {
        match self.returns[f] {
            // A function that escapes may be called where its kind is not known.
            Float if self.leaked.contains(&f) => Num,
            k => k,
        }
    }

    /// The kind of `e` used as one value.
    pub fn kind(&self, c: &Chunk, e: &Expr) -> Kind {
        match e {
            Expr::Nil => Nil,
            Expr::True | Expr::False => Bool,
            Expr::Int(v) => range(*v as i128, *v as i128),
            Expr::Num(_) => Float,
            Expr::Str(_) => Str,
            Expr::Local(v) => match c.vars[*v].builtin {
                Some(_) => Any,
                Option::None => c.vars[*v].kind,
            },
            Expr::Func(_) => Func,
            Expr::Table(..) => Table,
            Expr::Paren(e) => self.kind(c, e),
            Expr::Index(..) => match self.builtin(&c.vars, e) {
                Some("math.pi" | "math.huge") => Float,
                Some("math.maxinteger" | "math.mininteger") => Integer,
                _ => Any,
            },
            Expr::Global(..) | Expr::Vararg | Expr::Method(..) => Any,
            Expr::Call(f, args, _) => {
                if let Some(b) = self.builtin(&c.vars, f) {
                    return match (b, args.first().map(|a| self.kind(c, a))) {
                        ("math.floor" | "math.ceil" | "math.abs", Some(Int(l, h))) if b != "math.abs" => Int(l, h),
                        ("math.abs", Some(Int(l, h))) => Int(0, h.max(-l)),
                        ("math.abs", Some(Float)) => Float,
                        ("math.random", Option::None) => Float,
                        ("math.max" | "math.min", _) if args.len() == 2 => {
                            let (a, b) = (self.kind(c, &args[0]), self.kind(c, &args[1]));
                            if a.is_num() && b.is_num() { a.join(b) } else { Num }
                        }
                        _ => library(b).map_or(Any, |(_, k)| result_kind(k)),
                    };
                }
                match self.fixed(c, f) {
                    Some(f) if c.funcs[f].single => self.return_kind(f),
                    _ => Any,
                }
            }
            Expr::Un(op, a, _) => match op {
                UnOp::Not => Bool,
                UnOp::Neg => negate(self.kind(c, a)),
                UnOp::Len => match self.kind(c, a) {
                    Str => Int(0, 1 << 47),
                    Kind::None => Kind::None,
                    _ => Any,
                },
                UnOp::BNot => match self.kind(c, a) {
                    Kind::None => Kind::None,
                    k if k.is_num() => Integer,
                    _ => Any,
                },
            },
            Expr::Bin(op, a, b, _) => {
                let (ka, kb) = (self.kind(c, a), self.kind(c, b));
                match op {
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => Bool,
                    BinOp::And if ka == Nil => Nil,
                    BinOp::And if ka.truthy() => kb,
                    BinOp::Or if ka.truthy() => ka,
                    BinOp::Or if ka == Nil => kb,
                    // `x and 1 or 2`: never the falsy `x`.
                    BinOp::Or => match strip(a) {
                        Expr::Bin(BinOp::And, _, y, _) if self.kind(c, y).truthy() => self.kind(c, y).join(kb),
                        _ => ka.join(kb),
                    },
                    BinOp::And => ka.join(kb),
                    BinOp::Concat => match (ka, kb) {
                        (Kind::None, _) | (_, Kind::None) => Kind::None,
                        _ if (ka == Str || ka.is_num()) && (kb == Str || kb.is_num()) => Str,
                        _ => Any,
                    },
                    _ => arith(*op, ka, kb),
                }
            }
        }
    }
}

/// Whether control never runs off the end of `b`.
fn ends(f: &Facts, c: &Chunk, b: &Block) -> bool {
    match b.stmts.last() {
        Some(Stmt::Return(..)) => true,
        Some(Stmt::Do(b)) => ends(f, c, b),
        Some(Stmt::If(arms, Some(o))) => arms.iter().all(|(_, b)| ends(f, c, b)) && ends(f, c, o),
        Some(Stmt::Call(Expr::Call(callee, ..))) => f.builtin(&c.vars, callee) == Some("error"),
        _ => false,
    }
}

/// Whether `e` may give any number of values.
pub fn is_multi(e: &Expr) -> bool {
    matches!(e, Expr::Call(..) | Expr::Method(..) | Expr::Vararg)
}

/// Whether `f` looks like the library's `error`.
pub fn names_error(c: &Chunk, f: &Expr) -> bool {
    match strip(f) {
        Expr::Global(n, _) => n == "error",
        Expr::Local(v) => c.vars[*v].name == "error" || c.vars[*v].raises,
        Expr::Index(_, k, _) => field(k) == Some("error"),
        _ => false,
    }
}

/// Fills in what `c`'s variables and functions are. `library_known` is false for a
/// chunk that others may have changed the library for.
pub fn infer(c: &mut Chunk, library_known: bool) -> Facts {
    let n = c.funcs.len();
    let mut f = Facts {
        closed: library_known,
        assigned: HashSet::new(),
        escaped: HashSet::new(),
        leaked: HashSet::new(),
        returns: vec![Kind::None; n],
        global_fixed: HashMap::new(),
        by_name: HashMap::new(),
    };
    // Bodies out of the tree, so that facts can be written while reading it.
    let bodies: Vec<Block> = c.funcs.iter_mut().map(|x| std::mem::take(&mut x.body)).collect();
    for (id, x) in c.funcs.iter().enumerate() {
        let last = x.name.rsplit(['.', ':']).next().unwrap_or("").to_owned();
        f.by_name.entry(last).or_default().push(id);
    }

    // Names that are always one function or one library entry.
    let mut metatables = false;
    for b in &bodies {
        each_stmt(b, &mut |s| match s {
            Stmt::Assign(t, ..) => {
                for t in t {
                    if let Expr::Global(n, _) = t {
                        f.assigned.insert(n.clone());
                    }
                }
            }
            Stmt::LocalFunc(v, id) if !c.vars[*v].assigned => c.vars[*v].fixed = Some(*id),
            Stmt::Local(vs, es, _) => {
                for (v, e) in vs.iter().zip(es) {
                    if c.vars[*v].assigned || c.vars[*v].attrib == Attrib::Close {
                        continue;
                    }
                    match e {
                        Expr::Func(id) => c.vars[*v].fixed = Some(*id),
                        e => c.vars[*v].raises = names_error(c, e),
                    }
                }
            }
            _ => {}
        });
        each_expr(b, &mut |e| match e {
            Expr::Global(n, _) if OPENERS.contains(&n.as_str()) => f.closed = false,
            Expr::Global(n, _) if n == "getmetatable" => metatables = true,
            _ => {}
        });
    }
    if metatables {
        f.escaped.insert("string"); // through a string's `__index`
    }
    if f.closed {
        let mut count: HashMap<&str, usize> = HashMap::new();
        for b in &bodies {
            each_stmt(b, &mut |s| {
                if let Stmt::Assign(t, ..) = s {
                    for t in t {
                        if let Expr::Global(n, _) = t {
                            *count.entry(n).or_default() += 1;
                        }
                    }
                }
            });
        }
        for s in &bodies[0].stmts {
            if let Stmt::Assign(t, v, _) = s {
                if let ([Expr::Global(n, _)], [Expr::Func(id)]) = (t.as_slice(), v.as_slice()) {
                    if count[n.as_str()] == 1 && library(n).is_none() && !LIBS.contains(&n.as_str()) {
                        f.global_fixed.insert(n.clone(), *id);
                    }
                }
            }
        }
        // `local floor = math.floor`, `local t = table`; twice, for an alias
        // of an alias.
        for _ in 0..2 {
            for b in &bodies {
                each_stmt(b, &mut |s| {
                    let Stmt::Local(vs, es, _) = s else { return };
                    for (v, e) in vs.iter().zip(es) {
                        if !c.vars[*v].assigned && c.vars[*v].attrib != Attrib::Close {
                            c.vars[*v].builtin = f.builtin(&c.vars, e);
                        }
                    }
                });
            }
        }
        // A library table that is passed on or written to is any table.
        let mut lost: Vec<&'static str> = Vec::new();
        {
            let mut whole = |f: &Facts, e: &Expr| {
                if let Some(b) = f.builtin(&c.vars, e) {
                    if LIBS.contains(&b) {
                        lost.push(b);
                    }
                }
            };
            for b in &bodies {
                each_stmt(b, &mut |s| {
                    if let Stmt::Assign(t, ..) = s {
                        for t in t {
                            if let Expr::Index(o, k, _) = t {
                                // A new name beside the library's own is harmless.
                                let known = |l: &str, k: &str| library(&format!("{l}.{k}")).is_some();
                                match (f.builtin(&c.vars, o), field(k)) {
                                    (Some(l), Some(k)) if !known(l, k) && l != "math" => {}
                                    _ => whole(&f, o),
                                }
                            }
                        }
                    }
                    let mut direct = |e: &Expr| whole(&f, e);
                    match s {
                        // An alias is tracked by its own uses.
                        Stmt::Local(vs, es, _) => {
                            for (i, e) in es.iter().enumerate() {
                                if vs.get(i).is_none_or(|v| c.vars[*v].builtin.is_none()) {
                                    direct(e);
                                }
                            }
                        }
                        s => parts(s, &mut direct, &mut |_| {}),
                    }
                });
                each_expr(b, &mut |e| {
                    if let Expr::Index(o, k, _) = e {
                        if field(k).is_none() {
                            whole(&f, o);
                        }
                        whole(&f, k);
                    } else {
                        operands(e, &mut |x| whole(&f, x));
                    }
                });
            }
        }
        f.escaped.extend(lost);
        for v in c.vars.iter_mut() {
            if v.builtin.is_some_and(|b| b.split('.').next().is_some_and(|l| b.contains('.') && f.escaped.contains(l))) {
                v.builtin = Option::None;
            }
        }
    }

    // Functions called from places that are all known: named where they are
    // written, and the name used only to call them.
    let mut plain: HashSet<*const Expr> = HashSet::new();
    for b in &bodies {
        each_stmt(b, &mut |s| match s {
            Stmt::Local(vs, es, _) => {
                for (v, e) in vs.iter().zip(es) {
                    if c.vars[*v].fixed.is_some() {
                        plain.insert(e);
                    }
                }
            }
            Stmt::Assign(ts, es, _) => {
                if let ([Expr::Global(n, _)], [e]) = (ts.as_slice(), es.as_slice()) {
                    if f.global_fixed.contains_key(n) {
                        plain.insert(&ts[0]);
                        plain.insert(e);
                    }
                }
            }
            _ => {}
        });
        each_expr(b, &mut |e| {
            if let Expr::Call(g, ..) = e {
                plain.insert(&**g);
            }
        });
    }
    for b in &bodies {
        each_expr(b, &mut |e| {
            if !plain.contains(&(e as *const Expr)) || matches!(e, Expr::Paren(_)) {
                match e {
                    Expr::Local(v) => f.leaked.extend(c.vars[*v].fixed),
                    Expr::Global(n, _) => f.leaked.extend(f.global_fixed.get(n)),
                    Expr::Func(id) => {
                        f.leaked.insert(*id);
                    }
                    _ => {}
                }
            }
        });
    }
    f.leaked.insert(0);

    // Which functions give exactly one value: assume all, then disprove.
    for id in 0..n {
        c.funcs[id].single = ends(&f, c, &bodies[id]) && id != 0;
        let mut blames = false;
        each_expr(&bodies[id], &mut |e| {
            if let Expr::Call(g, a, _) = e {
                blames |= names_error(c, g) && a.len() > 1 && !matches!(a[1], Expr::Int(0 | 1));
            }
        });
        c.funcs[id].blames_caller = blames;
    }
    loop {
        let mut changed = false;
        for id in 0..n {
            if !c.funcs[id].single {
                continue;
            }
            let mut ok = true;
            each_stmt(&bodies[id], &mut |s| {
                if let Stmt::Return(v) = s {
                    ok &= match v.as_slice() {
                        [Expr::Call(g, a, _)] => f.single(c, g, a.len()),
                        [e] => !is_multi(e),
                        _ => false,
                    };
                }
            });
            if !ok {
                c.funcs[id].single = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Which functions may yield: assume none, then find a way.
    loop {
        let mut changed = false;
        for id in 0..n {
            if c.funcs[id].yields {
                continue;
            }
            let mut may = false;
            let known = |g: &Expr| match f.builtin(&c.vars, g) {
                Some(b) => !matches!(b, "pcall" | "xpcall" | "coroutine.yield" | "coroutine.isyieldable"),
                Option::None => f.fixed(c, g).is_some_and(|g| !c.funcs[g].yields),
            };
            each_expr(&bodies[id], &mut |e| match e {
                Expr::Call(g, ..) => may |= !known(g),
                // A method of a string cannot yield, but which one is it?
                Expr::Method(..) => may = true,
                _ => {}
            });
            each_stmt(&bodies[id], &mut |s| {
                if let Stmt::GenFor { exprs, .. } = s {
                    let plain = matches!(&exprs[0], Expr::Call(g, ..)
                        if matches!(f.builtin(&c.vars, g), Some("pairs" | "ipairs")));
                    may |= !plain;
                }
                // So may what closes a variable.
                if let Stmt::Local(v, ..) = s {
                    may |= v.iter().any(|v| c.vars[*v].attrib == Attrib::Close);
                }
            });
            if may {
                c.funcs[id].yields = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    kinds(&mut f, c, &bodies);
    for (x, b) in c.funcs.iter_mut().zip(bodies) {
        x.body = b;
    }
    f
}

/// The kinds of all variables and results: the least that is true of every
/// assignment. A range that keeps growing is given up after a few rounds.
fn kinds(f: &mut Facts, c: &mut Chunk, bodies: &[Block]) {
    const ROUNDS: usize = 12;
    for id in 0..c.funcs.len() {
        if f.leaked.contains(&id) {
            for p in c.funcs[id].params.clone() {
                c.vars[p].kind = Any;
            }
        }
    }
    for round in 0.. {
        let mut new: Vec<(VarId, Kind)> = Vec::new();
        let mut rets: Vec<(FuncId, Kind)> = Vec::new();
        for (id, b) in bodies.iter().enumerate() {
            each_stmt(b, &mut |s| match s {
                Stmt::Local(vs, es, _) => {
                    for (i, v) in vs.iter().enumerate() {
                        let k = match es.get(i) {
                            Some(e) if i + 1 < es.len() || !is_multi(e) => f.kind(c, e),
                            Some(e) if vs.len() == es.len() => f.kind(c, e),
                            Some(_) => Any,
                            Option::None if es.last().is_some_and(is_multi) => Any,
                            Option::None => Nil,
                        };
                        new.push((*v, k));
                    }
                }
                Stmt::LocalFunc(v, _) => new.push((*v, Func)),
                Stmt::Assign(ts, es, _) => {
                    for (i, t) in ts.iter().enumerate() {
                        let Expr::Local(v) = t else { continue };
                        let k = match es.get(i) {
                            Some(e) if i + 1 < es.len() || !is_multi(e) || ts.len() == es.len() => f.kind(c, e),
                            Some(_) => Any,
                            Option::None if es.last().is_some_and(is_multi) => Any,
                            Option::None => Nil,
                        };
                        new.push((*v, k));
                    }
                }
                Stmt::NumFor { var, start, step, .. } => new.push((*var, loop_kind(f, c, start, step.as_ref()))),
                Stmt::GenFor { vars, exprs, .. } => {
                    let ipairs = matches!(&exprs[0], Expr::Call(g, ..) if f.builtin(&c.vars, g) == Some("ipairs"));
                    for (i, v) in vars.iter().enumerate() {
                        new.push((*v, if i == 0 && ipairs { Int(1, 1 << 47) } else { Any }));
                    }
                }
                Stmt::Return(v) => {
                    if let [e] = v.as_slice() {
                        rets.push((id, f.kind(c, e)));
                    }
                }
                _ => {}
            });
            each_expr(b, &mut |e| {
                let Expr::Call(g, a, _) = e else { return };
                let Some(id) = f.fixed(c, g) else { return };
                if f.leaked.contains(&id) {
                    return;
                }
                let open = a.last().is_some_and(is_multi);
                for (i, p) in c.funcs[id].params.iter().enumerate() {
                    let k = match a.get(i) {
                        Some(e) if i + 1 < a.len() || !is_multi(e) => f.kind(c, e),
                        _ if open => Any,
                        _ => Nil,
                    };
                    new.push((*p, k));
                }
            });
        }
        let mut changed = false;
        let mut set = |old: &mut Kind, k: Kind| {
            let mut j = old.join(k);
            if j != *old {
                if round >= 3 && matches!(j, Int(..)) && *old != Kind::None {
                    j = Integer;
                }
                if round >= ROUNDS {
                    j = Any;
                }
                *old = j;
                changed = true;
            }
        };
        for (v, k) in new {
            set(&mut c.vars[v].kind, k);
        }
        for (id, k) in rets {
            set(&mut f.returns[id], k);
        }
        if !changed {
            break;
        }
    }
    // Code that never runs says nothing of its variables.
    for v in c.vars.iter_mut().filter(|v| v.kind == Kind::None) {
        v.kind = Any;
    }
    for r in f.returns.iter_mut().filter(|r| **r == Kind::None) {
        *r = Any;
    }
}

/// How a numeric `for` counts.
#[derive(Clone, Copy, PartialEq)]
pub enum Counter {
    /// From an integer of known range by this constant.
    Int(i64),
    /// All floats.
    Float,
    /// From a start only known at run time, by this constant.
    Mixed(i64),
    General,
}

pub fn counter(f: &Facts, c: &Chunk, start: &Expr, step: Option<&Expr>) -> Counter {
    let ks = f.kind(c, start);
    let by = match step {
        Option::None => Some(1),
        Some(Expr::Int(v)) if *v != 0 && v.unsigned_abs() <= 16 => Some(*v),
        Some(_) => Option::None,
    };
    match (ks, by) {
        (Int(lo, hi), Some(by)) if lo > -(1 << 52) && hi < 1 << 52 => Counter::Int(by),
        (Float, Some(_)) => Counter::Float,
        (Float, _) if step.is_some_and(|s| f.kind(c, s).is_num()) => Counter::Float,
        (Int(..), _) if step.is_some_and(|s| f.kind(c, s) == Float) => Counter::Float,
        (_, Some(by)) => Counter::Mixed(by),
        _ => Counter::General,
    }
}

fn loop_kind(f: &Facts, c: &Chunk, start: &Expr, step: Option<&Expr>) -> Kind {
    match counter(f, c, start, step) {
        Counter::Int(by) => {
            // No loop runs this many times: an empty one takes days.
            let far = by << 48;
            let Int(lo, hi) = f.kind(c, start) else { return Any };
            if by > 0 { Int(lo, hi + far) } else { Int(lo + far, hi) }
        }
        Counter::Float => Float,
        _ => match f.kind(c, start) {
            Kind::None => Kind::None,
            k if k.is_num() => Num,
            _ => Num,
        },
    }
}
