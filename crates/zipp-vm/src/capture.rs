//! Free-variable analysis for closures.
//!
//! Two questions drive closure compilation, both answered by a pure walk of the
//! AST (no register/compiler state):
//!
//! * **`free_vars(fn)`** — names a function references but does not bind itself,
//!   propagated up through nested functions. A name free in an inner function
//!   but not bound by a middle function stays free in the middle function too,
//!   so every level on the path between a capture and its definition lists it.
//!   This is what lets upvalue sourcing resolve one level at a time.
//!
//! * **`captured_locals(fn)`** — the subset of a function's OWN bindings
//!   (params + local declarations + nested function names) that appear free in
//!   some directly-nested function. Those bindings must be boxed into heap cells
//!   at declaration so the closure and the defining scope share one mutable
//!   slot. Bindings not captured stay in plain registers (the fast path).
//!
//! A MISSED reference is not conservative: the enclosing local stays a plain
//! register, the nested function has no cell to capture, and its reference
//! falls back to a global lookup — a ReferenceError, or a silent read or write
//! of a same-named global. So every expression position is walked (the
//! expression matches below are exhaustive), and free-variable analysis honours
//! block scoping: a `let`/`const`/`class`/catch-parameter/`for`-head binding
//! hides only the references inside its own block. Over-inclusion is the safe
//! direction — it at most boxes a local that did not need a cell.

use rustc_hash::FxHashSet as HashSet;

use rustc_hash::FxHashSet;

use crate::parse::ast::{
    Arg, ArrayElem, Arrow, ArrowBody, Class, ClassMember, ExportDecl, ExportDefault, Expr, ForInit,
    ForTarget, Function, ImportSpecifier, Member, MemberProp, ObjectMember, Params, Pattern, PropKey,
    Stmt, Target, VarDecl, VarKind,
};

/// The working set of every walk below: names borrowed from the AST, hashed
/// with the engine's fast hasher. A profile of the compiler on a guest that
/// compiles a great deal of code (SoftDOS running DOOM) put a third of its
/// time in this module, most of it allocating a `String` per identifier
/// reference and SipHashing it; the sets only ever answer "is this name in
/// it", so nothing needs owning until a result leaves the module.
#[cfg(not(feature = "safe-sandbox"))]
type Name<'a> = &'a str;

#[cfg(feature = "safe-sandbox")]
#[derive(Clone, Eq)]
enum SafeName<'a> {
    Borrowed(&'a str),
    Cached(std::rc::Rc<str>),
}

#[cfg(feature = "safe-sandbox")]
impl SafeName<'_> {
    #[inline(always)]
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Cached(rc) => rc,
        }
    }
}

#[cfg(feature = "safe-sandbox")]
impl PartialEq for SafeName<'_> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

#[cfg(feature = "safe-sandbox")]
impl std::hash::Hash for SafeName<'_> {
    #[inline(always)]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

#[cfg(feature = "safe-sandbox")]
impl std::borrow::Borrow<str> for SafeName<'_> {
    #[inline(always)]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

#[cfg(feature = "safe-sandbox")]
impl std::ops::Deref for SafeName<'_> {
    type Target = str;
    #[inline(always)]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

#[cfg(feature = "safe-sandbox")]
type Name<'a> = SafeName<'a>;

#[inline(always)]
fn mk_name<'a>(s: &'a str) -> Name<'a> {
    #[cfg(not(feature = "safe-sandbox"))]
    {
        s
    }
    #[cfg(feature = "safe-sandbox")]
    {
        SafeName::Borrowed(s)
    }
}

type Names<'a> = FxHashSet<Name<'a>>;

/// What the reference walk records, beside the names, for a call whose callee
/// is the bare identifier `eval` (`eval(src)`, `(eval)(src)`, a locally rebound
/// `eval`): the only shape that can be a direct eval (13.3.6.1). A NUL byte
/// keeps it apart from every identifier. "May this body direct-eval?" asks for
/// it rather than for the name: a body that only mentions `eval`
/// (`const indirect = eval`) used to compile as if it called it, with every
/// local boxed and every global access dynamic (f2i-com/zipp.org#52).
pub const DIRECT_EVAL_CALL: &str = "\0eval-call";

/// The free names of nested functions, memoised for one compile.
///
/// Every query here recurses through the functions nested in the code it
/// walks, and the compiler asks several per function it compiles (captured
/// locals, direct-eval detection, the free names it stashes for children,
/// `arguments` use), so a function nested d levels deep was walked about 5d
/// times: a fifth of the TypeScript compiler bundle's run. A nested
/// function's free names depend on its node alone, so the first walk's
/// answer is kept for the rest of the compile. `Session` (held by the
/// compiler) scopes it: the names point into that compile's AST, which
/// outlives the compiler; entries are keyed by the node's address, span and
/// kind, and outside a session nothing is kept. The safe profile, which
/// forbids the unsafe code that reads a name back, keeps none.
mod memo {
    use std::cell::RefCell;

    pub type Key = (usize, u32, u32, u8);
    type Slot = (u32, u32);
    struct Frame {
        id: u64,
        map: rustc_hash::FxHashMap<Key, Slot>,
        #[cfg(not(feature = "safe-sandbox"))]
        arena: Vec<(*const u8, usize)>,
        #[cfg(feature = "safe-sandbox")]
        arena: Vec<std::rc::Rc<str>>,
        #[cfg(feature = "safe-sandbox")]
        intern: rustc_hash::FxHashSet<std::rc::Rc<str>>,
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        source: Option<std::sync::Arc<str>>,
    }

    thread_local! {
        static STACK: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
        static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        /// Optional pointer to a `&Names<'_>` filter active during `captured_locals` /
        /// `late_box_names`, so skipped bodies only check membership in `bound`
        /// with zero per-function `FxHashSet` allocation or `memo::arena` writes.
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        static LAZY_FILTER: std::cell::Cell<*const ()> = const { std::cell::Cell::new(std::ptr::null()) };
        /// How many scans a filter has cut short.
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        static CUT_SCANS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// Read before names are collected and given to [`put`] with them: a scan that a filter
    /// cuts short meanwhile leaves them incomplete.
    pub fn cut_scans() -> u64 {
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            CUT_SCANS.with(|c| c.get())
        }
        #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
        {
            0
        }
    }

    /// Run `f` with `bound` installed as the active lazy-body identifier filter.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub fn with_lazy_filter<R>(bound: &super::Names<'_>, f: impl FnOnce() -> R) -> R {
        struct Reset(*const ());
        impl Drop for Reset {
            fn drop(&mut self) {
                LAZY_FILTER.with(|c| c.set(self.0));
            }
        }
        let prev = LAZY_FILTER.with(|c| c.replace(bound as *const super::Names<'_> as *const ()));
        let _guard = Reset(prev);
        f()
    }

    /// If a `with_lazy_filter` is active, scan `span` and insert into `out` only
    /// identifiers present in the filter and not in `exclude`. Returns `true` if
    /// handled by an active filter (so the caller should skip `own` & `memo`).
    ///
    /// # Safety
    /// Same lifetime contract as [`scan_source_idents`]: `out` does not outlive
    /// the active `Session`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub unsafe fn scan_source_idents_filtered<'a>(
        span: (u32, u32),
        exclude: &[&str],
        out: &mut super::Names<'a>,
    ) -> bool {
        let ptr = LAZY_FILTER.with(|c| c.get());
        if ptr.is_null() {
            return false;
        }
        // SAFETY: `ptr` points to a live `Names<'_>` owned by `with_lazy_filter` on this stack.
        let filter: &super::Names<'_> = unsafe { &*(ptr as *const super::Names<'_>) };
        CUT_SCANS.with(|c| c.set(c.get() + 1));
        if filter.is_empty() {
            return true;
        }
        let scanned = unsafe {
            scan_source_idents(span, |ident| {
                if filter.contains(ident) && !exclude.contains(&ident) {
                    out.insert(ident);
                }
                true
            })
        };
        debug_assert!(scanned, "lazy_span requires an active capture::Session with source");
        true
    }

    /// One compile's memo, popped on drop.
    pub struct Session(u64);

    impl Session {
        #[allow(dead_code)]
        pub fn new() -> Session {
            let id = NEXT.with(|n| {
                let id = n.get();
                n.set(id + 1);
                id
            });
            STACK.with(|s| {
                s.borrow_mut().push(Frame {
                    id,
                    map: Default::default(),
                    arena: Vec::new(),
                    #[cfg(feature = "safe-sandbox")]
                    intern: Default::default(),
                    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                    source: None,
                });
            });
            Session(id)
        }

        /// One compile's memo, retaining a handle to the program source so
        /// pre-parser-skipped function bodies can be scanned for free names.
        pub fn new_with_source(source: std::sync::Arc<str>) -> Session {
            #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
            {
                let _ = source;
                Self::new()
            }
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            {
                let id = NEXT.with(|n| {
                    let id = n.get();
                    n.set(id + 1);
                    id
                });
                STACK.with(|s| {
                    s.borrow_mut().push(Frame {
                        id,
                        map: Default::default(),
                        arena: Vec::new(),
                        source: Some(source),
                    });
                });
                Session(id)
            }
        }

        /// Make this session's memo the innermost again: a compiler kept
        /// for later compiles (`compile::LazySession`) outlives the sessions
        /// of compiles that ran in between.
        pub fn activate(&self) {
            STACK.with(|s| {
                let mut s = s.borrow_mut();
                if s.last().is_some_and(|f| f.id == self.0) {
                    return;
                }
                if let Some(i) = s.iter().position(|f| f.id == self.0) {
                    let entry = s.remove(i);
                    s.push(entry);
                }
            });
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            STACK.with(|s| s.borrow_mut().retain(|f| f.id != self.0));
        }
    }

    /// The memoised names for `key`, added to `out`. False when there is no
    /// session or no entry.
    ///
    /// # Safety
    /// `key` names a node of the innermost session's AST that is alive for
    /// `'a`, so the names recorded for it (which point into its subtree, or
    /// are static) are too.
    #[cfg(not(feature = "safe-sandbox"))]
    pub unsafe fn get<'a>(key: Key, out: &mut super::Names<'a>) -> bool {
        STACK.with(|s| {
            let s = s.borrow();
            let Some(frame) = s.last() else {
                return false;
            };
            let Some(&(start, len)) = frame.map.get(&key) else {
                return false;
            };
            let slice = &frame.arena[start as usize..(start + len) as usize];
            out.reserve(slice.len());
            for &(p, n) in slice {
                // SAFETY: the caller's contract; the bytes were a `&str`.
                out.insert(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n)) });
            }
            true
        })
    }

    #[cfg(feature = "safe-sandbox")]
    pub fn get<'a>(key: Key, out: &mut super::Names<'a>) -> bool {
        STACK.with(|s| {
            let s = s.borrow();
            let Some(frame) = s.last() else {
                return false;
            };
            let Some(&(start, len)) = frame.map.get(&key) else {
                return false;
            };
            let slice = &frame.arena[start as usize..(start + len) as usize];
            out.reserve(slice.len());
            for rc in slice {
                out.insert(super::SafeName::Cached(std::rc::Rc::clone(rc)));
            }
            true
        })
    }

    /// Visit each memoised name for `key` without allocating a temporary set;
    /// stops early if `f` returns `false`. Returns `true` on a cache hit.
    ///
    /// # Safety
    /// Same as [`get`]: `key` names a live AST node of the innermost session.
    #[cfg(not(feature = "safe-sandbox"))]
    pub unsafe fn for_each(key: Key, mut f: impl FnMut(&str) -> bool) -> bool {
        STACK.with(|s| {
            let s = s.borrow();
            let Some(frame) = s.last() else {
                return false;
            };
            let Some(&(start, len)) = frame.map.get(&key) else {
                return false;
            };
            let slice = &frame.arena[start as usize..(start + len) as usize];
            for &(p, n) in slice {
                // SAFETY: the caller's contract; the bytes were a `&str`.
                if !f(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n)) }) {
                    break;
                }
            }
            true
        })
    }

    #[cfg(feature = "safe-sandbox")]
    pub fn for_each(key: Key, mut f: impl FnMut(&str) -> bool) -> bool {
        STACK.with(|s| {
            let s = s.borrow();
            let Some(frame) = s.last() else {
                return false;
            };
            let Some(&(start, len)) = frame.map.get(&key) else {
                return false;
            };
            let slice = &frame.arena[start as usize..(start + len) as usize];
            for rc in slice {
                if !f(rc) {
                    break;
                }
            }
            true
        })
    }

    /// Record all the names of `key`, collected since [`cut_scans`] gave `cuts`.
    pub fn put(key: Key, names: &super::Names<'_>, cuts: u64) {
        if cut_scans() != cuts {
            return;
        }
        STACK.with(|s| {
            if let Some(frame) = s.borrow_mut().last_mut() {
                if let (Ok(start), Ok(len)) = (u32::try_from(frame.arena.len()), u32::try_from(names.len())) {
                    if start.checked_add(len).is_some() {
                        frame.arena.reserve(names.len());
                        #[cfg(not(feature = "safe-sandbox"))]
                        for n in names {
                            frame.arena.push((n.as_ptr(), n.len()));
                        }
                        #[cfg(feature = "safe-sandbox")]
                        for n in names {
                            let name_str: &str = n;
                            let rc = if let Some(existing) = frame.intern.get(name_str) {
                                std::rc::Rc::clone(existing)
                            } else {
                                let fresh: std::rc::Rc<str> = std::rc::Rc::from(name_str);
                                frame.intern.insert(std::rc::Rc::clone(&fresh));
                                fresh
                            };
                            frame.arena.push(rc);
                        }
                        frame.map.insert(key, (start, len));
                    }
                }
            }
        });
    }

    /// Scan identifiers in a pre-parser-skipped function body range `(start, end)`
    /// of the active session's source. Returns `false` if no source is attached.
    ///
    /// # Safety
    /// The yielded `&'a str` slices point into the innermost session's `Arc<str>`
    /// source buffer, which stays alive for the lifetime of that `Session`.
    /// Callers must not let those slices outlive the active `Session`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub unsafe fn scan_source_idents<'a>(
        span: (u32, u32),
        mut f: impl FnMut(&'a str) -> bool,
    ) -> bool {
        let raw = STACK.with(|s| {
            let s = s.borrow();
            let frame = s.last()?;
            let src = frame.source.as_ref()?;
            Some((src.as_ptr(), src.len()))
        });
        let Some((ptr, len)) = raw else {
            return false;
        };
        let end = (span.1 as usize).min(len);
        let start = (span.0 as usize).min(end);
        // SAFETY: `ptr..ptr+len` is valid UTF-8 owned by the active Session's `Arc<str>`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        scan_lazy_idents_in(bytes, start, end, |word| {
            // SAFETY: `word` is an ASCII identifier slice inside `bytes`.
            f(unsafe { std::str::from_utf8_unchecked(word) })
        });
        true
    }

    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    const ASCII_ID_CONT: [u8; 256] = {
        let mut t = [0u8; 256];
        let mut i = 0usize;
        while i < 128 {
            let b = i as u8;
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                t[i] = 1;
            }
            i += 1;
        }
        t
    };

    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline]
    fn is_js_reserved_keyword(word: &[u8]) -> bool {
        let n = word.len();
        if !(2..=10).contains(&n) {
            return false;
        }
        match word[0] {
            b'b' => word == b"break",
            b'c' => matches!(word, b"case" | b"catch" | b"class" | b"const" | b"continue"),
            b'd' => matches!(word, b"debugger" | b"default" | b"delete" | b"do"),
            b'e' => matches!(word, b"else" | b"enum" | b"export" | b"extends"),
            b'f' => matches!(word, b"false" | b"finally" | b"for" | b"function"),
            b'i' => matches!(word, b"if" | b"import" | b"in" | b"instanceof"),
            b'n' => matches!(word, b"new" | b"null"),
            b'r' => word == b"return",
            b's' => matches!(word, b"super" | b"switch"),
            b't' => matches!(word, b"this" | b"throw" | b"true" | b"try" | b"typeof"),
            b'v' => matches!(word, b"var" | b"void"),
            b'w' => matches!(word, b"while" | b"with"),
            _ => false,
        }
    }

    /// Fast ASCII identifier scanner over a pre-parser-skipped function body
    /// (guaranteed ASCII, balanced braces, no regex literals). Skips strings,
    /// comments, template raw chunks, numbers, reserved keywords, and `.prop`
    /// property names while visiting all expression identifiers (including
    /// inside `${...}` template substitutions).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    fn scan_lazy_idents_in<'a>(
        bytes: &'a [u8],
        start: usize,
        end: usize,
        mut f: impl FnMut(&'a [u8]) -> bool,
    ) {
        fn scan_tpl(bytes: &[u8], end: usize, i: &mut usize, depth: &mut u32, tpl_stack: &mut Vec<u32>) {
            while *i < end {
                let ch = bytes[*i];
                if ch == b'\\' {
                    *i = (*i + 2).min(end);
                } else if ch == b'`' {
                    *i += 1;
                    return;
                } else if ch == b'$' && *i + 1 < end && bytes[*i + 1] == b'{' {
                    tpl_stack.push(*depth);
                    *depth += 1;
                    *i += 2;
                    return;
                } else {
                    *i += 1;
                }
            }
        }

        let mut i = start;
        let mut depth: u32 = 0;
        let mut tpl_stack: Vec<u32> = Vec::new();
        let mut prev_dot = false;
        while i < end {
            let b = bytes[i];
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0B | 0x0C) {
                i += 1;
                continue;
            }
            match b {
                b'\'' | b'"' => {
                    let q = b;
                    i += 1;
                    while i < end {
                        let ch = bytes[i];
                        if ch == b'\\' {
                            i = (i + 2).min(end);
                        } else if ch == q {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                    prev_dot = false;
                }
                b'`' => {
                    i += 1;
                    scan_tpl(bytes, end, &mut i, &mut depth, &mut tpl_stack);
                    prev_dot = false;
                }
                b'/' => {
                    if i + 1 < end && bytes[i + 1] == b'/' {
                        i += 2;
                        while i < end && bytes[i] != b'\n' && bytes[i] != b'\r' {
                            i += 1;
                        }
                    } else if i + 1 < end && bytes[i + 1] == b'*' {
                        i += 2;
                        while i + 1 < end && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                            i += 1;
                        }
                        i = (i + 2).min(end);
                    } else {
                        i += 1;
                        prev_dot = false;
                    }
                }
                b'{' => {
                    depth += 1;
                    i += 1;
                    prev_dot = false;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    i += 1;
                    if tpl_stack.last() == Some(&depth) {
                        tpl_stack.pop();
                        scan_tpl(bytes, end, &mut i, &mut depth, &mut tpl_stack);
                    }
                    prev_dot = false;
                }
                b'.' => {
                    if i + 1 < end && bytes[i + 1] == b'.' {
                        while i < end && bytes[i] == b'.' {
                            i += 1;
                        }
                        prev_dot = false;
                    } else if i + 1 < end && bytes[i + 1].is_ascii_digit() {
                        i += 1;
                        while i < end && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.') {
                            i += 1;
                        }
                        prev_dot = false;
                    } else {
                        i += 1;
                        prev_dot = true;
                    }
                }
                b'0'..=b'9' => {
                    i += 1;
                    while i < end {
                        let c = bytes[i];
                        if (c == b'e' || c == b'E') && i + 1 < end && (bytes[i + 1] == b'+' || bytes[i + 1] == b'-') {
                            i += 2;
                        } else if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    prev_dot = false;
                }
                b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => {
                    let s = i;
                    i += 1;
                    while i < end && ASCII_ID_CONT[bytes[i] as usize] != 0 {
                        i += 1;
                    }
                    if prev_dot {
                        prev_dot = false;
                    } else {
                        let word = &bytes[s..i];
                        if !is_js_reserved_keyword(word) && !f(word) {
                            return;
                        }
                    }
                }
                _ => {
                    i += 1;
                    prev_dot = false;
                }
            }
        }
    }
}

pub use memo::Session;

/// The memoised free names of `node`, whose memo key is `key`, added to
/// `out`: false when there are none (the safe profile keeps none).
#[cfg(not(feature = "safe-sandbox"))]
#[inline]
fn memo_get<'a, T>(node: &'a T, span: (u32, u32), kind: u8, out: &mut Names<'a>) -> bool {
    // SAFETY: the key is `node`'s own address, span and kind, and `node` is
    // borrowed for `'a`: an entry under it was recorded from the names of
    // this node's subtree (or static names), alive for as long.
    unsafe { memo::get((node as *const T as usize, span.0, span.1, kind), out) }
}

#[cfg(feature = "safe-sandbox")]
#[inline]
fn memo_get<'a, T>(node: &'a T, span: (u32, u32), kind: u8, out: &mut Names<'a>) -> bool {
    memo::get((node as *const T as usize, span.0, span.1, kind), out)
}

#[cfg(not(feature = "safe-sandbox"))]
#[inline]
fn memo_for_each<T>(node: &T, span: (u32, u32), kind: u8, f: impl FnMut(&str) -> bool) -> bool {
    // SAFETY: same as `memo_get`.
    unsafe { memo::for_each((node as *const T as usize, span.0, span.1, kind), f) }
}

#[cfg(feature = "safe-sandbox")]
#[inline]
fn memo_for_each<T>(node: &T, span: (u32, u32), kind: u8, f: impl FnMut(&str) -> bool) -> bool {
    memo::for_each((node as *const T as usize, span.0, span.1, kind), f)
}

fn owned(set: Names<'_>) -> HashSet<String> {
    set.into_iter().map(|n| n.to_string()).collect()
}

fn borrowed(params: &[String]) -> Vec<&str> {
    params.iter().map(String::as_str).collect()
}

/// Names a function body references but does not bind (propagated through nested
/// functions). `params` are the function's parameters.
pub fn free_vars(params: &[String], body: &[Stmt]) -> HashSet<String> {
    owned(free_vars_in(&borrowed(params), body))
}

fn free_vars_in<'a>(params: &[&'a str], body: &'a [Stmt]) -> Names<'a> {
    let mut refs = Names::default();
    // Only FUNCTION-scoped bindings are subtracted here: parameters, every
    // `var` (wherever it is written), and the body's own top-level
    // declarations. A block-scoped binding hides references only inside its
    // block, which `stmt_refs` (scoped) handles as it walks. Subtracting every
    // nested `let`/`catch (e)`/`for (let i …)` name at function level made
    // `() => { { let x; } return x; }` look closed, so the enclosing `x` was
    // never boxed and the arrow read (or wrote) a global instead.
    let mut bound: Names<'a> = params.iter().copied().map(mk_name).collect();
    collect_function_scoped_bound(body, &mut bound);
    for s in body {
        stmt_refs(s, &mut refs, true);
    }
    refs.retain(|n| !bound.contains(n));
    refs
}

/// The bindings a function body creates at FUNCTION scope: its top-level
/// declarations of every kind, plus `var` declarations at any depth (they
/// hoist out of blocks, loops, `try`, `switch`, labels and `with`).
fn collect_function_scoped_bound<'a>(body: &'a [Stmt], out: &mut Names<'a>) {
    for s in body {
        match s {
            Stmt::VarDecl(d) => {
                for decl in &d.decls {
                    pattern_names(&decl.id, out);
                }
            }
            Stmt::ClassDecl(c) => {
                if let Some(n) = &c.name {
                    out.insert(mk_name(&**n));
                }
            }
            _ => {
                if let Some(n) = labelled_fn_decl_name(s) {
                    out.insert(mk_name(n));
                } else {
                    collect_var_names_stmt(s, out);
                }
            }
        }
    }
}

/// The name of a (possibly labelled) function declaration statement.
fn labelled_fn_decl_name(s: &Stmt) -> Option<&str> {
    match s {
        Stmt::FnDecl(f) => f.name.as_deref(),
        Stmt::Labeled { body, .. } => labelled_fn_decl_name(body),
        _ => None,
    }
}

/// `var`-declared names at any statement depth (not inside nested functions).
fn collect_var_names_stmt<'a>(s: &'a Stmt, out: &mut Names<'a>) {
    let var_decl = |d: &'a crate::parse::ast::VarDecl, out: &mut Names<'a>| {
        if !d.kind.is_lexical() {
            for decl in &d.decls {
                pattern_names(&decl.id, out);
            }
        }
    };
    match s {
        Stmt::VarDecl(d) => var_decl(d, out),
        Stmt::Block(b) => {
            for st in b {
                collect_var_names_stmt(st, out);
            }
        }
        Stmt::If { cons, alt, .. } => {
            collect_var_names_stmt(cons, out);
            if let Some(a) = alt {
                collect_var_names_stmt(a, out);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => collect_var_names_stmt(body, out),
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init.as_deref() {
                var_decl(d, out);
            }
            collect_var_names_stmt(body, out);
        }
        Stmt::ForOf { left, body, .. } | Stmt::ForIn { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                var_decl(d, out);
            }
            collect_var_names_stmt(body, out);
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            for st in block {
                collect_var_names_stmt(st, out);
            }
            if let Some(h) = handler {
                for st in &h.body {
                    collect_var_names_stmt(st, out);
                }
            }
            if let Some(f) = finalizer {
                for st in f {
                    collect_var_names_stmt(st, out);
                }
            }
        }
        Stmt::Switch { cases, .. } => {
            for case in cases {
                for st in &case.body {
                    collect_var_names_stmt(st, out);
                }
            }
        }
        Stmt::Labeled { body, .. } | Stmt::With { body, .. } => collect_var_names_stmt(body, out),
        _ => {}
    }
}

/// The names a statement list declares LEXICALLY in its own scope: `let`,
/// `const`, `using`, classes, and (possibly labelled) function declarations
/// — a block function is block-scoped; its Annex B var copy is left free,
/// which only over-approximates.
fn block_lexical_names<'a>(stmts: &'a [Stmt], out: &mut Names<'a>) {
    for s in stmts {
        match s {
            Stmt::VarDecl(d) if d.kind.is_lexical() => {
                for decl in &d.decls {
                    pattern_names(&decl.id, out);
                }
            }
            Stmt::ClassDecl(c) => {
                if let Some(n) = &c.name {
                    out.insert(mk_name(&**n));
                }
            }
            _ => {
                if let Some(n) = labelled_fn_decl_name(s) {
                    out.insert(mk_name(n));
                }
            }
        }
    }
}

/// Run `walk` for a scope binding `hidden`: the references it collects are
/// added to `out` except those naming a binding of that scope.
fn in_scope<'a>(hidden: &Names<'a>, out: &mut Names<'a>, walk: impl FnOnce(&mut Names<'a>)) {
    if hidden.is_empty() {
        walk(out);
        return;
    }
    // Walk straight into `out`, then drop the scope's own names again —
    // except any `out` already held from a reference OUTSIDE the scope.
    let outer: Vec<Name<'a>> = hidden.iter().filter(|n| out.contains(*n)).cloned().collect();
    walk(out);
    for n in hidden {
        if !outer.contains(n) {
            out.remove(n);
        }
    }
}

/// The same, for an ARROW body, which may be a bare expression.
///
/// oxc funnelled `x => x + 1` through a `FunctionBody` holding exactly one
/// synthetic `ExpressionStatement`, so the callers said `&a.body.statements` and
/// got the expression walked as a statement. `ArrowBody::Expr` says it directly
/// and there is no statement list to hand over, hence the extra entry point.
/// The expression arm is byte-identical to what the synthetic statement gave:
/// an expression body declares nothing, so only `params` are bound.
pub fn free_vars_arrow(params: &[String], body: &ArrowBody) -> HashSet<String> {
    owned(free_vars_arrow_in(&borrowed(params), body))
}

fn free_vars_arrow_in<'a>(params: &[&'a str], body: &'a ArrowBody) -> Names<'a> {
    match body {
        ArrowBody::Block(b) => free_vars_in(params, &b.stmts),
        ArrowBody::Expr(e) => {
            let mut refs = Names::default();
            let bound: Names<'a> = params.iter().copied().map(mk_name).collect();
            expr_refs(e, &mut refs);
            refs.retain(|n| !bound.contains(n));
            refs
        }
    }
}

/// Every name an EXPRESSION references, ignoring what it binds internally.
/// Deliberately over-approximate (a name bound by a nested function still shows
/// up): the one caller uses it as a "could this possibly see X?" guard.
pub fn expr_refs_all(e: &Expr) -> HashSet<String> {
    let mut refs = Names::default();
    expr_refs(e, &mut refs);
    owned(refs)
}

/// Every name a STATEMENT LIST references, ignoring what it binds — the
/// statement-level analogue of `expr_refs_all`. Superset of `free_vars`: a
/// Whether [`stmts_refs_each`]'s walk holds each of `names`, asked of the
/// walk's borrowed names: one walk for every question, and no owned copy.
/// Compiling a function walked its body twice for two such questions and
/// allocated a `String` per name it references each time.
pub fn stmts_refs_each<const N: usize>(body: &[Stmt], names: [&str; N]) -> [bool; N] {
    let mut refs = Names::default();
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        // Pre-parser-skipped function bodies never contain direct `eval` or
        // free `arguments` (the skip scanner bails out on both), so exclude
        // them from the lazy filter; when all queried names are excluded,
        // `filter` is empty and skipped bodies take 0 ns.
        let mut filter = Names::default();
        for &n in &names {
            if n != DIRECT_EVAL_CALL && n != "arguments" && n != "eval" {
                filter.insert(n);
            }
        }
        memo::with_lazy_filter(&filter, || {
            for s in body {
                stmt_refs(s, &mut refs, false);
            }
        });
    }
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    for s in body {
        stmt_refs(s, &mut refs, false);
    }
    names.map(|n| refs.contains(n))
}

/// Direct lexical bindings in the deterministic order used to assign TDZ
/// registers. Keep the const flag next to its borrowed name so destructuring
/// only needs one walk and we need neither owned keys nor a second set.
#[inline(never)]
pub(crate) fn direct_lexicals(stmts: &[Stmt]) -> Vec<(&str, bool)> {
    let mut lex = Vec::new();
    let mut names = Vec::new();
    for stmt in stmts {
        match stmt {
            Stmt::VarDecl(d) if d.kind.is_lexical() => {
                let is_const = matches!(
                    d.kind,
                    VarKind::Const | VarKind::Using | VarKind::AwaitUsing
                );
                for decl in &d.decls {
                    if let Pattern::Ident(n) = &decl.id {
                        lex.push((n.as_ref(), is_const));
                    } else {
                        pattern_ident_strs(&decl.id, &mut names);
                        for n in names.drain(..) {
                            lex.push((n, is_const));
                        }
                    }
                }
            }
            Stmt::ClassDecl(c) => {
                if let Some(id) = &c.name {
                    lex.push((id.as_ref(), false));
                }
            }
            _ => {}
        }
    }
    // Match set semantics even for repeated names: any const wins.
    crate::cold_sort::sort_unstable_by(&mut lex, |a, b| {
        a.0.cmp(b.0).then_with(|| b.1.cmp(&a.1))
    });
    lex.dedup_by_key(|item| item.0);
    lex
}

/// Arrow block bindings together with those requiring early TDZ cells.
/// The lazy-skip filter includes variable names but excludes classes.
pub(crate) fn arrow_entry_lexicals(stmts: &[Stmt]) -> (Vec<(&str, bool)>, HashSet<String>) {
    let lex = direct_lexicals(stmts);
    let mut early_cell = HashSet::default();
    if lex.is_empty() {
        return (lex, early_cell);
    }
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    let mut lex_filter = Names::default();
    let mut last_lex: usize = 0;
    for (i, s) in stmts.iter().enumerate() {
        match s {
            Stmt::VarDecl(d) if d.kind.is_lexical() => {
                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                for decl in &d.decls {
                    pattern_names(&decl.id, &mut lex_filter);
                }
                last_lex = i;
            }
            Stmt::ClassDecl(c) => {
                if let Some(id) = &c.name {
                    early_cell.insert(id.to_string());
                }
            }
            _ => {}
        }
    }
    let needs_walk = stmts.iter().enumerate().any(|(i, s)| match s {
        Stmt::VarDecl(d) if d.kind.is_lexical() => {
            i > 0
                || d.decls.len() > 1
                || d.decls.iter().any(|x| !matches!(x.id, Pattern::Ident(_)))
        }
        _ => false,
    });
    if !needs_walk {
        return (lex, early_cell);
    }
    let mut prior_refs = Names::default();
    let run = || {
        for (i, s) in stmts[..=last_lex].iter().enumerate() {
            match s {
                Stmt::VarDecl(d) if d.kind.is_lexical() => {
                    for decl in &d.decls {
                        let mut names = Names::default();
                        pattern_names(&decl.id, &mut names);
                        let mut own = Names::default();
                        if let Some(init) = &decl.init {
                            expr_refs(init, &mut own);
                        }
                        pattern_init_refs(&decl.id, &mut own);
                        for n in names {
                            if prior_refs.contains(&n) || own.contains(&n) {
                                early_cell.insert(n.to_string());
                            }
                        }
                        prior_refs.extend(own);
                    }
                }
                _ => {
                    if i < last_lex {
                        stmt_refs(s, &mut prior_refs, false);
                    }
                }
            }
        }
    };
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    memo::with_lazy_filter(&lex_filter, run);
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    (|f: &mut dyn FnMut()| f())(&mut { run });
    (lex, early_cell)
}

/// The lexical names a statement list declares at its own level (`let`,
/// `const`, `using`, classes) that some EARLIER code of the same list — an
/// earlier statement, or an earlier declarator of the same declaration —
/// references. Such a name can be reached in its Temporal Dead Zone, so the
/// compiler must bind it at scope entry (a TDZ cell) rather than at its
/// textual declaration, where a forward reference would resolve past it to an
/// outer or global binding. References hidden by a nested block's own binding
/// of the name do not count.
pub fn lexical_forward_refs(stmts: &[Stmt]) -> HashSet<String> {
    let mut found = HashSet::default();
    // The common shapes — no lexical declaration after the first statement,
    // and no multi-declarator or destructuring one — need no walk at all. A
    // destructuring declarator can reach its own names: `let [a = b, b] = []`.
    let needs_walk = stmts.iter().enumerate().any(|(i, s)| match s {
        Stmt::VarDecl(d) if d.kind.is_lexical() => {
            i > 0
                || d.decls.len() > 1
                || d.decls.iter().any(|x| !matches!(x.id, Pattern::Ident(_)))
        }
        Stmt::ClassDecl(_) => i > 0,
        _ => false,
    });
    if !needs_walk {
        return found;
    }
    // Code after the LAST lexical declaration cannot reference one before it.
    let last = stmts
        .iter()
        .rposition(|s| {
            matches!(s, Stmt::VarDecl(d) if d.kind.is_lexical()) || matches!(s, Stmt::ClassDecl(_))
        })
        .map_or(0, |i| i + 1);
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    let lex_filter = {
        let mut lf = Names::default();
        for s in &stmts[..last] {
            match s {
                Stmt::VarDecl(d) if d.kind.is_lexical() => {
                    for decl in &d.decls {
                        pattern_names(&decl.id, &mut lf);
                    }
                }
                Stmt::ClassDecl(c) => {
                    if let Some(n) = &c.name {
                        lf.insert(&**n);
                    }
                }
                _ => {}
            }
        }
        lf
    };
    let walk = || {
        let mut seen = Names::default();
        for s in &stmts[..last] {
            match s {
                Stmt::VarDecl(d) if d.kind.is_lexical() => {
                    for decl in &d.decls {
                        let mut names = Names::default();
                        pattern_names(&decl.id, &mut names);
                        // The declarator's own initializer and pattern defaults
                        // run before its names are bound, so they count too.
                        let mut own = Names::default();
                        if let Some(init) = &decl.init {
                            expr_refs(init, &mut own);
                        }
                        pattern_init_refs(&decl.id, &mut own);
                        found.extend(
                            names
                                .iter()
                                .filter(|n| seen.contains(*n) || own.contains(*n))
                                .map(|n| n.to_string()),
                        );
                        seen.extend(own);
                    }
                }
                Stmt::ClassDecl(c) => {
                    if let Some(n) = &c.name {
                        if seen.contains(&**n) {
                            found.insert(n.to_string());
                        }
                    }
                    stmt_refs(s, &mut seen, true);
                }
                _ => stmt_refs(s, &mut seen, true),
            }
        }
    };
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    memo::with_lazy_filter(&lex_filter, walk);
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    (|f: &mut dyn FnMut()| f())(&mut { walk });
    found
}

/// The names each statement list references (block scoping honoured), one set
/// per list — the switch CaseBlock's cross-clause TDZ test.
pub fn stmts_refs_scoped(body: &[Stmt]) -> HashSet<String> {
    let mut refs = Names::default();
    for s in body {
        stmt_refs(s, &mut refs, true);
    }
    owned(refs)
}

/// Whether any parameter DEFAULT expression references `name` (free) — used
/// to detect a possible direct eval in the parameter scope.
pub fn params_reference(name: &str, params: &Params) -> bool {
    let mut refs = Names::default();
    // A parameter default is `Pattern::Assign` and the rest parameter is
    // `Pattern::Rest`, both INSIDE `items` — oxc kept the initializer on
    // `FormalParameter::initializer` and the rest in its own field, so the two
    // side channels the old code had to read separately are now one list.
    for item in &params.items {
        pattern_init_refs(item, &mut refs);
    }
    refs.contains(name)
}

/// Nested functions living inside a binding pattern's DEFAULT expressions.
///
/// Mirrors `pattern_init_refs`, but feeds `collect_nested_free_expr` so a
/// function written as a default (`const {f = () => x} = o`) has its own free
/// names accounted for.
fn collect_nested_free_pattern<'a>(pat: &'a Pattern, out: &mut Names<'a>) {
    match pat {
        Pattern::Ident(_) => {}
        Pattern::Assign { left, right } => {
            collect_nested_free_expr(right, out);
            collect_nested_free_pattern(left, out);
        }
        Pattern::Rest(inner) => collect_nested_free_pattern(inner, out),
        Pattern::Object { props, rest } => {
            for prop in props {
                if let PropKey::Computed(ke) = &prop.key {
                    collect_nested_free_expr(ke, out);
                }
                collect_nested_free_pattern(&prop.value, out);
            }
            if let Some(rest) = rest {
                collect_nested_free_pattern(rest, out);
            }
        }
        Pattern::Array(elems) => {
            for el in elems.iter().flatten() {
                collect_nested_free_pattern(&el.pat, out);
            }
        }
    }
}

/// Collect every name referenced by a DEFAULT-VALUE expression nested anywhere
/// inside a binding pattern (array/object destructuring element defaults).
fn pattern_init_refs<'a>(pat: &'a Pattern, out: &mut Names<'a>) {
    match pat {
        Pattern::Ident(_) => {}
        Pattern::Assign { left, right } => {
            expr_refs(right, out);
            pattern_init_refs(left, out);
        }
        Pattern::Rest(inner) => pattern_init_refs(inner, out),
        Pattern::Object { props, rest } => {
            for prop in props {
                // A computed key `{[expr]: v}` evaluates in the param scope —
                // an eval there introduces vars like an element default does.
                if let PropKey::Computed(ke) = &prop.key {
                    expr_refs(ke, out);
                }
                pattern_init_refs(&prop.value, out);
            }
            if let Some(rest) = rest {
                pattern_init_refs(rest, out);
            }
        }
        Pattern::Array(elems) => {
            // A hole is `None`; the rest element, if any, is the last entry and
            // is a `Pattern::Rest` handled by the arm above.
            for el in elems.iter().flatten() {
                pattern_init_refs(&el.pat, out);
            }
        }
    }
}

/// Names a parameter list's DEFAULT VALUES reference freely.
///
/// A default is evaluated in the callee's own scope but can close over the
/// ENCLOSING one, so `function outer(){ const G=1; function i(r=G){} }` makes
/// `G` a captured variable of `outer` just as surely as reading it in the body
/// would. `fn_node_free`/`arrow_free` used to scan only the body, so a name
/// referenced ONLY from a default was never boxed into a cell, the nested
/// function had nothing to capture, and the default threw "G is not defined" at
/// runtime. Minified bundles hit this constantly — `function J(r=G){...}` is a
/// standard shape for a defaulted config argument.
///
/// The parameter names themselves are treated as bound: a default referring to
/// an earlier parameter is not a capture of anything outer.
fn params_free<'a>(p: &'a Params, bound: &[&str], out: &mut Names<'a>) {
    // `pattern_init_refs` already walks a Pattern for every expression that
    // evaluates in the parameter scope — defaults (`Pattern::Assign.right`) at
    // any depth, and computed keys in object patterns. In this AST a defaulted
    // parameter IS a `Pattern::Assign` inside `items`, so what used to need a
    // separate `initializer` field is one pass.
    let mut refs = Names::default();
    for item in &p.items {
        pattern_init_refs(item, &mut refs);
    }
    // The parameter names themselves are bound: a default referring to an
    // earlier parameter captures nothing outer.
    for r in refs {
        if !bound.iter().any(|b| *b == &*r) {
            out.insert(r);
        }
    }
}

/// Parameter patterns contain every binding, including defaults and rest.
/// The compiler's temporary slots for destructuring are not identifiers.
fn capture_parameters(params: Option<&Params>) -> Names<'_> {
    let mut bound = Names::default();
    if let Some(params) = params {
        bound.reserve(params.items.len());
        for item in &params.items {
            pattern_names(item, &mut bound);
        }
    }
    bound
}

/// The function's own bindings that some directly-nested function captures.
///
/// `params_ast` is the function's parameter list: a closure written in a
/// parameter DEFAULT (`function f(x, cb = () => x)`) is nested in this
/// function just as surely as one in the body, and the parameter it names has
/// to be boxed before `bind_params` creates the closure. Scanning only the body
/// left `x` a plain register, so the default's closure resolved it as a global.
pub fn captured_locals(
    self_name: Option<&str>,
    params_ast: Option<&Params>,
    body: &[Stmt],
) -> HashSet<String> {
    let mut bound = capture_parameters(params_ast);
    if let Some(name) = self_name {
        bound.insert(mk_name(name));
    }
    // This walk includes function-scoped var declarations at any depth.
    collect_bound_in_body(body, &mut bound);
    if bound.is_empty() {
        return HashSet::default();
    }

    // Union of free vars of each directly-nested function.
    let mut nested_free = Names::default();
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    memo::with_lazy_filter(&bound, || {
        params_nested_free(params_ast, &mut nested_free);
        for s in body {
            collect_nested_free(s, &mut nested_free);
        }
    });
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    {
        params_nested_free(params_ast, &mut nested_free);
        for s in body {
            collect_nested_free(s, &mut nested_free);
        }
    }
    bound.intersection(&nested_free).map(|n| n.to_string()).collect()
}

/// Like [`captured_locals`], but skips the top-level `Stmt::FnDecl` entries
/// whose indices are in `skip_fn_decls` (used after compile-time inlining of
/// private non-escaping local helper functions).
pub fn captured_locals_excluding(
    self_name: Option<&str>,
    params_ast: Option<&Params>,
    body: &[Stmt],
    skip_fn_decls: &FxHashSet<usize>,
) -> HashSet<String> {
    let mut bound = capture_parameters(params_ast);
    if let Some(name) = self_name {
        bound.insert(mk_name(name));
    }
    collect_bound_in_body(body, &mut bound);
    if bound.is_empty() {
        return HashSet::default();
    }
    let mut nested_free = Names::default();
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    memo::with_lazy_filter(&bound, || {
        params_nested_free(params_ast, &mut nested_free);
        for (i, s) in body.iter().enumerate() {
            if !skip_fn_decls.contains(&i) {
                collect_nested_free(s, &mut nested_free);
            }
        }
    });
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    {
        params_nested_free(params_ast, &mut nested_free);
        for (i, s) in body.iter().enumerate() {
            if !skip_fn_decls.contains(&i) {
                collect_nested_free(s, &mut nested_free);
            }
        }
    }
    bound.intersection(&nested_free).map(|n| n.to_string()).collect()
}

/// The same, for an ARROW body — see [`free_vars_arrow`] for why this exists.
pub fn captured_locals_arrow(params_ast: &Params, body: &ArrowBody) -> HashSet<String> {
    match body {
        ArrowBody::Block(b) => captured_locals(None, Some(params_ast), &b.stmts),
        ArrowBody::Expr(e) => {
            let bound = capture_parameters(Some(params_ast));
            if bound.is_empty() {
                return HashSet::default();
            }
            let mut nested_free = Names::default();
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            memo::with_lazy_filter(&bound, || {
                params_nested_free(Some(params_ast), &mut nested_free);
                collect_nested_free_expr(e, &mut nested_free);
            });
            #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
            {
                params_nested_free(Some(params_ast), &mut nested_free);
                collect_nested_free_expr(e, &mut nested_free);
            }
            bound.intersection(&nested_free).map(|n| n.to_string()).collect()
        }
    }
}

env_off_switch! {
    /// `ZIPP_NO_PRE_CAPTURE_VAL_UPVAL=1`: disable promoting top-level
    /// destructured `const` bindings in `copy_box_names` and unique
    /// pre-initialized lexical `let`/`const` bindings in `late_box_names`
    /// to direct-value (`Upvals::Vals`) captures (same-binary A/B).
    fn pre_capture_val_upval_enabled() = "ZIPP_NO_PRE_CAPTURE_VAL_UPVAL"
}

env_off_switch! {
    /// `ZIPP_NO_DEFER_FN_DECL_VAL=1`: disable deferring unreferenced top-level
    /// `function` declarations past earlier `const` declarations so they can
    /// capture those `const`s by direct value (`Upvals::Vals`) (same-binary A/B).
    fn defer_fn_decl_val_enabled() = "ZIPP_NO_DEFER_FN_DECL_VAL"
}

/// Top-level `Stmt::FnDecl` indices in `body` whose materialization can safely
/// be deferred from function entry to right before their earliest referencing
/// top-level statement (`fn_idx -> emit_before_stmt_idx`), unlocking direct
/// value capture (`Upvals::Vals`) of earlier top-level `const` bindings.
///
/// Only defers when the declaration's name is uniquely bound in `body`, not
/// referenced by itself or any sibling top-level `FnDecl`, first referenced at
/// some `first_use > 0`, and actually reads at least one captured top-level
/// `const` declared strictly before `first_use`.
#[inline(never)]
fn insert_const_at<'a>(
    map: &mut rustc_hash::FxHashMap<&'a str, u32>,
    name: &'a str,
    idx: u32,
) {
    map.entry(name).or_insert(idx);
}

#[inline(never)]
fn insert_str_set<'a>(set: &mut FxHashSet<&'a str>, name: &'a str) -> bool {
    set.insert(name)
}

#[inline(never)]
fn for_each_fn_free(f: &Function, visit: &mut dyn FnMut(&str) -> bool) {
    let hit = memo_for_each(f, (f.span.start, f.span.end), 0, |name| visit(name));
    if !hit {
        let mut fn_free = Names::default();
        fn_node_free(f, &mut fn_free);
        for name in fn_free {
            if !visit(&name) {
                break;
            }
        }
    }
}

#[inline(never)]
pub fn deferred_fn_decls(
    params_ast: Option<&Params>,
    self_name: Option<&str>,
    body: &[Stmt],
    captured: &HashSet<String>,
) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    if !defer_fn_decl_val_enabled()
        || captured.is_empty()
        || !params_ast.is_some_and(|p| p.simple)
        || body.len() <= 1
        || body.len() > 512
    {
        return out;
    }
    let has_fn = body.iter().any(|s| matches!(s, Stmt::FnDecl(f) if f.name.is_some()));
    if !has_fn {
        return out;
    }
    let pre_cap = pre_capture_val_upval_enabled();
    let mut const_at: rustc_hash::FxHashMap<&str, u32> = rustc_hash::FxHashMap::default();
    let mut tmp: Vec<&str> = Vec::new();
    for (idx, s) in body.iter().enumerate() {
        let idx_u32 = idx as u32;
        if let Stmt::VarDecl(d) = s {
            if d.kind == VarKind::Const {
                for decl in &d.decls {
                    if decl.init.is_none() {
                        continue;
                    }
                    if let Pattern::Ident(n) = &decl.id {
                        let ns: &str = n;
                        if captured.contains(ns) {
                            insert_const_at(&mut const_at, ns, idx_u32);
                        }
                    } else if pre_cap {
                        tmp.clear();
                        pattern_ident_strs(&decl.id, &mut tmp);
                        for &ns in &tmp {
                            if captured.contains(ns) {
                                insert_const_at(&mut const_at, ns, idx_u32);
                            }
                        }
                    }
                }
            }
        }
    }
    if const_at.is_empty() || body.iter().any(late_box_blocked) {
        return out;
    }
    let mut counts: rustc_hash::FxHashMap<&str, u32> = rustc_hash::FxHashMap::default();
    let mut valid_lex: FxHashSet<&str> = FxHashSet::default();
    if let Some(sn) = self_name {
        bump_decl_name(&mut counts, sn);
    }
    if let Some(pa) = params_ast {
        for item in &pa.items {
            bump_pat_decls(item, &mut counts, None, &mut tmp);
        }
    }
    count_own_decls_stmts(body, true, &mut counts, &mut valid_lex, &mut tmp);

    // Pre-collect top-level `FnDecl` names so sibling-reference tracking borrows
    // `&str` from `body` instead of cloning every identifier into a `String` set.
    let mut all_fn_names: FxHashSet<&str> = FxHashSet::default();
    for s in body {
        if let Stmt::FnDecl(f) = s {
            if let Some(fname) = f.name.as_deref() {
                insert_str_set(&mut all_fn_names, fname);
            }
        }
    }
    let mut referenced_fns: FxHashSet<&str> = FxHashSet::default();
    let mut fn_const_min: Vec<(u32, &str, u32)> = Vec::new();
    for (fi, s) in body.iter().enumerate() {
        let Stmt::FnDecl(f) = s else {
            continue;
        };
        let mut min_ci = u32::MAX;
        for_each_fn_free(f, &mut |name| {
            if let Some(&fname) = all_fn_names.get(name) {
                insert_str_set(&mut referenced_fns, fname);
            }
            if let Some(&ci) = const_at.get(name) {
                if ci < min_ci {
                    min_ci = ci;
                }
            }
            true
        });
        if let Some(fname) = f.name.as_deref() {
            if min_ci < u32::MAX
                && counts.get(fname).copied() == Some(1)
                && self_name != Some(fname)
                && !matches!(fname, "undefined" | "NaN" | "Infinity")
            {
                fn_const_min.push((fi as u32, fname, min_ci));
            }
        }
    }
    fn_const_min.retain(|&(_, fname, _)| !referenced_fns.contains(fname));
    if fn_const_min.is_empty() {
        return out;
    }

    // Find earliest non-`FnDecl` statement referencing each candidate `fname`.
    let mut first_use: Vec<u32> = vec![u32::MAX; fn_const_min.len()];
    let mut remaining = fn_const_min.len();
    let mut refs = Names::default();
    for (si, s) in body.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        if matches!(s, Stmt::FnDecl(_)) {
            continue;
        }
        refs.clear();
        stmt_refs(s, &mut refs, false);
        for (k, &(_, fname, _)) in fn_const_min.iter().enumerate() {
            if first_use[k] == u32::MAX && refs.contains(fname) {
                first_use[k] = si as u32;
                remaining -= 1;
            }
        }
    }
    for (k, &(fi, _, min_ci)) in fn_const_min.iter().enumerate() {
        let fu = first_use[k];
        if fu != u32::MAX && fu > 0 && min_ci < fu {
            out.push((fi, fu));
        }
    }
    out
}

fn pattern_ident_strs<'a>(pat: &'a Pattern, out: &mut Vec<&'a str>) {
    match pat {
        Pattern::Ident(n) => out.push(&**n),
        Pattern::Array(els) => {
            for el in els.iter().flatten() {
                pattern_ident_strs(&el.pat, out);
            }
        }
        Pattern::Object { props, rest } => {
            for pr in props {
                pattern_ident_strs(&pr.value, out);
            }
            if let Some(r) = rest {
                pattern_ident_strs(r, out);
            }
        }
        Pattern::Assign { left, .. } => pattern_ident_strs(left, out),
        Pattern::Rest(inner) => pattern_ident_strs(inner, out),
    }
}

fn pattern_has_any_captured(pat: &Pattern, captured: &HashSet<String>) -> bool {
    match pat {
        Pattern::Ident(n) => captured.contains(&**n),
        Pattern::Array(els) => els
            .iter()
            .flatten()
            .any(|el| pattern_has_any_captured(&el.pat, captured)),
        Pattern::Object { props, rest } => {
            props
                .iter()
                .any(|pr| pattern_has_any_captured(&pr.value, captured))
                || rest
                    .as_deref()
                    .is_some_and(|r| pattern_has_any_captured(r, captured))
        }
        Pattern::Assign { left, .. } => pattern_has_any_captured(left, captured),
        Pattern::Rest(inner) => pattern_has_any_captured(inner, captured),
    }
}

#[inline(never)]
fn bump_decl_name<'a>(counts: &mut rustc_hash::FxHashMap<&'a str, u32>, name: &'a str) {
    *counts.entry(name).or_insert(0) += 1;
}

#[inline(never)]
fn bump_pat_decls<'a>(
    pat: &'a Pattern,
    counts: &mut rustc_hash::FxHashMap<&'a str, u32>,
    mut valid_lex: Option<&mut FxHashSet<&'a str>>,
    tmp: &mut Vec<&'a str>,
) {
    tmp.clear();
    pattern_ident_strs(pat, tmp);
    for &n in tmp.iter() {
        bump_decl_name(counts, n);
        if let Some(vl) = valid_lex.as_deref_mut() {
            insert_str_set(vl, n);
        }
    }
}

#[inline(never)]
fn mark_uninit_closure_refs<'a>(
    arg: &'a Expr,
    cands: &FxHashSet<&'a str>,
    initialized: &FxHashSet<&'a str>,
    bad: &mut FxHashSet<&'a str>,
) {
    for name in closure_free_names(arg) {
        if let Some(&cand) = cands.get(name.as_str()) {
            if !initialized.contains(cand) {
                insert_str_set(bad, cand);
            }
        }
    }
}

fn count_own_decls_stmts<'a>(
    stmts: &'a [Stmt],
    in_block_slice: bool,
    counts: &mut rustc_hash::FxHashMap<&'a str, u32>,
    valid_lex: &mut FxHashSet<&'a str>,
    tmp: &mut Vec<&'a str>,
) {
    for s in stmts {
        count_own_decls_stmt(s, in_block_slice, counts, valid_lex, tmp);
    }
}

fn count_own_decls_stmt<'a>(
    s: &'a Stmt,
    in_block_slice: bool,
    counts: &mut rustc_hash::FxHashMap<&'a str, u32>,
    valid_lex: &mut FxHashSet<&'a str>,
    tmp: &mut Vec<&'a str>,
) {
    match s {
        Stmt::VarDecl(d) => {
            let allow_lex = in_block_slice && matches!(d.kind, VarKind::Let | VarKind::Const);
            for decl in &d.decls {
                let vl = if allow_lex { Some(&mut *valid_lex) } else { None };
                bump_pat_decls(&decl.id, counts, vl, tmp);
            }
        }
        Stmt::FnDecl(f) => {
            if let Some(n) = &f.name {
                bump_decl_name(counts, n);
            }
        }
        Stmt::ClassDecl(c) => {
            if let Some(n) = &c.name {
                bump_decl_name(counts, n);
            }
        }
        Stmt::Block(b) => count_own_decls_stmts(b, true, counts, valid_lex, tmp),
        Stmt::If { cons, alt, .. } => {
            count_own_decls_stmt(cons, false, counts, valid_lex, tmp);
            if let Some(a) = alt {
                count_own_decls_stmt(a, false, counts, valid_lex, tmp);
            }
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { body, .. }
        | Stmt::With { body, .. } => count_own_decls_stmt(body, false, counts, valid_lex, tmp),
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init.as_deref() {
                for decl in &d.decls {
                    bump_pat_decls(&decl.id, counts, None, tmp);
                }
            }
            count_own_decls_stmt(body, false, counts, valid_lex, tmp);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                for decl in &d.decls {
                    bump_pat_decls(&decl.id, counts, None, tmp);
                }
            }
            count_own_decls_stmt(body, false, counts, valid_lex, tmp);
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            count_own_decls_stmts(block, true, counts, valid_lex, tmp);
            if let Some(h) = handler {
                if let Some(p) = &h.param {
                    bump_pat_decls(p, counts, None, tmp);
                }
                count_own_decls_stmts(&h.body, true, counts, valid_lex, tmp);
            }
            if let Some(fin) = finalizer {
                count_own_decls_stmts(fin, true, counts, valid_lex, tmp);
            }
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                // Keep bare `switch` case slices non-eligible so cross-case jumps
                // cannot bypass a lexical declaration; braced `case X: { ... }`
                // enters `Stmt::Block` with `in_block_slice = true`.
                count_own_decls_stmts(&c.body, false, counts, valid_lex, tmp);
            }
        }
        _ => {}
    }
}

fn check_late_lex_slice<'a>(
    stmts: &'a [Stmt],
    in_block_slice: bool,
    cands: &FxHashSet<&'a str>,
    initialized: &mut FxHashSet<&'a str>,
    bad: &mut FxHashSet<&'a str>,
    tmp: &mut Vec<&'a str>,
) {
    let mut slice_added: Vec<&'a str> = Vec::new();
    let mut seen_refs = Names::default();
    for s in stmts {
        if bad.len() == cands.len() {
            break;
        }
        match s {
            Stmt::VarDecl(d) if in_block_slice && matches!(d.kind, VarKind::Let | VarKind::Const) => {
                for decl in &d.decls {
                    if let Some(init) = &decl.init {
                        expr_refs(init, &mut seen_refs);
                    }
                    pattern_init_refs(&decl.id, &mut seen_refs);
                    tmp.clear();
                    pattern_ident_strs(&decl.id, tmp);
                    for &leaf in tmp.iter() {
                        if let Some(&cand) = cands.get(leaf) {
                            if seen_refs.contains(cand) {
                                insert_str_set(bad, cand);
                            } else if insert_str_set(initialized, cand) {
                                slice_added.push(cand);
                            }
                        }
                    }
                }
            }
            Stmt::Return(Some(arg @ (Expr::Function(_) | Expr::Arrow(_)))) => {
                mark_uninit_closure_refs(arg, cands, initialized, bad);
                expr_refs(arg, &mut seen_refs);
            }
            _ => {
                check_late_lex_stmt(s, cands, initialized, bad, tmp);
                stmt_refs(s, &mut seen_refs, false);
            }
        }
    }
    for leaf in slice_added {
        initialized.remove(leaf);
    }
}

fn check_late_lex_stmt<'a>(
    s: &'a Stmt,
    cands: &FxHashSet<&'a str>,
    initialized: &mut FxHashSet<&'a str>,
    bad: &mut FxHashSet<&'a str>,
    tmp: &mut Vec<&'a str>,
) {
    match s {
        Stmt::Block(b) => check_late_lex_slice(b, true, cands, initialized, bad, tmp),
        Stmt::If { cons, alt, .. } => {
            check_late_lex_stmt(cons, cands, initialized, bad, tmp);
            if let Some(a) = alt {
                check_late_lex_stmt(a, cands, initialized, bad, tmp);
            }
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { body, .. }
        | Stmt::For { body, .. }
        | Stmt::ForIn { body, .. }
        | Stmt::ForOf { body, .. } => check_late_lex_stmt(body, cands, initialized, bad, tmp),
        Stmt::Try { block, handler, .. } => {
            check_late_lex_slice(block, true, cands, initialized, bad, tmp);
            if let Some(h) = handler {
                check_late_lex_slice(&h.body, true, cands, initialized, bad, tmp);
            }
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                check_late_lex_slice(&c.body, false, cands, initialized, bad, tmp);
            }
        }
        Stmt::Return(Some(arg @ (Expr::Function(_) | Expr::Arrow(_)))) => {
            mark_uninit_closure_refs(arg, cands, initialized, bad);
        }
        _ => {}
    }
}

/// The captured bindings that only closures RETURNED directly
/// (`return function () {…}`, `return () => …`) capture, and so can stay
/// plain registers until that `return` boxes them. Nothing in the function
/// reads or writes them once a returned closure is made, so a cell made right
/// before the closure holds the binding's last value and is its only copy from
/// then on, and a call that returns some other way allocates no cell at all.
/// (`_createForOfIteratorHelperLoose`'s array fallback captures `r` and `o`:
/// boxing them at entry cost every for-of loop two allocations it then threw
/// away.)
///
/// Parameters and `var`s qualify when unshadowed, and (when
/// `pre_capture_val_upval_enabled()` is on) unique `let`/`const` declarations
/// inside the function body or a block scope that are strictly initialized
/// before every direct-return closure capturing them. Everything in a body
/// with a `finally`, a `using` or a `with` stays boxed. The caller leaves out
/// generators, async functions, and bodies that direct-eval or name `arguments`.
#[inline(never)]
pub fn late_box_names(
    params_ast: Option<&Params>,
    body: &[Stmt],
    captured: &HashSet<String>,
) -> HashSet<String> {
    if captured.is_empty() || body.iter().any(late_box_blocked) {
        return HashSet::default();
    }
    let mut kept = Names::default();
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        let cap_filter: Names<'_> = captured.iter().map(String::as_str).collect();
        memo::with_lazy_filter(&cap_filter, || {
            params_nested_free(params_ast, &mut kept);
            for s in body {
                collect_nested_free_in(s, &mut kept, true);
            }
        });
    }
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    {
        params_nested_free(params_ast, &mut kept);
        for s in body {
            collect_nested_free_in(s, &mut kept, true);
        }
    }
    let mut lexical = Names::default();
    for s in body {
        collect_lexical_stmt(s, &mut lexical);
    }
    let mut out: HashSet<String> = captured
        .iter()
        .filter(|n| !kept.contains(n.as_str()) && !lexical.contains(n.as_str()))
        .cloned()
        .collect();
    if pre_capture_val_upval_enabled()
        && params_ast.is_some_and(|p| p.simple)
        && body.len() <= 512
        && captured
            .iter()
            .any(|n| !kept.contains(n.as_str()) && lexical.contains(n.as_str()))
    {
        let mut counts: rustc_hash::FxHashMap<&str, u32> = rustc_hash::FxHashMap::default();
        let mut valid_lex: FxHashSet<&str> = FxHashSet::default();
        let mut tmp: Vec<&str> = Vec::new();
        if let Some(pa) = params_ast {
            for item in &pa.items {
                bump_pat_decls(item, &mut counts, None, &mut tmp);
            }
        }
        count_own_decls_stmts(body, true, &mut counts, &mut valid_lex, &mut tmp);
        let mut cands: FxHashSet<&str> = FxHashSet::default();
        for n in captured {
            let ns = n.as_str();
            if !kept.contains(ns)
                && lexical.contains(ns)
                && !matches!(ns, "undefined" | "NaN" | "Infinity")
                && counts.get(ns).copied() == Some(1)
                && valid_lex.contains(ns)
            {
                insert_str_set(&mut cands, ns);
            }
        }
        if !cands.is_empty() {
            let mut initialized: FxHashSet<&str> = FxHashSet::default();
            let mut bad: FxHashSet<&str> = FxHashSet::default();
            check_late_lex_slice(body, true, &cands, &mut initialized, &mut bad, &mut tmp);
            for ns in cands {
                if !bad.contains(ns) {
                    out.insert(ns.to_string());
                }
            }
        }
    }
    out
}

/// The captured parameters a nested function can capture BY VALUE: never
/// written or declared again anywhere in the function (nor in anything nested
/// in it), captured only by function and arrow EXPRESSIONS, which the compiler
/// makes on the spot. Such a parameter stays a plain register, and each of
/// those closures gets a cell of its own holding the value right before it is
/// made: the binding never changes, so every copy reads what the shared cell
/// would have, and a call that makes no closure makes no cell. Declarations,
/// classes and object accessors capture through other paths, so a name they
/// capture is left out. Non-simple parameters have a narrower check below
/// (a default could capture a parameter not yet bound). Reject a body with a
/// `with`. The caller leaves out scripts, generators, async functions and
/// bodies that direct-eval or name `arguments`, as for `late_box_names`.
#[inline(never)]
pub fn copy_box_names(
    params: &[String],
    params_ast: Option<&Params>,
    body: &[Stmt],
    captured: &HashSet<String>,
    deferred_fns: &[(u32, u32)],
) -> HashSet<String> {
    if body.len() > 512 || captured.is_empty() {
        return HashSet::default();
    }
    let Some(pa) = params_ast else { return HashSet::default() };
    if !pa.simple {
        return object_param_copies(pa, body, captured);
    }
    let mut targets: Vec<&str> = Vec::new();
    for p in params {
        if captured.contains(p.as_str()) && !targets.contains(&p.as_str()) {
            targets.push(p.as_str());
        }
    }
    // Also admit top-level `const x = init;` (and, when enabled, destructured
    // `const { a, b } = init;` / `const [a, b] = init;`) bindings in `body` that
    // are captured, never referenced at or before their own declaration (so no
    // closure can observe them in TDZ), and never written/redeclared/blocked.
    let pre_cap = pre_capture_val_upval_enabled();
    let mut const_decl_at: rustc_hash::FxHashMap<&str, u32> = rustc_hash::FxHashMap::default();
    let has_const_candidate = body.iter().any(|s| {
        matches!(
            s,
            Stmt::VarDecl(d)
                if d.kind == VarKind::Const
                    && d.decls.iter().any(|decl| {
                        decl.init.is_some()
                            && (matches!(&decl.id, Pattern::Ident(n) if captured.contains(&**n))
                                || (pre_cap && pattern_has_any_captured(&decl.id, captured)))
                    })
        )
    });
    if has_const_candidate {
        let mut seen_refs = Names::default();
        let mut leaves: Vec<&str> = Vec::new();
        for (idx, s) in body.iter().enumerate() {
            let idx_u32 = idx as u32;
            if let Stmt::VarDecl(d) = s {
                if d.kind == VarKind::Const {
                    for decl in &d.decls {
                        if let Some(init) = &decl.init {
                            expr_refs(init, &mut seen_refs);
                        }
                        if let Pattern::Ident(name) = &decl.id {
                            let ns: &str = name;
                            if decl.init.is_some()
                                && captured.contains(ns)
                                && !targets.contains(&ns)
                                && !seen_refs.contains(ns)
                            {
                                targets.push(ns);
                                insert_const_at(&mut const_decl_at, ns, idx_u32);
                            }
                        } else {
                            pattern_init_refs(&decl.id, &mut seen_refs);
                            if pre_cap && decl.init.is_some() {
                                leaves.clear();
                                pattern_ident_strs(&decl.id, &mut leaves);
                                for &ns in &leaves {
                                    if captured.contains(ns)
                                        && !targets.contains(&ns)
                                        && !seen_refs.contains(ns)
                                        && !matches!(ns, "undefined" | "NaN" | "Infinity")
                                        && leaves.iter().filter(|&&x| x == ns).count() == 1
                                    {
                                        targets.push(ns);
                                        insert_const_at(&mut const_decl_at, ns, idx_u32);
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
            }
            stmt_refs(s, &mut seen_refs, false);
        }
    }
    if targets.is_empty() {
        return HashSet::default();
    }
    let mut scan = WriteScan::new(&targets);
    for (idx, s) in body.iter().enumerate() {
        let idx_u32 = idx as u32;
        if let Stmt::VarDecl(d) = s {
            if d.kind == VarKind::Const && !const_decl_at.is_empty() {
                for decl in &d.decls {
                    if scan.done() {
                        return HashSet::default();
                    }
                    if let Pattern::Ident(n) = &decl.id {
                        if const_decl_at.get(&**n).copied() != Some(idx_u32) {
                            scan.mark(n);
                        }
                    } else if pre_cap {
                        scan.pattern_skip_own(&decl.id, &const_decl_at, idx_u32);
                    } else {
                        scan.pattern(&decl.id);
                    }
                    if let Some(i) = &decl.init {
                        scan.expr(i);
                    }
                }
                continue;
            }
        }
        if let Stmt::FnDecl(f) = s {
            // Top-level hoisted `Stmt::FnDecl` runs at function entry (or at
            // `emit_at` when deferred by `deferred_fn_decls`), AFTER simple
            // parameters and any `const` declared at `ci < emit_at` are bound.
            // Block any `const_decl_at` target with `ci >= emit_at` (still in
            // TDZ when materialized), and still scan writes/shadowing/nested
            // blocked forms via `scan.function(f)`.
            if !const_decl_at.is_empty() {
                let emit_at = deferred_fns
                    .iter()
                    .find(|&&(fi, _)| fi == idx_u32)
                    .map_or(0, |&(_, at)| at);
                for_each_fn_free(f, &mut |name| {
                    if const_decl_at.get(name).is_some_and(|&ci| ci >= emit_at) {
                        scan.mark(name);
                    }
                    !scan.done()
                });
            }
            scan.function(f);
            if scan.done() {
                return HashSet::default();
            }
            continue;
        }
        scan.stmt(s);
        if scan.done() {
            return HashSet::default();
        }
    }
    scan.into_remaining()
}

env_off_switch! {
    fn object_param_copies_enabled() = "ZIPP_NO_OBJECT_PARAM_COPIES"
}

/// A flat object parameter with fixed keys runs no initializer or computed
/// expression in the parameter scope. Property getters still run in order
/// during binding. Only a later closure in the body can see the local, so
/// an unwritten binding can use the same capture path as a simple parameter.
#[inline(never)]
fn object_param_copies(pa: &Params, body: &[Stmt], captured: &HashSet<String>) -> HashSet<String> {
    if !object_param_copies_enabled() || !pre_capture_val_upval_enabled() {
        return HashSet::default();
    }
    let mut targets: Vec<&str> = Vec::new();
    for item in &pa.items {
        match item {
            Pattern::Ident(_) => {}
            Pattern::Object { props, rest: None } => {
                for prop in props {
                    let (PropKey::Ident(_), Pattern::Ident(name)) = (&prop.key, &prop.value) else {
                        return HashSet::default();
                    };
                    if captured.contains(&**name) {
                        targets.push(name);
                    }
                }
            }
            _ => return HashSet::default(),
        }
    }
    if targets.is_empty() {
        return HashSet::default();
    }
    let mut scan = WriteScan::new(&targets);
    scan.stmts(body);
    scan.into_remaining()
}

/// Whether nothing in `body` can write a parameter of `params`, or binds its
/// name again (`WriteScan`).
#[inline(never)]
pub fn never_written(params: &[String], body: &[Stmt]) -> bool {
    if params.is_empty() {
        return true;
    }
    let targets: Vec<&str> = params.iter().map(String::as_str).collect();
    let mut scan = WriteScan::new(&targets);
    scan.stmts(body);
    let left = scan.into_remaining();
    params.iter().all(|p| left.contains(p))
}

#[inline(never)]
fn write_scan_expr(targets: &[&str], expr: &Expr) -> HashSet<String> {
    if targets.is_empty() {
        return HashSet::default();
    }
    let mut scan = WriteScan::new(targets);
    scan.expr(expr);
    scan.into_remaining()
}

/// Expression-bodied arrow counterpart of [`copy_box_names`] (e.g. `a => b => a + b`).
pub fn copy_box_names_expr(
    params: &[String],
    params_ast: Option<&Params>,
    expr: &Expr,
    captured: &HashSet<String>,
) -> HashSet<String> {
    if !params_ast.is_some_and(|p| p.simple) || captured.is_empty() {
        return HashSet::default();
    }
    let mut targets: Vec<&str> = Vec::new();
    for p in params {
        if captured.contains(p.as_str()) && !targets.contains(&p.as_str()) {
            targets.push(p.as_str());
        }
    }
    write_scan_expr(&targets, expr)
}

/// Subset of `late_boxed` names captured by a directly returned closure `arg`
/// that are never written, shadowed, or captured by a blocked nested form
/// (`FnDecl`/`Class`/`ObjectMember`/`with`) anywhere inside `arg`. Those
/// bindings can be captured by direct value (`Upvals::Vals`) with zero cells.
pub fn late_box_val_names(arg: &Expr, names: &[String]) -> HashSet<String> {
    if names.is_empty() {
        return HashSet::default();
    }
    let targets: Vec<&str> = names.iter().map(String::as_str).collect();
    write_scan_expr(&targets, arg)
}

/// [`copy_box_names`]' walk: eliminates any candidate parameter in `targets`
/// that is written (an assignment, update or for-in/of target, at any depth),
/// declared (a `var`/`let`/`const`, a function, class or catch binding, a
/// parameter of a nested function, an import) anywhere in a body, or captured
/// by a nested function that is not a function/arrow expression, or invalidated
/// by a `with` statement. Stops immediately once every candidate is ruled out.
struct WriteScan<'t> {
    targets: &'t [&'t str],
    /// Bit `i` is 1 while `targets[i]` is still a viable copy-box candidate.
    remaining: u64,
    /// Conservative bitset of `name.len().min(63)` over all initial targets
    /// for 2-cycle early rejection in `mark()`.
    len_mask: u64,
    /// Overflow set for functions with > 64 distinct captured parameters.
    overflow: FxHashSet<&'t str>,
    with_seen: bool,
}

impl<'t> WriteScan<'t> {
    fn new(targets: &'t [&'t str]) -> Self {
        let n_inline = targets.len().min(64);
        let remaining = if n_inline == 64 {
            u64::MAX
        } else {
            (1u64 << n_inline) - 1
        };
        let mut len_mask = 0u64;
        for &name in targets {
            len_mask |= 1u64 << name.len().min(63);
        }
        let mut overflow = FxHashSet::default();
        if targets.len() > 64 {
            for &name in &targets[64..] {
                overflow.insert(name);
            }
        }
        Self {
            targets,
            remaining,
            len_mask,
            overflow,
            with_seen: false,
        }
    }

    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    fn remaining_names(&self) -> Names<'t> {
        let mut out = Names::default();
        let mut m = self.remaining;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            out.insert(self.targets[i]);
        }
        for &name in &self.overflow {
            out.insert(name);
        }
        out
    }

    #[inline]
    fn done(&self) -> bool {
        self.with_seen || (self.remaining == 0 && self.overflow.is_empty())
    }

    #[inline]
    fn mark(&mut self, name: &str) {
        if (self.len_mask & (1u64 << name.len().min(63))) == 0 {
            return;
        }
        let mut m = self.remaining;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            if self.targets[i] == name {
                self.remaining &= !(1u64 << i);
            }
        }
        if !self.overflow.is_empty() {
            self.overflow.remove(name);
        }
    }

    fn into_remaining(self) -> HashSet<String> {
        if self.with_seen {
            return HashSet::default();
        }
        let mut out = HashSet::default();
        let mut m = self.remaining;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            out.insert(self.targets[i].to_string());
        }
        for name in self.overflow {
            out.insert(name.to_string());
        }
        out
    }

    fn stmts(&mut self, v: &[Stmt]) {
        for s in v {
            if self.done() {
                return;
            }
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        if self.done() {
            return;
        }
        match s {
            Stmt::Block(v) => self.stmts(v),
            Stmt::Empty | Stmt::Debugger | Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::Expr(e) | Stmt::Throw(e) => self.expr(e),
            Stmt::Return(e) => {
                if let Some(e) = e {
                    self.expr(e);
                }
            }
            Stmt::If { test, cons, alt } => {
                self.expr(test);
                self.stmt(cons);
                if let Some(a) = alt {
                    self.stmt(a);
                }
            }
            Stmt::While { test, body } | Stmt::DoWhile { body, test } => {
                self.expr(test);
                self.stmt(body);
            }
            Stmt::For { init, test, update, body } => {
                match init.as_deref() {
                    Some(ForInit::Var(d)) => self.var_decl(d),
                    Some(ForInit::Expr(e)) => self.expr(e),
                    None => {}
                }
                if let Some(t) = test {
                    self.expr(t);
                }
                if let Some(u) = update {
                    self.expr(u);
                }
                self.stmt(body);
            }
            Stmt::ForIn { left, right, body } | Stmt::ForOf { left, right, body, .. } => {
                match left {
                    ForTarget::Var(d) => self.var_decl(d),
                    ForTarget::Target(t) => self.target(t),
                }
                self.expr(right);
                self.stmt(body);
            }
            Stmt::Switch { disc, cases } => {
                self.expr(disc);
                for c in cases {
                    if self.done() {
                        return;
                    }
                    if let Some(t) = &c.test {
                        self.expr(t);
                    }
                    self.stmts(&c.body);
                }
            }
            Stmt::Try { block, handler, finalizer } => {
                self.stmts(block);
                if let Some(h) = handler {
                    if self.done() {
                        return;
                    }
                    if let Some(p) = &h.param {
                        self.pattern(p);
                    }
                    self.stmts(&h.body);
                }
                if let Some(f) = finalizer {
                    self.stmts(f);
                }
            }
            Stmt::Labeled { body, .. } => self.stmt(body),
            Stmt::With { .. } => {
                self.with_seen = true;
            }
            Stmt::VarDecl(d) => self.var_decl(d),
            Stmt::FnDecl(f) => self.blocked_function(f),
            Stmt::ClassDecl(c) => self.blocked_class(c),
            Stmt::Import(i) => {
                for sp in &i.specifiers {
                    match sp {
                        ImportSpecifier::Default(n) | ImportSpecifier::Namespace(n) => {
                            self.mark(n);
                        }
                        ImportSpecifier::Named { local, .. } => {
                            self.mark(local);
                        }
                    }
                }
            }
            Stmt::Export(e) => match &**e {
                ExportDecl::Decl(s) => self.stmt(s),
                ExportDecl::Default(ExportDefault::Expr(e)) => self.expr(e),
                ExportDecl::Default(ExportDefault::Function(f)) => self.blocked_function(f),
                ExportDecl::Default(ExportDefault::Class(c)) => self.blocked_class(c),
                ExportDecl::Named { .. } | ExportDecl::All { .. } => {}
            },
        }
    }

    fn var_decl(&mut self, d: &crate::parse::ast::VarDecl) {
        for decl in &d.decls {
            if self.done() {
                return;
            }
            self.pattern(&decl.id);
            if let Some(i) = &decl.init {
                self.expr(i);
            }
        }
    }

    /// A binding pattern: every name it binds is a declaration.
    fn pattern(&mut self, p: &Pattern) {
        if self.done() {
            return;
        }
        match p {
            Pattern::Ident(n) => self.mark(n),
            Pattern::Array(els) => {
                for el in els.iter().flatten() {
                    if self.done() {
                        return;
                    }
                    self.pattern(&el.pat);
                }
            }
            Pattern::Object { props, rest } => {
                for pr in props {
                    if self.done() {
                        return;
                    }
                    self.prop_key(&pr.key);
                    self.pattern(&pr.value);
                }
                if let Some(r) = rest {
                    self.pattern(r);
                }
            }
            Pattern::Assign { left, right } => {
                self.pattern(left);
                self.expr(right);
            }
            Pattern::Rest(p) => self.pattern(p),
        }
    }

    /// Like [`Self::pattern`], scanning computed keys and default expressions
    /// normally while skipping `mark()` on leaves whose own `const` declaration
    /// is at `idx`.
    fn pattern_skip_own(
        &mut self,
        p: &Pattern,
        own: &rustc_hash::FxHashMap<&str, u32>,
        idx: u32,
    ) {
        if self.done() {
            return;
        }
        match p {
            Pattern::Ident(n) => {
                if own.get(&**n).copied() != Some(idx) {
                    self.mark(n);
                }
            }
            Pattern::Array(els) => {
                for el in els.iter().flatten() {
                    if self.done() {
                        return;
                    }
                    self.pattern_skip_own(&el.pat, own, idx);
                }
            }
            Pattern::Object { props, rest } => {
                for pr in props {
                    if self.done() {
                        return;
                    }
                    self.prop_key(&pr.key);
                    self.pattern_skip_own(&pr.value, own, idx);
                }
                if let Some(r) = rest {
                    self.pattern_skip_own(r, own, idx);
                }
            }
            Pattern::Assign { left, right } => {
                self.pattern_skip_own(left, own, idx);
                self.expr(right);
            }
            Pattern::Rest(p) => self.pattern_skip_own(p, own, idx),
        }
    }

    fn target(&mut self, t: &Target) {
        if self.done() {
            return;
        }
        match t {
            Target::Ident { name, .. } => self.mark(name),
            Target::Member(m) => self.member(m),
            Target::Call(c) => self.call(c),
            Target::Array(els) => {
                for el in els.iter().flatten() {
                    if self.done() {
                        return;
                    }
                    self.target(&el.target);
                    if let Some(d) = &el.default {
                        self.expr(d);
                    }
                }
            }
            Target::Object { props, rest } => {
                for p in props {
                    if self.done() {
                        return;
                    }
                    self.prop_key(&p.key);
                    self.target(&p.target);
                    if let Some(d) = &p.default {
                        self.expr(d);
                    }
                }
                if let Some(r) = rest {
                    self.target(r);
                }
            }
        }
    }

    fn prop_key(&mut self, k: &PropKey) {
        match k {
            PropKey::Computed(e) => self.expr(e),
            PropKey::Ident(_) | PropKey::Str(_) | PropKey::Num(_) | PropKey::Private(_) => {}
        }
    }

    fn member(&mut self, m: &Member) {
        self.expr(&m.object);
        if let MemberProp::Computed(k) = &m.prop {
            self.expr(k);
        }
    }

    fn call(&mut self, c: &crate::parse::ast::CallExpr) {
        self.expr(&c.callee);
        self.args(&c.args);
    }

    fn args(&mut self, args: &[Arg]) {
        for a in args {
            if self.done() {
                return;
            }
            match a {
                Arg::Expr(e) | Arg::Spread(e) => self.expr(e),
            }
        }
    }

    /// A function or arrow EXPRESSION's insides (its own name and parameters
    /// count as declarations).
    fn function(&mut self, f: &Function) {
        if self.done() {
            return;
        }
        if let Some(n) = &f.name {
            self.mark(n);
            if self.done() {
                return;
            }
        }
        for p in &f.params.items {
            self.pattern(p);
            if self.done() {
                return;
            }
        }
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if let Some(span) = f.body.lazy_span() {
            // SAFETY: slices are only compared against `self.targets` and never escape.
            unsafe {
                memo::scan_source_idents(span, |ident| {
                    self.mark(ident);
                    !self.done()
                });
            }
            return;
        }
        self.stmts(&f.body.stmts);
    }

    /// A nested function some other path makes (a declaration, a method, an
    /// accessor): what it captures is blocked, and its insides are walked.
    fn blocked_function(&mut self, f: &Function) {
        if self.done() {
            return;
        }
        // A pre-parser-skipped function body is scanned directly for every
        // identifier in `self.function(f)` (which is a superset of its free
        // vars, plus its name and params), avoiding an unfiltered `fn_node_free`
        // HashSet build and double source scan.
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if f.body.lazy_span().is_some() {
            self.function(f);
            return;
        }
        let hit = memo_for_each(f, (f.span.start, f.span.end), 0, |name| {
            self.mark(name);
            !self.done()
        });
        if !hit {
            let mut tmp = Names::default();
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            {
                let filter = self.remaining_names();
                memo::with_lazy_filter(&filter, || fn_node_free(f, &mut tmp));
            }
            #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
            fn_node_free(f, &mut tmp);
            for name in tmp {
                self.mark(&name);
                if self.done() {
                    return;
                }
            }
        }
        if self.done() {
            return;
        }
        self.function(f);
    }

    fn blocked_class(&mut self, c: &Class) {
        if self.done() {
            return;
        }
        let mut tmp = Names::default();
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        {
            let filter = self.remaining_names();
            memo::with_lazy_filter(&filter, || class_free(c, &mut tmp));
        }
        #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
        class_free(c, &mut tmp);
        for name in tmp {
            self.mark(&name);
            if self.done() {
                return;
            }
        }
        if let Some(n) = &c.name {
            self.mark(n);
            if self.done() {
                return;
            }
        }
        for d in &c.decorators {
            self.expr(d);
            if self.done() {
                return;
            }
        }
        if let Some(s) = &c.superclass {
            self.expr(s);
            if self.done() {
                return;
            }
        }
        for m in &c.body {
            if self.done() {
                return;
            }
            match m {
                ClassMember::Method(m) => {
                    self.prop_key(&m.key);
                    for d in &m.decorators {
                        self.expr(d);
                    }
                    self.function(&m.func);
                }
                ClassMember::Field(f) => {
                    self.prop_key(&f.key);
                    if let Some(v) = &f.value {
                        self.expr(v);
                    }
                    for d in &f.decorators {
                        self.expr(d);
                    }
                    if let Some(a) = &f.accessor {
                        self.function(&a.getter);
                        self.function(&a.setter);
                    }
                }
                ClassMember::StaticBlock(v) => self.stmts(v),
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        if self.done() {
            return;
        }
        match e {
            Expr::Ident(_)
            | Expr::This
            | Expr::Super
            | Expr::Null
            | Expr::Bool(_)
            | Expr::Num(_)
            | Expr::BigInt(_)
            | Expr::Str(_)
            | Expr::Regex { .. }
            | Expr::NewTarget
            | Expr::ImportMeta => {}
            Expr::Array(els, _) => {
                for el in els.iter().flatten() {
                    if self.done() {
                        return;
                    }
                    match el {
                        ArrayElem::Expr(e) | ArrayElem::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Object(members, _) => {
                for m in members {
                    if self.done() {
                        return;
                    }
                    match m {
                        ObjectMember::Prop { key, value, init, .. } => {
                            self.prop_key(key);
                            self.expr(value);
                            if let Some(i) = init {
                                self.expr(i);
                            }
                        }
                        ObjectMember::Method { key, func }
                        | ObjectMember::Get { key, func }
                        | ObjectMember::Set { key, func } => {
                            self.prop_key(key);
                            self.blocked_function(func);
                        }
                        ObjectMember::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Template(t) => {
                for e in &t.exprs {
                    if self.done() {
                        return;
                    }
                    self.expr(e);
                }
            }
            Expr::TaggedTemplate { tag, quasi } => {
                self.expr(tag);
                for e in &quasi.exprs {
                    if self.done() {
                        return;
                    }
                    self.expr(e);
                }
            }
            Expr::Unary { arg, .. } => self.expr(arg),
            Expr::Update { target, .. } => self.target(target),
            Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::Assign { target, value, .. } => {
                self.target(target);
                self.expr(value);
            }
            Expr::Cond { test, cons, alt } => {
                self.expr(test);
                self.expr(cons);
                self.expr(alt);
            }
            Expr::Call(c) => self.call(c),
            Expr::New { callee, args, .. } => {
                self.expr(callee);
                self.args(args);
            }
            Expr::Member(m) => self.member(m),
            Expr::Chain(inner) => self.expr(inner),
            Expr::Seq(v) => {
                for e in v {
                    if self.done() {
                        return;
                    }
                    self.expr(e);
                }
            }
            Expr::Arrow(a) => {
                for p in &a.params.items {
                    self.pattern(p);
                    if self.done() {
                        return;
                    }
                }
                match &a.body {
                    ArrowBody::Expr(e) => self.expr(e),
                    ArrowBody::Block(b) => {
                        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                        if let Some(span) = b.lazy_span() {
                            // SAFETY: slices are only compared against `self.targets` and never escape.
                            unsafe {
                                memo::scan_source_idents(span, |ident| {
                                    self.mark(ident);
                                    !self.done()
                                });
                            }
                            return;
                        }
                        self.stmts(&b.stmts);
                    }
                }
            }
            Expr::Function(f) => self.function(f),
            Expr::Class(c) => self.blocked_class(c),
            Expr::Yield { arg, .. } => {
                if let Some(a) = arg {
                    self.expr(a);
                }
            }
            Expr::Await(a) => self.expr(a),
            Expr::PrivateIn { object, .. } => self.expr(object),
            Expr::ImportCall { spec, options, .. } => {
                self.expr(spec);
                if let Some(o) = options {
                    self.expr(o);
                }
            }
        }
    }
}

/// The names, among a function's simply declared `var`/`let`/`const`
/// bindings, that only ever hold a NUMBER, or `undefined`, `null` or a
/// boolean: every declaration initializer and every assignment stores such a
/// value, given that the names in the set hold one. `x++`, `x -= e` and the
/// other arithmetic compound assignments always store a number then (or
/// throw before storing), as do `x += e`, `x = e`, `x ||= e` with such an
/// `e`. Arithmetic over these values runs no user code and cannot throw (no
/// object to coerce, no BigInt to mix), which is what the compiler's
/// call-order proof needs to fuse `s.charCodeAt(i + 1)` (`provably_primitive`).
///
/// The walk covers this function's own code only. A nested function, arrow,
/// method or class body that writes one of the names makes it a captured
/// cell, which the caller never asks about. A name bound or written any other
/// way (a parameter or one of `excluded`, a destructuring pattern, a
/// for-in/of head, a function, class, catch or import binding, `using`) is
/// left out, and so is everything two bindings share a name with: the walk is
/// by name, so it judges every same-named binding of the function together.
pub fn numeric_locals(excluded: &[&str], params: Option<&Params>, body: &[Stmt]) -> HashSet<String> {
    let mut scan = NumScan::default();
    // Every name a parameter binds is left out (a body `var` of the same name
    // is the same binding), and its defaults are walked.
    for p in params.map_or(&[][..], |p| &p.items) {
        scan.bad_pattern(p);
    }
    for s in body {
        scan.stmt(s);
    }
    // Only a method call with a computed argument can use the answer.
    if !scan.wants || scan.declared.is_empty() {
        return HashSet::default();
    }
    // Sets of the walk's own hashed kind (`FxHashSet`): a sort of `&str` here
    // was a monomorphized slice sort, 3 KB of the WebAssembly module.
    let bad: FxHashSet<&str> = scan.bad.iter().copied().collect();
    let mut set: FxHashSet<&str> = scan
        .declared
        .iter()
        .copied()
        .filter(|n| !bad.contains(n) && !excluded.contains(n))
        .collect();
    // The greatest fixed point: drop every name with a write that is not a
    // number under the current set, until none drops. Each round drops one
    // name at least; a body that has not settled by the cap keeps none.
    for _ in 0..NUM_LOCAL_ROUNDS {
        if set.is_empty() {
            return HashSet::default();
        }
        let drop: Vec<&str> = scan
            .writes
            .iter()
            .filter(|(n, e)| set.contains(n) && !num_value(e, &set, NUM_EXPR_DEPTH))
            .map(|(n, _)| *n)
            .collect();
        if drop.is_empty() {
            return set.into_iter().map(str::to_owned).collect();
        }
        for n in drop {
            set.remove(n);
        }
    }
    HashSet::default()
}

/// [`numeric_locals`]' bound on its fixed-point rounds.
const NUM_LOCAL_ROUNDS: usize = 16;
/// [`num_value`]'s bound on expression depth.
const NUM_EXPR_DEPTH: u8 = 24;

/// Whether `e`'s value is a number, `undefined`, `null` or a boolean when
/// every name in `set` holds one (or `e` throws instead of producing a value).
fn num_value(e: &Expr, set: &FxHashSet<&str>, depth: u8) -> bool {
    use crate::parse::ast::{AssignOp, BinaryOp, UnaryOp};
    if depth == 0 {
        return false;
    }
    let d = depth - 1;
    match e {
        Expr::Num(_) | Expr::Bool(_) | Expr::Null => true,
        Expr::Ident(n) => set.contains(&**n),
        Expr::Unary { op, arg } => match op {
            // ToNumber, ToBoolean, `undefined`, a boolean.
            UnaryOp::Plus | UnaryOp::Not | UnaryOp::Void | UnaryOp::Delete => true,
            // A BigInt operand stays a BigInt.
            UnaryOp::Minus | UnaryOp::BitNot => num_value(arg, set, d),
            UnaryOp::Typeof => false,
        },
        Expr::Update { target, .. } => matches!(target, Target::Ident { name, .. } if set.contains(&**name)),
        Expr::Binary { op, left, right } => match op {
            // A string or an object on either side may concatenate.
            BinaryOp::Add => num_value(left, set, d) && num_value(right, set, d),
            // A number on one side: the other's ToNumeric is a number, or a
            // BigInt that throws the mixed-type TypeError.
            BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Rem
            | BinaryOp::Exp
            | BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr => num_value(left, set, d) || num_value(right, set, d),
            // Always a number (a BigInt operand throws), or a boolean.
            BinaryOp::UShr
            | BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::StrictEq
            | BinaryOp::StrictNotEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq
            | BinaryOp::In
            | BinaryOp::Instanceof => true,
        },
        Expr::Logical { left, right, .. } => num_value(left, set, d) && num_value(right, set, d),
        Expr::Cond { cons, alt, .. } => num_value(cons, set, d) && num_value(alt, set, d),
        Expr::Seq(v) => v.last().is_some_and(|x| num_value(x, set, d)),
        Expr::Assign { op: AssignOp::Assign, value, .. } => num_value(value, set, d),
        _ => false,
    }
}

/// [`numeric_locals`]' walk over one function's own code: its simple
/// declarations, the values written to them, and the names bound or written
/// any other way. Exhaustive over the tree, as [`WriteScan`] is, except that
/// it does not enter nested function bodies (see `numeric_locals`).
#[derive(Default)]
struct NumScan<'a> {
    declared: Vec<&'a str>,
    bad: Vec<&'a str>,
    writes: Vec<(&'a str, &'a Expr)>,
    /// A method call has an argument other than a name or a literal.
    wants: bool,
}

impl<'a> NumScan<'a> {
    fn stmts(&mut self, v: &'a [Stmt]) {
        for s in v {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &'a Stmt) {
        match s {
            Stmt::Block(v) => self.stmts(v),
            Stmt::Empty | Stmt::Debugger | Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::Expr(e) | Stmt::Throw(e) => self.expr(e),
            Stmt::Return(e) => {
                if let Some(e) = e {
                    self.expr(e);
                }
            }
            Stmt::If { test, cons, alt } => {
                self.expr(test);
                self.stmt(cons);
                if let Some(a) = alt {
                    self.stmt(a);
                }
            }
            Stmt::While { test, body } | Stmt::DoWhile { body, test } => {
                self.expr(test);
                self.stmt(body);
            }
            Stmt::For { init, test, update, body } => {
                match init.as_deref() {
                    Some(ForInit::Var(d)) => self.var_decl(d),
                    Some(ForInit::Expr(e)) => self.expr(e),
                    None => {}
                }
                if let Some(t) = test {
                    self.expr(t);
                }
                if let Some(u) = update {
                    self.expr(u);
                }
                self.stmt(body);
            }
            Stmt::ForIn { left, right, body } | Stmt::ForOf { left, right, body, .. } => {
                match left {
                    ForTarget::Var(d) => {
                        for decl in &d.decls {
                            self.bad_pattern(&decl.id);
                            if let Some(i) = &decl.init {
                                self.expr(i);
                            }
                        }
                    }
                    ForTarget::Target(t) => self.bad_target(t),
                }
                self.expr(right);
                self.stmt(body);
            }
            Stmt::Switch { disc, cases } => {
                self.expr(disc);
                for c in cases {
                    if let Some(t) = &c.test {
                        self.expr(t);
                    }
                    self.stmts(&c.body);
                }
            }
            Stmt::Try { block, handler, finalizer } => {
                self.stmts(block);
                if let Some(h) = handler {
                    if let Some(p) = &h.param {
                        self.bad_pattern(p);
                    }
                    self.stmts(&h.body);
                }
                if let Some(f) = finalizer {
                    self.stmts(f);
                }
            }
            Stmt::Labeled { body, .. } => self.stmt(body),
            Stmt::With { object, body } => {
                self.expr(object);
                self.stmt(body);
            }
            Stmt::VarDecl(d) => self.var_decl(d),
            Stmt::FnDecl(f) => self.nested_function(f),
            Stmt::ClassDecl(c) => self.class(c),
            Stmt::Import(i) => {
                for sp in &i.specifiers {
                    match sp {
                        ImportSpecifier::Default(n) | ImportSpecifier::Namespace(n) => {
                            self.bad.push(&**n);
                        }
                        ImportSpecifier::Named { local, .. } => {
                            self.bad.push(&**local);
                        }
                    }
                }
            }
            Stmt::Export(e) => match &**e {
                ExportDecl::Decl(s) => self.stmt(s),
                ExportDecl::Default(ExportDefault::Expr(e)) => self.expr(e),
                ExportDecl::Default(ExportDefault::Function(f)) => self.nested_function(f),
                ExportDecl::Default(ExportDefault::Class(c)) => self.class(c),
                ExportDecl::Named { .. } | ExportDecl::All { .. } => {}
            },
        }
    }

    fn var_decl(&mut self, d: &'a VarDecl) {
        let simple = matches!(d.kind, VarKind::Var | VarKind::Let | VarKind::Const);
        for decl in &d.decls {
            match &decl.id {
                Pattern::Ident(n) if simple => {
                    self.declared.push(&**n);
                    if let Some(i) = &decl.init {
                        self.writes.push((&**n, i));
                    }
                }
                p => self.bad_pattern(p),
            }
            if let Some(i) = &decl.init {
                self.expr(i);
            }
        }
    }

    /// Every name `p` binds is left out; its defaults and keys are walked.
    fn bad_pattern(&mut self, p: &'a Pattern) {
        match p {
            Pattern::Ident(n) => {
                self.bad.push(&**n);
            }
            Pattern::Array(els) => {
                for el in els.iter().flatten() {
                    self.bad_pattern(&el.pat);
                }
            }
            Pattern::Object { props, rest } => {
                for pr in props {
                    self.prop_key(&pr.key);
                    self.bad_pattern(&pr.value);
                }
                if let Some(r) = rest {
                    self.bad_pattern(r);
                }
            }
            Pattern::Assign { left, right } => {
                self.bad_pattern(left);
                self.expr(right);
            }
            Pattern::Rest(p) => self.bad_pattern(p),
        }
    }

    /// An assignment target outside a plain `x = e` / `x op= e` / `x++`:
    /// every name it writes is left out.
    fn bad_target(&mut self, t: &'a Target) {
        match t {
            Target::Ident { name, .. } => {
                self.bad.push(&**name);
            }
            Target::Member(m) => self.member(m),
            Target::Call(c) => self.call(c),
            Target::Array(els) => {
                for el in els.iter().flatten() {
                    self.bad_target(&el.target);
                    if let Some(d) = &el.default {
                        self.expr(d);
                    }
                }
            }
            Target::Object { props, rest } => {
                for p in props {
                    self.prop_key(&p.key);
                    self.bad_target(&p.target);
                    if let Some(d) = &p.default {
                        self.expr(d);
                    }
                }
                if let Some(r) = rest {
                    self.bad_target(r);
                }
            }
        }
    }

    fn prop_key(&mut self, k: &'a PropKey) {
        match k {
            PropKey::Computed(e) => self.expr(e),
            PropKey::Ident(_) | PropKey::Str(_) | PropKey::Num(_) | PropKey::Private(_) => {}
        }
    }

    fn member(&mut self, m: &'a Member) {
        self.expr(&m.object);
        if let MemberProp::Computed(k) = &m.prop {
            self.expr(k);
        }
    }

    fn call(&mut self, c: &'a crate::parse::ast::CallExpr) {
        if !self.wants && matches!(c.callee, Expr::Member(_)) {
            self.wants = c.args.iter().any(|a| {
                !matches!(
                    a,
                    Arg::Expr(Expr::Ident(_) | Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null)
                )
            });
        }
        self.expr(&c.callee);
        self.args(&c.args);
    }

    fn args(&mut self, args: &'a [Arg]) {
        for a in args {
            match a {
                Arg::Expr(e) | Arg::Spread(e) => self.expr(e),
            }
        }
    }

    /// A function declaration: its name is a binding of this function; its
    /// body is its own.
    fn nested_function(&mut self, f: &'a Function) {
        if let Some(n) = &f.name {
            self.bad.push(&**n);
        }
    }

    /// A class: its name is a binding; what the definition evaluates here
    /// (decorators, the heritage, computed keys) is walked; method, field and
    /// static-block bodies are functions of their own.
    fn class(&mut self, c: &'a Class) {
        if let Some(n) = &c.name {
            self.bad.push(&**n);
        }
        for d in &c.decorators {
            self.expr(d);
        }
        if let Some(s) = &c.superclass {
            self.expr(s);
        }
        for m in &c.body {
            match m {
                ClassMember::Method(m) => {
                    self.prop_key(&m.key);
                    for d in &m.decorators {
                        self.expr(d);
                    }
                }
                ClassMember::Field(f) => {
                    self.prop_key(&f.key);
                    for d in &f.decorators {
                        self.expr(d);
                    }
                }
                ClassMember::StaticBlock(_) => {}
            }
        }
    }

    fn expr(&mut self, e: &'a Expr) {
        use crate::parse::ast::AssignOp;
        match e {
            Expr::Ident(_)
            | Expr::This
            | Expr::Super
            | Expr::Null
            | Expr::Bool(_)
            | Expr::Num(_)
            | Expr::BigInt(_)
            | Expr::Str(_)
            | Expr::Regex { .. }
            | Expr::NewTarget
            | Expr::ImportMeta => {}
            Expr::Array(els, _) => {
                for el in els.iter().flatten() {
                    match el {
                        ArrayElem::Expr(e) | ArrayElem::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Object(members, _) => {
                for m in members {
                    match m {
                        ObjectMember::Prop { key, value, init, .. } => {
                            self.prop_key(key);
                            self.expr(value);
                            if let Some(i) = init {
                                self.expr(i);
                            }
                        }
                        ObjectMember::Method { key, .. }
                        | ObjectMember::Get { key, .. }
                        | ObjectMember::Set { key, .. } => self.prop_key(key),
                        ObjectMember::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Template(t) => {
                for e in &t.exprs {
                    self.expr(e);
                }
            }
            Expr::TaggedTemplate { tag, quasi } => {
                self.expr(tag);
                for e in &quasi.exprs {
                    self.expr(e);
                }
            }
            Expr::Unary { arg, .. } => self.expr(arg),
            // `x++` stores ToNumeric(x) + 1: a number whenever `x` holds one.
            Expr::Update { target, .. } => match target {
                Target::Ident { .. } => {}
                t => self.bad_target(t),
            },
            Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::Assign { op, target, value, .. } => {
                match target {
                    Target::Ident { name, .. } => match op {
                        // The stored value is `value` (`+=`: with `x`).
                        AssignOp::Assign
                        | AssignOp::Add
                        | AssignOp::LogicalAnd
                        | AssignOp::LogicalOr
                        | AssignOp::LogicalCoalesce => self.writes.push((&**name, value)),
                        // A number on the left: a number, or a throw.
                        AssignOp::Sub
                        | AssignOp::Mul
                        | AssignOp::Div
                        | AssignOp::Rem
                        | AssignOp::Exp
                        | AssignOp::Shl
                        | AssignOp::Shr
                        | AssignOp::UShr
                        | AssignOp::BitAnd
                        | AssignOp::BitOr
                        | AssignOp::BitXor => {}
                    },
                    t => self.bad_target(t),
                }
                self.expr(value);
            }
            Expr::Cond { test, cons, alt } => {
                self.expr(test);
                self.expr(cons);
                self.expr(alt);
            }
            Expr::Call(c) => self.call(c),
            Expr::New { callee, args, .. } => {
                self.expr(callee);
                self.args(args);
            }
            Expr::Member(m) => self.member(m),
            Expr::Chain(inner) => self.expr(inner),
            Expr::Seq(v) => {
                for e in v {
                    self.expr(e);
                }
            }
            // Bodies of their own.
            Expr::Arrow(_) | Expr::Function(_) => {}
            Expr::Class(c) => self.class(c),
            Expr::Yield { arg, .. } => {
                if let Some(a) = arg {
                    self.expr(a);
                }
            }
            Expr::Await(a) => self.expr(a),
            Expr::PrivateIn { object, .. } => self.expr(object),
            Expr::ImportCall { spec, options, .. } => {
                self.expr(spec);
                if let Some(o) = options {
                    self.expr(o);
                }
            }
        }
    }
}

/// The free names of a closure expression: what a `return` of it must box
/// (`late_box_names`).
pub fn closure_free_names(e: &Expr) -> HashSet<String> {
    let mut out = Names::default();
    collect_nested_free_expr(e, &mut out);
    owned(out)
}

/// Whether `s` (this function's statements, not nested functions') has a
/// `finally`, a `using` declaration or a `with`.
fn late_box_blocked(s: &Stmt) -> bool {
    let using = |d: &VarDecl| matches!(d.kind, VarKind::Using | VarKind::AwaitUsing);
    match s {
        Stmt::With { .. } => true,
        Stmt::VarDecl(d) => using(d),
        Stmt::Block(b) => b.iter().any(late_box_blocked),
        Stmt::If { cons, alt, .. } => late_box_blocked(cons) || alt.as_deref().is_some_and(late_box_blocked),
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Labeled { body, .. } => {
            late_box_blocked(body)
        }
        Stmt::For { init, body, .. } => {
            matches!(init.as_deref(), Some(ForInit::Var(d)) if using(d)) || late_box_blocked(body)
        }
        Stmt::ForOf { left, body, .. } | Stmt::ForIn { left, body, .. } => {
            matches!(left, ForTarget::Var(d) if using(d)) || late_box_blocked(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            finalizer.is_some()
                || block.iter().any(late_box_blocked)
                || handler.as_ref().is_some_and(|h| h.body.iter().any(late_box_blocked))
        }
        Stmt::Switch { cases, .. } => cases.iter().any(|c| c.body.iter().any(late_box_blocked)),
        _ => false,
    }
}

/// The names this function's blocks declare lexically, as catch parameters
/// or as functions (not nested functions' own declarations).
fn collect_lexical_stmt<'a>(s: &'a Stmt, out: &mut Names<'a>) {
    match s {
        Stmt::VarDecl(d) if d.kind.is_lexical() => {
            for decl in &d.decls {
                pattern_names(&decl.id, out);
            }
        }
        Stmt::FnDecl(f) => {
            if let Some(n) = &f.name {
                out.insert(mk_name(&**n));
            }
        }
        Stmt::ClassDecl(c) => {
            if let Some(n) = &c.name {
                out.insert(mk_name(&**n));
            }
        }
        Stmt::Block(b) => {
            for st in b {
                collect_lexical_stmt(st, out);
            }
        }
        Stmt::If { cons, alt, .. } => {
            collect_lexical_stmt(cons, out);
            if let Some(a) = alt {
                collect_lexical_stmt(a, out);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Labeled { body, .. } => {
            collect_lexical_stmt(body, out)
        }
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init.as_deref() {
                if d.kind.is_lexical() {
                    for decl in &d.decls {
                        pattern_names(&decl.id, out);
                    }
                }
            }
            collect_lexical_stmt(body, out);
        }
        Stmt::ForOf { left, body, .. } | Stmt::ForIn { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                if d.kind.is_lexical() {
                    for decl in &d.decls {
                        pattern_names(&decl.id, out);
                    }
                }
            }
            collect_lexical_stmt(body, out);
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            for st in block {
                collect_lexical_stmt(st, out);
            }
            if let Some(h) = handler {
                if let Some(p) = &h.param {
                    pattern_names(p, out);
                }
                for st in &h.body {
                    collect_lexical_stmt(st, out);
                }
            }
            for st in finalizer.iter().flatten() {
                collect_lexical_stmt(st, out);
            }
        }
        Stmt::Switch { cases, .. } => {
            for case in cases {
                for st in &case.body {
                    collect_lexical_stmt(st, out);
                }
            }
        }
        _ => {}
    }
}

/// Free names of the functions nested in a parameter list's defaults and
/// computed pattern keys.
fn params_nested_free<'a>(params_ast: Option<&'a Params>, out: &mut Names<'a>) {
    if let Some(pa) = params_ast {
        for item in &pa.items {
            collect_nested_free_pattern(item, out);
        }
    }
}

/// True when a nested ARROW (transitively, with no intervening ordinary function
/// — ordinary functions bind their own `arguments`, see `fn_node_free`) references
/// `arguments`. The nearest enclosing ordinary function must then materialize and
/// box its `arguments` object so the arrow can capture it lexically as an upvalue.
pub fn nested_uses_arguments(body: &[Stmt]) -> bool {
    let mut nested_free = Names::default();
    // Pre-parser-skipped bodies never reference free `arguments`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        let empty = Names::default();
        memo::with_lazy_filter(&empty, || {
            for s in body {
                collect_nested_free(s, &mut nested_free);
            }
        });
    }
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    for s in body {
        collect_nested_free(s, &mut nested_free);
    }
    nested_free.contains("arguments")
}

/// The same, for the PARAMETER list: a closure written as a parameter default
/// (`function f(a = () => arguments.length)`) is created before the body runs
/// and captures the same `arguments` object, so the binding has to be boxed
/// before `bind_params` — the body-only scan above never sees it.
pub fn params_nested_use_arguments(params: &Params) -> bool {
    let mut nested_free = Names::default();
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    {
        let empty = Names::default();
        memo::with_lazy_filter(&empty, || {
            params_nested_free(Some(params), &mut nested_free);
        });
    }
    #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
    params_nested_free(Some(params), &mut nested_free);
    nested_free.contains("arguments")
}

/// The free names of the functions nested in a parameter list — the bindings
/// a closure created by a parameter default can observe.
pub fn params_closure_refs(params: &Params) -> HashSet<String> {
    let mut nested_free = Names::default();
    params_nested_free(Some(params), &mut nested_free);
    owned(nested_free)
}

// ── bound-name collection (this scope only; does NOT descend into nested fns) ──

fn collect_bound_in_body<'a>(body: &'a [Stmt], out: &mut Names<'a>) {
    for s in body {
        collect_bound_stmt(s, out);
    }
}

fn collect_bound_stmt<'a>(s: &'a Stmt, out: &mut Names<'a>) {
    match s {
        Stmt::VarDecl(d) => {
            for decl in &d.decls {
                pattern_names(&decl.id, out);
            }
        }
        Stmt::FnDecl(f) => {
            if let Some(n) = &f.name {
                out.insert(mk_name(&**n));
            }
        }
        // A class declaration is a lexical binding like `let`/`const`: a nested
        // closure that captures it must see it boxed (so a forward-materialised
        // function can hold its cell).
        Stmt::ClassDecl(c) => {
            if let Some(n) = &c.name {
                out.insert(mk_name(&**n));
            }
        }
        // Recurse into nested *statements* (blocks, loops, if) but NOT into
        // nested function bodies — those introduce their own scope.
        Stmt::Block(b) => collect_bound_in_body(b, out),
        Stmt::If { cons, alt, .. } => {
            collect_bound_stmt(cons, out);
            if let Some(a) = alt {
                collect_bound_stmt(a, out);
            }
        }
        Stmt::While { body, .. } => collect_bound_stmt(body, out),
        Stmt::DoWhile { body, .. } => collect_bound_stmt(body, out),
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init.as_deref() {
                for decl in &d.decls {
                    pattern_names(&decl.id, out);
                }
            }
            collect_bound_stmt(body, out);
        }
        // for-of / for-in declare their loop variable too, so a closure that
        // captures it must see it boxed.
        Stmt::ForOf { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                for decl in &d.decls {
                    pattern_names(&decl.id, out);
                }
            }
            collect_bound_stmt(body, out);
        }
        Stmt::ForIn { left, body, .. } => {
            if let ForTarget::Var(d) = left {
                for decl in &d.decls {
                    pattern_names(&decl.id, out);
                }
            }
            collect_bound_stmt(body, out);
        }
        // Descend into try/switch/labeled bodies so a binding declared inside one
        // that a nested closure captures is detected (and boxed).
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            collect_bound_in_body(block, out);
            if let Some(h) = handler {
                // The catch PARAMETER is a binding of this scope like any other:
                // omitting it kept the name out of `captured`, so
                // `compile_catch_body`'s `if self.captured.contains(n)` never
                // fired and the register was never boxed — a closure over it
                // then had no cell to capture and threw "e is not defined"
                // (`try{throw 5}catch(e){ f = () => e }`). It only appeared to
                // work when a same-named OUTER binding put the name in the set.
                if let Some(p) = &h.param {
                    pattern_names(p, out);
                }
                collect_bound_in_body(&h.body, out);
            }
            if let Some(f) = finalizer {
                collect_bound_in_body(f, out);
            }
        }
        Stmt::Switch { cases, .. } => {
            for case in cases {
                collect_bound_in_body(&case.body, out);
            }
        }
        Stmt::Labeled { body, .. } => collect_bound_stmt(body, out),
        // `var` declarations inside a `with` body hoist to the enclosing fn.
        Stmt::With { body, .. } => collect_bound_stmt(body, out),
        _ => {}
    }
}

/// Insert every name a binding pattern introduces — recursing through object/
/// array destructuring, defaults (`= d`), and rest elements — so a destructured
/// local captured by a nested closure is detected and boxed.
pub(crate) fn collect_pattern_names(pat: &Pattern, out: &mut HashSet<String>) {
    if let Pattern::Ident(name) = pat {
        out.insert(name.to_string());
        return;
    }
    let mut names = Names::default();
    pattern_names(pat, &mut names);
    out.extend(names.into_iter().map(|n| n.to_string()));
}

fn pattern_names<'a>(pat: &'a Pattern, out: &mut Names<'a>) {
    match pat {
        Pattern::Ident(n) => {
            out.insert(mk_name(&**n));
        }
        Pattern::Assign { left, .. } => pattern_names(left, out),
        Pattern::Rest(inner) => pattern_names(inner, out),
        Pattern::Object { props, rest } => {
            for prop in props {
                pattern_names(&prop.value, out);
            }
            if let Some(rest) = rest {
                pattern_names(rest, out);
            }
        }
        Pattern::Array(elems) => {
            // Holes are `None`; the rest element lives in the list as a
            // `Pattern::Rest`, so one pass covers both.
            for el in elems.iter().flatten() {
                pattern_names(&el.pat, out);
            }
        }
    }
}

// ── reference collection (descends into nested functions) ──

/// The names `s` references. With `scoped`, a reference inside a block-like
/// scope to one of that scope's own lexical bindings is dropped (free-variable
/// analysis); without it every mentioned name is kept (`stmts_refs_all`, whose
/// direct-eval guard must see a block-local `eval` too).
fn stmt_refs<'a>(s: &'a Stmt, out: &mut Names<'a>, scoped: bool) {
    // The lexical bindings of a scope, when the walk honours scoping.
    let hidden = |f: &dyn Fn(&mut Names<'a>)| -> Names<'a> {
        let mut names = Names::default();
        if scoped {
            f(&mut names);
        }
        names
    };
    match s {
        Stmt::Expr(e) => expr_refs(e, out),
        // The with OBJECT expression and every reference in the body count
        // (an outer local referenced only inside a with body must be captured).
        Stmt::With { object, body } => {
            expr_refs(object, out);
            stmt_refs(body, out, scoped);
        }
        Stmt::VarDecl(d) => var_decl_refs(d, out),
        Stmt::Block(b) => {
            let lex = hidden(&|n| block_lexical_names(b, n));
            scoped_stmts(b, &lex, out, scoped);
        }
        Stmt::If { test, cons, alt } => {
            expr_refs(test, out);
            stmt_refs(cons, out, scoped);
            if let Some(a) = alt {
                stmt_refs(a, out, scoped);
            }
        }
        Stmt::While { test, body } => {
            expr_refs(test, out);
            stmt_refs(body, out, scoped);
        }
        Stmt::DoWhile { body, test } => {
            stmt_refs(body, out, scoped);
            expr_refs(test, out);
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            // A `let`/`const` head scopes the whole loop.
            let lex = hidden(&|n| {
                if let Some(ForInit::Var(d)) = init.as_deref() {
                    if d.kind.is_lexical() {
                        for decl in &d.decls {
                            pattern_names(&decl.id, n);
                        }
                    }
                }
            });
            in_scope(&lex, out, |out| {
                if let Some(init) = init.as_deref() {
                    match init {
                        // The declarator PATTERN's defaults read names as well
                        // (`for (let {a = x} = o; …)`), as for any declaration.
                        ForInit::Var(d) => var_decl_refs(d, out),
                        ForInit::Expr(e) => expr_refs(e, out),
                    }
                }
                if let Some(t) = test {
                    expr_refs(t, out);
                }
                if let Some(u) = update {
                    expr_refs(u, out);
                }
                stmt_refs(body, out, scoped);
            });
        }
        Stmt::Return(r) => {
            if let Some(a) = r {
                expr_refs(a, out);
            }
        }
        Stmt::FnDecl(f) => {
            // A nested function declaration contributes its OWN free vars
            // (minus what it binds), exactly like a function expression would.
            fn_node_free(f, out);
        }
        Stmt::ForOf {
            left, right, body, ..
        }
        | Stmt::ForIn { left, right, body } => {
            // The head's lexical names are in scope (in their TDZ) for the
            // iterated expression too.
            let lex = hidden(&|n| {
                if let ForTarget::Var(d) = left {
                    if d.kind.is_lexical() {
                        for decl in &d.decls {
                            pattern_names(&decl.id, n);
                        }
                    }
                }
            });
            in_scope(&lex, out, |out| {
                for_head_refs(left, out);
                expr_refs(right, out);
                stmt_refs(body, out, scoped);
            });
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            let lex = hidden(&|n| block_lexical_names(block, n));
            scoped_stmts(block, &lex, out, scoped);
            if let Some(h) = handler {
                let lex = hidden(&|n| {
                    if let Some(p) = &h.param {
                        pattern_names(p, n);
                    }
                    block_lexical_names(&h.body, n);
                });
                in_scope(&lex, out, |out| {
                    if let Some(p) = &h.param {
                        pattern_init_refs(p, out);
                    }
                    for st in &h.body {
                        stmt_refs(st, out, scoped);
                    }
                });
            }
            if let Some(f) = finalizer {
                let lex = hidden(&|n| block_lexical_names(f, n));
                scoped_stmts(f, &lex, out, scoped);
            }
        }
        Stmt::Switch { disc, cases } => {
            expr_refs(disc, out);
            // One CaseBlock scope holds every clause's declarations, and the
            // case tests evaluate inside it.
            let lex = hidden(&|n| {
                for case in cases {
                    block_lexical_names(&case.body, n);
                }
            });
            in_scope(&lex, out, |out| {
                for case in cases {
                    if let Some(t) = &case.test {
                        expr_refs(t, out);
                    }
                    for st in &case.body {
                        stmt_refs(st, out, scoped);
                    }
                }
            });
        }
        Stmt::Throw(t) => expr_refs(t, out),
        Stmt::Labeled { body, .. } => stmt_refs(body, out, scoped),
        Stmt::ClassDecl(c) => class_free(c, out),
        // NOTE: `Stmt::Import`/`Stmt::Export` fall here and contribute nothing.
        // That is unchanged by the port — oxc flattened the module declarations
        // into `Statement` and they hit the same catch-all, so `export function
        // f(){ … }` never contributed its free vars before either. Preserved
        // deliberately: the gate is byte-identical bytecode.
        Stmt::Empty
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Debugger
        | Stmt::Import(_)
        | Stmt::Export(_) => {}
    }
}

/// A statement list forming one scope that binds `lex`.
fn scoped_stmts<'a>(stmts: &'a [Stmt], lex: &Names<'a>, out: &mut Names<'a>, scoped_walk: bool) {
    in_scope(lex, out, |out| {
        for st in stmts {
            stmt_refs(st, out, scoped_walk);
        }
    });
}

/// A declaration's initializers and its pattern's default expressions.
fn var_decl_refs<'a>(d: &'a crate::parse::ast::VarDecl, out: &mut Names<'a>) {
    for decl in &d.decls {
        if let Some(init) = &decl.init {
            expr_refs(init, out);
        }
        // Destructuring DEFAULTS read names too: `const {bgColor:m=Cb}=o`
        // references `Cb`. Walking only the initializer missed them, so a
        // name used solely as a pattern default was never captured and
        // threw "not defined" — the same gap parameter defaults had.
        pattern_init_refs(&decl.id, out);
    }
}

/// Does `e` reference `name` anywhere?
///
/// Used to decide whether an assignment's right-hand side may observe the
/// target register, which matters when a form writes the destination partway
/// through evaluating itself.
pub(crate) fn references_name(e: &Expr, name: &str) -> bool {
    let mut set = Names::default();
    expr_refs(e, &mut set);
    set.contains(name)
}

fn expr_refs<'a>(e: &'a Expr, out: &mut Names<'a>) {
    match e {
        Expr::Ident(n) => {
            // `undefined` is an ordinary IdentifierReference.  Its immutable
            // global value is only the final fallback: a parameter/local in an
            // enclosing function must be captured just like any other name.
            out.insert(mk_name(&**n));
        }
        Expr::Binary { left, right, .. } => {
            expr_refs(left, out);
            expr_refs(right, out);
        }
        Expr::Logical { left, right, .. } => {
            expr_refs(left, out);
            expr_refs(right, out);
        }
        Expr::Unary { arg, .. } => expr_refs(arg, out),
        Expr::Update { target, .. } => target_refs(target, out),
        Expr::Assign { target, value, .. } => {
            target_refs(target, out);
            expr_refs(value, out);
        }
        Expr::Cond { test, cons, alt } => {
            expr_refs(test, out);
            expr_refs(cons, out);
            expr_refs(alt, out);
        }
        Expr::Call(c) => {
            // A call through the bare identifier `eval` is the one shape the
            // compiler emits a DirectEval for (`compile/calls.rs`).
            if matches!(&c.callee, Expr::Ident(id) if &**id == "eval") {
                out.insert(mk_name(DIRECT_EVAL_CALL));
            }
            expr_refs(&c.callee, out);
            for arg in &c.args {
                // The SPREAD operand counts too (`f(...xs)`): skipping it would
                // drop a variable referenced ONLY inside a spread, so it would
                // not be captured.
                match arg {
                    Arg::Expr(e) | Arg::Spread(e) => expr_refs(e, out),
                }
            }
        }
        Expr::New { callee, args, .. } => {
            expr_refs(callee, out);
            for arg in args {
                match arg {
                    Arg::Expr(e) | Arg::Spread(e) => expr_refs(e, out),
                }
            }
        }
        Expr::Await(a) => expr_refs(a, out),
        Expr::Yield { arg, .. } => {
            if let Some(a) = arg {
                expr_refs(a, out);
            }
        }
        Expr::Seq(exprs) => {
            for e in exprs {
                expr_refs(e, out);
            }
        }
        Expr::Template(t) => {
            for e in &t.exprs {
                expr_refs(e, out);
            }
        }
        Expr::TaggedTemplate { tag, quasi } => {
            expr_refs(tag, out);
            for e in &quasi.exprs {
                expr_refs(e, out);
            }
        }
        // `a.b`, `a.#b` and `a[b]` are one node now; only the computed form has a
        // key expression to walk.
        Expr::Member(m) => {
            expr_refs(&m.object, out);
            if let MemberProp::Computed(k) = &m.prop {
                expr_refs(k, out);
            }
        }
        Expr::Array(els, _) => {
            // A hole is `None` and references nothing. The spread operand is
            // walked for the same reason as a spread argument.
            for el in els.iter().flatten() {
                match el {
                    ArrayElem::Expr(e) | ArrayElem::Spread(e) => expr_refs(e, out),
                }
            }
        }
        Expr::Object(members, _) => {
            for member in members {
                match member {
                    ObjectMember::Prop { key, value, .. } => {
                        // A computed key `{[expr]: v}` references variables too —
                        // they must be captured, not just the value's.
                        prop_key_refs(key, out);
                        expr_refs(value, out);
                        // NOTE: the CoverInitializedName (`{a = 1}`) initializer is
                        // not walked. It is unreachable in a program that compiles:
                        // as an expression `({a = 1})` is a SyntaxError, and as a
                        // destructuring target the initializer moves to
                        // `TargetProp::default`, which this walk does not reach
                        // either (see `target_refs`). oxc kept it outside the tree
                        // entirely, so this matches pre-port behaviour exactly.
                    }
                    // oxc spelled a method/getter/setter as an ordinary property
                    // whose value was a `FunctionExpression`, so these reached
                    // `fn_node_free` through the value arm above. They are named
                    // shapes now, and must still contribute their free vars.
                    ObjectMember::Method { key, func }
                    | ObjectMember::Get { key, func }
                    | ObjectMember::Set { key, func } => {
                        prop_key_refs(key, out);
                        fn_node_free(func, out);
                    }
                    ObjectMember::Spread(e) => expr_refs(e, out),
                }
            }
        }
        Expr::Function(f) => fn_node_free(f, out),
        Expr::Arrow(a) => arrow_free(a, out),
        Expr::Class(c) => class_free(c, out),
        // An optional chain wraps the whole chain, so without this arm every
        // name inside `r()?.getItem(k)` is invisible to the scan.
        //
        // Under-inclusion here is NOT safe. A missed name is not boxed into a
        // cell, so a nested function has nothing to capture and the reference
        // falls back to a global that does not exist — a ReferenceError, not a
        // slower lookup. That is what "r is not defined" was, thrown from a
        // storage adapter whose methods all reached their captured accessor
        // through `?.`.
        Expr::Chain(inner) => expr_refs(inner, out),
        // `#x in o` reads `o`; `import(spec, options)` reads both operands.
        Expr::PrivateIn { object, .. } => expr_refs(object, out),
        Expr::ImportCall { spec, options, .. } => {
            expr_refs(spec, out);
            if let Some(o) = options {
                expr_refs(o, out);
            }
        }
        // Leaves reference no binding. Listed rather than caught by `_` so a
        // new variant cannot silently drop its references.
        Expr::This
        | Expr::Super
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Num(_)
        | Expr::BigInt(_)
        | Expr::Str(_)
        | Expr::Regex { .. }
        | Expr::NewTarget
        | Expr::ImportMeta => {}
    }
}

/// The reads performed by an ASSIGNMENT TARGET — the names/objects an enclosing
/// arrow or function must capture in order to write through it.
///
/// One function for both `=` and `++`: oxc split these across `AssignmentTarget`
/// and `SimpleAssignmentTarget` with identical arms, and the destructuring forms
/// only ever reached the assignment side.
fn target_refs<'a>(t: &'a Target, out: &mut Names<'a>) {
    match t {
        // An assignment target names a binding just like an identifier read.
        Target::Ident { name, .. } => {
            out.insert(mk_name(&**name));
        }
        // `o.x = v` / `o.#x = v` / `o[k] = v`: the OBJECT (and key) are reads an
        // enclosing arrow/function must capture.
        Target::Member(m) => {
            expr_refs(&m.object, out);
            if let MemberProp::Computed(k) = &m.prop {
                expr_refs(k, out);
            }
        }
        // Annex B `f() = 1` / `f()++`. The call IS evaluated before the
        // ReferenceError is thrown, so its callee and arguments are genuine
        // reads. NOTE: unreachable before the hand-written parser lands — the
        // engine rewrites the source for this construct today
        // (`annexb_call_target_rewrite`) and oxc cannot build the node — so this
        // arm cannot move any bytecode the differential gate compares.
        Target::Call(c) => {
            expr_refs(&c.callee, out);
            for arg in &c.args {
                match arg {
                    Arg::Expr(e) | Arg::Spread(e) => expr_refs(e, out),
                }
            }
        }
        // A DESTRUCTURING target (`[a] = x`, `({k: o.b} = x)`) assigns every leaf
        // it names and evaluates every member base, computed key and default
        // inside it — all references of the enclosing scope, exactly as if each
        // leaf had been written as its own `=`. Missing them meant a closure that
        // only ever wrote an outer local through a pattern (`() => { [a,b] = v }`)
        // did not capture it and silently wrote a global instead.
        Target::Array(elems) => {
            for el in elems.iter().flatten() {
                target_refs(&el.target, out);
                if let Some(d) = &el.default {
                    expr_refs(d, out);
                }
            }
        }
        Target::Object { props, rest } => {
            for p in props {
                prop_key_refs(&p.key, out);
                target_refs(&p.target, out);
                if let Some(d) = &p.default {
                    expr_refs(d, out);
                }
            }
            if let Some(r) = rest {
                target_refs(r, out);
            }
        }
    }
}

/// Functions nested one level down inside an assignment TARGET — only a
/// default, a member base or a computed key can hold one (`[a = () => x] = []`).
fn target_nested_free<'a>(t: &'a Target, out: &mut Names<'a>) {
    match t {
        Target::Ident { .. } => {}
        Target::Member(m) => {
            collect_nested_free_expr(&m.object, out);
            if let MemberProp::Computed(k) = &m.prop {
                collect_nested_free_expr(k, out);
            }
        }
        Target::Call(c) => {
            collect_nested_free_expr(&c.callee, out);
            for arg in &c.args {
                match arg {
                    Arg::Expr(e) | Arg::Spread(e) => collect_nested_free_expr(e, out),
                }
            }
        }
        Target::Array(elems) => {
            for el in elems.iter().flatten() {
                target_nested_free(&el.target, out);
                if let Some(d) = &el.default {
                    collect_nested_free_expr(d, out);
                }
            }
        }
        Target::Object { props, rest } => {
            for p in props {
                if let PropKey::Computed(e) = &p.key {
                    collect_nested_free_expr(e, out);
                }
                target_nested_free(&p.target, out);
                if let Some(d) = &p.default {
                    collect_nested_free_expr(d, out);
                }
            }
            if let Some(r) = rest {
                target_nested_free(r, out);
            }
        }
    }
}

/// The references a `for (… in/of …)` HEAD makes. A declaration head BINDS its
/// names (subtracted later) but still READS its defaults; a target head assigns
/// EXISTING bindings once per iteration, which is a reference to each of them —
/// the case `Stmt::ForOf`/`Stmt::ForIn` used to drop entirely.
fn for_head_refs<'a>(left: &'a ForTarget, out: &mut Names<'a>) {
    match left {
        ForTarget::Var(d) => {
            for decl in &d.decls {
                pattern_init_refs(&decl.id, out);
                // Annex B `for (var x = init in obj)`.
                if let Some(i) = &decl.init {
                    expr_refs(i, out);
                }
            }
        }
        ForTarget::Target(t) => target_refs(t, out),
    }
}

/// `for_head_refs` for the nested-function walk.
fn for_head_nested_free<'a>(left: &'a ForTarget, out: &mut Names<'a>) {
    match left {
        ForTarget::Var(d) => {
            for decl in &d.decls {
                collect_nested_free_pattern(&decl.id, out);
                if let Some(i) = &decl.init {
                    collect_nested_free_expr(i, out);
                }
            }
        }
        ForTarget::Target(t) => target_nested_free(t, out),
    }
}

/// A computed property key evaluates expressions in the surrounding scope; a
/// literal / private key names nothing.
fn prop_key_refs<'a>(k: &'a PropKey, out: &mut Names<'a>) {
    if let PropKey::Computed(e) = k {
        expr_refs(e, out);
    }
}

/// Add a nested function's free variables to `out`. The nested function's own
/// bindings are subtracted, so only names it captures from further out remain.
fn fn_node_free<'a>(f: &'a Function, out: &mut Names<'a>) {
    if memo_get(f, (f.span.start, f.span.end), 0, out) {
        return;
    }
    let key = (f as *const Function as usize, f.span.start, f.span.end, 0);
    let cuts = memo::cut_scans();
    let mut param_names = param_names(&f.params);
    // An ordinary function BINDS its own `arguments` (and `this`), so a reference
    // to `arguments` inside it is NOT free — it must not leak out as a capture of
    // the enclosing scope. (Arrows, handled by `arrow_free`, do not bind it.)
    param_names.push("arguments");
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    if let Some(body_span) = f.body.lazy_span() {
        // SAFETY: `out` does not outlive the active `Session`.
        if unsafe { memo::scan_source_idents_filtered(body_span, &param_names, out) } {
            return;
        }
        let mut own = Names::default();
        // SAFETY: `own` and `out` do not outlive the active `Session` whose `Arc<str>` owns the bytes.
        let scanned = unsafe {
            memo::scan_source_idents(body_span, |ident| {
                if !param_names.contains(&ident) {
                    own.insert(ident);
                }
                true
            })
        };
        debug_assert!(scanned, "lazy_span requires an active capture::Session with source");
        memo::put(key, &own, cuts);
        if out.is_empty() {
            *out = own;
        } else {
            out.extend(own);
        }
        return;
    }
    let mut own = free_vars_in(&param_names, &f.body.stmts);
    params_free(&f.params, &param_names, &mut own);
    memo::put(key, &own, cuts);
    if out.is_empty() {
        *out = own;
    } else {
        out.extend(own);
    }
}

/// The names function `f` takes from outside itself: what its body and its
/// parameter defaults reference (nested functions' free names included) and
/// it does not bind, sorted. What a deferred compile of `f` must find among
/// its upvalues (`compile::lazy`).
#[allow(dead_code)]
pub(crate) fn function_free_names(f: &Function) -> Vec<String> {
    let mut out = Names::default();
    fn_node_free(f, &mut out);
    let mut v: Vec<String> = out.into_iter().map(|n| n.to_string()).collect();
    crate::cold_sort::sort(&mut v);
    v
}

/// Like [`function_free_names`], but keeps only names matching `keep`: avoids
/// allocating `FxHashSet` or `String`s for the ~98% of free identifiers that
/// resolve to globals when the function is already memoized.
#[inline]
pub(crate) fn function_free_matching(f: &Function, mut keep: impl FnMut(&str) -> bool) -> Vec<String> {
    function_free_matching_dyn(f, &mut keep)
}

#[inline(never)]
fn function_free_matching_dyn(f: &Function, keep: &mut dyn FnMut(&str) -> bool) -> Vec<String> {
    let mut v = Vec::new();
    if memo_for_each(f, (f.span.start, f.span.end), 0, |n| {
        if keep(n) {
            v.push(n.to_string());
        }
        true
    }) {
        crate::cold_sort::sort(&mut v);
        return v;
    }
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    if let Some(body_span) = f.body.lazy_span() {
        let mut pnames = param_names(&f.params);
        pnames.push("arguments");
        // SAFETY: slices are only filtered and copied into `String`s before returning.
        unsafe {
            memo::scan_source_idents(body_span, |n| {
                if !pnames.contains(&n) && keep(n) {
                    v.push(n.to_string());
                }
                true
            });
        }
        crate::cold_sort::sort(&mut v);
        v.dedup();
        return v;
    }
    let mut out = Names::default();
    fn_node_free(f, &mut out);
    for n in out {
        if keep(&n) {
            v.push(n.to_string());
        }
    }
    crate::cold_sort::sort(&mut v);
    v
}

/// [`function_free_names`] for an arrow.
#[allow(dead_code)]
pub(crate) fn arrow_free_names(a: &Arrow) -> Vec<String> {
    let mut out = Names::default();
    arrow_free(a, &mut out);
    let mut v: Vec<String> = out.into_iter().map(|n| n.to_string()).collect();
    crate::cold_sort::sort(&mut v);
    v
}

/// Like [`arrow_free_names`], keeping only names matching `keep`.
#[inline]
pub(crate) fn arrow_free_matching(a: &Arrow, mut keep: impl FnMut(&str) -> bool) -> Vec<String> {
    arrow_free_matching_dyn(a, &mut keep)
}

#[inline(never)]
fn arrow_free_matching_dyn(a: &Arrow, keep: &mut dyn FnMut(&str) -> bool) -> Vec<String> {
    let mut v = Vec::new();
    if memo_for_each(a, (a.span.start, a.span.end), 1, |n| {
        if keep(n) {
            v.push(n.to_string());
        }
        true
    }) {
        crate::cold_sort::sort(&mut v);
        return v;
    }
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    if let ArrowBody::Block(b) = &a.body {
        if let Some(body_span) = b.lazy_span() {
            let pnames = param_names(&a.params);
            // SAFETY: slices are only filtered and copied into `String`s before returning.
            unsafe {
                memo::scan_source_idents(body_span, |n| {
                    if !pnames.contains(&n) && keep(n) {
                        v.push(n.to_string());
                    }
                    true
                });
            }
            crate::cold_sort::sort(&mut v);
            v.dedup();
            return v;
        }
    }
    let mut out = Names::default();
    arrow_free(a, &mut out);
    for n in out {
        if keep(&n) {
            v.push(n.to_string());
        }
    }
    crate::cold_sort::sort(&mut v);
    v
}

fn arrow_free<'a>(a: &'a Arrow, out: &mut Names<'a>) {
    if memo_get(a, (a.span.start, a.span.end), 1, out) {
        return;
    }
    let key = (a as *const Arrow as usize, a.span.start, a.span.end, 1);
    let cuts = memo::cut_scans();
    let param_names = param_names(&a.params);
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    if let ArrowBody::Block(b) = &a.body {
        if let Some(body_span) = b.lazy_span() {
            // SAFETY: `out` does not outlive the active `Session`.
            if unsafe { memo::scan_source_idents_filtered(body_span, &param_names, out) } {
                return;
            }
            let mut own = Names::default();
            // SAFETY: `own` and `out` do not outlive the active `Session`.
            let scanned = unsafe {
                memo::scan_source_idents(body_span, |ident| {
                    if !param_names.contains(&ident) {
                        own.insert(ident);
                    }
                    true
                })
            };
            debug_assert!(scanned, "lazy_span requires an active capture::Session with source");
            memo::put(key, &own, cuts);
            if out.is_empty() {
                *out = own;
            } else {
                out.extend(own);
            }
            return;
        }
    }
    let mut own = free_vars_arrow_in(&param_names, &a.body);
    params_free(&a.params, &param_names, &mut own);
    memo::put(key, &own, cuts);
    if out.is_empty() {
        *out = own;
    } else {
        out.extend(own);
    }
}

/// Names a class body references from OUTSIDE a method's own scope: each
/// method/getter/setter/constructor's free vars (minus its own params), plus
/// field initializers, computed keys, static blocks, and the `extends`
/// expression. The methods/ctor/field-inits are NESTED functions, so an
/// enclosing local they reference must be boxed — hence this feeds both
/// `captured_locals` (boxing) and `free_vars` (transitive capture). Over-
/// inclusion is harmless: it at most boxes an enclosing local used only
/// directly, which is transparent.
fn class_free<'a>(class: &'a Class, out: &mut Names<'a>) {
    // Decorator expressions evaluate in the enclosing scope, and an inline
    // decorator (`@((v, ctx) => { local = v })`) is a nested function whose
    // free names must reach the enclosing function's capture set.
    for d in &class.decorators {
        expr_refs(d, out);
    }
    if let Some(sc) = &class.superclass {
        expr_refs(sc, out);
    }
    for el in &class.body {
        match el {
            ClassMember::Method(m) => {
                for d in &m.decorators {
                    expr_refs(d, out);
                }
                fn_node_free(&m.func, out);
                prop_key_refs(&m.key, out);
            }
            ClassMember::Field(p) => {
                for d in &p.decorators {
                    expr_refs(d, out);
                }
                if let Some(v) = &p.value {
                    expr_refs(v, out);
                }
                prop_key_refs(&p.key, out);
            }
            ClassMember::StaticBlock(b) => {
                out.extend(free_vars_in(&[], b));
            }
        }
    }
}

/// Union of free vars of functions nested DIRECTLY in `s` (one level down).
fn collect_nested_free<'a>(s: &'a Stmt, out: &mut Names<'a>) {
    collect_nested_free_in(s, out, false)
}

/// [`collect_nested_free`], optionally leaving out each function or arrow
/// expression that is the direct operand of one of this body's own `return`s
/// (`late_box_names`).
fn collect_nested_free_in<'a>(s: &'a Stmt, out: &mut Names<'a>, skip_returns: bool) {
    match s {
        Stmt::Expr(e) => collect_nested_free_expr(e, out),
        Stmt::VarDecl(d) => {
            for decl in &d.decls {
                if let Some(init) = &decl.init {
                    collect_nested_free_expr(init, out);
                }
                // A default can itself contain a function
                // (`const {f = () => x} = o`), whose free names must be seen.
                collect_nested_free_pattern(&decl.id, out);
            }
        }
        Stmt::Block(b) => {
            for st in b {
                collect_nested_free_in(st, out, skip_returns);
            }
        }
        Stmt::If { test, cons, alt } => {
            collect_nested_free_expr(test, out);
            collect_nested_free_in(cons, out, skip_returns);
            if let Some(a) = alt {
                collect_nested_free_in(a, out, skip_returns);
            }
        }
        Stmt::While { test, body } => {
            collect_nested_free_expr(test, out);
            collect_nested_free_in(body, out, skip_returns);
        }
        Stmt::With { object, body } => {
            collect_nested_free_expr(object, out);
            collect_nested_free_in(body, out, skip_returns);
        }
        Stmt::DoWhile { body, test } => {
            collect_nested_free_in(body, out, skip_returns);
            collect_nested_free_expr(test, out);
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            // A closure in the INIT (`for (let i = 0, f = () => i; …)`)
            // captures head bindings too — scan declarator initializers.
            if let Some(init) = init.as_deref() {
                match init {
                    ForInit::Var(d) => {
                        for decl in &d.decls {
                            if let Some(i) = &decl.init {
                                collect_nested_free_expr(i, out);
                            }
                            // …and a function in a declarator pattern's default
                            // (`for (let {f = () => x} = o; …)`).
                            collect_nested_free_pattern(&decl.id, out);
                        }
                    }
                    ForInit::Expr(e) => collect_nested_free_expr(e, out),
                }
            }
            if let Some(t) = test {
                collect_nested_free_expr(t, out);
            }
            if let Some(u) = update {
                collect_nested_free_expr(u, out);
            }
            collect_nested_free_in(body, out, skip_returns);
        }
        Stmt::ForOf {
            left, right, body, ..
        } => {
            for_head_nested_free(left, out);
            collect_nested_free_expr(right, out);
            collect_nested_free_in(body, out, skip_returns);
        }
        Stmt::ForIn { left, right, body } => {
            for_head_nested_free(left, out);
            collect_nested_free_expr(right, out);
            collect_nested_free_in(body, out, skip_returns);
        }
        Stmt::Return(r) => {
            if let Some(a) = r {
                if !(skip_returns && matches!(a, Expr::Function(_) | Expr::Arrow(_))) {
                    collect_nested_free_expr(a, out);
                }
            }
        }
        Stmt::FnDecl(f) => fn_node_free(f, out),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            for st in block {
                collect_nested_free_in(st, out, skip_returns);
            }
            if let Some(h) = handler {
                if let Some(p) = &h.param {
                    collect_nested_free_pattern(p, out);
                }
                for st in &h.body {
                    collect_nested_free_in(st, out, skip_returns);
                }
            }
            if let Some(f) = finalizer {
                for st in f {
                    collect_nested_free_in(st, out, skip_returns);
                }
            }
        }
        Stmt::Switch { disc, cases } => {
            collect_nested_free_expr(disc, out);
            for case in cases {
                if let Some(t) = &case.test {
                    collect_nested_free_expr(t, out);
                }
                for st in &case.body {
                    collect_nested_free_in(st, out, skip_returns);
                }
            }
        }
        Stmt::Throw(t) => collect_nested_free_expr(t, out),
        Stmt::Labeled { body, .. } => collect_nested_free_in(body, out, skip_returns),
        Stmt::ClassDecl(c) => class_free(c, out),
        _ => {}
    }
}

fn collect_nested_free_expr<'a>(e: &'a Expr, out: &mut Names<'a>) {
    match e {
        Expr::Function(f) => fn_node_free(f, out),
        Expr::Arrow(a) => arrow_free(a, out),
        Expr::Class(c) => class_free(c, out),
        Expr::Binary { left, right, .. } => {
            collect_nested_free_expr(left, out);
            collect_nested_free_expr(right, out);
        }
        Expr::Logical { left, right, .. } => {
            collect_nested_free_expr(left, out);
            collect_nested_free_expr(right, out);
        }
        Expr::Unary { arg, .. } => collect_nested_free_expr(arg, out),
        // Only the VALUE side: a target cannot hold a function literal that is
        // not already inside one of its own key expressions, which this walk did
        // not visit before the port either.
        // The TARGET too: `[a = () => x] = []` nests a function in a default.
        Expr::Assign { target, value, .. } => {
            target_nested_free(target, out);
            collect_nested_free_expr(value, out);
        }
        Expr::Cond { test, cons, alt } => {
            collect_nested_free_expr(test, out);
            collect_nested_free_expr(cons, out);
            collect_nested_free_expr(alt, out);
        }
        Expr::Call(c) => {
            collect_nested_free_expr(&c.callee, out);
            for arg in &c.args {
                // A SPREAD operand is walked like any argument: a closure in it
                // (`Math.max(...xs.map(o => o[key]))`) captures `key` all the
                // same. Skipping it (a pre-port asymmetry with `expr_refs`) left
                // `key` a register and the closure read a global.
                match arg {
                    Arg::Expr(e) | Arg::Spread(e) => collect_nested_free_expr(e, out),
                }
            }
        }
        Expr::New { callee, args, .. } => {
            collect_nested_free_expr(callee, out);
            for arg in args {
                match arg {
                    Arg::Expr(e) | Arg::Spread(e) => collect_nested_free_expr(e, out),
                }
            }
        }
        Expr::Await(a) => collect_nested_free_expr(a, out),
        Expr::Yield { arg, .. } => {
            if let Some(a) = arg {
                collect_nested_free_expr(a, out);
            }
        }
        Expr::Seq(exprs) => {
            for e in exprs {
                collect_nested_free_expr(e, out);
            }
        }
        Expr::Template(t) => {
            for e in &t.exprs {
                collect_nested_free_expr(e, out);
            }
        }
        Expr::TaggedTemplate { tag, quasi } => {
            collect_nested_free_expr(tag, out);
            for e in &quasi.exprs {
                collect_nested_free_expr(e, out);
            }
        }
        Expr::Member(m) => {
            collect_nested_free_expr(&m.object, out);
            if let MemberProp::Computed(k) = &m.prop {
                collect_nested_free_expr(k, out);
            }
        }
        Expr::Array(els, _) => {
            for el in els.iter().flatten() {
                // Spread walked, as for a call argument.
                match el {
                    ArrayElem::Expr(e) | ArrayElem::Spread(e) => collect_nested_free_expr(e, out),
                }
            }
        }
        Expr::Object(members, _) => {
            for member in members {
                match member {
                    ObjectMember::Prop { key, value, .. } => {
                        if let PropKey::Computed(ke) = key {
                            collect_nested_free_expr(ke, out);
                        }
                        collect_nested_free_expr(value, out);
                    }
                    // Reached through the property VALUE before the port, when a
                    // method was an `ObjectProperty` holding a `FunctionExpression`.
                    ObjectMember::Method { key, func }
                    | ObjectMember::Get { key, func }
                    | ObjectMember::Set { key, func } => {
                        if let PropKey::Computed(ke) = key {
                            collect_nested_free_expr(ke, out);
                        }
                        fn_node_free(func, out);
                    }
                    ObjectMember::Spread(e) => collect_nested_free_expr(e, out),
                }
            }
        }
        // Same as in `expr_refs`: a nested function inside an optional chain
        // must still be scanned, or the names it captures go unseen.
        Expr::Chain(inner) => collect_nested_free_expr(inner, out),
        // An update target's base and computed key (`o[(() => k)()]++`).
        Expr::Update { target, .. } => target_nested_free(target, out),
        Expr::PrivateIn { object, .. } => collect_nested_free_expr(object, out),
        Expr::ImportCall { spec, options, .. } => {
            collect_nested_free_expr(spec, out);
            if let Some(o) = options {
                collect_nested_free_expr(o, out);
            }
        }
        // No nested function can hide in a leaf. Listed rather than caught by
        // `_` so a new variant has to decide.
        Expr::Ident(_)
        | Expr::This
        | Expr::Super
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Num(_)
        | Expr::BigInt(_)
        | Expr::Str(_)
        | Expr::Regex { .. }
        | Expr::NewTarget
        | Expr::ImportMeta => {}
    }
}

fn param_names<'a>(p: &'a Params) -> Vec<&'a str> {
    // Every name a parameter list binds — plain identifiers, destructuring-pattern
    // leaves, and the rest parameter — so a nested function's own params shadow
    // outer bindings (they must NOT be reported as free / captured). Defaults are
    // `Pattern::Assign` and the rest parameter is `Pattern::Rest`, both inside
    // `items`, so one pass covers what used to need three.
    let mut set = Names::default();
    for item in &p.items {
        pattern_names(item, &mut set);
    }
    #[cfg(not(feature = "safe-sandbox"))]
    {
        set.into_iter().collect()
    }
    #[cfg(feature = "safe-sandbox")]
    {
        set.into_iter()
            .map(|n| match n {
                SafeName::Borrowed(s) => s,
                SafeName::Cached(_) => unreachable!("pattern_names only inserts Borrowed"),
            })
            .collect()
    }
}
