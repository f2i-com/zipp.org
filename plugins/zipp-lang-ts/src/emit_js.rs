//! JavaScript text for the tree the TypeScript front end produces, with a
//! source map back to the TypeScript it came from.
//!
//! `lang/ts` has already dropped the types and lowered `enum`, `namespace`,
//! parameter properties, legacy decorators and JSX to JavaScript's own nodes,
//! so what is left is to spell each node such that the core's parser reads the
//! same tree back. Three things a tree says that text can lose are kept here:
//!
//! - **Grouping.** An operand is parenthesized when its operator binds less
//!   tightly than its place allows ([`Level`]), never otherwise: a sum of a
//!   thousand terms would come back nested a thousand parentheses deep, past
//!   the parser's limit.
//! - **Names no program can write.** Lowering names its temporaries `%args`,
//!   `%jsx` and so on, so that they shadow nothing. Text needs identifiers:
//!   they are spelled with a prefix that no name in the program starts with
//!   ([`Emitter::ident`]).
//! - **Positions.** Each call and `new` records where it was written, which is
//!   what a stack frame reports ([`SourceMap`]).

use crate::parse::ast::*;
use crate::parse::token::StrVal;
use std::fmt::Write;

/// `prog` as JavaScript. `orig_src` is the text it was read from and `file`
/// the name the source map gives that text; the map is an inline comment on
/// the last line, and says whether the text is a module's.
pub fn emit_program(prog: &Program, orig_src: &str, file: &str) -> String {
    let (mut out, marks) = emit_marked(prog, orig_src);
    let map = SourceMap::encode(&out, orig_src, &marks, file, prog.goal);
    out.push_str("//# sourceMappingURL=data:application/json;charset=utf-8;base64,");
    push_base64(&mut out, map.as_bytes());
    out.push('\n');
    out
}

/// The JavaScript, and the position in it and in the original of every call.
fn emit_marked(prog: &Program, orig_src: &str) -> (String, Vec<(u32, u32)>) {
    let mut prefix = String::from("$ts$");
    loop {
        let mut e = Emitter {
            out: String::with_capacity(orig_src.len()),
            marks: Vec::new(),
            prefix: &prefix,
            prefix_taken: false,
            head_start: usize::MAX,
            head: Head::None,
            no_in: false,
        };
        e.directives(&prog.directives);
        e.stmts(&prog.body);
        // A module that kept none of its imports and exports is still one
        // (tsc writes the same line): strict, and not CommonJS.
        if prog.goal == Goal::Module
            && !prog.body.iter().any(|s| matches!(s, Stmt::Import(_) | Stmt::Export(_)))
        {
            e.out.push_str("export {};\n");
        }
        if !e.prefix_taken {
            return (e.out, e.marks);
        }
        prefix.push('$');
    }
}

/// How tightly an expression binds, loosest first: the productions of
/// ECMAScript's expression grammar.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// `a, b`
    Comma,
    /// AssignmentExpression: `=`, arrows, `yield`
    Assign,
    /// `?:`
    Cond,
    /// `??`
    Coalesce,
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Equality,
    Relational,
    Shift,
    Additive,
    Multiplicative,
    Exponent,
    /// UnaryExpression: prefix operators and `await`
    Unary,
    /// UpdateExpression in its postfix form
    Postfix,
    /// An optional chain, which ends where its short circuit does
    Chain,
    /// CallExpression and MemberExpression
    Call,
    Primary,
}

impl Level {
    /// The next tighter level: what the right operand of a left-associative
    /// operator has to be.
    fn next(self) -> Level {
        match self {
            Level::Comma => Level::Assign,
            Level::Assign => Level::Cond,
            Level::Cond => Level::Coalesce,
            Level::Coalesce => Level::Or,
            Level::Or => Level::And,
            Level::And => Level::BitOr,
            Level::BitOr => Level::BitXor,
            Level::BitXor => Level::BitAnd,
            Level::BitAnd => Level::Equality,
            Level::Equality => Level::Relational,
            Level::Relational => Level::Shift,
            Level::Shift => Level::Additive,
            Level::Additive => Level::Multiplicative,
            Level::Multiplicative => Level::Exponent,
            Level::Exponent => Level::Unary,
            Level::Unary => Level::Postfix,
            Level::Postfix => Level::Chain,
            Level::Chain => Level::Call,
            Level::Call | Level::Primary => Level::Primary,
        }
    }
}

fn binary(op: BinaryOp) -> (&'static str, Level) {
    match op {
        BinaryOp::Add => (" + ", Level::Additive),
        BinaryOp::Sub => (" - ", Level::Additive),
        BinaryOp::Mul => (" * ", Level::Multiplicative),
        BinaryOp::Div => (" / ", Level::Multiplicative),
        BinaryOp::Rem => (" % ", Level::Multiplicative),
        BinaryOp::Exp => (" ** ", Level::Exponent),
        BinaryOp::Eq => (" == ", Level::Equality),
        BinaryOp::NotEq => (" != ", Level::Equality),
        BinaryOp::StrictEq => (" === ", Level::Equality),
        BinaryOp::StrictNotEq => (" !== ", Level::Equality),
        BinaryOp::Lt => (" < ", Level::Relational),
        BinaryOp::LtEq => (" <= ", Level::Relational),
        BinaryOp::Gt => (" > ", Level::Relational),
        BinaryOp::GtEq => (" >= ", Level::Relational),
        BinaryOp::In => (" in ", Level::Relational),
        BinaryOp::Instanceof => (" instanceof ", Level::Relational),
        BinaryOp::Shl => (" << ", Level::Shift),
        BinaryOp::Shr => (" >> ", Level::Shift),
        BinaryOp::UShr => (" >>> ", Level::Shift),
        BinaryOp::BitAnd => (" & ", Level::BitAnd),
        BinaryOp::BitOr => (" | ", Level::BitOr),
        BinaryOp::BitXor => (" ^ ", Level::BitXor),
    }
}

fn logical(op: LogicalOp) -> (&'static str, Level) {
    match op {
        LogicalOp::And => (" && ", Level::And),
        LogicalOp::Or => (" || ", Level::Or),
        LogicalOp::Coalesce => (" ?? ", Level::Coalesce),
    }
}

fn assign(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => " = ",
        AssignOp::Add => " += ",
        AssignOp::Sub => " -= ",
        AssignOp::Mul => " *= ",
        AssignOp::Div => " /= ",
        AssignOp::Rem => " %= ",
        AssignOp::Exp => " **= ",
        AssignOp::Shl => " <<= ",
        AssignOp::Shr => " >>= ",
        AssignOp::UShr => " >>>= ",
        AssignOp::BitAnd => " &= ",
        AssignOp::BitOr => " |= ",
        AssignOp::BitXor => " ^= ",
        AssignOp::LogicalAnd => " &&= ",
        AssignOp::LogicalOr => " ||= ",
        AssignOp::LogicalCoalesce => " ??= ",
    }
}

/// The level of the text [`Emitter::expr`] writes for `e`.
fn level(e: &Expr) -> Level {
    match e {
        Expr::Seq(_) => Level::Comma,
        Expr::Assign { .. } | Expr::Arrow(_) | Expr::Yield { .. } => Level::Assign,
        Expr::Cond { .. } => Level::Cond,
        Expr::Binary { op, .. } => binary(*op).1,
        Expr::Logical { op, .. } => logical(*op).1,
        Expr::PrivateIn { .. } => Level::Relational,
        Expr::Unary { .. } | Expr::Await(_) => Level::Unary,
        Expr::Update { prefix: true, .. } => Level::Unary,
        Expr::Update { prefix: false, .. } => Level::Postfix,
        // Spelled as a division (`num_lit`).
        Expr::Num(n) if n.is_nan() => Level::Multiplicative,
        // A negative constant (a folded enum member) is written with `-`.
        Expr::Num(n) if n.is_sign_negative() => Level::Unary,
        Expr::Chain(_) => Level::Chain,
        Expr::Call(_) | Expr::New { .. } | Expr::Member(_) | Expr::TaggedTemplate { .. } | Expr::ImportCall { .. } => {
            Level::Call
        }
        _ => Level::Primary,
    }
}

/// Whether `e` may follow `new` bare: `new a.b.C(x)`. A call in it would end
/// the callee early (`new (f().C)(x)` is not `new f().C(x)`).
fn plain_callee(e: &Expr) -> bool {
    match e {
        Expr::Ident(_) | Expr::This => true,
        Expr::Member(m) => matches!(m.object, Expr::Super) || plain_callee(&m.object),
        _ => false,
    }
}

/// Whether an `else` after `s` would join an `if` inside it.
fn takes_else(s: &Stmt) -> bool {
    match s {
        Stmt::If { alt: None, .. } => true,
        Stmt::If { alt: Some(b), .. } => takes_else(b),
        Stmt::While { body, .. }
        | Stmt::For { body, .. }
        | Stmt::ForIn { body, .. }
        | Stmt::ForOf { body, .. }
        | Stmt::Labeled { body, .. }
        | Stmt::With { body, .. } => takes_else(body),
        _ => false,
    }
}

/// What an expression at [`Emitter::head_start`] may not begin with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    None,
    /// An expression statement: not `{`, `function`, `class` or `let [`.
    Statement,
    /// An arrow's expression body: not `{`.
    ArrowBody,
    /// `export default`: not a function or class, which it would declare.
    ExportDefault,
}

struct Emitter<'a> {
    out: String,
    /// `(offset in out, offset in the original)` of each call and `new`, as
    /// `CallExpr::pos` places them.
    marks: Vec<(u32, u32)>,
    /// What stands for the `%` of lowering's names.
    prefix: &'a str,
    /// The program has a name starting with `prefix`.
    prefix_taken: bool,
    /// Where the expression `head` restricts begins in `out`.
    head_start: usize,
    head: Head,
    /// Inside a `for` head's initializer, where a bare `in` would end it.
    no_in: bool,
}

impl Emitter<'_> {
    fn put(&mut self, s: &str) {
        self.out.push_str(s);
    }

    // ---- names and literals ----------------------------------------------

    /// A name that binds or refers to a variable.
    fn ident(&mut self, n: &str) {
        match n.strip_prefix('%') {
            Some(rest) => {
                self.out.push_str(self.prefix);
                self.out.push_str(rest);
            }
            None => {
                self.prefix_taken |= n.starts_with(self.prefix);
                self.out.push_str(n);
            }
        }
    }

    fn private(&mut self, n: &str) {
        self.out.push('#');
        self.out.push_str(n);
    }

    fn str_lit(&mut self, s: &StrVal) {
        self.out.push('"');
        match s {
            StrVal::Utf8(text) => {
                for ch in text.chars() {
                    match ch {
                        '"' => self.put("\\\""),
                        '\\' => self.put("\\\\"),
                        '\n' => self.put("\\n"),
                        '\r' => self.put("\\r"),
                        '\t' => self.put("\\t"),
                        '\u{2028}' => self.put("\\u2028"),
                        '\u{2029}' => self.put("\\u2029"),
                        c if (c as u32) < 0x20 || c == '\u{7f}' => {
                            let _ = write!(self.out, "\\u{:04x}", c as u32);
                        }
                        c => self.out.push(c),
                    }
                }
            }
            StrVal::Utf16(units) => {
                for &u in units {
                    if (0x20..0x7f).contains(&u) && u != b'"' as u16 && u != b'\\' as u16 {
                        self.out.push(u as u8 as char);
                    } else {
                        let _ = write!(self.out, "\\u{u:04x}");
                    }
                }
            }
        }
        self.out.push('"');
    }

    fn num_lit(&mut self, n: f64) {
        if n.is_nan() {
            // Not by the name: a program may bind `NaN` and `Infinity`.
            self.put("0 / 0");
            return;
        }
        if n.is_sign_negative() {
            // `- -1`, never `--1`.
            if self.out.ends_with('-') {
                self.out.push(' ');
            }
            self.out.push('-');
        }
        let n = n.abs();
        if n.is_infinite() {
            self.put("1e999");
        } else if n >= 1e21 || (n != 0.0 && n < 1e-6) {
            let _ = write!(self.out, "{n:e}");
        } else {
            let _ = write!(self.out, "{n}");
        }
    }

    /// Source text kept as written: a template chunk or a regex pattern.
    fn raw_text(&mut self, s: &StrVal) {
        match s {
            StrVal::Utf8(s) => self.put(s),
            StrVal::Utf16(units) => {
                for r in char::decode_utf16(units.iter().copied()) {
                    match r {
                        Ok(c) => self.out.push(c),
                        Err(e) => {
                            let _ = write!(self.out, "\\u{:04x}", e.unpaired_surrogate());
                        }
                    }
                }
            }
        }
    }

    fn template_lit(&mut self, t: &TemplateLit) {
        self.out.push('`');
        for (i, q) in t.quasis.iter().enumerate() {
            self.raw_text(&q.raw);
            if let Some(ex) = t.exprs.get(i) {
                self.put("${");
                self.nested(ex, Level::Comma);
                self.out.push('}');
            }
        }
        self.out.push('`');
    }

    fn directives(&mut self, list: &[Directive]) {
        for d in list {
            // The raw text has no quotes of its own, and an unescaped one of
            // the kind it was written in cannot be inside it.
            let bytes = d.raw.as_bytes();
            let mut i = 0;
            let mut double = false;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 1,
                    b'"' => double = true,
                    _ => {}
                }
                i += 1;
            }
            let q = if double { '\'' } else { '"' };
            self.out.push(q);
            self.put(&d.raw);
            self.out.push(q);
            self.put(";\n");
        }
    }

    // ---- statements --------------------------------------------------------

    fn stmts(&mut self, list: &[Stmt]) {
        for s in list {
            self.stmt(s);
            self.out.push('\n');
        }
    }

    fn block(&mut self, list: &[Stmt]) {
        self.put("{\n");
        self.stmts(list);
        self.out.push('}');
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Block(stmts) => self.block(stmts),
            Stmt::Empty => self.out.push(';'),
            Stmt::Expr(e) => {
                self.headed(e, Head::Statement, Level::Comma);
                self.out.push(';');
            }
            Stmt::If { test, cons, alt } => {
                self.put("if (");
                self.nested(test, Level::Comma);
                self.put(") ");
                let Some(alt) = alt else {
                    self.stmt(cons);
                    return;
                };
                if takes_else(cons) {
                    self.put("{ ");
                    self.stmt(cons);
                    self.put(" }");
                } else {
                    self.stmt(cons);
                }
                self.put(" else ");
                self.stmt(alt);
            }
            Stmt::While { test, body } => {
                self.put("while (");
                self.nested(test, Level::Comma);
                self.put(") ");
                self.stmt(body);
            }
            Stmt::DoWhile { body, test } => {
                self.put("do ");
                self.stmt(body);
                self.put(" while (");
                self.nested(test, Level::Comma);
                self.put(");");
            }
            Stmt::For { init, test, update, body } => {
                self.put("for (");
                match init.as_deref() {
                    Some(ForInit::Var(vd)) => {
                        self.no_in = true;
                        self.var_decl(vd);
                    }
                    Some(ForInit::Expr(e)) => {
                        self.no_in = true;
                        // `let` first would start a declaration here too.
                        self.head_start = self.out.len();
                        self.head = Head::Statement;
                        self.expr(e, Level::Comma);
                        self.head = Head::None;
                    }
                    None => {}
                }
                self.no_in = false;
                self.put("; ");
                if let Some(t) = test {
                    self.nested(t, Level::Comma);
                }
                self.put("; ");
                if let Some(u) = update {
                    self.nested(u, Level::Comma);
                }
                self.put(") ");
                self.stmt(body);
            }
            Stmt::ForIn { left, right, body } => {
                self.put("for (");
                self.for_target(left);
                self.put(" in ");
                self.nested(right, Level::Comma);
                self.put(") ");
                self.stmt(body);
            }
            Stmt::ForOf { left, right, body, is_await } => {
                self.put(if *is_await { "for await (" } else { "for (" });
                self.for_target(left);
                self.put(" of ");
                self.nested(right, Level::Assign);
                self.put(") ");
                self.stmt(body);
            }
            Stmt::Switch { disc, cases } => {
                self.put("switch (");
                self.nested(disc, Level::Comma);
                self.put(") {\n");
                for c in cases {
                    match &c.test {
                        Some(t) => {
                            self.put("case ");
                            self.nested(t, Level::Comma);
                            self.put(":\n");
                        }
                        None => self.put("default:\n"),
                    }
                    self.stmts(&c.body);
                }
                self.out.push('}');
            }
            Stmt::Return(arg) => {
                self.put("return");
                if let Some(e) = arg {
                    self.out.push(' ');
                    self.nested(e, Level::Comma);
                }
                self.out.push(';');
            }
            Stmt::Throw(arg) => {
                self.put("throw ");
                self.nested(arg, Level::Comma);
                self.out.push(';');
            }
            Stmt::Try { block, handler, finalizer } => {
                self.put("try ");
                self.block(block);
                if let Some(h) = handler {
                    self.put(" catch ");
                    if let Some(p) = &h.param {
                        self.out.push('(');
                        self.pattern(p);
                        self.put(") ");
                    }
                    self.block(&h.body);
                }
                if let Some(f) = finalizer {
                    self.put(" finally ");
                    self.block(f);
                }
            }
            Stmt::Break(label) => self.jump("break", label.as_deref()),
            Stmt::Continue(label) => self.jump("continue", label.as_deref()),
            Stmt::Labeled { label, body } => {
                self.put(label);
                self.put(": ");
                self.stmt(body);
            }
            Stmt::With { object, body } => {
                self.put("with (");
                self.nested(object, Level::Comma);
                self.put(") ");
                self.stmt(body);
            }
            Stmt::Debugger => self.put("debugger;"),
            Stmt::VarDecl(vd) => {
                self.var_decl(vd);
                self.out.push(';');
            }
            Stmt::FnDecl(f) => self.function(f),
            Stmt::ClassDecl(c) => self.class(c),
            Stmt::Import(d) => self.import_decl(d),
            Stmt::Export(d) => self.export_decl(d),
        }
    }

    fn jump(&mut self, word: &str, label: Option<&str>) {
        self.put(word);
        if let Some(l) = label {
            self.out.push(' ');
            self.put(l);
        }
        self.out.push(';');
    }

    fn var_decl(&mut self, vd: &VarDecl) {
        self.put(match vd.kind {
            VarKind::Var => "var ",
            VarKind::Let => "let ",
            VarKind::Const => "const ",
            VarKind::Using => "using ",
            VarKind::AwaitUsing => "await using ",
        });
        for (i, d) in vd.decls.iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            self.pattern(&d.id);
            if let Some(init) = &d.init {
                self.put(" = ");
                self.expr(init, Level::Assign);
            }
        }
    }

    fn for_target(&mut self, t: &ForTarget) {
        match t {
            ForTarget::Var(vd) => {
                self.no_in = true;
                self.var_decl(vd);
                self.no_in = false;
            }
            // `for (let of …)`, `for (let in …)` and `for (async of …)` are
            // not heads: the name is written `(let)`.
            ForTarget::Target(Target::Ident { name, .. }) if matches!(&**name, "let" | "async") => {
                self.out.push('(');
                self.put(name);
                self.out.push(')');
            }
            ForTarget::Target(t) => {
                self.head_start = self.out.len();
                // `let[0]` would declare; `{` and `[` patterns are wanted.
                self.head = Head::Statement;
                self.target(t);
                self.head = Head::None;
            }
        }
    }

    // ---- expressions -------------------------------------------------------

    /// `e` where brackets of some kind enclose it, so an enclosing `for`
    /// head's ban on `in` does not reach it.
    fn nested(&mut self, e: &Expr, min: Level) {
        let no_in = std::mem::replace(&mut self.no_in, false);
        self.expr(e, min);
        self.no_in = no_in;
    }

    /// `e` at a place that gives its first token another meaning.
    fn headed(&mut self, e: &Expr, head: Head, min: Level) {
        self.head_start = self.out.len();
        self.head = head;
        // A string alone would be a directive.
        if head == Head::Statement && matches!(e, Expr::Str(_)) {
            self.out.push('(');
            self.expr(e, min);
            self.out.push(')');
        } else {
            self.nested(e, min);
        }
        self.head = Head::None;
    }

    /// Whether `e`, about to be written, is at a place that would read its
    /// first token as something else.
    fn misread_here(&self, e: &Expr) -> bool {
        if self.head == Head::None || self.out.len() != self.head_start {
            return false;
        }
        match e {
            Expr::Object(..) => self.head != Head::ExportDefault,
            Expr::Function(_) | Expr::Class(_) => self.head != Head::ArrowBody,
            _ => false,
        }
    }

    fn expr(&mut self, e: &Expr, min: Level) {
        let in_operator = matches!(e, Expr::Binary { op: BinaryOp::In, .. } | Expr::PrivateIn { .. });
        if level(e) < min || self.misread_here(e) || (self.no_in && in_operator) {
            self.out.push('(');
            self.nested_bare(e);
            self.out.push(')');
        } else {
            self.bare(e);
        }
    }

    fn nested_bare(&mut self, e: &Expr) {
        let no_in = std::mem::replace(&mut self.no_in, false);
        self.bare(e);
        self.no_in = no_in;
    }

    fn bare(&mut self, e: &Expr) {
        match e {
            Expr::Ident(n) => self.ident(n),
            Expr::This => self.put("this"),
            Expr::Super => self.put("super"),
            Expr::Null => self.put("null"),
            Expr::Bool(b) => self.put(if *b { "true" } else { "false" }),
            Expr::Num(n) => self.num_lit(*n),
            Expr::BigInt(s) => {
                self.put(s);
                self.out.push('n');
            }
            Expr::Str(s) => self.str_lit(s),
            Expr::Regex { pattern, flags } => {
                self.out.push('/');
                self.raw_text(pattern);
                self.out.push('/');
                self.put(flags);
            }
            Expr::Array(elems, _) => {
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    match el {
                        Some(ArrayElem::Expr(ex)) => self.nested(ex, Level::Assign),
                        Some(ArrayElem::Spread(ex)) => {
                            self.put("...");
                            self.nested(ex, Level::Assign);
                        }
                        // A comma after a last hole keeps it an element.
                        None if i + 1 == elems.len() => self.out.push(','),
                        None => {}
                    }
                }
                self.out.push(']');
            }
            Expr::Object(members, _) => self.object(members),
            Expr::Template(t) => self.template_lit(t),
            Expr::TaggedTemplate { tag, quasi } => {
                self.callee(tag);
                self.template_lit(quasi);
            }
            Expr::Unary { op, arg } => {
                let word = match op {
                    UnaryOp::Minus => "-",
                    UnaryOp::Plus => "+",
                    UnaryOp::Not => "!",
                    UnaryOp::BitNot => "~",
                    UnaryOp::Typeof => "typeof ",
                    UnaryOp::Void => "void ",
                    UnaryOp::Delete => "delete ",
                };
                self.sign(word);
                self.expr(arg, Level::Unary);
            }
            Expr::Update { op, prefix, target } => {
                let word = match op {
                    UpdateOp::Inc => "++",
                    UpdateOp::Dec => "--",
                };
                if *prefix {
                    self.sign(word);
                    self.target(target);
                } else {
                    self.target(target);
                    self.put(word);
                }
            }
            Expr::Binary { op, left, right } => {
                let (word, at) = binary(*op);
                if *op == BinaryOp::Exp {
                    // Right-associative, and its base may not be a prefix
                    // operator's expression (`-a ** b` is no expression).
                    self.expr(left, Level::Postfix);
                    self.put(word);
                    self.expr(right, Level::Exponent);
                } else {
                    self.expr(left, at);
                    self.put(word);
                    self.expr(right, at.next());
                }
            }
            Expr::Logical { op, left, right } => {
                let (word, at) = logical(*op);
                if *op == LogicalOp::Coalesce {
                    // `??` and `||`/`&&` do not mix without parentheses.
                    let min = |e: &Expr| match e {
                        Expr::Logical { op: LogicalOp::And | LogicalOp::Or, .. } => Level::BitOr,
                        _ => Level::Coalesce,
                    };
                    self.expr(left, min(left));
                    self.put(word);
                    self.expr(right, Level::BitOr);
                } else {
                    self.expr(left, at);
                    self.put(word);
                    self.expr(right, at.next());
                }
            }
            Expr::Assign { op, target, value, .. } => {
                // An object pattern starting a statement would be a block.
                if self.head == Head::Statement || self.head == Head::ArrowBody {
                    if self.out.len() == self.head_start && matches!(target, Target::Object { .. }) {
                        self.out.push('(');
                        self.nested_bare(e);
                        self.out.push(')');
                        return;
                    }
                }
                self.target(target);
                self.put(assign(*op));
                self.expr(value, Level::Assign);
            }
            Expr::Cond { test, cons, alt } => {
                self.expr(test, Level::Coalesce);
                self.put(" ? ");
                self.nested(cons, Level::Assign);
                self.put(" : ");
                self.expr(alt, Level::Assign);
            }
            Expr::Call(c) => self.call_expr(c),
            Expr::New { callee, args, pos } => {
                self.marks.push((self.out.len() as u32, *pos));
                self.put("new ");
                if plain_callee(callee) {
                    self.expr(callee, Level::Call);
                } else {
                    self.out.push('(');
                    self.nested(callee, Level::Comma);
                    self.out.push(')');
                }
                self.args(args);
            }
            Expr::Member(m) => {
                self.member_expr(m);
            }
            // Bare: what may not continue it asks for a tighter level.
            Expr::Chain(inner) => self.bare(inner),
            Expr::Seq(exprs) => {
                for (i, ex) in exprs.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    self.expr(ex, Level::Assign);
                }
            }
            Expr::Arrow(a) => {
                if a.is_async {
                    self.put("async ");
                }
                self.params(&a.params);
                self.put(" => ");
                match &a.body {
                    ArrowBody::Expr(ex) => {
                        let (at, head) = (self.head_start, self.head);
                        self.head_start = self.out.len();
                        self.head = Head::ArrowBody;
                        self.expr(ex, Level::Assign);
                        (self.head_start, self.head) = (at, head);
                    }
                    ArrowBody::Block(b) => self.fn_body(b),
                }
            }
            Expr::Function(f) => self.function(f),
            Expr::Class(c) => self.class(c),
            Expr::Yield { arg, delegate } => {
                self.put(if *delegate { "yield*" } else { "yield" });
                if let Some(a) = arg {
                    self.out.push(' ');
                    self.expr(a, Level::Assign);
                }
            }
            Expr::Await(arg) => {
                self.put("await ");
                self.expr(arg, Level::Unary);
            }
            Expr::PrivateIn { name, object } => {
                self.private(name);
                self.put(" in ");
                self.expr(object, Level::Shift);
            }
            Expr::NewTarget => self.put("new.target"),
            Expr::ImportMeta => self.put("import.meta"),
            Expr::ImportCall { spec, options, phase } => {
                self.put(match phase {
                    ImportPhase::Evaluation => "import(",
                    ImportPhase::Source => "import.source(",
                    ImportPhase::Defer => "import.defer(",
                });
                self.nested(spec, Level::Assign);
                if let Some(o) = options {
                    self.put(", ");
                    self.nested(o, Level::Assign);
                }
                self.out.push(')');
            }
        }
    }

    /// A prefix operator, kept apart from the same sign before it (`- -x`,
    /// `+ ++x`).
    fn sign(&mut self, word: &str) {
        if self.out.as_bytes().last() == word.as_bytes().first() && matches!(word.as_bytes()[0], b'+' | b'-') {
            self.out.push(' ');
        }
        self.put(word);
    }

    fn object(&mut self, members: &[ObjectMember]) {
        if members.is_empty() {
            self.put("{}");
            return;
        }
        self.put("{ ");
        for (i, m) in members.iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            match m {
                ObjectMember::Prop { key, value, shorthand, .. } => {
                    // `{ __proto__ }` defines a property and `{ __proto__: v }`
                    // sets the prototype. A shorthand whose value lowering
                    // replaced (`ns.__proto__`) defines it by a computed key.
                    let proto = matches!(key, PropKey::Ident(k) if &**k == "__proto__");
                    match value {
                        Expr::Ident(v) if *shorthand && matches!(key, PropKey::Ident(k) if k == v) => {
                            self.ident(v);
                        }
                        _ => {
                            if *shorthand && proto {
                                self.put("[\"__proto__\"]");
                            } else {
                                self.prop_key(key);
                            }
                            self.put(": ");
                            self.nested(value, Level::Assign);
                        }
                    }
                }
                ObjectMember::Method { key, func } => self.method("", key, func),
                ObjectMember::Get { key, func } => self.method("get ", key, func),
                ObjectMember::Set { key, func } => self.method("set ", key, func),
                ObjectMember::Spread(ex) => {
                    self.put("...");
                    self.nested(ex, Level::Assign);
                }
            }
        }
        self.put(" }");
    }

    /// A method of an object or class, `word` being `get `, `set ` or empty.
    fn method(&mut self, word: &str, key: &PropKey, f: &Function) {
        self.put(word);
        if f.is_async {
            self.put("async ");
        }
        if f.is_generator {
            self.out.push('*');
        }
        self.prop_key(key);
        self.params(&f.params);
        self.out.push(' ');
        self.fn_body(&f.body);
    }

    /// What `.`, `[`, `(` or a template follows. Returns where a call on it
    /// reports itself when that is its own start (an identifier or `super`).
    fn callee(&mut self, e: &Expr) -> Option<u32> {
        let at = self.out.len() as u32;
        match e {
            // `1.x` is a malformed number; a function or literal is readable
            // only in parentheses, whatever comes before it.
            Expr::Num(_) | Expr::Function(_) | Expr::Class(_) | Expr::Object(..) => {
                self.out.push('(');
                self.nested(e, Level::Comma);
                self.out.push(')');
                None
            }
            Expr::Member(m) => self.member_expr(m),
            Expr::Ident(_) | Expr::Super => {
                self.expr(e, Level::Call);
                Some(at)
            }
            _ => {
                self.expr(e, Level::Call);
                None
            }
        }
    }

    fn call_expr(&mut self, c: &CallExpr) {
        let named = self.callee(&c.callee);
        if c.optional {
            self.put("?.");
        }
        let at = named.unwrap_or(self.out.len() as u32);
        self.marks.push((at, c.pos));
        self.args(&c.args);
    }

    fn args(&mut self, args: &[Arg]) {
        self.out.push('(');
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            match a {
                Arg::Expr(e) => self.nested(e, Level::Assign),
                Arg::Spread(e) => {
                    self.put("...");
                    self.nested(e, Level::Assign);
                }
            }
        }
        self.out.push(')');
    }

    /// Returns where a call on this member reports itself: its name, if it is
    /// written with one.
    fn member_expr(&mut self, m: &Member) -> Option<u32> {
        // `let[` starts a declaration.
        if self.head == Head::Statement
            && self.out.len() == self.head_start
            && matches!(&m.object, Expr::Ident(n) if &**n == "let")
        {
            self.put("(let)");
        } else {
            self.callee(&m.object);
        }
        if m.optional {
            self.put("?.");
        }
        match &m.prop {
            MemberProp::Computed(ex) => {
                self.out.push('[');
                self.nested(ex, Level::Comma);
                self.out.push(']');
                None
            }
            named => {
                if !m.optional {
                    self.out.push('.');
                }
                let at = self.out.len() as u32;
                match named {
                    MemberProp::Private(n) => self.private(n),
                    MemberProp::Ident(n) => self.put(n),
                    MemberProp::Computed(_) => {}
                }
                Some(at)
            }
        }
    }

    // ---- keys, targets and patterns ----------------------------------------

    fn prop_key(&mut self, k: &PropKey) {
        match k {
            PropKey::Ident(n) => self.put(n),
            PropKey::Str(s) => self.str_lit(s),
            PropKey::Num(n) => self.num_lit(*n),
            PropKey::Computed(e) => {
                self.out.push('[');
                self.nested(e, Level::Assign);
                self.out.push(']');
            }
            PropKey::Private(n) => self.private(n),
        }
    }

    fn default(&mut self, value: Option<&Expr>) {
        if let Some(v) = value {
            self.put(" = ");
            self.nested(v, Level::Assign);
        }
    }

    fn target(&mut self, t: &Target) {
        match t {
            // Written `(x) = function () {}`, which names no function.
            Target::Ident { name, covered: true } => {
                self.out.push('(');
                self.ident(name);
                self.out.push(')');
            }
            Target::Ident { name, .. } => self.ident(name),
            Target::Member(m) => {
                self.member_expr(m);
            }
            Target::Call(c) => self.call_expr(c),
            Target::Array(elems) => {
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    match el {
                        Some(te) => {
                            if te.rest {
                                self.put("...");
                            }
                            self.target(&te.target);
                            self.default(te.default.as_ref());
                        }
                        None if i + 1 == elems.len() => self.out.push(','),
                        None => {}
                    }
                }
                self.out.push(']');
            }
            Target::Object { props, rest } => {
                self.put("{ ");
                for (i, p) in props.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    // `{ a = 1 }`, not `{ a: a = 1 }`.
                    if !matches!((&p.key, &p.target),
                        (PropKey::Ident(k), Target::Ident { name, covered: false }) if k == name)
                    {
                        self.prop_key(&p.key);
                        self.put(": ");
                    }
                    self.target(&p.target);
                    self.default(p.default.as_ref());
                }
                if let Some(r) = rest {
                    if !props.is_empty() {
                        self.put(", ");
                    }
                    self.put("...");
                    self.target(r);
                }
                self.put(" }");
            }
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match p {
            Pattern::Ident(n) => self.ident(n),
            Pattern::Array(elems) => {
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    match el {
                        Some(pe) => self.pattern(&pe.pat),
                        None if i + 1 == elems.len() => self.out.push(','),
                        None => {}
                    }
                }
                self.out.push(']');
            }
            Pattern::Object { props, rest } => {
                self.put("{ ");
                for (i, p) in props.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    let name = match &p.value {
                        Pattern::Assign { left, .. } => left,
                        value => value,
                    };
                    if !matches!((&p.key, name), (PropKey::Ident(k), Pattern::Ident(n)) if k == n) {
                        self.prop_key(&p.key);
                        self.put(": ");
                    }
                    self.pattern(&p.value);
                }
                if let Some(r) = rest {
                    if !props.is_empty() {
                        self.put(", ");
                    }
                    self.put("...");
                    self.pattern(r);
                }
                self.put(" }");
            }
            Pattern::Assign { left, right } => {
                self.pattern(left);
                self.default(Some(right));
            }
            Pattern::Rest(inner) => {
                self.put("...");
                self.pattern(inner);
            }
        }
    }

    // ---- functions and classes -----------------------------------------------

    fn params(&mut self, params: &Params) {
        self.out.push('(');
        for (i, p) in params.items.iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            self.pattern(p);
        }
        self.out.push(')');
    }

    fn fn_body(&mut self, body: &FnBody) {
        debug_assert!(body.lazy_span().is_none(), "TypeScript bodies are never skipped");
        // A body is statements again, whatever expression it is part of.
        let (no_in, head) = (std::mem::replace(&mut self.no_in, false), (self.head_start, self.head));
        self.head = Head::None;
        self.put("{\n");
        self.directives(&body.directives);
        self.stmts(&body.stmts);
        self.out.push('}');
        self.no_in = no_in;
        (self.head_start, self.head) = head;
    }

    fn function(&mut self, f: &Function) {
        if f.is_async {
            self.put("async ");
        }
        self.put("function");
        if f.is_generator {
            self.out.push('*');
        }
        if let Some(name) = &f.name {
            self.out.push(' ');
            self.ident(name);
        }
        self.params(&f.params);
        self.out.push(' ');
        self.fn_body(&f.body);
    }

    fn decorators(&mut self, list: &[Expr]) {
        for d in list {
            self.put("@(");
            self.nested(d, Level::Comma);
            self.put(") ");
        }
    }

    fn class(&mut self, c: &Class) {
        let (no_in, head) = (std::mem::replace(&mut self.no_in, false), (self.head_start, self.head));
        self.head = Head::None;
        self.decorators(&c.decorators);
        self.put("class");
        if let Some(name) = &c.name {
            self.out.push(' ');
            self.ident(name);
        }
        if let Some(sup) = &c.superclass {
            self.put(" extends ");
            self.callee(sup);
        }
        self.put(" {\n");
        for m in &c.body {
            match m {
                ClassMember::Method(m) => {
                    self.decorators(&m.decorators);
                    if m.is_static {
                        self.put("static ");
                    }
                    let word = match m.kind {
                        MethodKind::Get => "get ",
                        MethodKind::Set => "set ",
                        MethodKind::Constructor | MethodKind::Method => "",
                    };
                    self.method(word, &m.key, &m.func);
                }
                ClassMember::Field(f) => {
                    self.decorators(&f.decorators);
                    if f.is_static {
                        self.put("static ");
                    }
                    if f.accessor.is_some() {
                        self.put("accessor ");
                    }
                    self.prop_key(&f.key);
                    self.default(f.value.as_ref());
                    self.out.push(';');
                }
                ClassMember::StaticBlock(stmts) => {
                    self.put("static ");
                    self.block(stmts);
                }
            }
            self.out.push('\n');
        }
        self.out.push('}');
        self.no_in = no_in;
        (self.head_start, self.head) = head;
    }

    // ---- modules -------------------------------------------------------------

    fn export_name(&mut self, n: &ModuleExportName) {
        match n {
            ModuleExportName::Ident(id) => self.ident(id),
            ModuleExportName::Str(s) => self.str_lit(s),
        }
    }

    fn import_attrs(&mut self, attrs: &[ImportAttribute]) {
        if attrs.is_empty() {
            return;
        }
        self.put(" with { ");
        for (i, a) in attrs.iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            self.str_lit(&a.key);
            self.put(": ");
            self.str_lit(&a.value);
        }
        self.put(" }");
    }

    fn import_decl(&mut self, d: &ImportDecl) {
        self.put("import ");
        self.put(match d.phase {
            ImportPhase::Evaluation => "",
            ImportPhase::Source => "source ",
            ImportPhase::Defer => "defer ",
        });
        // `default, * as ns` or `default, { a as b }`, the grammar's order,
        // whatever order the specifiers are kept in.
        let mut wrote = false;
        for sp in &d.specifiers {
            if let ImportSpecifier::Default(n) = sp {
                self.ident(n);
                wrote = true;
            }
        }
        for sp in &d.specifiers {
            if let ImportSpecifier::Namespace(n) = sp {
                self.put(if wrote { ", * as " } else { "* as " });
                self.ident(n);
                wrote = true;
            }
        }
        let mut named = false;
        for sp in &d.specifiers {
            if let ImportSpecifier::Named { imported, local } = sp {
                self.put(match (named, wrote) {
                    (true, _) => ", ",
                    (false, true) => ", { ",
                    (false, false) => "{ ",
                });
                named = true;
                self.export_name(imported);
                self.put(" as ");
                self.ident(local);
            }
        }
        if named {
            self.put(" }");
        }
        if wrote || named {
            self.put(" from ");
        }
        self.str_lit(&d.source);
        self.import_attrs(&d.attributes);
        self.out.push(';');
    }

    fn export_decl(&mut self, d: &ExportDecl) {
        match d {
            ExportDecl::Named { specifiers, source, attributes } => {
                self.put("export { ");
                for (i, sp) in specifiers.iter().enumerate() {
                    if i > 0 {
                        self.put(", ");
                    }
                    self.export_name(&sp.local);
                    self.put(" as ");
                    self.export_name(&sp.exported);
                }
                self.put(" }");
                if let Some(src) = source {
                    self.put(" from ");
                    self.str_lit(src);
                    self.import_attrs(attributes);
                }
                self.out.push(';');
            }
            ExportDecl::Default(def) => {
                self.put("export default ");
                match def {
                    ExportDefault::Expr(e) => {
                        self.headed(e, Head::ExportDefault, Level::Assign);
                        self.out.push(';');
                    }
                    ExportDefault::Function(f) => self.function(f),
                    ExportDefault::Class(c) => self.class(c),
                }
            }
            ExportDecl::All { alias, source, attributes } => {
                self.put("export *");
                if let Some(a) = alias {
                    self.put(" as ");
                    self.export_name(a);
                }
                self.put(" from ");
                self.str_lit(source);
                self.import_attrs(attributes);
                self.out.push(';');
            }
            ExportDecl::Decl(s) => {
                self.put("export ");
                self.stmt(s);
            }
        }
    }
}

// ============================================================================
// Source map
// ============================================================================

/// A source map (version 3) of one source: `mappings` alone says something,
/// one segment for each call and `new`.
struct SourceMap;

impl SourceMap {
    fn encode(out: &str, orig: &str, marks: &[(u32, u32)], file: &str, goal: Goal) -> String {
        let mut marks = marks.to_vec();
        marks.sort_unstable();
        marks.dedup_by_key(|m| m.0);
        // Both sides count columns in UTF-16 units from 0, lines from 0.
        let gen_at = Positions::of(out, marks.iter().map(|m| m.0));
        let mut by_orig: Vec<usize> = (0..marks.len()).collect();
        by_orig.sort_unstable_by_key(|&i| marks[i].1);
        let sorted = Positions::of(orig, by_orig.iter().map(|&i| marks[i].1));
        let mut orig_at = vec![(0u32, 0u32); marks.len()];
        for (at, &i) in sorted.iter().zip(&by_orig) {
            orig_at[i] = *at;
        }
        let mut mappings = String::with_capacity(marks.len() * 8);
        let (mut line, mut gen_col, mut src_line, mut src_col) = (0u32, 0i64, 0i64, 0i64);
        let mut first_on_line = true;
        for (gen, src) in gen_at.iter().zip(&orig_at) {
            while line < gen.0 {
                mappings.push(';');
                line += 1;
                gen_col = 0;
                first_on_line = true;
            }
            if !first_on_line {
                mappings.push(',');
            }
            first_on_line = false;
            push_vlq(&mut mappings, gen.1 as i64 - gen_col);
            push_vlq(&mut mappings, 0);
            push_vlq(&mut mappings, src.0 as i64 - src_line);
            push_vlq(&mut mappings, src.1 as i64 - src_col);
            (gen_col, src_line, src_col) = (gen.1 as i64, src.0 as i64, src.1 as i64);
        }
        let mut json = String::from("{\"version\":3,\"sources\":[\"");
        for c in file.chars() {
            match c {
                '"' | '\\' => {
                    json.push('\\');
                    json.push(c);
                }
                c if (c as u32) < 0x20 => {
                    let _ = write!(json, "\\u{:04x}", c as u32);
                }
                c => json.push(c),
            }
        }
        json.push_str("\"],\"names\":[],\"mappings\":\"");
        json.push_str(&mappings);
        // The host's loader asks: a script is CommonJS.
        json.push_str("\",\"x_zipp_module\":");
        json.push_str(if goal == Goal::Module { "true}" } else { "false}" });
        json
    }
}

/// The `(line, column)` of ascending byte offsets, in one pass over the text.
struct Positions;

impl Positions {
    fn of(text: &str, offsets: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
        let bytes = text.as_bytes();
        let (mut at, mut line, mut col) = (0usize, 0u32, 0u32);
        offsets
            .map(|off| {
                let off = (off as usize).min(bytes.len());
                while at < off {
                    let b = bytes[at];
                    match b {
                        b'\n' => {
                            line += 1;
                            col = 0;
                        }
                        b'\r' => {
                            // CR LF ends one line, at its LF.
                            if bytes.get(at + 1) != Some(&b'\n') {
                                line += 1;
                                col = 0;
                            }
                        }
                        0xE2 if bytes.get(at + 1) == Some(&0x80)
                            && matches!(bytes.get(at + 2), Some(0xA8 | 0xA9)) =>
                        {
                            line += 1;
                            col = 0;
                            at += 3;
                            continue;
                        }
                        // Continuation bytes add nothing, a four-byte
                        // character is two UTF-16 units.
                        0x80..=0xBF => {}
                        0xF0..=0xFF => col += 2,
                        _ => col += 1,
                    }
                    at += 1;
                }
                (line, col)
            })
            .collect()
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn push_vlq(out: &mut String, n: i64) {
    let mut v = (n.unsigned_abs() << 1) | u64::from(n < 0);
    loop {
        let digit = (v & 31) as usize;
        v >>= 5;
        out.push(BASE64[digit | if v > 0 { 32 } else { 0 }] as char);
        if v == 0 {
            return;
        }
    }
}

fn push_base64(out: &mut String, bytes: &[u8]) {
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as usize) << 16
            | (chunk.get(1).copied().unwrap_or(0) as usize) << 8
            | chunk.get(2).copied().unwrap_or(0) as usize;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(BASE64[(n >> (18 - 6 * i)) & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
}

#[cfg(test)]
mod tests;
