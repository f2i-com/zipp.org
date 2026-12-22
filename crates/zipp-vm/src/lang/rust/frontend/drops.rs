//! Destructors. Programs that implement `Drop`, or that look at reference
//! counts, drop values where Rust does: variables at the end of their scope,
//! temporaries at the end of their statement, and the old value on assignment.
//! Other programs cannot tell, so nothing is emitted for them.
//!
//! A register that a value was moved out of holds `undefined`, which the drop
//! code skips. Not covered: unwinding after a panic, and what library
//! functions discard.

use super::emitter::{LocalVar, RsEmitter, R};
use super::facts::var_name;
use super::types::{for_each_block_item, for_each_body, Ty};
use super::visit::{walk_block, MacroTable};
use crate::bytecode::{Instr, Reg};
use std::collections::{HashMap, HashSet};
use zipp_rsparse::ast::*;
use zipp_rsparse::token::{Token, TokenKind};

/// A value to drop when control leaves its frame.
#[derive(Clone)]
pub(super) struct Owned {
    reg: Reg,
    /// The register holds the cell of a variable.
    boxed: bool,
    desc: String,
}

/// Values of a scope, or the temporaries of a statement.
#[derive(Default)]
struct Frame {
    owned: Vec<Owned>,
    temps: bool,
}

/// A part of the matched value that a name in a pattern takes over. Without a
/// slot, this is the whole value.
pub(super) struct Taken {
    pub name: String,
    pub slot: Option<(Reg, Reg)>,
}

/// Jumps taken when a condition fails, and what to drop on that path.
#[derive(Default)]
pub(super) struct Fails(Vec<(Vec<usize>, Vec<Owned>)>);

impl Fails {
    fn clean(&self) -> bool {
        self.0.iter().all(|(_, o)| o.is_empty())
    }
}

#[derive(Default)]
pub(super) struct Drops {
    on: bool,
    frames: Vec<Frame>,
    pub taken: Vec<Taken>,
    /// Captured variables by register, and those the body moves on.
    captured: HashMap<Reg, String>,
    pub consumed: Vec<String>,
    /// Closures that are called once and then dropped.
    once: HashSet<*const Expr>,
    /// Temporaries that live as long as the variable being declared.
    extended: HashSet<*const Expr>,
}

impl<'a> RsEmitter<'a> {
    pub(super) fn start_drops(&mut self) {
        if self.u.table.track_drops {
            self.drops.on = true;
            self.drops.frames.push(Frame::default());
        }
    }

    pub(super) fn tracks(&self) -> bool {
        self.drops.on
    }

    /// Whether using a value of this type by value leaves its place empty.
    pub(super) fn moves(&self, t: &Ty) -> bool {
        self.drops.on && self.u.table.needs_drop(t) && !self.u.table.is_copy(t)
    }

    // ---- Frames ----

    pub(super) fn push_frame(&mut self, temps: bool) {
        if self.drops.on {
            self.drops.frames.push(Frame {
                owned: Vec::new(),
                temps,
            });
        }
    }

    /// End a frame and drop what it still owns.
    pub(super) fn pop_frame(&mut self) -> R<()> {
        match self.drops.frames.pop() {
            Some(f) => self.drop_all(&f.owned),
            None => Ok(()),
        }
    }

    /// Hand the values of the innermost frame to the one outside, or leave
    /// them alone.
    pub(super) fn merge_frame(&mut self, keep: bool) {
        if let Some(f) = self.drops.frames.pop() {
            if let (true, Some(to)) = (keep, self.drops.frames.last_mut()) {
                to.owned.extend(f.owned);
            }
        }
    }

    pub(super) fn frame_depth(&self) -> usize {
        self.drops.frames.len()
    }

    /// Drop what the frames above `depth` own, on a path that leaves them.
    pub(super) fn leave(&mut self, depth: usize) -> R<()> {
        let list: Vec<Owned> = self.drops.frames.iter().skip(depth).flat_map(|f| f.owned.iter().cloned()).collect();
        self.drop_all(&list)
    }

    /// First register after those that hold values to drop.
    pub(super) fn held(&self) -> usize {
        let regs = self.drops.frames.iter().flat_map(|f| &f.owned).map(|o| o.reg as usize + 1);
        regs.max().unwrap_or(0)
    }

    fn drop_all(&mut self, list: &[Owned]) -> R<()> {
        for o in list.iter().rev() {
            let mark = self.mark();
            let r = if o.boxed { self.prop(o.reg, "v")? } else { o.reg };
            self.drop_value(r, &o.desc)?;
            self.release(mark);
        }
        Ok(())
    }

    fn drop_value(&mut self, r: Reg, desc: &str) -> R<()> {
        let gone = self.jump_if_false(r)?;
        let desc = self.string(desc)?;
        self.helper("dropVal", &[r, desc])?;
        self.patch(gone, self.here())
    }

    /// Drop a value of type `t` now.
    pub(super) fn drop_now(&mut self, r: Reg, t: &Ty) -> R<()> {
        if !self.moves(t) {
            return Ok(());
        }
        let desc = self.u.table.owned_desc(t);
        self.drop_value(r, &desc)
    }

    /// Leave the values of the innermost frame alone from here on.
    pub(super) fn forget_frame(&mut self) {
        if let Some(f) = self.drops.frames.last_mut() {
            f.owned.clear();
        }
    }

    fn owned(&self, reg: Reg, boxed: bool, t: &Ty) -> Owned {
        Owned {
            reg,
            boxed,
            desc: self.u.table.owned_desc(t),
        }
    }

    /// Have the scope drop the variable in `reg`.
    pub(super) fn own_var(&mut self, reg: Reg, boxed: bool, t: &Ty) {
        if self.moves(t) {
            let o = self.owned(reg, boxed, t);
            if let Some(f) = self.drops.frames.iter_mut().rev().find(|f| !f.temps) {
                f.owned.push(o);
            }
        }
    }

    /// Have the statement drop the value of `e`, which nothing takes over.
    pub(super) fn own_temp(&mut self, e: &Expr, r: Reg) {
        if !self.drops.on || super::typed::is_place_expr(e) || matches!(e.kind, ExprKind::Ref { .. }) {
            return;
        }
        let t = self.ty(e);
        if self.drops.extended.contains(&(e as *const Expr)) {
            self.own_var(r, false, &t);
        } else if self.moves(&t) {
            let o = self.owned(r, false, &t);
            if let Some(f) = self.drops.frames.last_mut() {
                f.owned.push(o);
            }
        }
    }

    /// Find the temporaries in the initializer of a `let` that live on with
    /// the variable, as in `let x = &make();`.
    pub(super) fn extend_temps(&mut self, e: &Expr) {
        if !self.drops.on {
            return;
        }
        match &e.kind {
            ExprKind::Ref { expr, .. } => {
                let mut e = &**expr;
                while let ExprKind::Field { receiver, .. }
                | ExprKind::TupleIndex { receiver, .. }
                | ExprKind::Index { receiver, .. } = &e.kind
                {
                    e = receiver;
                }
                self.drops.extended.insert(e);
                self.extend_temps(e);
            }
            ExprKind::Tuple(es) | ExprKind::Array(es) => es.iter().for_each(|e| self.extend_temps(e)),
            ExprKind::Struct { fields, .. } => fields.iter().for_each(|f| self.extend_temps(&f.value)),
            ExprKind::Cast { expr, .. } => self.extend_temps(expr),
            ExprKind::Block(b) => {
                if let Some(t) = &b.tail {
                    self.extend_temps(t);
                }
            }
            _ => {}
        }
    }

    /// The value of the initializer `e` itself lives on, as in
    /// `let Pair(ref a, _) = make();`.
    pub(super) fn extend_value(&mut self, e: &Expr) {
        self.drops.extended.insert(e);
    }

    // ---- Moves ----

    /// A function value can only be copied if it owns nothing. Returns the
    /// jump that leaves its place as it is in that case.
    fn unless_owner(&mut self, r: Reg, t: &Ty) -> R<Option<usize>> {
        if !matches!(t, Ty::Fn(..)) {
            return Ok(None);
        }
        let mark = self.mark();
        let owns = self.prop(r, "__rs_env")?;
        self.release(mark);
        self.jump_if_false(owns).map(Some)
    }

    /// Evaluate a field, or what a `Box` holds, and leave the place empty.
    pub(super) fn move_out(&mut self, e: &Expr, t: &Ty) -> R<Reg> {
        let dst = self.alloc()?;
        let mark = self.mark();
        let place = self.emit_place(e)?;
        let cur = self.load_place(&place, t)?;
        self.emit(Instr::Move { dst, src: cur })?;
        let keep = self.unless_owner(dst, t)?;
        let none = self.undefined()?;
        self.store_place(&place, none)?;
        if let Some(j) = keep {
            self.patch(j, self.here())?;
        }
        self.release(mark);
        Ok(dst)
    }

    /// Mark a variable as moved away.
    pub(super) fn clear_var(&mut self, lv: &LocalVar) -> R<()> {
        if let Some(name) = self.drops.captured.get(&lv.reg).cloned() {
            // The closure that moves a captured variable owns it.
            if !self.drops.consumed.contains(&name) {
                self.drops.consumed.push(name);
                let o = self.owned(lv.reg, lv.boxed, &lv.ty);
                self.drops.frames[0].owned.insert(0, o);
            }
        }
        let mark = self.mark();
        if lv.boxed {
            let v = self.prop(lv.reg, "v")?;
            let keep = self.unless_owner(v, &lv.ty)?;
            let none = self.undefined()?;
            self.set_prop(lv.reg, "v", none)?;
            if let Some(j) = keep {
                self.patch(j, self.here())?;
            }
        } else {
            let keep = self.unless_owner(lv.reg, &lv.ty)?;
            self.emit(Instr::LoadUndefined { dst: lv.reg })?;
            if let Some(j) = keep {
                self.patch(j, self.here())?;
            }
        }
        self.release(mark);
        Ok(())
    }

    /// Empty the place that the value of `e` was taken from.
    pub(super) fn moved(&mut self, e: &Expr, t: &Ty) -> R<()> {
        if self.moves(t) {
            if let Some(lv) = var_name(e).and_then(|x| self.lookup_local(x)).filter(|lv| lv.fid.is_none()) {
                self.clear_var(&lv)?;
            }
        }
        Ok(())
    }

    /// After a match: empty the parts that names took over. `from` is the
    /// matched expression and the register its value is in.
    pub(super) fn settle_moves(&mut self, from: Option<(&Expr, Reg)>) -> R<()> {
        for t in std::mem::take(&mut self.drops.taken) {
            let mark = self.mark();
            match (t.slot, from) {
                (Some((obj, key)), _) => {
                    let val = self.undefined()?;
                    self.emit(Instr::SetIndex { obj, key, val })?;
                }
                (None, Some((e, _))) if super::typed::is_place_expr(e) => {
                    let t = self.ty(e);
                    if var_name(e).is_some() {
                        self.moved(e, &t)?;
                    } else {
                        self.move_out(e, &t)?;
                    }
                }
                (None, Some((_, r))) => {
                    self.emit(Instr::LoadUndefined { dst: r })?;
                }
                (None, None) => {}
            }
            self.release(mark);
        }
        Ok(())
    }

    // ---- Conditions ----

    /// Record the jumps of a condition that failed with the values owned now.
    pub(super) fn add_fails(&mut self, fails: &mut Fails, jumps: Vec<usize>, owned: Vec<Owned>) {
        fails.0.push((jumps, owned));
    }

    /// Values of the innermost frame.
    pub(super) fn owned_now(&self) -> Vec<Owned> {
        self.drops.frames.last().map_or_else(Vec::new, |f| f.owned.clone())
    }

    /// Continue the failed paths here, after dropping what they own. Control
    /// that reaches this point otherwise jumps over that code.
    pub(super) fn land(&mut self, fails: Fails, falls_through: bool) -> R<()> {
        if fails.clean() {
            for at in fails.0.into_iter().flat_map(|(j, _)| j) {
                self.patch(at, self.here())?;
            }
            return Ok(());
        }
        let mut done = Vec::new();
        if falls_through {
            done.push(self.jump()?);
        }
        for (jumps, owned) in fails.0 {
            if jumps.is_empty() {
                continue;
            }
            for at in jumps {
                self.patch(at, self.here())?;
            }
            self.drop_all(&owned)?;
            done.push(self.jump()?);
        }
        for at in done {
            self.patch(at, self.here())?;
        }
        Ok(())
    }

    // ---- Closures ----

    /// Note the closures passed to a function that calls them once.
    pub(super) fn note_once(&mut self, callee: &str, args: &[Expr]) {
        if self.drops.on && matches!(callee, "spawn" | "spawn_blocking" | "catch_unwind" | "scope") {
            self.drops.once.extend(args.iter().map(|a| a as *const Expr));
        }
    }

    pub(super) fn runs_once(&self, e: &Expr) -> bool {
        self.drops.once.contains(&(e as *const Expr))
    }

    /// Note that `lv` is a captured variable. With `owns`, the body drops it.
    pub(super) fn note_capture(&mut self, name: &str, lv: &LocalVar, owns: bool) {
        if self.moves(&lv.ty) {
            if owns {
                self.own_var(lv.reg, lv.boxed, &lv.ty);
            } else {
                self.drops.captured.insert(lv.reg, name.to_owned());
            }
        }
    }

    /// Have the closure `f` drop what it captured when it is dropped itself.
    /// `given` has the position of each variable in `env`.
    pub(super) fn own_captures(&mut self, f: Reg, env: Reg, given: &[(usize, LocalVar)], consumed: &[String]) -> R<()> {
        let mark = self.mark();
        let mut list = Vec::new();
        for (i, lv) in given {
            list.push(self.small_int(*i as i32)?);
            list.push(self.string(&self.u.table.owned_desc(&lv.ty))?);
        }
        if !list.is_empty() && consumed.is_empty() {
            let list = self.js_array(&list)?;
            self.helper("ownCaptures", &[f, env, list])?;
        }
        self.release(mark);
        Ok(())
    }
}

/// Standard methods that take `self`, for types that can hold something with
/// a destructor.
pub(super) fn consumes(t: &Ty, method: &str) -> bool {
    match t.std_name() {
        Some("Option" | "Result") => !matches!(
            method,
            "is_some" | "is_none" | "is_ok" | "is_err" | "as_ref" | "as_mut" | "as_deref" | "as_deref_mut" | "iter"
                | "iter_mut" | "take" | "take_if" | "replace" | "insert" | "get_or_insert" | "get_or_insert_with"
                | "get_or_insert_default" | "clone" | "to_owned" | "eq" | "ne" | "cmp" | "partial_cmp" | "lt" | "le"
                | "gt" | "ge" | "hash" | "fmt"
        ),
        _ => matches!(method, "try_into" | "unwrap") || method == "into" || method.starts_with("into_"),
    }
}

/// Whether some function of the crate needs what only dropping values keeps
/// right: the counts of `Rc` and `Arc`, and sockets that close.
pub(super) fn reads_counts(items: &[Item]) -> bool {
    finds(items, &|owner, name| match name {
        "bind" | "connect" => matches!(owner, "TcpListener" | "TcpStream"),
        "strong_count" | "weak_count" | "downgrade" | "upgrade" | "make_mut" | "unwrap_or_clone" => true,
        "get_mut" | "try_unwrap" | "into_inner" => matches!(owner, "Rc" | "Arc"),
        _ => false,
    })
}

/// Whether the program asks if a `RefCell` or a lock is in use.
pub(super) fn reads_borrows(items: &[Item]) -> bool {
    finds(items, &|_, name| {
        matches!(name, "try_borrow" | "try_borrow_mut" | "try_lock" | "try_read" | "try_write")
    })
}

/// Look for a path or a method call by the last two names.
fn finds(items: &[Item], is: &dyn Fn(&str, &str) -> bool) -> bool {
    let mut found = false;
    let macros = MacroTable::default();
    for item in items {
        if let ItemKind::Mod(m) = &item.kind {
            found |= m.items.as_deref().is_some_and(|sub| finds(sub, is));
        }
        for_each_body(item, &mut |b| {
            for_each_block_item(b, &mut |it| found |= finds(std::slice::from_ref(it), is));
            walk_block(b, &macros, &mut |e| {
                found |= match &e.kind {
                    ExprKind::Path(p) => match &p.segments[..] {
                        [.., owner, name] => is(&owner.ident, &name.ident),
                        _ => false,
                    },
                    ExprKind::MethodCall { method, .. } => is("", method),
                    ExprKind::MacroCall(mc) => in_tokens(&mc.tokens, is),
                    _ => false,
                }
            })
        });
    }
    found
}

fn in_tokens(tokens: &[Token], is: &dyn Fn(&str, &str) -> bool) -> bool {
    let ident = |t: &Token| match &t.kind {
        TokenKind::Ident(x) => x.clone(),
        _ => String::new(),
    };
    tokens.windows(3).any(|w| is(&ident(&w[0]), &ident(&w[2])))
}
