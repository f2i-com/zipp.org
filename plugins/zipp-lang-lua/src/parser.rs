//! Recursive-descent parser for Lua 5.4 (reference manual §9), resolving
//! names to variables as the reference compiler does.

use crate::ast::*;
use crate::infer::Kind;
use crate::lexer::{lex, token_text, LexError, Tok, Token};

/// Nesting of blocks, functions and expressions, as the reference compiler's
/// `LUAI_MAXCCALLS`.
const MAX_LEVELS: u32 = 200;
/// Operators in a row (`a + b + c ...`): the tree is as deep as the row.
const MAX_CHAIN: u32 = 2000;

struct Parser<'a> {
    src: &'a [u8],
    toks: Vec<Token>,
    pos: usize,
    funcs: Vec<Func>,
    vars: Vec<Var>,
    /// The names in scope, innermost last, over all open functions.
    scope: Vec<VarId>,
    func: FuncId,
    level: u32,
    /// Depth of enclosing loops in the current function.
    loops: u32,
    /// The labels of the open blocks, with their lines and functions.
    labels: Vec<(String, u32, FuncId)>,
}

type R<T> = Result<T, LexError>;

fn str_expr(s: &str) -> Expr {
    Expr::Str(s.as_bytes().to_vec())
}

/// Binding strength of a binary operator, left and right (§3.4.8).
fn binary(op: &str) -> Option<(BinOp, u8, u8)> {
    use BinOp::*;
    Some(match op {
        "or" => (Or, 1, 1),
        "and" => (And, 2, 2),
        "<" => (Lt, 3, 3),
        ">" => (Gt, 3, 3),
        "<=" => (Le, 3, 3),
        ">=" => (Ge, 3, 3),
        "~=" => (Ne, 3, 3),
        "==" => (Eq, 3, 3),
        "|" => (BOr, 4, 4),
        "~" => (BXor, 5, 5),
        "&" => (BAnd, 6, 6),
        "<<" => (Shl, 7, 7),
        ">>" => (Shr, 7, 7),
        ".." => (Concat, 9, 8),
        "+" => (Add, 10, 10),
        "-" => (Sub, 10, 10),
        "*" => (Mul, 11, 11),
        "/" => (Div, 11, 11),
        "//" => (IDiv, 11, 11),
        "%" => (Mod, 11, 11),
        "^" => (Pow, 14, 13),
        _ => return None,
    })
}

const UNARY: u8 = 12;

impl Parser<'_> {
    fn tok(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }

    /// The line of the token just read.
    fn last_line(&self) -> u32 {
        self.toks[self.pos.saturating_sub(1)].line
    }

    fn bump(&mut self) {
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
    }

    fn fail<T>(&self, msg: impl Into<String>) -> R<T> {
        Err(LexError { line: self.line(), msg: msg.into() })
    }

    fn near<T>(&self, msg: &str) -> R<T> {
        self.fail(format!("{msg} near {}", token_text(self.src, &self.toks[self.pos])))
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.tok(), Tok::Op(o) if *o == op)
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.tok(), Tok::Kw(k) if *k == kw)
    }

    fn eat(&mut self, op: &str) -> bool {
        let hit = self.is_op(op) || self.is_kw(op);
        if hit {
            self.bump();
        }
        hit
    }

    fn expect(&mut self, what: &str) -> R<()> {
        if self.eat(what) {
            return Ok(());
        }
        self.near(&format!("'{what}' expected"))
    }

    /// The closer of a construct opened on `line`.
    fn expect_match(&mut self, what: &str, open: &str, line: u32) -> R<()> {
        if self.eat(what) {
            return Ok(());
        }
        if line == self.line() {
            return self.near(&format!("'{what}' expected"));
        }
        self.near(&format!("'{what}' expected (to close '{open}' at line {line})"))
    }

    fn name(&mut self) -> R<String> {
        if let Tok::Name(n) = self.tok() {
            let n = n.clone();
            self.bump();
            return Ok(n);
        }
        self.near("<name> expected")
    }

    fn enter(&mut self) -> R<()> {
        self.level += 1;
        if self.level > MAX_LEVELS {
            return self.fail("chunk has too many syntax levels");
        }
        Ok(())
    }

    fn new_var(&mut self, name: &str) -> VarId {
        self.vars.push(Var {
            name: name.to_owned(),
            func: self.func,
            attrib: Attrib::None,
            assigned: false,
            captured: false,
            param: false,
            kind: Kind::None,
            builtin: None,
            raises: false,
            fixed: None,
        });
        self.vars.len() - 1
    }

    fn declare(&mut self, name: &str) -> VarId {
        let v = self.new_var(name);
        self.scope.push(v);
        v
    }

    fn lookup(&mut self, name: &str) -> Option<VarId> {
        let v = self.scope.iter().rev().copied().find(|&v| self.vars[v].name == name)?;
        let home = self.vars[v].func;
        if home != self.func {
            self.vars[v].captured = true;
            // Every function between the use and the declaration passes it on.
            let mut f = self.func;
            while f != home {
                if !self.funcs[f].free.contains(&v) {
                    self.funcs[f].free.push(v);
                }
                match self.funcs[f].parent {
                    Some(p) => f = p,
                    None => break,
                }
            }
        }
        Some(v)
    }

    /// A name is a local variable, or a field of `_ENV` (§2.2).
    fn resolve(&mut self, name: &str, line: u32) -> Expr {
        if let Some(v) = self.lookup(name) {
            return Expr::Local(v);
        }
        if let Some(env) = self.lookup("_ENV") {
            return Expr::Index(Box::new(Expr::Local(env)), Box::new(str_expr(name)), line);
        }
        Expr::Global(name.to_owned(), line)
    }

    fn block_ends(&self) -> bool {
        matches!(self.tok(), Tok::Eof | Tok::Kw("end" | "else" | "elseif" | "until"))
    }

    fn block(&mut self) -> R<Block> {
        let scope = self.scope.len();
        let b = self.block_open()?;
        self.scope.truncate(scope);
        Ok(b)
    }

    /// A block whose names stay in scope for the caller to close.
    fn block_open(&mut self) -> R<Block> {
        self.enter()?;
        let mut stmts = Vec::new();
        let labels = self.labels.len();
        while !self.block_ends() {
            if self.is_kw("return") {
                self.bump();
                let values = if self.block_ends() || self.is_op(";") { Vec::new() } else { self.expr_list()? };
                self.eat(";");
                stmts.push(Stmt::Return(values));
                if !self.block_ends() {
                    return self.near("<eof> expected");
                }
                break;
            }
            self.statement(&mut stmts)?;
        }
        self.level -= 1;
        self.labels.truncate(labels);
        Ok(Block { stmts })
    }

    fn statement(&mut self, out: &mut Vec<Stmt>) -> R<()> {
        let line = self.line();
        let kw = match self.tok() {
            Tok::Kw(k) => *k,
            Tok::Op(";") => {
                self.bump();
                return Ok(());
            }
            Tok::Op("::") => {
                self.bump();
                let n = self.name()?;
                self.expect("::")?;
                if let Some((_, first, _)) = self.labels.iter().find(|(m, _, f)| *m == n && *f == self.func) {
                    let msg = format!("label '{n}' already defined on line {first}");
                    return Err(LexError { line, msg });
                }
                self.labels.push((n.clone(), line, self.func));
                out.push(Stmt::Label(n));
                return Ok(());
            }
            _ => "",
        };
        match kw {
            "if" => {
                let mut arms = Vec::new();
                let mut other = None;
                self.bump();
                loop {
                    let c = self.expr()?;
                    self.expect("then")?;
                    arms.push((c, self.block()?));
                    if self.eat("elseif") {
                        continue;
                    }
                    if self.eat("else") {
                        other = Some(self.block()?);
                    }
                    self.expect_match("end", "if", line)?;
                    break;
                }
                out.push(Stmt::If(arms, other));
            }
            "while" => {
                self.bump();
                let c = self.expr()?;
                self.expect("do")?;
                let b = self.loop_block()?;
                self.expect_match("end", "while", line)?;
                out.push(Stmt::While(c, b));
            }
            "do" => {
                self.bump();
                let b = self.block()?;
                self.expect_match("end", "do", line)?;
                out.push(Stmt::Do(b));
            }
            "for" => out.push(self.for_stmt(line)?),
            "repeat" => {
                self.bump();
                // The condition sees the body's names (§3.3.4).
                let scope = self.scope.len();
                self.loops += 1;
                let b = self.block_open()?;
                self.loops -= 1;
                self.expect_match("until", "repeat", line)?;
                let c = self.expr()?;
                self.scope.truncate(scope);
                out.push(Stmt::Repeat(b, c));
            }
            "function" => {
                self.bump();
                let first = self.name()?;
                let mut full = first.clone();
                let mut target = self.resolve(&first, line);
                let mut method = false;
                while self.is_op(".") || self.is_op(":") {
                    method = self.is_op(":");
                    self.bump();
                    let key = self.name()?;
                    full = format!("{full}{}{key}", if method { ':' } else { '.' });
                    target = Expr::Index(Box::new(target), Box::new(str_expr(&key)), line);
                    if method {
                        break;
                    }
                }
                let f = self.func_body(method, line, &full)?;
                self.mark_assigned(&target)?;
                out.push(Stmt::Assign(vec![target], vec![Expr::Func(f)], line));
            }
            "local" => {
                self.bump();
                if self.eat("function") {
                    let n = self.name()?;
                    let v = self.declare(&n);
                    let f = self.func_body(false, line, &n)?;
                    out.push(Stmt::LocalFunc(v, f));
                } else {
                    out.push(self.local_stmt(line)?);
                }
            }
            "break" => {
                self.bump();
                if self.loops == 0 {
                    return self.fail(format!("break outside a loop at line {line}"));
                }
                out.push(Stmt::Break);
            }
            "goto" => {
                self.bump();
                let n = self.name()?;
                out.push(Stmt::Goto(n, line));
            }
            _ => {
                let e = self.suffixed()?;
                if self.is_op("=") || self.is_op(",") {
                    let mut targets = vec![e];
                    while self.eat(",") {
                        targets.push(self.suffixed()?);
                    }
                    for t in &targets {
                        if !matches!(t, Expr::Local(_) | Expr::Global(..) | Expr::Index(..)) {
                            return self.near("syntax error");
                        }
                    }
                    self.expect("=")?;
                    let values = self.expr_list()?;
                    for t in &targets {
                        self.mark_assigned(t)?;
                    }
                    out.push(Stmt::Assign(targets, values, line));
                } else if matches!(e, Expr::Call(..) | Expr::Method(..)) {
                    out.push(Stmt::Call(e));
                } else {
                    return self.near("syntax error");
                }
            }
        }
        Ok(())
    }

    fn mark_assigned(&mut self, target: &Expr) -> R<()> {
        if let Expr::Local(v) = target {
            let v = &mut self.vars[*v];
            v.assigned = true;
            if v.attrib != Attrib::None {
                let msg = format!("attempt to assign to const variable '{}'", v.name);
                return Err(LexError { line: self.last_line(), msg });
            }
        }
        Ok(())
    }

    fn loop_block(&mut self) -> R<Block> {
        self.loops += 1;
        let b = self.block();
        self.loops -= 1;
        b
    }

    fn for_stmt(&mut self, line: u32) -> R<Stmt> {
        self.bump();
        let mut names = vec![self.name()?];
        let scope = self.scope.len();
        if self.eat("=") {
            let start = self.expr()?;
            self.expect(",")?;
            let limit = self.expr()?;
            let step = if self.eat(",") { Some(self.expr()?) } else { None };
            self.expect("do")?;
            let var = self.declare(&names[0]);
            let body = self.loop_block()?;
            self.expect_match("end", "for", line)?;
            self.scope.truncate(scope);
            return Ok(Stmt::NumFor { var, start, limit, step, body, line });
        }
        while self.eat(",") {
            names.push(self.name()?);
        }
        if !self.is_kw("in") {
            return self.near("'=' or 'in' expected");
        }
        self.bump();
        let at = self.line();
        let exprs = self.expr_list()?;
        self.expect("do")?;
        let vars = names.iter().map(|n| self.declare(n)).collect();
        let body = self.loop_block()?;
        self.expect_match("end", "for", line)?;
        self.scope.truncate(scope);
        Ok(Stmt::GenFor { vars, exprs, body, line: at })
    }

    fn local_stmt(&mut self, line: u32) -> R<Stmt> {
        let mut names = Vec::new();
        loop {
            let n = self.name()?;
            let mut attrib = Attrib::None;
            if self.eat("<") {
                let a = self.name()?;
                attrib = match a.as_str() {
                    "const" => Attrib::Const,
                    "close" => Attrib::Close,
                    _ => return self.fail(format!("unknown attribute '{a}'")),
                };
                self.expect(">")?;
                if attrib == Attrib::Close && names.iter().any(|(_, a)| *a == Attrib::Close) {
                    return self.fail("multiple to-be-closed variables in local list");
                }
            }
            names.push((n, attrib));
            if !self.eat(",") {
                break;
            }
        }
        // The names are in scope only after the statement.
        let values = if self.eat("=") { self.expr_list()? } else { Vec::new() };
        let vars = names
            .iter()
            .map(|(n, a)| {
                let v = self.declare(n);
                self.vars[v].attrib = *a;
                v
            })
            .collect();
        Ok(Stmt::Local(vars, values, line))
    }

    fn func_body(&mut self, method: bool, line: u32, name: &str) -> R<FuncId> {
        self.enter()?;
        let id = self.funcs.len();
        self.funcs.push(Func {
            parent: Some(self.func),
            params: Vec::new(),
            vararg: false,
            body: Block::default(),
            line,
            name: name.to_owned(),
            free: Vec::new(),
            blames_caller: false,
            single: false,
            yields: false,
        });
        let outer = std::mem::replace(&mut self.func, id);
        let loops = std::mem::replace(&mut self.loops, 0);
        let scope = self.scope.len();
        let mut params = Vec::new();
        if method {
            params.push(self.declare("self"));
        }
        self.expect("(")?;
        if !self.is_op(")") {
            loop {
                if self.eat("...") {
                    self.funcs[id].vararg = true;
                    break;
                }
                let n = self.name()?;
                params.push(self.declare(&n));
                if !self.eat(",") {
                    break;
                }
            }
        }
        self.expect(")")?;
        for &p in &params {
            self.vars[p].param = true;
        }
        let body = self.block()?;
        self.expect_match("end", "function", line)?;
        self.scope.truncate(scope);
        self.func = outer;
        self.loops = loops;
        let f = &mut self.funcs[id];
        f.params = params;
        f.body = body;
        self.level -= 1;
        Ok(id)
    }

    fn expr_list(&mut self) -> R<Vec<Expr>> {
        let mut v = vec![self.expr()?];
        while self.eat(",") {
            v.push(self.expr()?);
        }
        Ok(v)
    }

    fn expr(&mut self) -> R<Expr> {
        self.sub_expr(0)
    }

    fn sub_expr(&mut self, limit: u8) -> R<Expr> {
        self.enter()?;
        let line = self.line();
        let un = match self.tok() {
            Tok::Kw("not") => Some(UnOp::Not),
            Tok::Op("-") => Some(UnOp::Neg),
            Tok::Op("#") => Some(UnOp::Len),
            Tok::Op("~") => Some(UnOp::BNot),
            _ => None,
        };
        let mut left = if let Some(op) = un {
            self.bump();
            let e = self.sub_expr(UNARY)?;
            match (op, e) {
                (UnOp::Neg, Expr::Int(v)) => Expr::Int(v.wrapping_neg()),
                (UnOp::Neg, Expr::Num(v)) => Expr::Num(-v),
                (op, e) => Expr::Un(op, Box::new(e), line),
            }
        } else {
            self.simple()?
        };
        let mut chain = 0;
        loop {
            let op = match self.tok() {
                Tok::Op(o) => *o,
                Tok::Kw(k) => *k,
                _ => break,
            };
            let Some((op, l, r)) = binary(op) else { break };
            if l <= limit {
                break;
            }
            let line = self.line();
            self.bump();
            let right = self.sub_expr(r)?;
            chain += 1;
            if chain > MAX_CHAIN {
                return self.fail("expression has too many operators");
            }
            left = Expr::Bin(op, Box::new(left), Box::new(right), line);
        }
        self.level -= 1;
        Ok(left)
    }

    fn simple(&mut self) -> R<Expr> {
        let e = match self.tok() {
            Tok::Int(v) => Expr::Int(*v),
            Tok::Num(v) => Expr::Num(*v),
            Tok::Str(s) => Expr::Str(s.clone()),
            Tok::Kw("nil") => Expr::Nil,
            Tok::Kw("true") => Expr::True,
            Tok::Kw("false") => Expr::False,
            Tok::Op("...") => {
                if !self.funcs[self.func].vararg {
                    return self.near("cannot use '...' outside a vararg function");
                }
                Expr::Vararg
            }
            Tok::Op("{") => return self.table(),
            Tok::Kw("function") => {
                let line = self.line();
                self.bump();
                return Ok(Expr::Func(self.func_body(false, line, "anonymous")?));
            }
            _ => return self.suffixed(),
        };
        self.bump();
        Ok(e)
    }

    fn table(&mut self) -> R<Expr> {
        let line = self.line();
        self.expect("{")?;
        let mut items = Vec::new();
        while !self.is_op("}") {
            if self.is_op("[") {
                self.bump();
                let k = self.expr()?;
                self.expect("]")?;
                self.expect("=")?;
                items.push(Item::Named(k, self.expr()?));
            } else if matches!(self.tok(), Tok::Name(_))
                && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Op("=")))
            {
                let k = self.name()?;
                self.bump();
                items.push(Item::Named(str_expr(&k), self.expr()?));
            } else {
                items.push(Item::Pos(self.expr()?));
            }
            if !self.eat(",") && !self.eat(";") {
                break;
            }
        }
        self.expect_match("}", "{", line)?;
        Ok(Expr::Table(items, line))
    }

    /// `prefixexp {'.' Name | '[' exp ']' | ':' Name args | args}`. A call is
    /// at the line where all of it starts.
    fn suffixed(&mut self) -> R<Expr> {
        let start = self.line();
        let line = start;
        let mut e = match self.tok() {
            Tok::Name(n) => {
                let n = n.clone();
                self.bump();
                self.resolve(&n, line)
            }
            Tok::Op("(") => {
                self.bump();
                let e = self.expr()?;
                self.expect_match(")", "(", line)?;
                match e {
                    Expr::Call(..) | Expr::Method(..) | Expr::Vararg => Expr::Paren(Box::new(e)),
                    // Parentheses also stop an assignment to what they hold.
                    Expr::Local(_) | Expr::Global(..) | Expr::Index(..) => Expr::Paren(Box::new(e)),
                    e => e,
                }
            }
            _ => return self.near("unexpected symbol"),
        };
        let mut links = 0;
        loop {
            let line = self.line();
            links += 1;
            if links > MAX_CHAIN {
                return self.fail("expression has too many suffixes");
            }
            match self.tok() {
                Tok::Op(".") => {
                    self.bump();
                    let k = self.name()?;
                    e = Expr::Index(Box::new(e), Box::new(str_expr(&k)), line);
                }
                Tok::Op("[") => {
                    self.bump();
                    let k = self.expr()?;
                    self.expect("]")?;
                    e = Expr::Index(Box::new(e), Box::new(k), line);
                }
                Tok::Op(":") => {
                    self.bump();
                    let m = self.name()?;
                    let args = self.args()?;
                    e = Expr::Method(Box::new(e), m, args, start);
                }
                Tok::Op("(" | "{") | Tok::Str(_) => {
                    let args = self.args()?;
                    e = Expr::Call(Box::new(e), args, start);
                }
                _ => return Ok(e),
            }
        }
    }

    fn args(&mut self) -> R<Vec<Expr>> {
        match self.tok() {
            Tok::Str(s) => {
                let s = s.clone();
                self.bump();
                Ok(vec![Expr::Str(s)])
            }
            Tok::Op("{") => Ok(vec![self.table()?]),
            Tok::Op("(") => {
                let line = self.line();
                self.bump();
                let a = if self.is_op(")") { Vec::new() } else { self.expr_list()? };
                self.expect_match(")", "(", line)?;
                Ok(a)
            }
            _ => self.near("function arguments expected"),
        }
    }
}

pub fn parse(src: &[u8]) -> Result<Chunk, LexError> {
    let toks = lex(src)?;
    let main = Func {
        parent: None,
        params: Vec::new(),
        vararg: true,
        body: Block::default(),
        line: 0,
        name: "main chunk".into(),
        free: Vec::new(),
        blames_caller: false,
        single: false,
        yields: false,
    };
    let mut p = Parser {
        src,
        toks,
        pos: 0,
        funcs: vec![main],
        vars: Vec::new(),
        scope: Vec::new(),
        func: 0,
        level: 0,
        loops: 0,
        labels: Vec::new(),
    };
    let body = p.block()?;
    if *p.tok() != Tok::Eof {
        return p.near("<eof> expected");
    }
    p.funcs[0].body = body;
    Ok(Chunk { funcs: p.funcs, vars: p.vars })
}
