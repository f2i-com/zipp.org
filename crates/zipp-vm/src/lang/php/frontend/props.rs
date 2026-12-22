//! Inline reads and writes of properties whose name the source gives. Apache-2.0.
//!
//! An object has views of its properties (`dropViews` in runtime/oop.js), each there only while the
//! code that uses it needs no other check: `rp` and `fp` are for reading and writing in the methods
//! of a property's class, `xp` and `wp` for the same anywhere. The values in a view are plain, and
//! a private property's key has its class in it. What a view does not have, the runtime handles.

use super::emitter::{PhpEmitter, R, REG_THIS};
use super::exprs::{TY_BIGINT, TY_NUMBER, TY_OBJECT, TY_STRING, TY_UNDEFINED};
use crate::bytecode::{Instr, Reg};

/// How a property is read. All but `Plain` give null, without an error, for one that is not there.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum PropRead {
    Plain,
    /// `??` and the outer parts of `isset` and `empty`: `__isset` is asked before `__get`.
    Quiet,
    /// `empty($obj->name)`: without `__isset` a property of `__get` counts as not there.
    Empty,
}

/// Where a property is found: the view, its key there, and the jumps taken if it is not there.
struct Place {
    view: Reg,
    key: String,
    missing: Vec<usize>,
}

impl PhpEmitter<'_> {
    /// The key of a private property that the class of this code declares.
    fn private_key(&self, name: &str) -> Option<String> {
        let class = self.class_name.as_ref()?;
        self.class_private_props.contains(name).then(|| format!("\0{class}\0{name}"))
    }

    /// Whether `$this` is an object of this code's class. A closure can be given any object and scope.
    fn in_method(&self) -> bool {
        self.class_name.is_some() && self.trait_name.is_none() && !self.in_closure
    }

    /// The view `name` of `obj`, or of `$this` if there is none.
    fn emit_view(&mut self, obj: Option<Reg>, name: &str, missing: &mut Vec<usize>) -> R<Reg> {
        let reg = obj.unwrap_or(REG_THIS);
        if obj.is_some() || !self.has_this {
            missing.push(self.jump_if_false(reg)?);
        }
        let view = self.prop(reg, name)?;
        missing.push(self.jump_if_false(view)?);
        Ok(view)
    }

    /// Where `$obj->name` can be read. `obj` is `None` for `$this`.
    fn emit_read_place(&mut self, obj: Option<Reg>, name: &str) -> R<Place> {
        let mut missing = Vec::new();
        let private = self.private_key(name);
        let own = private.is_some() || (obj.is_none() && self.class_name.is_some() && self.trait_name.is_none());
        if own && self.in_closure {
            // The closure may have been bound to another object, scope or both.
            let scope = self.scope_cls_reg()?;
            let ok = self.alloc()?;
            missing.push(self.jump_if_false(scope)?);
            if private.is_some() {
                let class = self.class_name.clone().unwrap_or_default();
                let class = self.string(&class)?;
                let found = self.prop(scope, "name")?;
                self.emit(Instr::Eq { dst: ok, a: found, b: class })?;
            } else {
                missing.push(self.jump_if_false(REG_THIS)?);
                let found = self.prop(REG_THIS, "cls")?;
                self.emit(Instr::Eq { dst: ok, a: found, b: scope })?;
            }
            missing.push(self.jump_if_false(ok)?);
        }
        let view = self.emit_view(obj, if own { "rp" } else { "xp" }, &mut missing)?;
        Ok(Place { view, key: private.unwrap_or_else(|| name.to_owned()), missing })
    }

    /// The object of a slow path.
    fn prop_object(&mut self, obj: Option<Reg>, quiet: bool) -> R<Reg> {
        match obj {
            Some(r) => Ok(r),
            None => self.load_var("this", quiet),
        }
    }

    /// `$obj->name`.
    pub(super) fn emit_prop_get(&mut self, obj: Option<Reg>, name: &str, read: PropRead) -> R<Reg> {
        let quiet = read != PropRead::Plain;
        let dst = self.alloc()?;
        let mut place = self.emit_read_place(obj, name)?;
        let v = self.prop(place.view, &place.key)?;
        let is = self.type_of_is(v, TY_UNDEFINED, false)?;
        place.missing.push(self.jump_if_true(is)?);
        self.emit(Instr::Move { dst, src: v })?;
        let done = self.jump()?;
        for j in place.missing {
            self.patch(j, self.here())?;
        }
        let obj = self.prop_object(obj, quiet)?;
        let pn = self.string(name)?;
        let ns = self.boolean(false)?;
        let sc = self.scope_cls_reg()?;
        let q = match read {
            PropRead::Empty => self.string("empty")?,
            _ => self.boolean(quiet)?,
        };
        let got = self.helper("propGet", &[obj, pn, ns, sc, q])?;
        self.emit(Instr::Move { dst, src: got })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }

    /// `isset($obj->name)`.
    pub(super) fn emit_prop_isset(&mut self, obj: Option<Reg>, name: &str) -> R<Reg> {
        let dst = self.alloc()?;
        let mut place = self.emit_read_place(obj, name)?;
        let v = self.prop(place.view, &place.key)?;
        let is = self.type_of_is(v, TY_UNDEFINED, false)?;
        place.missing.push(self.jump_if_true(is)?);
        let null = self.null()?;
        self.emit(Instr::Ne { dst, a: v, b: null })?;
        let done = self.jump()?;
        for j in place.missing {
            self.patch(j, self.here())?;
        }
        let obj = self.prop_object(obj, true)?;
        let pn = self.string(name)?;
        let sc = self.scope_cls_reg()?;
        let got = self.helper("propIsset", &[obj, pn, sc])?;
        self.emit(Instr::Move { dst, src: got })?;
        self.patch(done, self.here())?;
        Ok(dst)
    }

    /// `$obj->name = val`.
    pub(super) fn emit_prop_assign(&mut self, obj: Option<Reg>, name: &str, val: Reg) -> R<Reg> {
        let dst = self.alloc()?;
        let mut missing = Vec::new();
        let private = self.private_key(name);
        if private.is_none() || !self.in_closure {
            let own = private.is_some() || (obj.is_none() && self.in_method());
            let view = self.emit_view(obj, if own { "fp" } else { "wp" }, &mut missing)?;
            let of_this_class = obj.is_none() || private.is_some();
            let key = private.unwrap_or_else(|| name.to_owned());
            let declared = if own { self.class_fast_props.get(name).copied() } else { None };
            // Another object may be of a class that does not have the property.
            let cur = if obj.is_some() || declared.is_none() { Some(self.prop(view, &key)?) } else { None };
            let mut store = Vec::new();
            match declared {
                Some(ty) if of_this_class => {
                    if let Some(cur) = cur {
                        let is = self.type_of_is(cur, TY_UNDEFINED, false)?;
                        missing.push(self.jump_if_true(is)?);
                    }
                    match ty {
                        Some(ty) => {
                            let is = self.type_of_is(val, ty, false)?;
                            missing.push(self.jump_if_false(is)?);
                        }
                        // Without a type it takes any value. An array is then shared, which is
                        // left to the runtime; objects are not copied.
                        None => {
                            let is = self.type_of_is(val, TY_OBJECT, false)?;
                            store.push(self.jump_if_false(is)?);
                            store.push(self.jump_if_false(val)?);
                            let tag = self.prop(val, "__php")?;
                            let two = self.small_int(2)?;
                            let is = self.alloc()?;
                            self.emit(Instr::Eq { dst: is, a: tag, b: two })?;
                            missing.push(self.jump_if_false(is)?);
                        }
                    }
                }
                // The property's type is not known here. It allows an int, float or string if
                // the property holds one already.
                _ => {
                    let cur = cur.unwrap_or(val);
                    for ty in [TY_BIGINT, TY_NUMBER, TY_STRING] {
                        let is = self.type_of_is(val, ty, false)?;
                        let next = self.jump_if_false(is)?;
                        let same = self.type_of_is(cur, ty, false)?;
                        store.push(self.jump_if_true(same)?);
                        missing.push(self.jump()?);
                        self.patch(next, self.here())?;
                    }
                    missing.push(self.jump()?);
                }
            }
            for j in store {
                self.patch(j, self.here())?;
            }
            self.set_prop(view, &key, val)?;
            self.emit(Instr::Move { dst, src: val })?;
        }
        let done = if missing.is_empty() { None } else { Some(self.jump()?) };
        for j in missing {
            self.patch(j, self.here())?;
        }
        let obj = self.prop_object(obj, false)?;
        let pn = self.string(name)?;
        let stored = self.emit_prop_set(obj, pn, val)?;
        self.emit(Instr::Move { dst, src: stored })?;
        if let Some(j) = done {
            self.patch(j, self.here())?;
        }
        Ok(dst)
    }

    /// `$this->name[$key] = $val`, or `$this->name[] = $val` without a key.
    pub(super) fn emit_this_elem_set(&mut self, name: &str, key: Option<Reg>, val: Reg) -> R<Reg> {
        let mut done = Vec::new();
        let mut missing = Vec::new();
        if self.in_method() {
            // The values in `fp` can be changed here: an array that is not shared changes in place.
            let fp = self.emit_view(None, "fp", &mut missing)?;
            let prop = self.private_key(name).unwrap_or_else(|| name.to_owned());
            let cur = self.prop(fp, &prop)?;
            missing.push(self.jump_if_false(cur)?);
            let is = self.type_of_is(cur, TY_OBJECT, false)?;
            missing.push(self.jump_if_false(is)?);
            let next = match key {
                Some(k) => self.helper("idxSet", &[cur, k, val])?,
                None => self.helper("idxPush", &[cur, val])?,
            };
            let same = self.alloc()?;
            self.emit(Instr::Eq { dst: same, a: next, b: cur })?;
            done.push(self.jump_if_true(same)?);
            self.set_prop(fp, &prop, next)?;
            done.push(self.jump()?);
        }
        for j in missing {
            self.patch(j, self.here())?;
        }
        let this = self.load_var("this", false)?;
        let pn = self.string(name)?;
        let key = match key {
            Some(k) => k,
            None => self.undefined()?,
        };
        let sc = self.scope_cls_reg()?;
        self.helper("propIdxSet", &[this, pn, key, val, sc])?;
        for j in done {
            self.patch(j, self.here())?;
        }
        Ok(val)
    }
}
