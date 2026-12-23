//! Signatures of the standard library methods and associated functions that
//! the runtime provides, as far as type inference needs them.

use super::infer::{Infer, Sig};
use super::types::*;
use std::rc::Rc;
use zipp_rsparse::ast::{Expr, ExprKind};

fn int(i: IntTy) -> Ty {
    Ty::Int(i)
}

fn usize_ty() -> Ty {
    Ty::Int(IntTy::Usize)
}

fn u32_ty() -> Ty {
    Ty::Int(IntTy::U32)
}

fn shared(t: &Ty) -> Ty {
    Ty::reference(false, t.clone())
}

fn exclusive(t: &Ty) -> Ty {
    Ty::reference(true, t.clone())
}

fn str_ref() -> Ty {
    Ty::reference(false, Ty::Str)
}

fn function(params: Vec<Ty>, ret: Ty) -> Ty {
    Ty::Fn(params.into(), Rc::new(ret))
}

fn slice(t: &Ty) -> Ty {
    Ty::reference(false, Ty::Slice(Rc::new(t.clone())))
}

fn slice_mut(t: &Ty) -> Ty {
    Ty::reference(true, Ty::Slice(Rc::new(t.clone())))
}

fn vec_of(t: &Ty) -> Ty {
    Ty::std("Vec", vec![t.clone()])
}

fn result(t: Ty, e: Ty) -> Ty {
    Ty::std("Result", vec![t, e])
}

fn ordering() -> Ty {
    Ty::std("Ordering", vec![])
}

fn pair(a: Ty, b: Ty) -> Ty {
    Ty::tuple(vec![a, b])
}

fn error(name: &str) -> Ty {
    Ty::std(name, vec![])
}

impl Infer<'_, '_> {
    /// Signature of a standard method on exactly this type (no dereferencing).
    /// Parameters exclude the receiver.
    pub(super) fn std_method(&mut self, t: &Ty, name: &str, args: &[Expr], targs: &[Ty]) -> Option<Sig> {
        if let ("downcast_ref" | "downcast_mut" | "downcast", [to]) = (name, targs) {
            let ret = match name {
                "downcast_ref" => Ty::option(shared(to)),
                "downcast_mut" => Ty::option(exclusive(to)),
                _ => result(Ty::std("Box", vec![to.clone()]), Ty::Unknown),
            };
            return Some((vec![], ret));
        }
        if let Some(sig) = self.serde_method(t, name, args, targs) {
            return Some(sig);
        }
        let specific = match t {
            Ty::Int(i) => self.int_method(t, Some(*i), name),
            Ty::F32 | Ty::F64 => float_method(t, name),
            Ty::Var(_) if self.is_numeric(t) => {
                let t = t.clone();
                self.int_method(&t, None, name).or_else(|| float_method(&t, name))
            }
            Ty::Bool => match name {
                "then" => {
                    let v = self.var();
                    Some((vec![function(vec![], v.clone())], Ty::option(v)))
                }
                "then_some" => {
                    let v = self.var();
                    Some((vec![v.clone()], Ty::option(v)))
                }
                _ => None,
            },
            Ty::Char => char_method(name),
            Ty::Str => self.str_method(name, args, targs),
            Ty::Slice(e) => self.slice_method(e, name, args),
            Ty::Array(e, n) => self.array_method(e, *n, name),
            Ty::Iter(i) => self.iter_method(i, name, targs),
            Ty::Std(n, a) => {
                let (n, a) = (n.clone(), a.to_vec());
                self.std_type_method(t, &n, &a, name, args, targs)
            }
            Ty::User(..) | Ty::Param(_) | Ty::Ref(true, _) => match self.items_if_iterator(t) {
                Some(i) => self.iter_method(&i, name, targs),
                None => None,
            },
            _ => None,
        };
        if specific.is_some() {
            return specific;
        }
        self.any_method(t, name)
    }

    fn items_if_iterator(&self, t: &Ty) -> Option<Ty> {
        match t {
            Ty::User(..) => {
                let id = self.cx.table.impls_of.get(&head(t))?.iter().copied().find(|&id| {
                    matches!(&self.cx.table.impls[id].trait_ref, Some((n, _)) if &**n == "Iterator")
                })?;
                let _ = id;
                self.items_of(t)
            }
            Ty::Param(_) => self.items_of(t),
            _ => None,
        }
    }

    /// Methods of `Clone`, `Ord`, `ToString` and other traits most types have.
    fn any_method(&mut self, t: &Ty, name: &str) -> Option<Sig> {
        let s = shared(t);
        Some(match name {
            "clone" => match t {
                // `(&T).clone()` gives a `T`, found one dereference further.
                Ty::Ref(..) | Ty::Str | Ty::Slice(_) | Ty::Dyn(..) => return None,
                _ => (vec![], t.clone()),
            },
            "to_owned" => match t {
                Ty::Str => (vec![], Ty::string()),
                Ty::Slice(e) => (vec![], vec_of(e)),
                Ty::Ref(..) | Ty::Var(_) => return None,
                _ => (vec![], t.clone()),
            },
            "to_string" => (vec![], Ty::string()),
            "into" | "try_into" => {
                let v = self.var();
                match name {
                    "into" => (vec![], v),
                    _ => (vec![], result(v, self.var())),
                }
            }
            "cmp" => (vec![s], ordering()),
            "partial_cmp" => (vec![s], Ty::option(ordering())),
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => (vec![s], Ty::Bool),
            "max" | "min" if !matches!(t, Ty::Ref(..) | Ty::Param(_)) => (vec![t.clone()], t.clone()),
            "clamp" => (vec![t.clone(), t.clone()], t.clone()),
            "borrow" | "as_ref" if !matches!(t, Ty::Std(..) | Ty::Ref(..) | Ty::User(..)) => {
                // `S: AsRef<str>`
                let by = |b: &&super::types::Bound| b.subject == *t && matches!(&*b.trait_name, "AsRef" | "Borrow");
                let to = self.bounds.iter().find(by).and_then(|b| b.args.first()).map(shared);
                (vec![], to.unwrap_or_else(|| self.var()))
            }
            _ => return None,
        })
    }

    fn int_method(&mut self, t: &Ty, i: Option<IntTy>, name: &str) -> Option<Sig> {
        let s = || t.clone();
        if let Some((kind, op)) = name.split_once('_') {
            if matches!(kind, "wrapping" | "checked" | "saturating" | "overflowing") {
                let param = match op {
                    "neg" | "abs" | "next_power_of_two" => vec![],
                    "shl" | "shr" | "pow" => vec![u32_ty()],
                    "add_signed" | "sub_signed" => vec![i.map_or(s(), |i| int(i.flip(true)))],
                    "add_unsigned" | "sub_unsigned" => vec![i.map_or(s(), |i| int(i.flip(false)))],
                    "ilog2" | "ilog10" => vec![],
                    _ => vec![s()],
                };
                let ret = if op.starts_with("ilog") { u32_ty() } else { s() };
                let ret = match kind {
                    "checked" => Ty::option(ret),
                    "overflowing" => pair(ret, Ty::Bool),
                    _ => ret,
                };
                return Some((param, ret));
            }
        }
        Some(match name {
            "abs" | "signum" | "swap_bytes" | "reverse_bits" | "isqrt" | "next_power_of_two" | "to_be" | "to_le"
            | "to_ascii_uppercase" | "to_ascii_lowercase" => (vec![], s()),
            "pow" | "rotate_left" | "rotate_right" => (vec![u32_ty()], s()),
            "rem_euclid" | "div_euclid" | "div_ceil" | "div_floor" | "next_multiple_of" | "midpoint" => (vec![s()], s()),
            "abs_diff" => (vec![s()], i.map_or(s(), |i| int(i.flip(false)))),
            "unsigned_abs" => (vec![], i.map_or(s(), |i| int(i.flip(false)))),
            "count_ones" | "count_zeros" | "leading_zeros" | "trailing_zeros" | "leading_ones" | "trailing_ones"
            | "ilog2" | "ilog10" => (vec![], u32_ty()),
            "ilog" => (vec![s()], u32_ty()),
            "to_be_bytes" | "to_le_bytes" | "to_ne_bytes" => {
                (vec![], Ty::array(int(IntTy::U8), i.map(|i| i.bits() / 8)))
            }
            _ if name.starts_with("is_") => match name {
                "is_multiple_of" => (vec![s()], Ty::Bool),
                _ => (vec![], Ty::Bool),
            },
            _ => return None,
        })
    }

    /// Parameter type for a string pattern: closures and functions get `char`.
    fn pattern_arg(&self, args: &[Expr], i: usize) -> Ty {
        match args.get(i).map(|a| &a.kind) {
            Some(ExprKind::Closure { .. }) => function(vec![Ty::Char], Ty::Bool),
            _ => Ty::Unknown,
        }
    }

    fn str_method(&mut self, name: &str, args: &[Expr], targs: &[Ty]) -> Option<Sig> {
        let pat = self.pattern_arg(args, 0);
        let string = Ty::string;
        Some(match name {
            "len" => (vec![], usize_ty()),
            "chars" => (vec![], Ty::iter(Ty::Char)),
            "bytes" => (vec![], Ty::iter(int(IntTy::U8))),
            "encode_utf16" => (vec![], Ty::iter(int(IntTy::U16))),
            "char_indices" => (vec![], Ty::iter(pair(usize_ty(), Ty::Char))),
            "lines" | "split_whitespace" | "split_ascii_whitespace" => (vec![], Ty::iter(str_ref())),
            "split" | "rsplit" | "split_terminator" | "rsplit_terminator" | "split_inclusive" | "matches"
            | "rmatches" => (vec![pat], Ty::iter(str_ref())),
            "match_indices" | "rmatch_indices" => (vec![pat], Ty::iter(pair(usize_ty(), str_ref()))),
            "splitn" | "rsplitn" => {
                let p = self.pattern_arg(args, 1);
                (vec![usize_ty(), p], Ty::iter(str_ref()))
            }
            "split_once" | "rsplit_once" => (vec![pat], Ty::option(pair(str_ref(), str_ref()))),
            "split_at" => (vec![usize_ty()], pair(str_ref(), str_ref())),
            "trim" | "trim_start" | "trim_end" | "trim_left" | "trim_right" | "as_str" => (vec![], str_ref()),
            "trim_matches" | "trim_start_matches" | "trim_end_matches" => (vec![pat], str_ref()),
            "strip_prefix" | "strip_suffix" => (vec![pat], Ty::option(str_ref())),
            "parse" => {
                let t = match targs.first() {
                    Some(t) => t.clone(),
                    None => self.var(),
                };
                let e = self.var();
                (vec![], result(t, e))
            }
            "to_string" | "to_owned" | "to_uppercase" | "to_lowercase" | "to_ascii_uppercase" | "to_ascii_lowercase"
            | "into_string" => (vec![], string()),
            "repeat" => (vec![usize_ty()], string()),
            "replace" => (vec![pat, str_ref()], string()),
            "replacen" => (vec![pat, str_ref(), usize_ty()], string()),
            "contains" | "starts_with" | "ends_with" => (vec![pat], Ty::Bool),
            "is_empty" | "is_ascii" => (vec![], Ty::Bool),
            "eq_ignore_ascii_case" => (vec![str_ref()], Ty::Bool),
            "is_char_boundary" => (vec![usize_ty()], Ty::Bool),
            "find" | "rfind" => (vec![pat], Ty::option(usize_ty())),
            "as_bytes" => (vec![], slice(&int(IntTy::U8))),
            "get" => (vec![Ty::Unknown], Ty::option(str_ref())),
            "escape_debug" | "escape_default" | "escape_unicode" => (vec![], Ty::iter(Ty::Char)),
            _ => return None,
        })
    }

    fn string_method(&mut self, name: &str) -> Option<Sig> {
        let unit = Ty::unit;
        Some(match name {
            "push" => (vec![Ty::Char], unit()),
            "push_str" => (vec![str_ref()], unit()),
            "insert" => (vec![usize_ty(), Ty::Char], unit()),
            "insert_str" => (vec![usize_ty(), str_ref()], unit()),
            "pop" => (vec![], Ty::option(Ty::Char)),
            "remove" => (vec![usize_ty()], Ty::Char),
            "truncate" | "reserve" => (vec![usize_ty()], unit()),
            "clear" | "shrink_to_fit" | "make_ascii_lowercase" | "make_ascii_uppercase" => (vec![], unit()),
            "capacity" => (vec![], usize_ty()),
            "drain" => (vec![Ty::Unknown], Ty::iter(Ty::Char)),
            "retain" => (vec![function(vec![Ty::Char], Ty::Bool)], unit()),
            "extend" => (vec![Ty::Unknown], unit()),
            "into_bytes" => (vec![], vec_of(&int(IntTy::U8))),
            "split_off" => (vec![usize_ty()], Ty::string()),
            "as_mut_str" => (vec![], Ty::reference(true, Ty::Str)),
            "into_boxed_str" => (vec![], Ty::std("Box", vec![Ty::Str])),
            "as_ref" => (vec![], str_ref()),
            _ => return None,
        })
    }

    fn array_method(&mut self, e: &Rc<Ty>, n: Len, name: &str) -> Option<Sig> {
        Some(match name {
            "map" => {
                let u = self.var();
                (
                    vec![function(vec![(**e).clone()], u.clone())],
                    Ty::Array(Rc::new(u), n),
                )
            }
            "into_iter" => (vec![], Ty::iter((**e).clone())),
            _ => return None,
        })
    }

    fn slice_method(&mut self, e: &Rc<Ty>, name: &str, args: &[Expr]) -> Option<Sig> {
        let (t, unit, n) = (&**e, Ty::unit, usize_ty);
        let by_range = args.first().is_some_and(|a| matches!(a.kind, ExprKind::Range { .. }));
        let test = || function(vec![shared(t)], Ty::Bool);
        let order = || function(vec![shared(t), shared(t)], ordering());
        Some(match name {
            "len" => (vec![], n()),
            "is_empty" | "is_sorted" => (vec![], Ty::Bool),
            "iter" => (vec![], Ty::iter(shared(t))),
            "iter_mut" => (vec![], Ty::iter(exclusive(t))),
            "into_iter" => (vec![], Ty::iter(shared(t))),
            "first" | "last" => (vec![], Ty::option(shared(t))),
            "first_mut" | "last_mut" => (vec![], Ty::option(exclusive(t))),
            "get" if by_range => (vec![Ty::Unknown], Ty::option(slice(t))),
            "get_mut" if by_range => (vec![Ty::Unknown], Ty::option(slice_mut(t))),
            "get" => (vec![n()], Ty::option(shared(t))),
            "get_mut" => (vec![n()], Ty::option(exclusive(t))),
            "get_unchecked" => (vec![n()], shared(t)),
            "contains" => (vec![shared(t)], Ty::Bool),
            "starts_with" | "ends_with" => (vec![slice(t)], Ty::Bool),
            "to_vec" | "to_owned" | "into_vec" => (vec![], vec_of(t)),
            "sort" | "sort_unstable" | "reverse" => (vec![], unit()),
            "sort_by" | "sort_unstable_by" => (vec![order()], unit()),
            "is_sorted_by" => (vec![function(vec![shared(t), shared(t)], Ty::Bool)], Ty::Bool),
            "sort_by_key" | "sort_unstable_by_key" | "sort_by_cached_key" | "is_sorted_by_key" => {
                let k = self.var();
                let r = if name.starts_with("is_") { Ty::Bool } else { unit() };
                (vec![function(vec![shared(t)], k)], r)
            }
            "swap" => (vec![n(), n()], unit()),
            "fill" => (vec![t.clone()], unit()),
            "windows" | "chunks" | "chunks_exact" | "rchunks" => (vec![n()], Ty::iter(slice(t))),
            "chunks_mut" | "chunks_exact_mut" => (vec![n()], Ty::iter(slice_mut(t))),
            "chunk_by" => (vec![function(vec![shared(t), shared(t)], Ty::Bool)], Ty::iter(slice(t))),
            "split_at" => (vec![n()], pair(slice(t), slice(t))),
            "split_at_mut" => (vec![n()], pair(slice_mut(t), slice_mut(t))),
            "split_first" | "split_last" => (vec![], Ty::option(pair(shared(t), slice(t)))),
            "split_first_mut" | "split_last_mut" => (vec![], Ty::option(pair(exclusive(t), slice_mut(t)))),
            "split" => (vec![test()], Ty::iter(slice(t))),
            "concat" => (vec![], self.joined(t)),
            "join" => (vec![Ty::Unknown], self.joined(t)),
            "binary_search" => (vec![shared(t)], result(n(), n())),
            "binary_search_by" => (vec![function(vec![shared(t)], ordering())], result(n(), n())),
            "binary_search_by_key" => {
                let k = self.var();
                (
                    vec![shared(&k), function(vec![shared(t)], k.clone())],
                    result(n(), n()),
                )
            }
            "partition_point" => (vec![test()], n()),
            "rotate_left" | "rotate_right" => (vec![n()], unit()),
            "copy_from_slice" | "clone_from_slice" => (vec![slice(t)], unit()),
            "copy_within" => (vec![Ty::Unknown, n()], unit()),
            "swap_with_slice" => (vec![slice_mut(t)], unit()),
            "repeat" => (vec![n()], vec_of(t)),
            "as_slice" | "as_ref" => (vec![], slice(t)),
            "as_mut_slice" | "as_mut" => (vec![], slice_mut(t)),
            "select_nth_unstable" => (vec![n()], Ty::Unknown),
            _ => return None,
        })
    }

    /// Result of `concat` and `join`: text stays text, sequences flatten.
    fn joined(&self, t: &Ty) -> Ty {
        let t = self.peel(t);
        if t.is_stringy() {
            return Ty::string();
        }
        match super::infer::seq_elem(&t) {
            Some(e) => vec_of(&e),
            None => Ty::Unknown,
        }
    }

    fn iter_method(&mut self, item: &Ty, name: &str, targs: &[Ty]) -> Option<Sig> {
        let i = || item.clone();
        let same = || Ty::iter(item.clone());
        let test = || function(vec![shared(item)], Ty::Bool);
        let n = usize_ty;
        Some(match name {
            "next" | "next_back" | "last" => (vec![], Ty::option(i())),
            "iter" | "into_iter" | "rev" | "fuse" | "cycle" => (vec![], same()),
            "peekable" => (vec![], same()),
            "by_ref" => (vec![], Ty::reference(true, same())),
            "peek" => (vec![], Ty::option(shared(item))),
            "peek_mut" => (vec![], Ty::option(exclusive(item))),
            "next_if" => (vec![test()], Ty::option(i())),
            "next_if_eq" => (vec![shared(item)], Ty::option(i())),
            "map" => {
                let b = self.var();
                (vec![function(vec![i()], b.clone())], Ty::iter(b))
            }
            "filter" | "skip_while" | "take_while" => (vec![test()], same()),
            "inspect" => (vec![function(vec![shared(item)], Ty::unit())], same()),
            "filter_map" | "map_while" => {
                let b = self.var();
                (vec![function(vec![i()], Ty::option(b.clone()))], Ty::iter(b))
            }
            "flat_map" => {
                let u = self.var();
                let b = self.later_items(u.clone());
                (vec![function(vec![i()], u)], Ty::iter(b))
            }
            "flatten" => {
                let b = self.later_items(i());
                (vec![], Ty::iter(b))
            }
            "enumerate" => (vec![], Ty::iter(pair(n(), i()))),
            "zip" => {
                let u = self.var();
                let b = self.later_items(u.clone());
                (vec![u], Ty::iter(pair(i(), b)))
            }
            "chain" => {
                let u = self.var();
                let b = self.later_items(u.clone());
                self.unify(&b, item);
                (vec![u], same())
            }
            "skip" | "take" | "step_by" => (vec![n()], same()),
            "cloned" | "copied" => (vec![], Ty::iter(self.deref_once(&self.get(item)).unwrap_or_else(i))),
            "scan" => {
                let (s, b) = (self.var(), self.var());
                (
                    vec![s.clone(), function(vec![exclusive(&s), i()], Ty::option(b.clone()))],
                    Ty::iter(b),
                )
            }
            "collect" => match targs.first() {
                Some(t) => {
                    let v = self.later_collect(i());
                    self.unify(&v, t);
                    (vec![], t.clone())
                }
                None => (vec![], self.later_collect(i())),
            },
            "sum" | "product" => {
                let v = self.later_sum(i());
                if let Some(t) = targs.first() {
                    self.unify(&v, t);
                }
                (vec![], v)
            }
            "count" => (vec![], n()),
            "len" => (vec![], n()),
            "nth" | "nth_back" => (vec![n()], Ty::option(i())),
            "fold" | "rfold" => {
                let b = self.var();
                (vec![b.clone(), function(vec![b.clone(), i()], b.clone())], b)
            }
            "try_fold" => {
                let (b, r) = (self.var(), self.var());
                (vec![b.clone(), function(vec![b, i()], r.clone())], r)
            }
            "reduce" => (vec![function(vec![i(), i()], i())], Ty::option(i())),
            "all" | "any" => (vec![function(vec![i()], Ty::Bool)], Ty::Bool),
            "find" | "rfind" => (vec![test()], Ty::option(i())),
            "find_map" => {
                let b = self.var();
                (vec![function(vec![i()], Ty::option(b.clone()))], Ty::option(b))
            }
            "position" | "rposition" => (vec![function(vec![i()], Ty::Bool)], Ty::option(n())),
            "max" | "min" => (vec![], Ty::option(i())),
            "max_by_key" | "min_by_key" => {
                let k = self.var();
                (vec![function(vec![shared(item)], k)], Ty::option(i()))
            }
            "max_by" | "min_by" => (
                vec![function(vec![shared(item), shared(item)], ordering())],
                Ty::option(i()),
            ),
            "for_each" => (vec![function(vec![i()], Ty::unit())], Ty::unit()),
            "try_for_each" => {
                let r = self.var();
                (vec![function(vec![i()], r.clone())], r)
            }
            "partition" => {
                let c = self.later_collect(i());
                if let Some(t) = targs.first() {
                    self.unify(&c, t);
                }
                (vec![test()], pair(c.clone(), c))
            }
            "unzip" => {
                let (a, b) = (self.var(), self.var());
                self.unify(item, &pair(a.clone(), b.clone()));
                let (c, d) = (self.later_collect(a), self.later_collect(b));
                // `unzip::<A, B, FromA, FromB>()`
                if let [_, _, x, y] = targs {
                    self.unify(&c, x);
                    self.unify(&d, y);
                }
                (vec![], pair(c, d))
            }
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => (vec![Ty::Unknown], Ty::Bool),
            "cmp" => (vec![Ty::Unknown], ordering()),
            "partial_cmp" => (vec![Ty::Unknown], Ty::option(ordering())),
            "is_sorted" => (vec![], Ty::Bool),
            "size_hint" => (vec![], pair(n(), Ty::option(n()))),
            "to_string" => (vec![], Ty::string()),
            "as_str" => (vec![], str_ref()),
            "clone" => (vec![], same()),
            _ => return None,
        })
    }

    #[allow(clippy::too_many_lines)]
    fn std_type_method(
        &mut self,
        t: &Ty,
        type_name: &str,
        a: &[Ty],
        name: &str,
        args: &[Expr],
        targs: &[Ty],
    ) -> Option<Sig> {
        let unit = Ty::unit;
        let n = usize_ty;
        let t0 = a.first().cloned().unwrap_or(Ty::Unknown);
        let t1 = a.get(1).cloned().unwrap_or(Ty::Unknown);
        Some(match (type_name, name) {
            ("String", _) => return self.string_method(name),
            ("Vec", _) => match name {
                "push" => (vec![t0], unit()),
                "pop" => (vec![], Ty::option(t0)),
                "insert" => (vec![n(), t0], unit()),
                "remove" | "swap_remove" => (vec![n()], t0),
                "truncate" | "reserve" | "reserve_exact" | "shrink_to" => (vec![n()], unit()),
                "clear" | "shrink_to_fit" | "dedup" => (vec![], unit()),
                "extend" => (vec![self.extended_by(t)], unit()),
                "extend_from_slice" => (vec![slice(&t0)], unit()),
                "extend_from_within" => (vec![Ty::Unknown], unit()),
                "append" => (vec![exclusive(t)], unit()),
                "drain" => (vec![Ty::Unknown], Ty::iter(t0)),
                "splice" => (vec![Ty::Unknown, Ty::Unknown], Ty::iter(t0)),
                "retain" => (vec![function(vec![shared(&t0)], Ty::Bool)], unit()),
                "retain_mut" => (vec![function(vec![exclusive(&t0)], Ty::Bool)], unit()),
                "dedup_by_key" => (vec![function(vec![exclusive(&t0)], self.var())], unit()),
                "dedup_by" => (
                    vec![function(vec![exclusive(&t0), exclusive(&t0)], Ty::Bool)],
                    unit(),
                ),
                "into_iter" => (vec![], Ty::iter(t0)),
                "resize" => (vec![n(), t0], unit()),
                "resize_with" => (vec![n(), function(vec![], t0)], unit()),
                "split_off" => (vec![n()], t.clone()),
                "capacity" => (vec![], n()),
                "into_boxed_slice" => (vec![], Ty::std("Box", vec![Ty::Slice(Rc::new(t0))])),
                "leak" => (vec![], slice_mut(&t0)),
                _ => return None,
            },
            ("VecDeque" | "LinkedList", _) => match name {
                "push_back" | "push_front" => (vec![t0], unit()),
                "pop_back" | "pop_front" => (vec![], Ty::option(t0)),
                "front" | "back" => (vec![], Ty::option(shared(&t0))),
                "front_mut" | "back_mut" => (vec![], Ty::option(exclusive(&t0))),
                "get" => (vec![n()], Ty::option(shared(&t0))),
                "get_mut" => (vec![n()], Ty::option(exclusive(&t0))),
                "len" | "capacity" => (vec![], n()),
                "is_empty" => (vec![], Ty::Bool),
                "iter" => (vec![], Ty::iter(shared(&t0))),
                "iter_mut" => (vec![], Ty::iter(exclusive(&t0))),
                "into_iter" => (vec![], Ty::iter(t0)),
                "drain" => (vec![Ty::Unknown], Ty::iter(t0)),
                "contains" => (vec![shared(&t0)], Ty::Bool),
                "clear" => (vec![], unit()),
                "truncate" | "reserve" | "rotate_left" | "rotate_right" => (vec![n()], unit()),
                "swap" => (vec![n(), n()], unit()),
                "insert" => (vec![n(), t0], unit()),
                "remove" | "swap_remove_back" | "swap_remove_front" => (vec![n()], Ty::option(t0)),
                "extend" => (vec![self.extended_by(t)], unit()),
                "append" => (vec![exclusive(t)], unit()),
                "retain" => (vec![function(vec![shared(&t0)], Ty::Bool)], unit()),
                "make_contiguous" => (vec![], slice_mut(&t0)),
                "resize" => (vec![n(), t0], unit()),
                _ => return None,
            },
            ("HashMap" | "BTreeMap", _) => {
                let (k, v) = (t0, t1);
                let kv = |m: bool| pair(shared(&k), Ty::reference(m, v.clone()));
                match name {
                    "insert" => (vec![k, v.clone()], Ty::option(v)),
                    "get" => (vec![Ty::Unknown], Ty::option(shared(&v))),
                    "get_mut" => (vec![Ty::Unknown], Ty::option(exclusive(&v))),
                    "contains_key" => (vec![Ty::Unknown], Ty::Bool),
                    "remove" => (vec![Ty::Unknown], Ty::option(v)),
                    "remove_entry" => (vec![Ty::Unknown], Ty::option(pair(k, v))),
                    "entry" => (vec![k.clone()], Ty::std("Entry", vec![k, v])),
                    "keys" => (vec![], Ty::iter(shared(&k))),
                    "values" => (vec![], Ty::iter(shared(&v))),
                    "values_mut" => (vec![], Ty::iter(exclusive(&v))),
                    "into_keys" => (vec![], Ty::iter(k)),
                    "into_values" => (vec![], Ty::iter(v)),
                    "iter" => (vec![], Ty::iter(kv(false))),
                    "iter_mut" => (vec![], Ty::iter(kv(true))),
                    "range" => (vec![Ty::Unknown], Ty::iter(kv(false))),
                    "range_mut" => (vec![Ty::Unknown], Ty::iter(kv(true))),
                    "into_iter" | "drain" => (vec![], Ty::iter(pair(k, v))),
                    "len" | "capacity" => (vec![], n()),
                    "is_empty" => (vec![], Ty::Bool),
                    "clear" => (vec![], unit()),
                    "reserve" => (vec![n()], unit()),
                    "extend" => (vec![self.extended_by(t)], unit()),
                    "retain" => (vec![function(vec![shared(&k), exclusive(&v)], Ty::Bool)], unit()),
                    "get_key_value" => (vec![Ty::Unknown], Ty::option(kv(false))),
                    "first_key_value" | "last_key_value" => (vec![], Ty::option(kv(false))),
                    "pop_first" | "pop_last" => (vec![], Ty::option(pair(k, v))),
                    "first_entry" | "last_entry" => (vec![], Ty::option(Ty::std("OccupiedEntry", vec![k, v]))),
                    "split_off" => (vec![Ty::Unknown], t.clone()),
                    "append" => (vec![exclusive(t)], unit()),
                    _ => return None,
                }
            }
            ("Entry", _) => match name {
                "or_insert" => (vec![t1.clone()], exclusive(&t1)),
                "or_insert_with" => (vec![function(vec![], t1.clone())], exclusive(&t1)),
                "or_insert_with_key" => (vec![function(vec![shared(&t0)], t1.clone())], exclusive(&t1)),
                "or_default" => (vec![], exclusive(&t1)),
                "and_modify" => (vec![function(vec![exclusive(&t1)], unit())], t.clone()),
                "key" => (vec![], shared(&t0)),
                _ => return None,
            },
            ("OccupiedEntry" | "VacantEntry", _) => match name {
                "key" => (vec![], shared(&t0)),
                "get" => (vec![], shared(&t1)),
                "get_mut" | "into_mut" => (vec![], exclusive(&t1)),
                "insert" if type_name == "VacantEntry" => (vec![t1.clone()], exclusive(&t1)),
                "insert" => (vec![t1.clone()], t1),
                "remove" => (vec![], t1),
                "remove_entry" => (vec![], pair(t0, t1)),
                "into_key" => (vec![], t0),
                _ => return None,
            },
            ("HashSet" | "BTreeSet", _) => match name {
                "insert" => (vec![t0], Ty::Bool),
                "contains" | "remove" => (vec![Ty::Unknown], Ty::Bool),
                "iter" => (vec![], Ty::iter(shared(&t0))),
                "into_iter" | "drain" => (vec![], Ty::iter(t0)),
                "union" | "intersection" | "difference" | "symmetric_difference" => {
                    (vec![shared(t)], Ty::iter(shared(&t0)))
                }
                "is_subset" | "is_superset" | "is_disjoint" => (vec![shared(t)], Ty::Bool),
                "len" => (vec![], n()),
                "is_empty" => (vec![], Ty::Bool),
                "clear" => (vec![], unit()),
                "get" => (vec![Ty::Unknown], Ty::option(shared(&t0))),
                "take" => (vec![Ty::Unknown], Ty::option(t0)),
                "replace" => (vec![t0.clone()], Ty::option(t0)),
                "first" | "last" => (vec![], Ty::option(shared(&t0))),
                "pop_first" | "pop_last" => (vec![], Ty::option(t0)),
                "range" => (vec![Ty::Unknown], Ty::iter(shared(&t0))),
                "retain" => (vec![function(vec![shared(&t0)], Ty::Bool)], unit()),
                "extend" => (vec![self.extended_by(t)], unit()),
                "append" => (vec![exclusive(t)], unit()),
                _ => return None,
            },
            ("BinaryHeap", _) => match name {
                "push" => (vec![t0], unit()),
                "pop" => (vec![], Ty::option(t0)),
                "peek" => (vec![], Ty::option(shared(&t0))),
                "peek_mut" => (vec![], Ty::option(Ty::std("PeekMut", vec![t0]))),
                "len" => (vec![], n()),
                "is_empty" => (vec![], Ty::Bool),
                "into_sorted_vec" | "into_vec" => (vec![], vec_of(&t0)),
                "iter" => (vec![], Ty::iter(shared(&t0))),
                "into_iter" | "drain" => (vec![], Ty::iter(t0)),
                "clear" => (vec![], unit()),
                "extend" => (vec![self.extended_by(t)], unit()),
                _ => return None,
            },
            ("Option", _) => return self.option_method(t, &t0, name),
            ("Result", _) => return self.result_method(&t0, &t1, name),
            ("Ordering", _) => match name {
                "reverse" => (vec![], ordering()),
                "then" => (vec![ordering()], ordering()),
                "then_with" => (vec![function(vec![], ordering())], ordering()),
                _ if name.starts_with("is_") => (vec![], Ty::Bool),
                _ => return None,
            },
            ("Range" | "RangeInclusive" | "RangeFrom" | "RangeTo", _) => match name {
                "contains" => (vec![shared(&t0)], Ty::Bool),
                "is_empty" => (vec![], Ty::Bool),
                "start" | "end" => (vec![], shared(&t0)),
                "clone" => (vec![], t.clone()),
                _ => return self.iter_method(&t0, name, targs),
            },
            ("Box" | "Rc" | "Arc", "as_ref") => (vec![], shared(&t0)),
            ("Box", "as_mut") => (vec![], exclusive(&t0)),
            ("Weak", "upgrade") => (vec![], Ty::option(Ty::std("Rc", vec![t0]))),
            ("Weak", "clone") => (vec![], t.clone()),
            ("RefCell", _) => match name {
                "borrow" => (vec![], Ty::std("Ref", vec![t0])),
                "borrow_mut" => (vec![], Ty::std("RefMut", vec![t0])),
                "get_mut" => (vec![], exclusive(&t0)),
                "try_borrow" => (vec![], result(Ty::std("Ref", vec![t0]), error("BorrowError"))),
                "try_borrow_mut" => (vec![], result(Ty::std("RefMut", vec![t0]), error("BorrowMutError"))),
                "into_inner" | "take" => (vec![], t0),
                "replace" => (vec![t0.clone()], t0),
                "swap" => (vec![shared(t)], unit()),
                _ => return None,
            },
            ("Cell", _) => match name {
                "get" | "take" | "into_inner" => (vec![], t0),
                "set" => (vec![t0], unit()),
                "replace" => (vec![t0.clone()], t0),
                "get_mut" => (vec![], exclusive(&t0)),
                "update" => (vec![function(vec![t0.clone()], t0)], unit()),
                _ => return None,
            },
            ("Mutex" | "RwLock", _) => {
                let e = error("PoisonError");
                let guard = |n: &str| Ty::std(n, vec![t0.clone()]);
                match name {
                    "lock" | "try_lock" => (vec![], result(guard("MutexGuard"), e)),
                    "write" | "try_write" => (vec![], result(guard("RwLockWriteGuard"), e)),
                    "read" | "try_read" => (vec![], result(guard("RwLockReadGuard"), e)),
                    "get_mut" => (vec![], result(exclusive(&t0), e)),
                    "into_inner" => (vec![], result(t0, e)),
                    _ => return None,
                }
            }
            ("OnceCell" | "OnceLock", _) => match name {
                "get" => (vec![], Ty::option(shared(&t0))),
                "set" => (vec![t0.clone()], result(unit(), t0)),
                "get_or_init" => (vec![function(vec![], t0.clone())], shared(&t0)),
                "into_inner" => (vec![], Ty::option(t0)),
                _ => return None,
            },
            ("Duration", _) => match name {
                "as_secs" => (vec![], int(IntTy::U64)),
                "as_millis" | "as_micros" | "as_nanos" => (vec![], int(IntTy::U128)),
                "subsec_nanos" | "subsec_micros" | "subsec_millis" => (vec![], u32_ty()),
                "as_secs_f64" => (vec![], Ty::F64),
                "as_secs_f32" => (vec![], Ty::F32),
                _ => return None,
            },
            ("Instant", "elapsed") => (vec![], Ty::std("Duration", vec![])),
            ("Instant", "duration_since") => (vec![Ty::Unknown], Ty::std("Duration", vec![])),
            ("TcpListener", "accept") => {
                let peer = pair(Ty::std("TcpStream", vec![]), Ty::Unknown);
                (vec![], result(peer, error("io::Error")))
            }
            ("TcpListener", "incoming") => (vec![], Ty::iter(result(Ty::std("TcpStream", vec![]), error("io::Error")))),
            ("TcpStream", "try_clone") => (vec![], result(t.clone(), error("io::Error"))),
            ("BufReader", "into_inner") => (vec![], t0),
            ("BufReader", "get_ref") => (vec![], shared(&t0)),
            ("BufReader", "get_mut") => (vec![], exclusive(&t0)),
            ("Stdin" | "StdinLock" | "BufReader" | "Cursor", "lines") => {
                (vec![], Ty::iter(result(Ty::string(), error("io::Error"))))
            }
            ("Stdin", "lock") => (vec![], Ty::std("StdinLock", vec![])),
            ("JoinHandle", "join") => (vec![], result(t0, Ty::Unknown)),
            ("Sender" | "SyncSender", "send") => (vec![t0], result(unit(), Ty::Unknown)),
            // `serde_json::Value`
            ("Value", _) => {
                let v = Ty::std("Value", vec![]);
                let of = match name {
                    "as_f64" => Ty::F64,
                    "as_i64" => int(IntTy::I64),
                    "as_u64" => int(IntTy::U64),
                    "as_bool" => Ty::Bool,
                    "as_str" => str_ref(),
                    "as_array" => shared(&vec_of(&v)),
                    "as_object" => shared(&Ty::std("BTreeMap", vec![Ty::string(), v])),
                    "get" => shared(&v),
                    "to_string" => return Some((vec![], Ty::string())),
                    _ if name.starts_with("is_") => return Some((vec![], Ty::Bool)),
                    _ => return None,
                };
                (args.iter().map(|_| Ty::Unknown).collect(), Ty::option(of))
            }
            ("Receiver", _) => match name {
                "recv" | "try_recv" => (vec![], result(t0, Ty::Unknown)),
                "recv_timeout" => (vec![Ty::Unknown], result(t0, Ty::Unknown)),
                "iter" | "try_iter" | "into_iter" => (vec![], Ty::iter(t0)),
                _ => return None,
            },
            (at, _) if at.starts_with("Atomic") => {
                let v = match at {
                    "AtomicBool" => Ty::Bool,
                    _ => match IntTy::parse(&at[6..].to_ascii_lowercase()) {
                        Some(i) => int(i),
                        None => return None,
                    },
                };
                match name {
                    "load" => (vec![Ty::Unknown], v),
                    "store" => (vec![v, Ty::Unknown], unit()),
                    "into_inner" => (vec![], v),
                    _ if name.starts_with("fetch_") && name != "fetch_update" => (vec![v.clone(), Ty::Unknown], v),
                    "swap" => (vec![v.clone(), Ty::Unknown], v),
                    "compare_exchange" | "compare_exchange_weak" => (
                        vec![v.clone(), v.clone(), Ty::Unknown, Ty::Unknown],
                        result(v.clone(), v),
                    ),
                    _ => return None,
                }
            }
            _ => {
                let _ = args;
                return None;
            }
        })
    }

    fn option_method(&mut self, t: &Ty, t0: &Ty, name: &str) -> Option<Sig> {
        let v = || t0.clone();
        let opt = || Ty::option(t0.clone());
        let unit = Ty::unit;
        Some(match name {
            "unwrap" | "unwrap_or_default" | "unwrap_unchecked" => (vec![], v()),
            "expect" => (vec![str_ref()], v()),
            "unwrap_or" => (vec![v()], v()),
            "unwrap_or_else" => (vec![function(vec![], v())], v()),
            "map" => {
                let u = self.var();
                (vec![function(vec![v()], u.clone())], Ty::option(u))
            }
            "and_then" => {
                let u = Ty::option(self.var());
                (vec![function(vec![v()], u.clone())], u)
            }
            "and" => {
                let u = Ty::option(self.var());
                (vec![u.clone()], u)
            }
            "or" | "xor" => (vec![opt()], opt()),
            "or_else" => (vec![function(vec![], opt())], opt()),
            "filter" => (vec![function(vec![shared(t0)], Ty::Bool)], opt()),
            "inspect" => (vec![function(vec![shared(t0)], unit())], opt()),
            "is_some" | "is_none" => (vec![], Ty::Bool),
            "is_some_and" | "is_none_or" => (vec![function(vec![v()], Ty::Bool)], Ty::Bool),
            "as_ref" => (vec![], Ty::option(shared(t0))),
            "as_mut" => (vec![], Ty::option(exclusive(t0))),
            "as_deref" | "as_deref_mut" => {
                let inner = self.deref_once(&self.get(t0)).unwrap_or(Ty::Unknown);
                (
                    vec![],
                    Ty::option(Ty::reference(name == "as_deref_mut", inner)),
                )
            }
            "take" => (vec![], opt()),
            "replace" => (vec![v()], opt()),
            "insert" | "get_or_insert" => (vec![v()], exclusive(t0)),
            "get_or_insert_with" => (vec![function(vec![], v())], exclusive(t0)),
            "context" => (vec![Ty::Unknown], result(v(), Ty::Unknown)),
            "with_context" => (vec![function(vec![], Ty::Unknown)], result(v(), Ty::Unknown)),
            "ok_or" => {
                let e = self.var();
                (vec![e.clone()], result(v(), e))
            }
            "ok_or_else" => {
                let e = self.var();
                (vec![function(vec![], e.clone())], result(v(), e))
            }
            "map_or" => {
                let u = self.var();
                (vec![u.clone(), function(vec![v()], u.clone())], u)
            }
            "map_or_else" => {
                let u = self.var();
                (vec![function(vec![], u.clone()), function(vec![v()], u.clone())], u)
            }
            "cloned" | "copied" => (vec![], Ty::option(self.deref_once(&self.get(t0)).unwrap_or_else(v))),
            "iter" => (vec![], Ty::iter(shared(t0))),
            "iter_mut" => (vec![], Ty::iter(exclusive(t0))),
            "into_iter" => (vec![], Ty::iter(v())),
            "zip" => {
                let u = self.var();
                (vec![Ty::option(u.clone())], Ty::option(pair(v(), u)))
            }
            "flatten" => (vec![], v()),
            "transpose" => match self.get(t0) {
                Ty::Std(n, a) if &*n == "Result" => (vec![], result(Ty::option(a[0].clone()), a[1].clone())),
                _ => (vec![], Ty::Unknown),
            },
            "unzip" => match self.get(t0) {
                Ty::Tuple(a) if a.len() == 2 => {
                    (vec![], pair(Ty::option(a[0].clone()), Ty::option(a[1].clone())))
                }
                _ => (vec![], Ty::Unknown),
            },
            _ => {
                let _ = t;
                return None;
            }
        })
    }

    fn result_method(&mut self, t0: &Ty, t1: &Ty, name: &str) -> Option<Sig> {
        let v = || t0.clone();
        let e = || t1.clone();
        let same = || result(t0.clone(), t1.clone());
        let unit = Ty::unit;
        Some(match name {
            "unwrap" | "unwrap_or_default" => (vec![], v()),
            "expect" => (vec![str_ref()], v()),
            "unwrap_or" => (vec![v()], v()),
            "unwrap_or_else" => (vec![function(vec![e()], v())], v()),
            "unwrap_err" => (vec![], e()),
            "expect_err" => (vec![str_ref()], e()),
            "map" => {
                let u = self.var();
                (vec![function(vec![v()], u.clone())], result(u, e()))
            }
            "context" => (vec![Ty::Unknown], result(v(), Ty::Unknown)),
            "with_context" => (vec![function(vec![], Ty::Unknown)], result(v(), Ty::Unknown)),
            "map_err" => {
                let f = self.var();
                (vec![function(vec![e()], f.clone())], result(v(), f))
            }
            "and_then" => {
                let u = result(self.var(), e());
                (vec![function(vec![v()], u.clone())], u)
            }
            "or_else" => {
                let u = result(v(), self.var());
                (vec![function(vec![e()], u.clone())], u)
            }
            "or" => (vec![same()], same()),
            "and" => {
                let u = result(self.var(), e());
                (vec![u.clone()], u)
            }
            "ok" => (vec![], Ty::option(v())),
            "err" => (vec![], Ty::option(e())),
            "is_ok" | "is_err" => (vec![], Ty::Bool),
            "is_ok_and" => (vec![function(vec![v()], Ty::Bool)], Ty::Bool),
            "is_err_and" => (vec![function(vec![e()], Ty::Bool)], Ty::Bool),
            "as_ref" => (vec![], result(shared(t0), shared(t1))),
            "as_mut" => (vec![], result(exclusive(t0), exclusive(t1))),
            "map_or" => {
                let u = self.var();
                (vec![u.clone(), function(vec![v()], u.clone())], u)
            }
            "map_or_else" => {
                let u = self.var();
                (vec![function(vec![e()], u.clone()), function(vec![v()], u.clone())], u)
            }
            "inspect" => (vec![function(vec![shared(t0)], unit())], same()),
            "inspect_err" => (vec![function(vec![shared(t1)], unit())], same()),
            "copied" | "cloned" => (
                vec![],
                result(self.deref_once(&self.get(t0)).unwrap_or_else(v), e()),
            ),
            "iter" => (vec![], Ty::iter(shared(t0))),
            "into_iter" => (vec![], Ty::iter(v())),
            "transpose" => match self.get(t0) {
                Ty::Std(n, a) if &*n == "Option" => (vec![], Ty::option(result(a[0].clone(), e()))),
                _ => (vec![], Ty::Unknown),
            },
            _ => return None,
        })
    }

    /// Value of `Type::name` for a standard type: a constant or a function.
    pub(super) fn std_assoc(&mut self, t: &Ty, name: &str, targs: &[Ty]) -> Option<Ty> {
        let f = |p: Vec<Ty>, r: Ty| Some(function(p, r));
        let me = || t.clone();
        if let Some(t) = self.serde_assoc(t, name) {
            return Some(t);
        }
        match (t, name) {
            (_, "default") => return f(vec![], me()),
            (Ty::Int(_), "MAX" | "MIN") | (Ty::F32 | Ty::F64, _) if name.chars().all(|c| !c.is_lowercase()) => {
                return Some(match name {
                    "BITS" | "DIGITS" | "MANTISSA_DIGITS" | "RADIX" => u32_ty(),
                    _ => me(),
                });
            }
            (Ty::Int(_), "BITS") => return Some(u32_ty()),
            (Ty::Char, "MAX") => return Some(Ty::Char),
            (_, "from") => {
                let p = match t {
                    Ty::Std(n, _) if matches!(&**n, "Rc" | "Arc" | "Box" | "Cell" | "RefCell" | "Mutex" | "Option") => {
                        t.arg(0)
                    }
                    Ty::Std(n, a) if matches!(&**n, "Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "BinaryHeap") => {
                        Ty::array(a[0].clone(), None)
                    }
                    Ty::Std(n, a) if matches!(&**n, "HashMap" | "BTreeMap") => {
                        Ty::array(pair(a[0].clone(), a[1].clone()), None)
                    }
                    _ => Ty::Unknown,
                };
                return f(vec![p], me());
            }
            (_, "try_from") => return f(vec![Ty::Unknown], result(me(), error("TryFromIntError"))),
            (_, "from_str") => return f(vec![str_ref()], result(me(), Ty::Unknown)),
            (_, "from_iter") => {
                let u = self.var();
                let i = self.later_items(u.clone());
                let c = self.later_collect(i);
                self.unify(&c, t);
                return f(vec![u], me());
            }
            _ => {}
        }
        match t {
            Ty::Int(i) => match name {
                "from_str_radix" => f(vec![str_ref(), u32_ty()], result(me(), error("ParseIntError"))),
                "from_be_bytes" | "from_le_bytes" | "from_ne_bytes" => {
                    f(vec![Ty::array(int(IntTy::U8), Some(i.bits() / 8))], me())
                }
                _ => None,
            },
            Ty::F32 => match name {
                "from_bits" => f(vec![u32_ty()], me()),
                _ => None,
            },
            Ty::F64 => match name {
                "from_bits" => f(vec![int(IntTy::U64)], me()),
                _ => None,
            },
            Ty::Char => match name {
                "from_u32" => f(vec![u32_ty()], Ty::option(Ty::Char)),
                "from_digit" => f(vec![u32_ty(), u32_ty()], Ty::option(Ty::Char)),
                _ => None,
            },
            Ty::Std(n, a) => {
                let t0 = a.first().cloned().unwrap_or(Ty::Unknown);
                match (&**n, name) {
                    ("Vec" | "VecDeque" | "HashMap" | "BTreeMap" | "HashSet" | "BTreeSet" | "BinaryHeap" | "String"
                    | "LinkedList", "new") => f(vec![], me()),
                    (_, "with_capacity") => f(vec![usize_ty()], me()),
                    ("Box" | "Rc" | "Arc" | "Cell" | "RefCell" | "Mutex" | "RwLock", "new") => f(vec![t0], me()),
                    ("Cow", "Borrowed") => f(vec![shared(&t0)], me()),
                    ("Cow", "Owned") => f(vec![Ty::Unknown], me()),
                    ("LazyLock" | "LazyCell", "new") => f(vec![function(vec![], t0)], me()),
                    ("OnceCell" | "OnceLock" | "Weak", "new") => f(vec![], me()),
                    ("Rc" | "Arc" | "Weak", "clone") => f(vec![shared(t)], me()),
                    ("Rc" | "Arc" | "Weak", "strong_count" | "weak_count") => f(vec![shared(t)], usize_ty()),
                    ("Rc" | "Arc", "ptr_eq") => f(vec![shared(t), shared(t)], Ty::Bool),
                    ("Rc" | "Arc", "downgrade") => f(vec![shared(t)], Ty::std("Weak", vec![t0])),
                    ("Rc" | "Arc", "try_unwrap") => f(vec![me()], result(t0, me())),
                    ("Rc" | "Arc", "into_inner") => f(vec![me()], Ty::option(t0)),
                    ("Rc" | "Arc", "get_mut") => f(vec![exclusive(t)], Ty::option(exclusive(&t0))),
                    ("Rc" | "Arc", "make_mut") => f(vec![exclusive(t)], exclusive(&t0)),
                    ("String", "from_utf8") => f(
                        vec![vec_of(&int(IntTy::U8))],
                        result(Ty::string(), error("FromUtf8Error")),
                    ),
                    ("String", "from_utf8_lossy") => f(vec![slice(&int(IntTy::U8))], Ty::string()),
                    ("Instant" | "SystemTime", "now") => f(vec![], me()),
                    ("TcpListener", "bind") | ("TcpStream", "connect") => {
                        f(vec![Ty::Unknown], result(me(), error("io::Error")))
                    }
                    ("BufReader", "new") => {
                        let v = self.var();
                        f(vec![v.clone()], Ty::std("BufReader", vec![v]))
                    }
                    ("Duration", _) if name.starts_with("from_") => {
                        let p = match name {
                            "from_secs_f64" => Ty::F64,
                            "from_secs_f32" => Ty::F32,
                            _ => int(IntTy::U64),
                        };
                        f(vec![p], me())
                    }
                    ("Duration", "new") => f(vec![int(IntTy::U64), u32_ty()], me()),
                    (at, "new") if at.starts_with("Atomic") => {
                        let v = IntTy::parse(&at[6..].to_ascii_lowercase()).map_or(Ty::Unknown, Ty::Int);
                        f(vec![v], me())
                    }
                    _ => {
                        let _ = targs;
                        None
                    }
                }
            }
            _ => None,
        }
    }

    /// Argument of `extend`, whose items have the element type.
    fn extended_by(&mut self, t: &Ty) -> Ty {
        let u = self.var();
        let item = self.later_items(u.clone());
        let c = self.later_collect(item);
        self.unify(&c, t);
        u
    }

    /// Free functions of `std`, by the last two segments of the path.
    pub(super) fn module_fn(&mut self, raw: &[String]) -> Option<Ty> {
        let [.., module, name] = raw else { return None };
        let (p, r) = match (module.as_str(), name.as_str()) {
            ("mem", "swap") => {
                let v = self.var();
                (vec![exclusive(&v), exclusive(&v)], Ty::unit())
            }
            ("mem", "replace") => {
                let v = self.var();
                (vec![exclusive(&v), v.clone()], v)
            }
            ("mem", "take") => {
                let v = self.var();
                (vec![exclusive(&v)], v)
            }
            ("serde_json", "to_string" | "to_string_pretty") => (vec![shared(&self.var())], result(Ty::string(), error("serde_json::Error"))),
            ("serde_json", "from_str" | "from_slice" | "from_reader" | "from_value") => {
                (vec![Ty::Unknown], result(self.var(), error("serde_json::Error")))
            }
            ("io", "stdin") => (vec![], Ty::std("Stdin", vec![])),
            ("mem", "size_of" | "size_of_val" | "align_of") => (vec![], usize_ty()),
            ("mem", "drop" | "forget") => (vec![self.var()], Ty::unit()),
            ("cmp", "max" | "min") => {
                let v = self.var();
                (vec![v.clone(), v.clone()], v)
            }
            ("iter", "repeat") => {
                let v = self.var();
                (vec![v.clone()], Ty::iter(v))
            }
            ("iter", "once") => {
                let v = self.var();
                (vec![v.clone()], Ty::iter(v))
            }
            ("iter", "empty") => (vec![], Ty::iter(self.var())),
            ("iter", "repeat_with") => {
                let v = self.var();
                (vec![function(vec![], v.clone())], Ty::iter(v))
            }
            ("iter", "once_with") => {
                let v = self.var();
                (vec![function(vec![], v.clone())], Ty::iter(v))
            }
            ("iter", "repeat_n") => {
                let v = self.var();
                (vec![v.clone(), usize_ty()], Ty::iter(v))
            }
            ("panic", "catch_unwind") => {
                let v = self.var();
                (vec![function(vec![], v.clone())], result(v, Ty::std("Box", vec![Ty::Unknown])))
            }
            ("panic", "AssertUnwindSafe") | ("hint", "black_box") | ("convert", "identity") => {
                let v = self.var();
                (vec![v.clone()], v)
            }
            ("fmt", "format") => (vec![Ty::Unknown], Ty::string()),
            ("char", "from_u32") => (vec![u32_ty()], Ty::option(Ty::Char)),
            ("char", "from_digit") => (vec![u32_ty(), u32_ty()], Ty::option(Ty::Char)),
            ("ptr" | "Rc" | "Arc", "eq" | "ptr_eq") => (vec![Ty::Unknown, Ty::Unknown], Ty::Bool),
            ("iter", "from_fn") => {
                let v = self.var();
                (vec![function(vec![], Ty::option(v.clone()))], Ty::iter(v))
            }
            ("iter", "successors") => {
                let v = self.var();
                (
                    vec![
                        Ty::option(v.clone()),
                        function(vec![shared(&v)], Ty::option(v.clone())),
                    ],
                    Ty::iter(v),
                )
            }
            ("iter", "zip") => {
                let (a, b) = (self.var(), self.var());
                let (x, y) = (self.later_items(a.clone()), self.later_items(b.clone()));
                (vec![a, b], Ty::iter(pair(x, y)))
            }
            ("array", "from_fn") => {
                let v = self.var();
                (vec![function(vec![usize_ty()], v.clone())], Ty::array(v, None))
            }
            ("thread", "spawn") => {
                let v = self.var();
                (vec![function(vec![], v.clone())], Ty::std("JoinHandle", vec![v]))
            }
            ("mpsc", "channel") => {
                let v = self.var();
                (
                    vec![],
                    pair(Ty::std("Sender", vec![v.clone()]), Ty::std("Receiver", vec![v])),
                )
            }
            ("process", "exit") => (vec![int(IntTy::I32)], Ty::Never),
            ("env", "args") => (vec![], Ty::iter(Ty::string())),
            ("env", "var") => (vec![Ty::Unknown], result(Ty::string(), error("VarError"))),
            ("str", "from_utf8") => (
                vec![slice(&int(IntTy::U8))],
                result(str_ref(), error("Utf8Error")),
            ),
            ("Ordering", "Less" | "Equal" | "Greater") => return Some(Ty::std("Ordering", vec![])),
            ("consts", _) => {
                let f32s = raw.len() >= 3 && raw[raw.len() - 3] == "f32";
                return Some(if f32s { Ty::F32 } else { Ty::F64 });
            }
            (m, "MAX" | "MIN") => return IntTy::parse(m).map(Ty::Int),
            _ => return None,
        };
        Some(function(p, r))
    }
}

fn float_method(t: &Ty, name: &str) -> Option<Sig> {
    let s = || t.clone();
    Some(match name {
        "abs" | "signum" | "floor" | "ceil" | "round" | "trunc" | "fract" | "sqrt" | "cbrt" | "exp" | "exp2"
        | "exp_m1" | "ln" | "ln_1p" | "log2" | "log10" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "sinh"
        | "cosh" | "tanh" | "asinh" | "acosh" | "atanh" | "to_degrees" | "to_radians" | "recip" | "round_ties_even" => {
            (vec![], s())
        }
        "powf" | "atan2" | "hypot" | "log" | "max" | "min" | "copysign" | "rem_euclid" | "div_euclid" | "midpoint" => {
            (vec![s()], s())
        }
        "powi" => (vec![int(IntTy::I32)], s()),
        "mul_add" | "clamp" => (vec![s(), s()], s()),
        "sin_cos" => (vec![], pair(s(), s())),
        "total_cmp" => (vec![shared(t)], ordering()),
        "to_bits" => (
            vec![],
            int(if *t == Ty::F32 { IntTy::U32 } else { IntTy::U64 }),
        ),
        _ if name.starts_with("is_") => (vec![], Ty::Bool),
        _ => return None,
    })
}

fn char_method(name: &str) -> Option<Sig> {
    Some(match name {
        "to_digit" => (vec![u32_ty()], Ty::option(u32_ty())),
        "is_digit" => (vec![u32_ty()], Ty::Bool),
        "to_ascii_uppercase" | "to_ascii_lowercase" => (vec![], Ty::Char),
        "to_uppercase" | "to_lowercase" => (vec![], Ty::iter(Ty::Char)),
        "escape_debug" | "escape_default" | "escape_unicode" => (vec![], Ty::iter(Ty::Char)),
        "make_ascii_uppercase" | "make_ascii_lowercase" => (vec![], Ty::unit()),
        "len_utf8" | "len_utf16" => (vec![], usize_ty()),
        "encode_utf8" => (vec![Ty::Unknown], shared(&Ty::Str)),
        "eq_ignore_ascii_case" => (vec![shared(&Ty::Char)], Ty::Bool),
        _ if name.starts_with("is_") => (vec![], Ty::Bool),
        _ => return None,
    })
}
