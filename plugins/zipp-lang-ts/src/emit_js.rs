//! Exhaustive ES2025 JS source emitter over `parse::ast::Program`.
//!
//! Takes the pure-JS AST produced by `lang/ts` (with all TypeScript types
//! stripped and `enum`, `namespace`, parameter properties, decorators, and JSX
//! already lowered to standard ES2025 AST nodes) and prints compact valid JS
//! for core `zipp.exe`'s VM + native JIT.

use crate::parse::ast::*;
use crate::parse::token::StrVal;
use std::fmt::Write;

pub fn emit_program(prog: &Program, orig_src: &str) -> String {
    let mut e = Emitter {
        out: String::with_capacity(orig_src.len()),
        orig: orig_src,
    };
    for d in &prog.directives {
        e.out.push_str(&d.raw);
        e.out.push_str(";\n");
    }
    for s in &prog.body {
        e.stmt(s);
        e.out.push('\n');
    }
    e.out
}

struct Emitter<'a> {
    out: String,
    orig: &'a str,
}

impl<'a> Emitter<'a> {
    fn str_lit(&mut self, s: &StrVal) {
        self.out.push('"');
        match s {
            StrVal::Utf8(text) => {
                for ch in text.chars() {
                    self.push_escaped_char(ch);
                }
            }
            StrVal::Utf16(units) => {
                for &u in units {
                    if u < 0x80 && u != b'"' as u16 && u != b'\\' as u16 && u >= 0x20 {
                        self.out.push(u as u8 as char);
                    } else {
                        let _ = write!(self.out, "\\u{u:04x}");
                    }
                }
            }
        }
        self.out.push('"');
    }

    fn push_escaped_char(&mut self, ch: char) {
        match ch {
            '"' => self.out.push_str("\\\""),
            '\\' => self.out.push_str("\\\\"),
            '\n' => self.out.push_str("\\n"),
            '\r' => self.out.push_str("\\r"),
            '\t' => self.out.push_str("\\t"),
            '\u{2028}' => self.out.push_str("\\u2028"),
            '\u{2029}' => self.out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(self.out, "\\u{:04x}", c as u32);
            }
            c => self.out.push(c),
        }
    }

    fn num_lit(&mut self, n: f64) {
        if n.is_nan() {
            self.out.push_str("NaN");
        } else if n.is_infinite() {
            if n.is_sign_negative() {
                self.out.push_str("(-Infinity)");
            } else {
                self.out.push_str("Infinity");
            }
        } else if n == 0.0 && n.is_sign_negative() {
            self.out.push_str("(-0)");
        } else if n < 0.0 {
            let _ = write!(self.out, "({n})");
        } else {
            let _ = write!(self.out, "{n}");
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Block(stmts) => {
                self.out.push('{');
                for st in stmts {
                    self.stmt(st);
                    self.out.push('\n');
                }
                self.out.push('}');
            }
            Stmt::Empty => self.out.push(';'),
            Stmt::Expr(expr) => {
                // Guard leading `{`, `function`, `class`, `async function` in ExpressionStatement.
                let need_paren = matches!(
                    expr,
                    Expr::Object(..) | Expr::Function(_) | Expr::Class(_)
                );
                if need_paren {
                    self.out.push('(');
                }
                self.expr(expr);
                if need_paren {
                    self.out.push(')');
                }
                self.out.push(';');
            }
            Stmt::If { test, cons, alt } => {
                self.out.push_str("if(");
                self.expr(test);
                self.out.push(')');
                self.stmt(cons);
                if let Some(a) = alt {
                    self.out.push_str(" else ");
                    self.stmt(a);
                }
            }
            Stmt::While { test, body } => {
                self.out.push_str("while(");
                self.expr(test);
                self.out.push(')');
                self.stmt(body);
            }
            Stmt::DoWhile { body, test } => {
                self.out.push_str("do ");
                self.stmt(body);
                self.out.push_str(" while(");
                self.expr(test);
                self.out.push_str(");");
            }
            Stmt::For {
                init,
                test,
                update,
                body,
            } => {
                self.out.push_str("for(");
                if let Some(i) = init {
                    match i.as_ref() {
                        ForInit::Var(vd) => self.var_decl_no_semi(vd),
                        ForInit::Expr(e) => self.expr(e),
                    }
                }
                self.out.push(';');
                if let Some(t) = test {
                    self.expr(t);
                }
                self.out.push(';');
                if let Some(u) = update {
                    self.expr(u);
                }
                self.out.push(')');
                self.stmt(body);
            }
            Stmt::ForIn { left, right, body } => {
                self.out.push_str("for(");
                self.for_target(left);
                self.out.push_str(" in ");
                self.expr(right);
                self.out.push(')');
                self.stmt(body);
            }
            Stmt::ForOf {
                left,
                right,
                body,
                is_await,
            } => {
                if *is_await {
                    self.out.push_str("for await(");
                } else {
                    self.out.push_str("for(");
                }
                self.for_target(left);
                self.out.push_str(" of ");
                self.expr(right);
                self.out.push(')');
                self.stmt(body);
            }
            Stmt::Switch { disc, cases } => {
                self.out.push_str("switch(");
                self.expr(disc);
                self.out.push_str("){");
                for c in cases {
                    if let Some(t) = &c.test {
                        self.out.push_str("case ");
                        self.expr(t);
                        self.out.push(':');
                    } else {
                        self.out.push_str("default:");
                    }
                    for st in &c.body {
                        self.stmt(st);
                        self.out.push('\n');
                    }
                }
                self.out.push('}');
            }
            Stmt::Return(arg) => {
                self.out.push_str("return");
                if let Some(e) = arg {
                    self.out.push(' ');
                    self.expr(e);
                }
                self.out.push(';');
            }
            Stmt::Throw(arg) => {
                self.out.push_str("throw ");
                self.expr(arg);
                self.out.push(';');
            }
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => {
                self.out.push_str("try{");
                for st in block {
                    self.stmt(st);
                    self.out.push('\n');
                }
                self.out.push('}');
                if let Some(h) = handler {
                    self.out.push_str("catch");
                    if let Some(p) = &h.param {
                        self.out.push('(');
                        self.pattern(p);
                        self.out.push(')');
                    }
                    self.out.push('{');
                    for st in &h.body {
                        self.stmt(st);
                        self.out.push('\n');
                    }
                    self.out.push('}');
                }
                if let Some(f) = finalizer {
                    self.out.push_str("finally{");
                    for st in f {
                        self.stmt(st);
                        self.out.push('\n');
                    }
                    self.out.push('}');
                }
            }
            Stmt::Break(lbl) => {
                self.out.push_str("break");
                if let Some(l) = lbl {
                    self.out.push(' ');
                    self.out.push_str(l);
                }
                self.out.push(';');
            }
            Stmt::Continue(lbl) => {
                self.out.push_str("continue");
                if let Some(l) = lbl {
                    self.out.push(' ');
                    self.out.push_str(l);
                }
                self.out.push(';');
            }
            Stmt::Labeled { label, body } => {
                self.out.push_str(label);
                self.out.push(':');
                self.stmt(body);
            }
            Stmt::With { object, body } => {
                self.out.push_str("with(");
                self.expr(object);
                self.out.push(')');
                self.stmt(body);
            }
            Stmt::Debugger => self.out.push_str("debugger;"),
            Stmt::VarDecl(vd) => {
                self.var_decl_no_semi(vd);
                self.out.push(';');
            }
            Stmt::FnDecl(f) => self.function(f, false),
            Stmt::ClassDecl(c) => self.class(c),
            Stmt::Import(imp) => self.import_decl(imp),
            Stmt::Export(exp) => self.export_decl(exp),
        }
    }

    fn var_decl_no_semi(&mut self, vd: &VarDecl) {
        self.out.push_str(match vd.kind {
            VarKind::Var => "var ",
            VarKind::Let => "let ",
            VarKind::Const => "const ",
            VarKind::Using => "using ",
            VarKind::AwaitUsing => "await using ",
        });
        for (i, d) in vd.decls.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            self.pattern(&d.id);
            if let Some(init) = &d.init {
                self.out.push('=');
                self.expr_no_seq(init);
            }
        }
    }

    fn for_target(&mut self, ft: &ForTarget) {
        match ft {
            ForTarget::Var(vd) => self.var_decl_no_semi(vd),
            ForTarget::Target(t) => self.target(t),
        }
    }

    fn expr_no_seq(&mut self, e: &Expr) {
        if matches!(e, Expr::Seq(_)) {
            self.out.push('(');
            self.expr(e);
            self.out.push(')');
        } else {
            self.expr(e);
        }
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Ident(n) => self.out.push_str(n),
            Expr::This => self.out.push_str("this"),
            Expr::Super => self.out.push_str("super"),
            Expr::Null => self.out.push_str("null"),
            Expr::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Expr::Num(n) => self.num_lit(*n),
            Expr::BigInt(s) => {
                self.out.push_str(s);
                self.out.push('n');
            }
            Expr::Str(s) => self.str_lit(s),
            Expr::Regex { pattern, flags } => {
                self.out.push('/');
                match pattern.as_ref() {
                    StrVal::Utf8(s) => {
                        if s.is_empty() {
                            self.out.push_str("(?:)");
                        } else {
                            self.out.push_str(s);
                        }
                    }
                    StrVal::Utf16(u) => {
                        for &c in u {
                            if c < 0x80 {
                                self.out.push(c as u8 as char);
                            } else {
                                let _ = write!(self.out, "\\u{c:04x}");
                            }
                        }
                    }
                }
                self.out.push('/');
                self.out.push_str(flags);
            }
            Expr::Array(elems, _) => {
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    match el {
                        None => {
                            if i + 1 == elems.len() {
                                self.out.push(',');
                            }
                        }
                        Some(ArrayElem::Expr(ex)) => self.expr_no_seq(ex),
                        Some(ArrayElem::Spread(ex)) => {
                            self.out.push_str("...");
                            self.expr_no_seq(ex);
                        }
                    }
                }
                self.out.push(']');
            }
            Expr::Object(members, _) => {
                self.out.push('{');
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    match m {
                        ObjectMember::Prop { key, value, .. } => {
                            self.prop_key(key);
                            self.out.push(':');
                            self.expr_no_seq(value);
                        }
                        ObjectMember::Method { key, func } => {
                            if func.is_async {
                                self.out.push_str("async ");
                            }
                            if func.is_generator {
                                self.out.push('*');
                            }
                            self.prop_key(key);
                            self.fn_params_and_body(func);
                        }
                        ObjectMember::Get { key, func } => {
                            self.out.push_str("get ");
                            self.prop_key(key);
                            self.fn_params_and_body(func);
                        }
                        ObjectMember::Set { key, func } => {
                            self.out.push_str("set ");
                            self.prop_key(key);
                            self.fn_params_and_body(func);
                        }
                        ObjectMember::Spread(ex) => {
                            self.out.push_str("...");
                            self.expr_no_seq(ex);
                        }
                    }
                }
                self.out.push('}');
            }
            Expr::Template(t) => self.template_lit(t),
            Expr::TaggedTemplate { tag, quasi } => {
                self.out.push('(');
                self.expr(tag);
                self.out.push(')');
                self.template_lit(quasi);
            }
            Expr::Unary { op, arg } => {
                self.out.push('(');
                self.out.push_str(match op {
                    UnaryOp::Minus => "-",
                    UnaryOp::Plus => "+",
                    UnaryOp::Not => "!",
                    UnaryOp::BitNot => "~",
                    UnaryOp::Typeof => "typeof ",
                    UnaryOp::Void => "void ",
                    UnaryOp::Delete => "delete ",
                });
                self.out.push('(');
                self.expr(arg);
                self.out.push_str("))");
            }
            Expr::Update { op, prefix, target } => {
                let s = match op {
                    UpdateOp::Inc => "++",
                    UpdateOp::Dec => "--",
                };
                self.out.push('(');
                if *prefix {
                    self.out.push_str(s);
                    self.target(target);
                } else {
                    self.target(target);
                    self.out.push_str(s);
                }
                self.out.push(')');
            }
            Expr::Binary { op, left, right } => {
                self.out.push('(');
                self.expr(left);
                self.out.push_str(match op {
                    BinaryOp::Add => "+",
                    BinaryOp::Sub => "-",
                    BinaryOp::Mul => "*",
                    BinaryOp::Div => "/",
                    BinaryOp::Rem => "%",
                    BinaryOp::Exp => "**",
                    BinaryOp::Eq => "==",
                    BinaryOp::NotEq => "!=",
                    BinaryOp::StrictEq => "===",
                    BinaryOp::StrictNotEq => "!==",
                    BinaryOp::Lt => "<",
                    BinaryOp::LtEq => "<=",
                    BinaryOp::Gt => ">",
                    BinaryOp::GtEq => ">=",
                    BinaryOp::Shl => "<<",
                    BinaryOp::Shr => ">>",
                    BinaryOp::UShr => ">>>",
                    BinaryOp::BitAnd => "&",
                    BinaryOp::BitOr => "|",
                    BinaryOp::BitXor => "^",
                    BinaryOp::In => " in ",
                    BinaryOp::Instanceof => " instanceof ",
                });
                self.expr(right);
                self.out.push(')');
            }
            Expr::Logical { op, left, right } => {
                self.out.push('(');
                self.expr(left);
                self.out.push_str(match op {
                    LogicalOp::And => "&&",
                    LogicalOp::Or => "||",
                    LogicalOp::Coalesce => "??",
                });
                self.expr(right);
                self.out.push(')');
            }
            Expr::Assign {
                op, target, value, ..
            } => {
                self.out.push('(');
                self.target(target);
                self.out.push_str(match op {
                    AssignOp::Assign => "=",
                    AssignOp::Add => "+=",
                    AssignOp::Sub => "-=",
                    AssignOp::Mul => "*=",
                    AssignOp::Div => "/=",
                    AssignOp::Rem => "%=",
                    AssignOp::Exp => "**=",
                    AssignOp::Shl => "<<=",
                    AssignOp::Shr => ">>=",
                    AssignOp::UShr => ">>>=",
                    AssignOp::BitAnd => "&=",
                    AssignOp::BitOr => "|=",
                    AssignOp::BitXor => "^=",
                    AssignOp::LogicalAnd => "&&=",
                    AssignOp::LogicalOr => "||=",
                    AssignOp::LogicalCoalesce => "??=",
                });
                self.expr_no_seq(value);
                self.out.push(')');
            }
            Expr::Cond { test, cons, alt } => {
                self.out.push('(');
                self.expr(test);
                self.out.push('?');
                self.expr_no_seq(cons);
                self.out.push(':');
                self.expr_no_seq(alt);
                self.out.push(')');
            }
            Expr::Call(c) => self.call_expr(c),
            Expr::New { callee, args, .. } => {
                self.out.push_str("(new ");
                let need_p = !matches!(callee.as_ref(), Expr::Ident(_) | Expr::Member(_));
                if need_p {
                    self.out.push('(');
                }
                self.expr(callee);
                if need_p {
                    self.out.push(')');
                }
                self.emit_args(args);
                self.out.push(')');
            }
            Expr::Member(m) => self.member_expr(m),
            Expr::Chain(inner) => {
                self.out.push('(');
                self.expr(inner);
                self.out.push(')');
            }
            Expr::Seq(exprs) => {
                self.out.push('(');
                for (i, ex) in exprs.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.expr_no_seq(ex);
                }
                self.out.push(')');
            }
            Expr::Arrow(a) => {
                self.out.push('(');
                if a.is_async {
                    self.out.push_str("async ");
                }
                self.params(&a.params);
                self.out.push_str("=>");
                match &a.body {
                    ArrowBody::Expr(ex) => {
                        self.out.push('(');
                        self.expr_no_seq(ex);
                        self.out.push(')');
                    }
                    ArrowBody::Block(b) => self.fn_body(b),
                }
                self.out.push(')');
            }
            Expr::Function(f) => {
                self.out.push('(');
                self.function(f, true);
                self.out.push(')');
            }
            Expr::Class(c) => {
                self.out.push('(');
                self.class(c);
                self.out.push(')');
            }
            Expr::Yield { arg, delegate } => {
                self.out.push_str(if *delegate { "(yield*" } else { "(yield" });
                if let Some(a) = arg {
                    self.out.push(' ');
                    self.expr_no_seq(a);
                }
                self.out.push(')');
            }
            Expr::Await(arg) => {
                self.out.push_str("(await ");
                self.expr(arg);
                self.out.push(')');
            }
            Expr::PrivateIn { name, object } => {
                self.out.push('(');
                self.out.push_str(name);
                self.out.push_str(" in ");
                self.expr(object);
                self.out.push(')');
            }
            Expr::NewTarget => self.out.push_str("new.target"),
            Expr::ImportMeta => self.out.push_str("import.meta"),
            Expr::ImportCall {
                spec,
                options,
                phase,
            } => {
                match phase {
                    ImportPhase::Evaluation => self.out.push_str("import("),
                    ImportPhase::Source => self.out.push_str("import.source("),
                    ImportPhase::Defer => self.out.push_str("import.defer("),
                }
                self.expr_no_seq(spec);
                if let Some(o) = options {
                    self.out.push(',');
                    self.expr_no_seq(o);
                }
                self.out.push(')');
            }
        }
    }

    fn call_expr(&mut self, c: &CallExpr) {
        let need_p = !matches!(
            c.callee,
            Expr::Ident(_) | Expr::Member(_) | Expr::Call(_) | Expr::Super | Expr::This
        );
        if need_p {
            self.out.push('(');
        }
        self.expr(&c.callee);
        if need_p {
            self.out.push(')');
        }
        if c.optional {
            self.out.push_str("?.");
        }
        self.emit_args(&c.args);
    }

    fn emit_args(&mut self, args: &[Arg]) {
        self.out.push('(');
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            match a {
                Arg::Expr(e) => self.expr_no_seq(e),
                Arg::Spread(e) => {
                    self.out.push_str("...");
                    self.expr_no_seq(e);
                }
            }
        }
        self.out.push(')');
    }

    fn member_expr(&mut self, m: &Member) {
        let need_p = !matches!(
            m.object,
            Expr::Ident(_) | Expr::This | Expr::Super | Expr::Member(_) | Expr::Call(_)
        );
        if need_p {
            self.out.push('(');
        }
        self.expr(&m.object);
        if need_p {
            self.out.push(')');
        }
        if m.optional {
            self.out.push_str("?.");
        }
        match &m.prop {
            MemberProp::Ident(name) => {
                if !m.optional {
                    self.out.push('.');
                }
                self.out.push_str(name);
            }
            MemberProp::Computed(ex) => {
                self.out.push('[');
                self.expr(ex);
                self.out.push(']');
            }
            MemberProp::Private(name) => {
                if !m.optional {
                    self.out.push('.');
                }
                self.out.push_str(name);
            }
        }
    }

    fn template_lit(&mut self, t: &TemplateLit) {
        self.out.push('`');
        for (i, q) in t.quasis.iter().enumerate() {
            match &q.raw {
                StrVal::Utf8(s) => self.out.push_str(s),
                StrVal::Utf16(u) => {
                    for &c in u {
                        if c < 0x80 {
                            self.out.push(c as u8 as char);
                        } else {
                            let _ = write!(self.out, "\\u{c:04x}");
                        }
                    }
                }
            }
            if let Some(ex) = t.exprs.get(i) {
                self.out.push_str("${");
                self.expr(ex);
                self.out.push('}');
            }
        }
        self.out.push('`');
    }

    fn prop_key(&mut self, k: &PropKey) {
        match k {
            PropKey::Ident(n) => self.out.push_str(n),
            PropKey::Str(s) => self.str_lit(s),
            PropKey::Num(n) => self.num_lit(*n),
            PropKey::Computed(e) => {
                self.out.push('[');
                self.expr_no_seq(e);
                self.out.push(']');
            }
            PropKey::Private(n) => self.out.push_str(n),
        }
    }

    fn target(&mut self, t: &Target) {
        match t {
            Target::Ident { name, covered } => {
                if *covered {
                    self.out.push('(');
                    self.out.push_str(name);
                    self.out.push(')');
                } else {
                    self.out.push_str(name);
                }
            }
            Target::Member(m) => self.member_expr(m),
            Target::Call(c) => self.call_expr(c),
            Target::Array(elems) => {
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    if let Some(te) = el {
                        if te.rest {
                            self.out.push_str("...");
                        }
                        self.target(&te.target);
                        if let Some(d) = &te.default {
                            self.out.push('=');
                            self.expr_no_seq(d);
                        }
                    } else if i + 1 == elems.len() {
                        self.out.push(',');
                    }
                }
                self.out.push(']');
            }
            Target::Object { props, rest } => {
                self.out.push('{');
                for (i, p) in props.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.prop_key(&p.key);
                    self.out.push(':');
                    self.target(&p.target);
                    if let Some(d) = &p.default {
                        self.out.push('=');
                        self.expr_no_seq(d);
                    }
                }
                if let Some(r) = rest {
                    if !props.is_empty() {
                        self.out.push(',');
                    }
                    self.out.push_str("...");
                    self.target(r);
                }
                self.out.push('}');
            }
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match p {
            Pattern::Ident(n) => self.out.push_str(n),
            Pattern::Array(elems) => {
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    if let Some(pe) = el {
                        self.pattern(&pe.pat);
                    } else if i + 1 == elems.len() {
                        self.out.push(',');
                    }
                }
                self.out.push(']');
            }
            Pattern::Object { props, rest } => {
                self.out.push('{');
                for (i, pr) in props.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.prop_key(&pr.key);
                    self.out.push(':');
                    self.pattern(&pr.value);
                }
                if let Some(r) = rest {
                    if !props.is_empty() {
                        self.out.push(',');
                    }
                    self.out.push_str("...");
                    self.pattern(r);
                }
                self.out.push('}');
            }
            Pattern::Assign { left, right } => {
                self.pattern(left);
                self.out.push('=');
                self.expr_no_seq(right);
            }
            Pattern::Rest(inner) => {
                self.out.push_str("...");
                self.pattern(inner);
            }
        }
    }

    fn params(&mut self, params: &Params) {
        self.out.push('(');
        for (i, p) in params.items.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            self.pattern(p);
        }
        self.out.push(')');
    }

    fn fn_body(&mut self, body: &FnBody) {
        if let Some((start, end)) = body.lazy_span() {
            let s = start as usize;
            let e = (end as usize).min(self.orig.len());
            if s < e {
                self.out.push_str(&self.orig[s..e]);
                return;
            }
        }
        self.out.push('{');
        for d in &body.directives {
            self.out.push_str(&d.raw);
            self.out.push_str(";\n");
        }
        for st in &body.stmts {
            self.stmt(st);
            self.out.push('\n');
        }
        self.out.push('}');
    }

    fn fn_params_and_body(&mut self, f: &Function) {
        self.params(&f.params);
        self.fn_body(&f.body);
    }

    fn function(&mut self, f: &Function, _is_expr: bool) {
        if f.is_async {
            self.out.push_str("async ");
        }
        self.out.push_str("function");
        if f.is_generator {
            self.out.push('*');
        }
        if let Some(name) = &f.name {
            self.out.push(' ');
            self.out.push_str(name);
        }
        self.fn_params_and_body(f);
    }

    fn class(&mut self, c: &Class) {
        for dec in &c.decorators {
            self.out.push('@');
            self.out.push('(');
            self.expr(dec);
            self.out.push_str(")\n");
        }
        self.out.push_str("class");
        if let Some(name) = &c.name {
            self.out.push(' ');
            self.out.push_str(name);
        }
        if let Some(sup) = &c.superclass {
            self.out.push_str(" extends (");
            self.expr(sup);
            self.out.push(')');
        }
        self.out.push('{');
        for m in &c.body {
            match m {
                ClassMember::Method(cm) => {
                    for dec in &cm.decorators {
                        self.out.push('@');
                        self.out.push('(');
                        self.expr(dec);
                        self.out.push_str(")\n");
                    }
                    if cm.is_static {
                        self.out.push_str("static ");
                    }
                    match cm.kind {
                        MethodKind::Get => self.out.push_str("get "),
                        MethodKind::Set => self.out.push_str("set "),
                        MethodKind::Constructor | MethodKind::Method => {
                            if cm.func.is_async {
                                self.out.push_str("async ");
                            }
                            if cm.func.is_generator {
                                self.out.push('*');
                            }
                        }
                    }
                    self.prop_key(&cm.key);
                    self.fn_params_and_body(&cm.func);
                    self.out.push('\n');
                }
                ClassMember::Field(cf) => {
                    for dec in &cf.decorators {
                        self.out.push('@');
                        self.out.push('(');
                        self.expr(dec);
                        self.out.push_str(")\n");
                    }
                    if cf.is_static {
                        self.out.push_str("static ");
                    }
                    if cf.accessor.is_some() {
                        self.out.push_str("accessor ");
                    }
                    self.prop_key(&cf.key);
                    if let Some(val) = &cf.value {
                        self.out.push('=');
                        self.expr_no_seq(val);
                    }
                    self.out.push_str(";\n");
                }
                ClassMember::StaticBlock(stmts) => {
                    self.out.push_str("static{");
                    for st in stmts {
                        self.stmt(st);
                        self.out.push('\n');
                    }
                    self.out.push_str("}\n");
                }
            }
        }
        self.out.push('}');
    }

    fn export_name(&mut self, n: &ModuleExportName) {
        match n {
            ModuleExportName::Ident(id) => self.out.push_str(id),
            ModuleExportName::Str(s) => self.str_lit(s),
        }
    }

    fn import_attrs(&mut self, attrs: &[ImportAttribute]) {
        if attrs.is_empty() {
            return;
        }
        self.out.push_str(" with {");
        for (i, a) in attrs.iter().enumerate() {
            if i > 0 {
                self.out.push(',');
            }
            self.str_lit(&a.key);
            self.out.push(':');
            self.str_lit(&a.value);
        }
        self.out.push('}');
    }

    fn import_decl(&mut self, imp: &ImportDecl) {
        self.out.push_str("import ");
        match imp.phase {
            ImportPhase::Evaluation => {}
            ImportPhase::Source => self.out.push_str("source "),
            ImportPhase::Defer => self.out.push_str("defer "),
        }
        if !imp.specifiers.is_empty() {
            let mut has_default = false;
            let mut named = Vec::new();
            let mut ns = None;
            for sp in &imp.specifiers {
                match sp {
                    ImportSpecifier::Default(d) => {
                        self.out.push_str(d);
                        has_default = true;
                    }
                    ImportSpecifier::Namespace(n) => ns = Some(n),
                    ImportSpecifier::Named { imported, local } => named.push((imported, local)),
                }
            }
            if let Some(n) = ns {
                if has_default {
                    self.out.push(',');
                }
                self.out.push_str("* as ");
                self.out.push_str(n);
            }
            if !named.is_empty() {
                if has_default || ns.is_some() {
                    self.out.push(',');
                }
                self.out.push('{');
                for (i, (im, loc)) in named.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.export_name(im);
                    self.out.push_str(" as ");
                    self.out.push_str(loc);
                }
                self.out.push('}');
            }
            self.out.push_str(" from ");
        }
        self.str_lit(&imp.source);
        self.import_attrs(&imp.attributes);
        self.out.push(';');
    }

    fn export_decl(&mut self, exp: &ExportDecl) {
        match exp {
            ExportDecl::Named {
                specifiers,
                source,
                attributes,
            } => {
                self.out.push_str("export{");
                for (i, sp) in specifiers.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.export_name(&sp.local);
                    self.out.push_str(" as ");
                    self.export_name(&sp.exported);
                }
                self.out.push('}');
                if let Some(src) = source {
                    self.out.push_str(" from ");
                    self.str_lit(src);
                    self.import_attrs(attributes);
                }
                self.out.push(';');
            }
            ExportDecl::Default(def) => {
                self.out.push_str("export default ");
                match def {
                    ExportDefault::Expr(e) => {
                        self.expr_no_seq(e);
                        self.out.push(';');
                    }
                    ExportDefault::Function(f) => self.function(f, false),
                    ExportDefault::Class(c) => self.class(c),
                }
            }
            ExportDecl::All {
                alias,
                source,
                attributes,
            } => {
                self.out.push_str("export * ");
                if let Some(a) = alias {
                    self.out.push_str("as ");
                    self.export_name(a);
                    self.out.push(' ');
                }
                self.out.push_str("from ");
                self.str_lit(source);
                self.import_attrs(attributes);
                self.out.push(';');
            }
            ExportDecl::Decl(st) => {
                self.out.push_str("export ");
                self.stmt(st);
            }
        }
    }
}
