//! The parser: recursive descent over [`super::lexer`], producing
//! [`super::ast`].
//!
//! ## Why hand-written
//!
//! Not for speed — parsing is ~12% of the cost of getting from source to
//! bytecode. For the ~2,200 static-semantics EARLY ERRORS the engine cannot
//! currently raise, every one of which needs binding, strictness or positional
//! state that only exists *while parsing*. A tree handed over after the fact
//! cannot reconstruct "was this the second `let x` in this scope".
//!
//! ## The three hard parts, and how they are handled here
//!
//! **1. Cover grammars.** JavaScript has three places where a prefix is
//! ambiguous for an unbounded distance, and no amount of lookahead fixes them:
//!
//! - `( a, b )` is either a parenthesized expression or arrow parameters, and
//!   the `=>` that decides it comes after the closing paren.
//! - `{ a = 1 }` is either an object literal (a SyntaxError, because
//!   `CoverInitializedName` is not a valid property) or a destructuring target
//!   (perfectly legal), decided by a later `=`.
//! - `async` is an identifier, a call target, or a function/arrow modifier.
//!
//! The technique is the spec's own: parse the permissive superset once, RECORD
//! rather than raise the errors that are fatal in one reading but not the
//! other, and discharge them when the ambiguity resolves. [`Cover`] holds those
//! deferred errors. Never backtrack, never re-lex.
//!
//! **2. ASI.** Driven entirely by [`Token::newline_before`], which the lexer
//! already computes correctly through block comments.
//!
//! **3. Scope tracking for early errors.** [`ScopeStack`] is the one structure
//! shared by the duplicate-declaration, parameter, for-head and export rules.
//! It is discarded when parsing finishes — the compiler builds its own.

use super::ast::*;
use super::lexer::{LexError, Lexer};
use super::token::{Keyword, Punct, Span, Token, TokenKind};

/// A syntax error, with the byte offset it was found at.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxError {
    pub msg: String,
    pub pos: u32,
}

impl SyntaxError {
    // Keep error allocation out of the successful WASM parser paths.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), cold)]
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), inline(never))]
    pub(crate) fn new(msg: impl Into<String>, pos: u32) -> SyntaxError {
        SyntaxError {
            msg: msg.into(),
            pos,
        }
    }
}

impl From<LexError> for SyntaxError {
    fn from(e: LexError) -> SyntaxError {
        SyntaxError {
            msg: e.msg,
            pos: e.pos,
        }
    }
}

pub type PResult<T> = Result<T, SyntaxError>;

/// Recursive-descent work is deliberately capped in the hardened build.  A
/// JavaScript source file is data supplied by the guest; letting its grammar
/// nesting map one-for-one onto the native (or WebAssembly) call stack turns a
/// syntax error into a process abort.  This is a parser-stack limit, not the VM
/// call-stack limit used while executing JavaScript.  It is the load-bearing
/// one of the three: the completed-AST validator below cannot help here,
/// because with this counter disabled a deeply nested `if` kills the process
/// while still being parsed, long before there is a tree to validate.
///
/// MEASURED 2026-08-30 against the shipped hardened profile — rustc 1.92.0,
/// wasm-bindgen 0.2.126, linked with the release workflow's own
/// `-C link-arg=-zstack-size=1048576`.  The counter reaches 795 before the
/// shadow stack walks off the bottom of linear memory; the module then traps
/// with `RuntimeError: memory access out of bounds` and cannot be re-entered,
/// so there is no softer failure past this point to fall back on.  The worst
/// shape is an `else if` ladder at roughly 1.3 KB of stack per counter unit.
/// Doubling `-zstack-size` doubles that ceiling to within 2%, which is how we
/// know the linker's stack is the only thing bounding it.
///
/// 48 rejected working code.  Across a 36-file real-application corpus the
/// deepest file needs 51 (a 26-branch `else if` ladder, one counter unit per
/// branch), and the host preamble spends 23 of the budget before the guest's
/// first token.  192 is 3.8x what the deepest real program needs and 4.1x
/// below the trap.  Prefer that 4x to a tighter fit: the same source measured
/// ~5% differently between two builds of it, so 795 is a property of this
/// compiler's frame layout rather than of the grammar.  Re-run the bisection
/// after a rustc or wasm-bindgen bump instead of trusting the number.
#[cfg(feature = "safe-sandbox")]
pub const MAX_SAFE_SYNTAX_RECURSION: usize = 192;

/// Left-associated operator/member chains are built iteratively by the parser,
/// but produce a recursively-shaped AST consumed by the compiler and capture
/// analysis.  Bound each individual grammar tier before constructing a tree
/// deep enough to overflow those later walks.
///
/// Read the units before changing this.  `check_syntax_chain` is called with
/// the number of links ALREADY accepted and rejects on `>=`, so the constant is
/// a count of links and admits one more operand than that.  16 therefore
/// rejected an 18-term sum, which is ordinary arithmetic, not an attack — that
/// is how it broke a shipped application whose one-line state hash adds 22
/// register buffers together.
///
/// MEASURED 2026-08-30, same profile as MAX_SAFE_SYNTAX_RECURSION: the
/// post-parse recursive walks survive roughly 2131 links on a left spine
/// before the shadow stack traps, so 16 sat two orders of magnitude below the
/// hardware.  The deepest chain in the real-application corpus is 21 links.
/// 128 is 6x that and 16x below the trap.
///
/// It is deliberately equal to `limits::MAX_SAFE_AST_NESTING`, because an
/// N-link chain builds a tree of depth N+1: anything this guard let past would
/// be rejected by the completed-AST validator regardless, and this guard's job
/// is only to reject it before the tree is built.  Raise the two together or
/// not at all — raising this one alone changes nothing a guest can observe.
#[cfg(feature = "safe-sandbox")]
pub const MAX_SAFE_SYNTAX_CHAIN: usize = 128;

/// The default (native) profile's parser-stack budget, in the same units as
/// [`MAX_SAFE_SYNTAX_RECURSION`]. The native CLI is not a hostile-code
/// boundary, but `eval`/`Function` of generated or user-supplied text is
/// ordinary trusted code, and without a bound recursive descent mapped its
/// nesting one-for-one onto the Rust stack: `eval('('.repeat(40000) + '1' +
/// ')'.repeat(40000))` aborted the whole process with an uncatchable stack
/// overflow where node throws a RangeError.
///
/// Sized for the CLI's 256 MiB interpreter thread (and the test harnesses'
/// 256 MiB threads), and to accept every nesting depth real code reaches
/// (29,310 files of npm and application JavaScript compile unchanged; the
/// deepest shape in them is far below this). MEASURED 2026-09-15 with a
/// `Function(source)` bisection per shape, deepest accepted here / by node
/// v24.19: parentheses 2,726 / 1,773; array literals 2,727 / 2,388; object
/// literals 1,363 / 757; arrows 2,726 / 926; template substitutions 2,726 /
/// 2,069; blocks 4,092 / 2,834; `else if` arms 7,812 / 4,153; `a=a=…` 8,179 /
/// 3,267; nested functions 8,184 / 1,070. Node takes a few cheap-per-level
/// shapes deeper than this bound: unary `!!…` 8,179 / 10,346, conditional
/// alternates `a?0:a?0:…` 8,174 / ≥200,000, and (through
/// [`MAX_NATIVE_SYNTAX_CHAIN`]) `||`/`&&`/`??` and string `+` spines at
/// 32,768 links / ≥300,000. Nothing real writes eight thousand `!` or two
/// hundred thousand ternaries in a row, and a deeper bound costs stack the
/// expensive shapes need. The most expensive shape per unit is a nested
/// function: the
/// release build survived ~21,000 of them on 256 MiB before this guard,
/// ~12.5 KB each through parser and compiler, so the budget spends at most
/// ~100 MiB and leaves the rest for the native frames an `eval` may already
/// sit under.
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_NATIVE_SYNTAX_RECURSION: usize = 8192;

/// The default profile's per-tier chain limit, in the units of
/// [`MAX_SAFE_SYNTAX_CHAIN`]. Equal to `limits::MAX_NATIVE_AST_NESTING` for
/// the same reason the safe pair is equal. Chains are parsed iteratively, so
/// this bounds the recursive walks after the parser rather than the parser
/// itself: a million-term `a.x.x…` or `1+1+…` overflowed capture analysis,
/// the compiler or the tree's drop, and a 100,000-term numeric spine already
/// failed to compile ("function needs more than 32768 registers").
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_NATIVE_SYNTAX_CHAIN: usize = 32_768;

#[cfg(feature = "safe-sandbox")]
const SYNTAX_RECURSION_LIMIT: usize = MAX_SAFE_SYNTAX_RECURSION;
#[cfg(not(feature = "safe-sandbox"))]
const SYNTAX_RECURSION_LIMIT: usize = MAX_NATIVE_SYNTAX_RECURSION;
#[cfg(feature = "safe-sandbox")]
const SYNTAX_CHAIN_LIMIT: usize = MAX_SAFE_SYNTAX_CHAIN;
#[cfg(not(feature = "safe-sandbox"))]
const SYNTAX_CHAIN_LIMIT: usize = MAX_NATIVE_SYNTAX_CHAIN;

/// What a guest sees when source nesting runs out of budget. The hardened
/// profile keeps its long-standing SyntaxError; the default profile reports
/// the resource limit the way node does, as a (catchable, from `eval` and
/// `Function`) RangeError.
#[cfg(feature = "safe-sandbox")]
const SYNTAX_NESTING_ERROR: &str = "SyntaxError: source nesting exceeds the sandbox limit";
#[cfg(not(feature = "safe-sandbox"))]
const SYNTAX_NESTING_ERROR: &str =
    "RangeError: Maximum call stack size exceeded (source nesting is too deep)";
#[cfg(feature = "safe-sandbox")]
const SYNTAX_CHAIN_ERROR: &str =
    "SyntaxError: source expression nesting exceeds the sandbox limit";
#[cfg(not(feature = "safe-sandbox"))]
const SYNTAX_CHAIN_ERROR: &str =
    "RangeError: Maximum call stack size exceeded (source expression chain is too long)";
#[cfg(not(feature = "safe-sandbox"))]
const SYNTAX_TREE_ERROR: &str =
    "RangeError: Maximum call stack size exceeded (syntax tree is too deep)";

/// The default profile's ceiling on the running tree-height bound (see the
/// `tree_depth` field), checked at every chain link. Twice the most the bound
/// can exceed `limits::MAX_NATIVE_AST_NESTING` by for a tree that is within
/// it — `TREE_LEVELS_PER_ACTIVATION` for each of at most
/// `MAX_NATIVE_SYNTAX_RECURSION` nested activations — so no program the
/// validator accepts is refused here. Cheap to drop: a release build dropped
/// a 3,000,000-level spine on its 256 MiB thread and overflowed at 6,000,000.
#[cfg(not(feature = "safe-sandbox"))]
pub const MAX_NATIVE_TREE_DEPTH_BOUND: usize = 2
    * (MAX_NATIVE_SYNTAX_RECURSION * TREE_LEVELS_PER_ACTIVATION
        + super::limits::MAX_NATIVE_AST_NESTING);

/// Grammar parameters — the `[Yield]`, `[Await]`, `[In]`, `[Return]` subscripts
/// the spec threads through its productions, plus strictness.
///
/// Saved and restored around every construct that changes them, which is why
/// this is `Copy`: a function body resets `yield`/`await` from its own
/// generator/async flags rather than inheriting the enclosing ones, and an
/// arrow does the opposite (it inherits, because it has no binding of its own).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ctx {
    pub strict: bool,
    /// `yield` is a keyword here (inside a generator).
    pub yield_: bool,
    /// `await` is a keyword here (inside an async function, or a module's top
    /// level, where top-level await is legal).
    pub await_: bool,
    /// The `[In]` parameter: false only inside a `for` head, where a bare `in`
    /// would be mistaken for the `for-in` separator.
    pub in_: bool,
    /// `return` is legal (inside a function body, or `Goal::FunctionBody`).
    pub return_: bool,
    /// `new.target` is legal.
    pub new_target: bool,
    /// `super.x` is legal (a method).
    pub super_prop: bool,
    /// `super()` is legal (a derived constructor).
    pub super_call: bool,
    /// Inside a class field initializer or static block, where `arguments` is an
    /// early error.
    pub in_field_init: bool,
    /// Inside iteration/switch, for `break`/`continue` validity.
    pub in_loop: bool,
    pub in_switch: bool,
}

impl Default for Ctx {
    fn default() -> Ctx {
        Ctx {
            strict: false,
            yield_: false,
            await_: false,
            in_: true,
            return_: false,
            new_target: false,
            super_prop: false,
            super_call: false,
            in_field_init: false,
            in_loop: false,
            in_switch: false,
        }
    }
}

/// Errors deferred because the construct they occurred in is still ambiguous.
///
/// A cover region is parsed as the permissive superset of two productions. Some
/// things are fatal only if it turns out to be an expression (`...rest`,
/// `{a = 1}`), others only if it turns out to be a binding target (`a++`,
/// `new x`). Recording both and discharging the losing one when the `=>` or `=`
/// arrives is what avoids backtracking.
///
/// The FIRST of each kind wins, because the spec reports the earliest error.
#[derive(Debug, Clone, Default)]
pub(crate) struct Cover {
    /// Legal only as a binding/target: `...rest`, `{a = 1}`, a trailing comma
    /// after a rest element.
    pub pattern_only: Option<SyntaxError>,
    /// Legal only as an expression: `a++`, `new x`, a call, a literal.
    pub expr_only: Option<SyntaxError>,
    /// `yield`/`await` USED AS EXPRESSIONS inside the region. Legal where they
    /// stand, illegal in the arrow parameters the region may become — so this
    /// cannot be decided until the `=>` is seen.
    pub yield_await: Vec<SyntaxError>,
    /// `await` used as an IDENTIFIER inside the region — a perfectly ordinary
    /// name in a sloppy Script, so it parses. But an AsyncArrowFunction's
    /// `ArrowFormalParameters[~Yield, +Await]` reserve it, so `async(await) =>
    /// {}`, `async(a = await) => {}` and `async(...await) => {}` are all early
    /// errors, and which reading applies is not known until the `=>` (and the
    /// leading `async`) are both in hand. Separate from `yield_await`: that one
    /// fires for a plain arrow too, this one ONLY for an async arrow.
    pub await_ident: Vec<SyntaxError>,
}

/// What kind of binding a name introduces. Decides which duplicate-declaration
/// rule applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindKind {
    Var,
    Let,
    Const,
    Class,
    /// A plain `FunctionDeclaration` — the ONLY shape Annex B B.3.2.4/B.3.2.5
    /// let repeat inside a Block or a CaseBlock.
    Function,
    /// A `GeneratorDeclaration`, `AsyncFunctionDeclaration` or
    /// `AsyncGeneratorDeclaration`. Scoped exactly like `Function` (its name is
    /// var-scoped where `TopLevelVarDeclaredNames` applies), but held apart
    /// because the Annex B duplicate carve-out names `FunctionDeclaration`
    /// specifically: `{ function* f(){} function* f(){} }` is an error in every
    /// mode, and so is a plain/generator PAIR in either order.
    GenFunction,
    Import,
}

/// Where a Statement sits. Three Annex B / §14.x rules read this, and they
/// disagree with each other, so the position has to be carried rather than
/// inferred:
///
///   * B.3.2 lets a bare `FunctionDeclaration` be a `LabelledItem`
///     (`l: function f(){}`) in sloppy code.
///   * B.3.4 lets one be an `IfStatement` clause (`if (x) function f(){}`).
///   * Every other Statement position — a loop body, a `with` body — takes no
///     declaration at all.
///   * And §14.6.1/§14.7.x add `IsLabelledFunction(Statement) is false` to
///     if/else and to every loop, so `if (x) l: function f(){}` is an error
///     even though both halves are individually legal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StmtPos {
    /// A `StatementListItem`'s Statement, or a LabelledStatement body that
    /// itself sits at statement-list level.
    ListItem,
    /// An `if`/`else` clause.
    IfClause,
    /// A loop body or a `with` body.
    Nested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeKind {
    Script,
    Module,
    Function,
    Block,
    /// A `switch`'s CaseBlock is ONE scope spanning every clause, not one per
    /// clause — `switch (x) { case 1: let a; case 2: let a; }` is a duplicate.
    Switch,
    Catch,
    /// A `for` head, so `for (let x of ...) { let x; }` is legal but
    /// `for (let x of ...) let x;` is not.
    ForHead,
    ClassStaticBlock,
}

#[derive(Debug)]
pub(crate) struct Scope {
    pub kind: ScopeKind,
    lex: Vec<(Name, BindKind, u32)>,
    var: Vec<(Name, u32)>,
    /// `lex`'s names once it holds `NAME_INDEX_MIN` of them: `(all, non_fn)`,
    /// where `non_fn` tracks names with any non-FunctionDeclaration entry (the
    /// Annex B duplicate carve-out, `declare_lexical`). Shares `FxHashSet<Name>`
    /// with `var_index`.
    lex_index: Option<(rustc_hash::FxHashSet<Name>, rustc_hash::FxHashSet<Name>)>,
    /// `var`'s names once it holds `NAME_INDEX_MIN` of them.
    var_index: Option<rustc_hash::FxHashSet<Name>>,
    /// `var` stops here: Script, Module, Function, ClassStaticBlock.
    pub var_boundary: bool,
    /// Annex B B.3.5: `catch (e) { var e; }` is legal for a SIMPLE catch
    /// parameter only, so the exception has to know the parameter's shape.
    pub simple_catch_param: Option<Name>,
}

/// Entries a scope's name list holds before it is indexed. Each declaration
/// checks its scope (and every one out to the var boundary) for the name, so
/// scanning made a body of n declarations parse in O(n^2): 6,400 `var`s took
/// a third of a second (f2i-com/zipp.org#72). Most scopes are a few names,
/// which a scan finds faster than a hash.
const NAME_INDEX_MIN: usize = 16;

impl Scope {
    /// A lexical entry for `name` that the carve-out does not excuse: any,
    /// or, with `annexb_dup_ok`, one that is not a plain FunctionDeclaration.
    fn lex_conflict(&self, name: &str, annexb_dup_ok: bool) -> bool {
        match &self.lex_index {
            Some((all, non_fn)) => {
                if annexb_dup_ok {
                    non_fn.contains(name)
                } else {
                    all.contains(name)
                }
            }
            None => self
                .lex
                .iter()
                .any(|(n, k, _)| &**n == name && !(annexb_dup_ok && *k == BindKind::Function)),
        }
    }

    /// Remove an import binding of `name`, if this scope has one.
    fn take_import(&mut self, name: &str) -> bool {
        if !self.lex.iter().any(|(n, k, _)| &**n == name && *k == BindKind::Import) {
            return false;
        }
        self.lex.retain(|(n, k, _)| !(&**n == name && *k == BindKind::Import));
        if let Some((all, non_fn)) = self.lex_index.as_mut() {
            all.remove(name);
            non_fn.remove(name);
            for (n, k, _) in &self.lex {
                if &**n == name {
                    all.insert(n.clone());
                    if *k != BindKind::Function {
                        non_fn.insert(n.clone());
                    }
                }
            }
        }
        true
    }

    fn has_lex(&self, name: &str) -> bool {
        match &self.lex_index {
            Some((all, _)) => all.contains(name),
            None => self.lex.iter().any(|(n, _, _)| &**n == name),
        }
    }

    fn has_var(&self, name: &str) -> bool {
        match &self.var_index {
            Some(index) => index.contains(name),
            None => self.var.iter().any(|(n, _)| &**n == name),
        }
    }

    fn push_lex(&mut self, name: &str, kind: BindKind, pos: u32) {
        let owned: Name = name.into();
        if let Some((all, non_fn)) = self.lex_index.as_mut() {
            all.insert(owned.clone());
            if kind != BindKind::Function {
                non_fn.insert(owned.clone());
            }
        }
        self.lex.push((owned, kind, pos));
        if self.lex_index.is_none() && self.lex.len() >= NAME_INDEX_MIN {
            let mut all = rustc_hash::FxHashSet::default();
            let mut non_fn = rustc_hash::FxHashSet::default();
            for (n, k, _) in &self.lex {
                all.insert(n.clone());
                if *k != BindKind::Function {
                    non_fn.insert(n.clone());
                }
            }
            self.lex_index = Some((all, non_fn));
        }
    }

    /// Record a `var` name unless the scope has it already.
    fn push_var(&mut self, name: &str, pos: u32) {
        if self.has_var(name) {
            return;
        }
        let owned: Name = name.into();
        if let Some(index) = self.var_index.as_mut() {
            index.insert(owned.clone());
        }
        self.var.push((owned, pos));
        if self.var_index.is_none() && self.var.len() >= NAME_INDEX_MIN {
            self.var_index = Some(self.var.iter().map(|(n, _)| n.clone()).collect());
        }
    }
}

/// The scope chain, owned by the parser and thrown away when it finishes.
///
/// Exists solely to raise early errors. The compiler builds its own scope
/// structures from the tree afterwards; duplicating them onto AST nodes would
/// be dead weight everywhere except here.
#[derive(Debug, Default)]
pub(crate) struct ScopeStack {
    pub scopes: Vec<Scope>,
    /// TypeScript: a value declaration may share its name with an import,
    /// which TypeScript then knows to be a type (they live in different
    /// declaration spaces: `import { Symbol }` of an interface beside `function
    /// Symbol`). The import gives way, and its name is recorded here for the
    /// import to be dropped (`lang/ts/elide.rs`). Read through [`Self::ts`].
    pub(crate) ts_on: bool,
    pub(crate) import_clashes: Vec<Name>,
}

impl ScopeStack {
    /// The scopes are a TypeScript file's: never in a build without the
    /// `typescript` feature (see [`Parser::ts`]).
    #[inline(always)]
    pub(crate) fn ts(&self) -> bool {
        cfg!(feature = "typescript") && self.ts_on
    }

    pub(crate) fn push(&mut self, kind: ScopeKind) {
        let var_boundary = matches!(
            kind,
            ScopeKind::Script
                | ScopeKind::Module
                | ScopeKind::Function
                | ScopeKind::ClassStaticBlock
        );
        self.scopes.push(Scope {
            kind,
            lex: Vec::new(),
            var: Vec::new(),
            lex_index: None,
            var_index: None,
            var_boundary,
            simple_catch_param: None,
        });
    }

    /// Pop, propagating `var` names outward to the nearest var boundary — this
    /// is what makes `{ var x; }` a function-scoped declaration, and it is where
    /// `let x; { var x; }` is finally caught.
    pub(crate) fn pop(&mut self) -> PResult<()> {
        let Some(scope) = self.scopes.pop() else {
            return Ok(());
        };
        if scope.var_boundary {
            return Ok(());
        }
        for (name, pos) in scope.var {
            self.declare_var(&name, pos)?;
        }
        Ok(())
    }

    /// `annexb_dup_ok`: Annex B.3.2.4/B.3.2.5 drop the duplicate-
    /// `LexicallyDeclaredNames` error in a Block or a CaseBlock when the source
    /// is NOT strict and BOTH entries come from FunctionDeclarations — which is
    /// what makes `{ function f(){} function f(){} }` legal in sloppy code and
    /// an error under `"use strict"`.
    ///
    /// BOTH is the load-bearing word. The carve-out names `FunctionDeclaration`,
    /// so a generator or async declaration on EITHER side re-arms the error:
    /// `{ function f(){} function* f(){} }` is a SyntaxError in every mode. The
    /// caller passes `annexb_dup_ok = false` for the new entry's side and
    /// [`BindKind::GenFunction`] keeps the existing entry's side honest.
    pub(crate) fn declare_lexical(
        &mut self,
        name: &str,
        kind: BindKind,
        pos: u32,
        annexb_dup_ok: bool,
    ) -> PResult<()> {
        if self.ts() && kind != BindKind::Import {
            self.ts_take_import(name);
        }
        let Some(scope) = self.scopes.last_mut() else {
            return Ok(());
        };
        if scope.lex_conflict(name, annexb_dup_ok) || scope.has_var(name) {
            return Err(SyntaxError::new(
                format!("SyntaxError: Identifier '{name}' has already been declared"),
                pos,
            ));
        }
        scope.push_lex(name, kind, pos);
        Ok(())
    }

    /// A FunctionDeclaration's name is VAR-scoped only at the top level of a
    /// Script, a FunctionBody or a ClassStaticBlock (the spec's
    /// `TopLevelVarDeclaredNames`). At a MODULE's top level it is lexical
    /// (`ModuleItemList` uses the plain `LexicallyDeclaredNames`), and inside a
    /// Block, a CaseBlock or a catch body it is block-scoped — so it must not be
    /// walked out to the nearest var boundary and checked against bindings it
    /// can never actually collide with.
    /// The parse position is a ModuleItemList's own top level — the only place
    /// an `import` or `export` DECLARATION may appear. A function body, an
    /// arrow body or a plain Block all push a scope, so depth alone settles it.
    pub(crate) fn at_module_top_level(&self) -> bool {
        self.scopes.len() == 1 && self.scopes[0].kind == ScopeKind::Module
    }

    /// The same for a script's own top level.
    pub(crate) fn at_script_top_level(&self) -> bool {
        self.scopes.len() == 1 && self.scopes[0].kind == ScopeKind::Script
    }

    /// Is `name` declared in a scope inside the outermost one, so a reference
    /// to it here does not reach a top-level binding of that name?
    pub(crate) fn shadowed(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .skip(1)
            .any(|s| s.has_lex(name) || s.has_var(name))
    }

    /// How many scopes are open.
    pub(crate) fn depth(&self) -> usize {
        self.scopes.len()
    }

    /// Is `name` declared in a scope opened after the first `depth`?
    pub(crate) fn binds_from(&self, depth: usize, name: &str) -> bool {
        self.scopes
            .iter()
            .skip(depth)
            .any(|s| s.has_lex(name) || s.has_var(name))
    }

    /// Is `name` declared in the innermost scope (lexically or by a `var`)?
    pub(crate) fn declared_here(&self, name: &str) -> bool {
        self.scopes
            .last()
            .is_some_and(|s| s.has_lex(name) || s.has_var(name))
    }

    /// Is `name` bound anywhere at the module's top level (lexically or by a
    /// `var`)? An `export { x }` must resolve to such a binding.
    pub(crate) fn module_binds(&self, name: &str) -> bool {
        self.scopes.iter().any(|s| s.has_lex(name) || s.has_var(name))
    }

    /// May a `using` / `await using` declaration appear in the current scope?
    ///
    /// Explicit resource management scopes disposal to a BLOCK, so the proposal
    /// bans the declaration exactly where there is no block to hang it on: a
    /// Script's top level, an eval's top level (which is a Script here), and
    /// directly in a CaseClause or DefaultClause. A Module's top level IS
    /// allowed — it has a proper environment record — and so is a `for`-of head.
    pub(crate) fn using_decl_allowed(&self) -> bool {
        !matches!(
            self.scopes.last().map(|s| s.kind),
            Some(ScopeKind::Script) | Some(ScopeKind::Switch) | None
        )
    }

    pub(crate) fn fn_decl_is_var_scoped(&self) -> bool {
        matches!(
            self.scopes.last().map(|s| s.kind),
            Some(ScopeKind::Script | ScopeKind::Function | ScopeKind::ClassStaticBlock)
        )
    }

    /// Seed a parameter name into the CURRENT scope's var list. Unlike
    /// `declare_var` this raises nothing: the parameter list's own duplicate
    /// rules are checked separately, and a parameter cannot conflict with a
    /// binding that does not exist yet.
    pub(crate) fn declare_param(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.push_var(name, 0);
        }
    }

    /// TypeScript: a value declaration of `name` in the innermost scope takes
    /// the place of an import binding of it there (see `import_clashes`).
    pub(crate) fn ts_take_import(&mut self, name: &str) {
        if self.scopes.len() == 1 && self.scopes[0].take_import(name) {
            self.import_clashes.push(name.into());
        }
    }

    /// A `var` conflicts with any lexical binding between here and the nearest
    /// var boundary, inclusive.
    pub(crate) fn declare_var(&mut self, name: &str, pos: u32) -> PResult<()> {
        if self.ts() {
            self.ts_take_import(name);
        }
        for scope in self.scopes.iter().rev() {
            if let Some(p) = &scope.simple_catch_param {
                // Annex B B.3.5 carve-out.
                if &**p == name {
                    break;
                }
            }
            if scope.has_lex(name) {
                return Err(SyntaxError::new(
                    format!("SyntaxError: Identifier '{name}' has already been declared"),
                    pos,
                ));
            }
            if scope.var_boundary {
                break;
            }
        }
        // Record in the CURRENT scope, not at the boundary. `pop` walks the name
        // outward one scope at a time (re-running the check above at each), so it
        // still reaches the boundary — but on the way it stays visible to the
        // block it was written in, which is what `{ var f; let f }` needs: the
        // spec's Block early error compares LexicallyDeclaredNames against the
        // VarDeclaredNames of the SAME StatementList, and jumping straight to the
        // boundary erased exactly that association. `var f; { let f }` stays
        // legal because there the `var` is recorded in the outer scope.
        if let Some(scope) = self.scopes.last_mut() {
            scope.push_var(name, pos);
        }
        Ok(())
    }
}

/// Options the caller supplies. The goal is never sniffed: the engine has to
/// decide it once, explicitly, and a wrong guess changes strictness and whether
/// top-level `return` is legal.
#[derive(Debug, Clone)]
pub struct ParseOptions {
    pub goal: Goal,
    /// A direct eval from strict code, or `new Function` from a strict caller.
    pub force_strict: bool,
    /// Inherited from an eval call site — grammar parameters, not guesses.
    pub allow_return: bool,
    pub allow_new_target: bool,
    pub allow_super_property: bool,
    pub allow_super_call: bool,
    pub allow_await_expr: bool,
    pub allow_yield_expr: bool,
    /// Read TypeScript: the grammar of `crate::lang::ts`, whose types are
    /// checked and dropped as they are read, so the tree is the one the same
    /// program written in JavaScript would give.
    pub typescript: bool,
    /// TypeScript's `useDefineForClassFields`: class fields stay fields
    /// (defined on the instance) rather than becoming assignments at the head
    /// of the constructor (see `lang/ts/config.rs`).
    pub ts_define_fields: bool,
    /// TypeScript's `experimentalDecorators` and `emitDecoratorMetadata`:
    /// decorators are the legacy ones, lowered to tsc's helper calls (see
    /// `lang/ts/legacy.rs`).
    pub ts_legacy_decorators: bool,
    pub ts_decorator_metadata: bool,
    /// Read JSX (a `.jsx` or `.tsx` file), lowered as these options say
    /// (see `jsx.rs`).
    pub jsx: Option<super::jsx::JsxOptions>,
    /// Skip nested simple-parameter function bodies during the initial parse,
    /// recording only their source byte ranges for on-demand lazy parsing.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub skip_fn_bodies: bool,
}

impl Default for ParseOptions {
    fn default() -> ParseOptions {
        ParseOptions {
            goal: Goal::Script,
            force_strict: false,
            allow_return: false,
            allow_new_target: false,
            allow_super_property: false,
            allow_super_call: false,
            allow_await_expr: false,
            allow_yield_expr: false,
            typescript: false,
            ts_define_fields: false,
            ts_legacy_decorators: false,
            ts_decorator_metadata: false,
            jsx: None,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            skip_fn_bodies: false,
        }
    }
}

impl ParseOptions {
    pub fn script() -> ParseOptions {
        ParseOptions::default()
    }

    pub fn module() -> ParseOptions {
        ParseOptions {
            goal: Goal::Module,
            force_strict: true,
            allow_await_expr: true,
            ..Default::default()
        }
    }
}

pub struct Parser<'s> {
    lx: Lexer<'s>,
    src: &'s str,
    /// The current token. There is always one; EOF is a token.
    tok: Token,
    /// Byte offset of the token BEFORE `tok`, for error positions that should
    /// point at what preceded rather than what follows.
    prev_end: u32,
    pub(crate) ctx: Ctx,
    pub(crate) scopes: ScopeStack,
    pub(crate) cover: Cover,
    /// Labels in scope, for duplicate-label and `break`/`continue` target
    /// checks. Reset at every function boundary.
    pub(crate) labels: Vec<Name>,
    /// The expression just parsed was parenthesized. A one-slot flag rather
    /// than a wrapper node: parenthesization is observable in exactly two
    /// places, and both consume it immediately.
    pub(crate) parenthesized: bool,
    /// The grammar goal. `import`/`export` are declarations only in a module;
    /// in a script they are ordinary identifiers.
    pub(crate) goal: Goal,
    /// Where the Statement about to be parsed sits — see [`StmtPos`]. Reset to
    /// `ListItem` by every `parse_stmt_list_item`, so a braced body restores it
    /// automatically and only the unbraced single-statement forms have to set it.
    pub(crate) stmt_pos: StmtPos,
    /// Every name this module exports, for the duplicate-`ExportedNames` rule.
    pub(crate) exported_names: Vec<Name>,
    /// Local names an `export { … }` (with no `from`) referred to, and where.
    /// A module must declare every one of them, but the declaration may come
    /// LATER in the file, so the check waits until the module's top level is
    /// complete.
    pub(crate) pending_export_locals: Vec<(Name, u32)>,
    /// Counter for the private backing slot an auto-accessor (`accessor x`)
    /// desugars to. Unique across the whole parse, so a base class and a
    /// derived class that both declare `accessor x` get DISTINCT slots on the
    /// same instance (private names are keyed by string).
    pub(crate) accessor_seq: u32,
    /// A DecoratorList parsed before `export` (`@dec export class C {}`) or after
    /// it (`export @dec class C {}`), waiting for the ClassDeclaration it
    /// belongs to: `(offset of the first `@`, the list)`.
    pub(crate) pending_class_decorators: Option<(u32, Vec<super::ast::Expr>)>,
    /// Number of active recursive grammar entry points, bounded in every
    /// profile — tightly in the hardened one, by the native thread's stack in
    /// the default one (see [`MAX_NATIVE_SYNTAX_RECURSION`]).
    syntax_recursion: usize,
    /// A running UPPER BOUND on the height of the tree built so far by the
    /// current recursive activation, in `limits::validate_program_nesting`'s
    /// units: each activation reports `TREE_LEVELS_PER_ACTIVATION` above its
    /// tallest child, and every chain link one more. When the whole program's
    /// bound is within the limit the exact walk cannot fail, which is what
    /// lets the default profile skip that walk for ordinary code — it cost
    /// 3-5% of parse+compile on a 6 MB source.
    tree_depth: usize,
    /// The statements of the lists being parsed, innermost last
    /// (`parse_stmt_items`): each list gathers here and leaves in a `Vec`
    /// of exactly its length.
    pub(crate) stmt_scratch: Vec<Stmt>,
    /// The same for call arguments (`parse_args`).
    pub(crate) arg_scratch: Vec<Arg>,
    /// The same for object literal members (`parse_object_literal`).
    pub(crate) member_scratch: Vec<ObjectMember>,
    /// The source is TypeScript (`ParseOptions::typescript`): the hooks into
    /// `crate::lang::ts` are taken. Read through [`Self::ts`].
    ts_on: bool,
    /// What the TypeScript grammar keeps while it reads (see `lang/ts`).
    pub(crate) ts_state: crate::lang::ts::TsState,
    /// JSX's settings and what its lowering has used, when the file has JSX.
    pub(crate) jsx: Option<Box<super::jsx::JsxState>>,
    /// Pre-parser skip mode for nested function bodies (`ParseOptions::skip_fn_bodies`).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) skip_fn_bodies: bool,
    /// Current nesting depth of function/arrow bodies (0 at script top level).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(crate) fn_depth: u32,
}

/// Where a speculative parse started, to go back to: TypeScript decides some
/// prefixes (`(a): T => …` against `(a)`, `f<T>(x)` against `f < T > (x)`)
/// only by trying one reading. Everything a failed attempt may have changed
/// is here; the scratch lists and the recursion count restore themselves on
/// the error path.
pub(crate) struct Snapshot {
    pos: u32,
    tok: Token,
    prev_end: u32,
    ctx: Ctx,
    cover: Cover,
    labels: Vec<Name>,
    parenthesized: bool,
    stmt_pos: StmtPos,
    scope_depth: usize,
    tree_depth: usize,
    /// TypeScript's legacy-decorator classes open (`TsState::legacy_classes`).
    legacy_depth: usize,
}

/// How many validator levels one recursive activation may add above the
/// tallest subtree its children built: the node it constructs plus the
/// wrappers with no activation of their own between it and them. The widest
/// such stack is a class declaration's synthesized `accessor` getter —
/// statement, class, function, return statement, member, `this` — six levels;
/// eight leaves room for a wrapper added later.
const TREE_LEVELS_PER_ACTIVATION: usize = 8;

impl<'s> Parser<'s> {
    /// The source is TypeScript. Never in a build without the `typescript`
    /// feature: every hook into `crate::lang::ts` sits behind this, so that
    /// build's optimizer drops the whole TypeScript grammar.
    #[inline(always)]
    pub(crate) fn ts(&self) -> bool {
        cfg!(feature = "typescript") && self.ts_on
    }

    /// The source has JSX (a `.jsx` or `.tsx` file). Never in a build without
    /// the `typescript` feature, the one front end that reads such a file:
    /// each way into `parse::jsx` sits behind this, so that build's optimizer
    /// drops the JSX grammar as it drops TypeScript's. It was 26 KB of the
    /// JavaScript WebAssembly module and 16 KB of Lite, which never read JSX.
    #[inline(always)]
    pub(crate) fn jsx_on(&self) -> bool {
        cfg!(feature = "typescript") && self.jsx.is_some()
    }

    #[cfg(test)]
    pub fn new(src: &'s str, opts: ParseOptions) -> PResult<Parser<'s>> {
        Parser::new_exact(src, None, opts)
    }

    /// Constructs a parser and supplies the EXACT WTF-8 bytes `src` is a lossy
    /// view of — see [`Lexer::set_exact_src`]. Only `eval` or a `Function`
    /// constructor given a code string holding a lone surrogate has any.
    pub fn new_exact(
        src: &'s str,
        exact: Option<&'s [u8]>,
        opts: ParseOptions,
    ) -> PResult<Parser<'s>> {
        let mut lx = Lexer::new(src);
        lx.set_html_comments(opts.goal != Goal::Module);
        lx.set_exact_src(exact);
        // A program starts in operand position, so a leading `/` is a regex.
        let tok = lx.next_token(true)?;
        let ctx = Ctx {
            strict: opts.force_strict || opts.goal == Goal::Module,
            await_: opts.allow_await_expr || opts.goal == Goal::Module,
            yield_: opts.allow_yield_expr,
            return_: opts.allow_return || opts.goal == Goal::FunctionBody,
            new_target: opts.allow_new_target,
            super_prop: opts.allow_super_property,
            super_call: opts.allow_super_call,
            ..Ctx::default()
        };
        let goal = opts.goal;
        Ok(Parser {
            lx,
            src,
            tok,
            prev_end: 0,
            ctx,
            scopes: ScopeStack {
                ts_on: opts.typescript,
                ..ScopeStack::default()
            },
            cover: Cover::default(),
            labels: Vec::new(),
            parenthesized: false,
            goal,
            stmt_pos: StmtPos::ListItem,
            exported_names: Vec::new(),
            pending_export_locals: Vec::new(),
            accessor_seq: 0,
            pending_class_decorators: None,
            syntax_recursion: 0,
            tree_depth: 0,
            stmt_scratch: Vec::new(),
            arg_scratch: Vec::new(),
            member_scratch: Vec::new(),
            ts_on: opts.typescript,
            ts_state: crate::lang::ts::TsState {
                define_fields: opts.ts_define_fields,
                legacy_decorators: opts.ts_legacy_decorators,
                decorator_metadata: opts.ts_decorator_metadata,
                ..Default::default()
            },
            jsx: if cfg!(feature = "typescript") {
                opts.jsx.map(|o| Box::new(super::jsx::JsxState::new(o, src)))
            } else {
                None
            },
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            skip_fn_bodies: opts.skip_fn_bodies,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            fn_depth: 0,
        })
    }

    /// Construct a parser positioned at byte offset `start` of `src`, keeping
    /// exact file-relative byte offsets for lazy function-body parsing.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub fn new_at(src: &'s str, start: u32, opts: ParseOptions) -> PResult<Parser<'s>> {
        let mut lx = Lexer::new_at(src, start);
        lx.set_html_comments(opts.goal != Goal::Module);
        let tok = lx.next_token(true)?;
        let ctx = Ctx {
            strict: opts.force_strict || opts.goal == Goal::Module,
            await_: opts.allow_await_expr || opts.goal == Goal::Module,
            yield_: opts.allow_yield_expr,
            return_: opts.allow_return || opts.goal == Goal::FunctionBody,
            new_target: opts.allow_new_target,
            super_prop: opts.allow_super_property,
            super_call: opts.allow_super_call,
            ..Ctx::default()
        };
        let goal = opts.goal;
        Ok(Parser {
            lx,
            src,
            tok,
            prev_end: start,
            ctx,
            scopes: ScopeStack {
                ts_on: opts.typescript,
                ..ScopeStack::default()
            },
            cover: Cover::default(),
            labels: Vec::new(),
            parenthesized: false,
            goal,
            stmt_pos: StmtPos::ListItem,
            exported_names: Vec::new(),
            pending_export_locals: Vec::new(),
            accessor_seq: 0,
            pending_class_decorators: None,
            syntax_recursion: 0,
            tree_depth: 0,
            stmt_scratch: Vec::new(),
            arg_scratch: Vec::new(),
            member_scratch: Vec::new(),
            ts_on: opts.typescript,
            ts_state: crate::lang::ts::TsState::default(),
            jsx: None,
            skip_fn_bodies: opts.skip_fn_bodies,
            fn_depth: 0,
        })
    }

    /// The parser's position and state, for [`Self::rewind`].
    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            pos: self.lx.pos(),
            tok: self.tok.clone(),
            prev_end: self.prev_end,
            ctx: self.ctx,
            cover: self.cover.clone(),
            labels: self.labels.clone(),
            parenthesized: self.parenthesized,
            stmt_pos: self.stmt_pos,
            scope_depth: self.scopes.scopes.len(),
            tree_depth: self.tree_depth,
            legacy_depth: self.ts_state.legacy_classes.len(),
        }
    }

    /// Go back to `s`, undoing a speculative parse that failed or was not
    /// wanted.
    pub(crate) fn rewind(&mut self, s: Snapshot) {
        self.lx.seek(s.pos);
        self.tok = s.tok;
        self.prev_end = s.prev_end;
        self.ctx = s.ctx;
        self.cover = s.cover;
        self.labels = s.labels;
        self.parenthesized = s.parenthesized;
        self.stmt_pos = s.stmt_pos;
        self.scopes.scopes.truncate(s.scope_depth);
        self.tree_depth = s.tree_depth;
        self.ts_state.legacy_classes.truncate(s.legacy_depth);
    }

    /// The source text `start..end`.
    /// The whole source text.
    pub(crate) fn source(&self) -> &'s str {
        self.src
    }

    pub(crate) fn src_text(&self, start: u32, end: u32) -> &'s str {
        self.src.get(start as usize..end as usize).unwrap_or("")
    }

    /// The source text's length.
    pub(crate) fn src_len(&self) -> u32 {
        self.src.len() as u32
    }

    /// A one-token lookahead's rewind point: [`Self::save`] plus `prev_end`.
    pub(crate) fn peek_state(&self) -> (u32, Token, u32) {
        (self.lx.pos(), self.tok.clone(), self.prev_end)
    }

    pub(crate) fn peek_restore(&mut self, s: (u32, Token, u32)) {
        self.lx.seek(s.0);
        self.tok = s.1;
        self.prev_end = s.2;
    }

    /// The current token is a compound punctuator of which only the first
    /// character belongs to the production: `>>`, `>=` and the like ending a
    /// TypeScript type argument list (`Array<Array<T>>`), or `<<` opening one
    /// whose first type is generic (`Mock<<T>(x: T) => T>`). Take that
    /// character and lex the rest again as the token that follows it.
    pub(crate) fn split_first(&mut self) -> PResult<()> {
        let at = self.tok.span.start + 1;
        self.prev_end = at;
        self.lx.seek(at);
        self.tok = self.lx.next_token(false)?;
        Ok(())
    }

    /// Lex on from byte `pos`, whose token becomes the current one. JSX reads
    /// its own text and hands the lexer back its position this way; the
    /// trivia before the token is skipped, so `newline_before` is right.
    pub(crate) fn resume_at(&mut self, pos: u32, regex_allowed: bool) -> PResult<()> {
        self.prev_end = pos;
        self.lx.seek(pos);
        self.tok = self.lx.next_token(regex_allowed)?;
        Ok(())
    }

    /// The first byte at or after `pos` that is not whitespace or part of a
    /// comment. Moves the lexer, so a [`Self::resume_at`] must follow before
    /// tokens are read again.
    pub(crate) fn skip_trivia_from(&mut self, pos: u32) -> PResult<u32> {
        self.lx.seek(pos);
        self.lx.skip_trivia()?;
        Ok(self.lx.pos())
    }

    /// This parse's one allocation of the name `s` (see `Lexer::intern`).
    pub(crate) fn intern_name(&mut self, s: &str) -> Name {
        self.lx.intern(s)
    }

    pub(super) fn dynamic_names(&self) -> super::ast::DynamicNames {
        use super::ast::DynamicNames;
        if self.ts() || self.jsx_on() {
            return DynamicNames::UNKNOWN;
        }
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if self.skip_fn_bodies {
            return DynamicNames::UNKNOWN;
        }
        DynamicNames {
            eval: self.lx.saw_identifier("eval"),
            arguments: self.lx.saw_identifier("arguments"),
        }
    }

    /// The source text from byte `pos` on.
    pub(crate) fn rest_from(&self, pos: u32) -> &'s str {
        self.src.get(pos as usize..).unwrap_or("")
    }

    /// The upper bound on the finished program's tree height — see the
    /// `tree_depth` field.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(crate) fn tree_depth_bound(&self) -> usize {
        self.tree_depth
    }

    /// Enter a recursion-bearing grammar production under the parser-stack
    /// budget of the active profile, returning the caller's saved `tree_depth`.
    /// Kept out of line so [`Self::with_syntax_recursion`] stays a tiny inline
    /// wrapper instead of monomorphizing its body across every parser closure
    /// (~31 KB in `zipp-wasm` lite).
    #[inline(never)]
    fn enter_syntax_recursion(&mut self) -> PResult<usize> {
        if self.syntax_recursion >= SYNTAX_RECURSION_LIMIT {
            return Err(SyntaxError::new(
                SYNTAX_NESTING_ERROR,
                self.cur().span.start,
            ));
        }
        self.syntax_recursion += 1;
        Ok(std::mem::replace(&mut self.tree_depth, 0))
    }

    #[inline(always)]
    fn leave_syntax_recursion(&mut self, outer_depth: usize) {
        self.tree_depth = outer_depth.max(self.tree_depth + TREE_LEVELS_PER_ACTIVATION);
        self.syntax_recursion -= 1;
    }

    /// Run one recursion-bearing grammar production under the parser-stack
    /// budget of the active profile.  The closure form is important:
    /// decrementing after it returns also covers every `?`/early-error path
    /// without an unsafe raw pointer or a guard that keeps `self` borrowed.
    #[inline(always)]
    pub(crate) fn with_syntax_recursion<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> PResult<T>,
    ) -> PResult<T> {
        let outer_depth = self.enter_syntax_recursion()?;
        let result = f(self);
        self.leave_syntax_recursion(outer_depth);
        result
    }

    /// Reject an iterative grammar chain before it becomes a deeply recursive
    /// AST.  `links` is the number of suffix/operator links already accepted at
    /// the current grammar tier.
    pub(crate) fn check_syntax_chain(&mut self, links: usize) -> PResult<()> {
        if links >= SYNTAX_CHAIN_LIMIT {
            return Err(SyntaxError::new(
                SYNTAX_CHAIN_ERROR,
                self.cur().span.start,
            ));
        }
        // Each link raises the spine one level above everything the
        // activation has built so far (see `tree_depth`).
        self.tree_depth += 1;
        // Chains stacked through parentheses — `((o.x…).x…)…` — keep every
        // tier under its own limit while the spine grows by a whole tier per
        // level, and the walk that rejects the finished tree runs only once it
        // exists: a 12 MB `eval` built a six-million-level spine whose
        // recursive DROP then overflowed the stack. The bound exceeds the real
        // height by at most `TREE_LEVELS_PER_ACTIVATION` per enclosing
        // activation, so past this ceiling the tree is certainly too deep for
        // `limits::validate_program_nesting` — stopping here only moves that
        // rejection earlier, and caps what the error path drops.
        #[cfg(not(feature = "safe-sandbox"))]
        if self.tree_depth > MAX_NATIVE_TREE_DEPTH_BOUND {
            return Err(SyntaxError::new(
                SYNTAX_TREE_ERROR,
                self.cur().span.start,
            ));
        }
        Ok(())
    }

    /// Parse one operand of a chain link that has no recursive activation of
    /// its own, measuring its height apart from the spine it hangs off. Its
    /// links would otherwise stack on everything the enclosing activation had
    /// already built — `a && b || c && d || …` counted every `&&` of every arm
    /// on one spine, a decorator list every hop of every decorator — and turn
    /// the bound's small constant slack into slack proportional to the source.
    pub(crate) fn with_operand_height<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> PResult<T>,
    ) -> PResult<T> {
        let spine = std::mem::replace(&mut self.tree_depth, 0);
        let result = f(self);
        self.tree_depth = spine.max(self.tree_depth + 1);
        result
    }

    // ---- token plumbing ----------------------------------------------------

    pub(crate) fn cur(&self) -> &Token {
        &self.tok
    }

    pub(crate) fn at_eof(&self) -> bool {
        matches!(self.tok.kind, TokenKind::Eof)
    }

    /// Advance. `regex_allowed` says whether a `/` starting the NEXT token
    /// begins a regex literal — only the parser knows, from the production it
    /// is in.
    pub(crate) fn bump(&mut self, regex_allowed: bool) -> PResult<Token> {
        self.prev_end = self.tok.span.end;
        let next = self.lx.next_token(regex_allowed)?;
        Ok(std::mem::replace(&mut self.tok, next))
    }

    /// Advance expecting an operand to follow (so `/` is a regex).
    pub(crate) fn bump_before_operand(&mut self) -> PResult<Token> {
        self.bump(true)
    }

    /// Advance expecting an operator to follow (so `/` is division).
    pub(crate) fn bump_after_operand(&mut self) -> PResult<Token> {
        self.bump(false)
    }

    /// Re-decide a `/` (or `/=`) that has already been lexed as an OPERATOR: at
    /// this point it starts a regular expression.
    ///
    /// `regex_allowed` must be supplied when a token is PRODUCED, but the `}`
    /// closing a function or class body is scanned by code shared between a
    /// DECLARATION (a statement — a regex may follow) and an EXPRESSION (an
    /// operand — a division may follow). That site cannot know which it is, so
    /// rather than thread the answer through every helper, the statement layer
    /// corrects the single offending token afterwards.
    ///
    /// Seeking to `prev_end` — the end of the `}` — rather than to the token's
    /// own start makes the lexer re-skip the intervening trivia, so
    /// `saw_newline`, which ASI reads, is recomputed rather than lost.
    pub(crate) fn reinterpret_slash_as_regex(&mut self) -> PResult<()> {
        if !(self.at(Punct::Slash) || self.at(Punct::SlashEq)) {
            return Ok(());
        }
        // Only a `}`, or the `)` of a `do … while (…)`, can end a statement and
        // still leave a `/` pending; after any other statement the expression
        // parser has already consumed the `/` as an operator. Guarding on the
        // preceding byte keeps this from ever re-reading a genuine division.
        let prev = self.prev_end as usize;
        if prev == 0 || !matches!(self.src.as_bytes()[prev - 1], b'}' | b')') {
            return Ok(());
        }
        self.lx.seek(self.prev_end);
        self.tok = self.lx.next_token(true)?;
        Ok(())
    }

    pub(crate) fn at(&self, p: Punct) -> bool {
        self.tok.is_punct(p)
    }

    pub(crate) fn at_kw(&self, k: Keyword) -> bool {
        self.tok.is_kw(k)
    }

    /// Consume `p` if present.
    pub(crate) fn eat(&mut self, p: Punct, regex_allowed: bool) -> PResult<bool> {
        if self.at(p) {
            self.bump(regex_allowed)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Consume `p` or fail.
    pub(crate) fn expect(&mut self, p: Punct, regex_allowed: bool) -> PResult<Span> {
        if !self.at(p) {
            return Err(self.err_here(format!("SyntaxError: expected {p:?}")));
        }
        Ok(self.bump(regex_allowed)?.span)
    }

    pub(crate) fn eat_kw(&mut self, k: Keyword, regex_allowed: bool) -> PResult<bool> {
        if self.at_kw(k) {
            self.bump(regex_allowed)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn err_here(&self, msg: impl Into<String>) -> SyntaxError {
        SyntaxError::new(msg, self.tok.span.start)
    }

    /// `unexpected token ';'` at the current token, quoted as it is written.
    pub(crate) fn unexpected_here(&self) -> SyntaxError {
        let span = self.tok.span;
        match self.src.get(span.start as usize..span.end as usize) {
            Some(text) if !text.is_empty() => {
                self.err_here(format!("SyntaxError: unexpected token '{text}'"))
            }
            _ => self.err_here("SyntaxError: unexpected end of input"),
        }
    }

    /// After a ClassDeclaration's `class`: the name it must have. Only
    /// `export default class {}` may leave it out, and that form does not
    /// come here.
    pub(crate) fn expect_class_decl_name(&self) -> PResult<()> {
        if self.is_binding_ident() {
            Ok(())
        } else {
            Err(self.unexpected_here())
        }
    }

    pub(crate) fn prev_end(&self) -> u32 {
        self.prev_end
    }

    /// A rewind point.
    ///
    /// Used ONLY for the bounded, single-token lookaheads the grammar genuinely
    /// needs — is `get` an accessor or a property name, is `async` a modifier or
    /// an identifier. The unbounded ambiguities are handled by the cover
    /// grammar, which never rewinds, so this can never walk back over an
    /// arbitrary amount of input.
    pub(crate) fn save(&self) -> (u32, Token) {
        (self.lx.pos(), self.tok.clone())
    }

    pub(crate) fn restore(&mut self, s: (u32, Token)) {
        self.lx.seek(s.0);
        self.tok = s.1;
    }

    /// Resume template scanning at the `}` that closes a substitution.
    ///
    /// The `}` is not a punctuator in this position — it is the start of the
    /// next template chunk — so the lexer has to be re-entered AT it rather
    /// than after it.
    pub(crate) fn resume_template(&mut self) -> PResult<Token> {
        self.lx.seek(self.tok.span.start);
        let t = self.lx.read_template_continue()?;
        // This bypasses `bump`, so it must maintain `prev_end` itself — an
        // arrow or function whose body ENDS in a template gets its span's end
        // from here, and a stale value truncated it by the tail chunk's length.
        self.prev_end = t.span.end;
        // A TemplateMiddle (`}…${`) is followed by an Expression — the spec's
        // InputElementRegExpOrTemplateTail position — so a `/` there is a regex.
        // After a TemplateTail the whole literal is an operand: division.
        let more = matches!(t.kind, TokenKind::Template { tail: false, .. });
        self.tok = self.lx.next_token(more)?;
        Ok(t)
    }

    /// Parse one `[+In]` sub-production: `[In]` is off only at the top level
    /// of a `for` head, and every initializer, computed key and bracketed
    /// member inside that head turns it back on — `for (var [x = 'a' in {}]
    /// = [];;)` is legal.
    pub(crate) fn with_in<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        let saved_in = self.ctx.in_;
        self.ctx.in_ = true;
        let result = f(self);
        self.ctx.in_ = saved_in;
        result
    }

    pub(crate) fn cover_pattern_only(&mut self, e: SyntaxError) {
        if self.cover.pattern_only.is_none() {
            self.cover.pattern_only = Some(e);
        }
    }

    /// Step across a nested FUNCTION-CODE boundary, hiding the enclosing cover
    /// region's deferred `yield`/`await` records from it and dropping whatever
    /// the nested code files.
    ///
    /// Static Semantics `Contains` does not descend into a FunctionBody, a
    /// method, or an arrow's ConciseBody, and the [Await] grammar parameter is
    /// re-supplied at each of them. So `async(a = async function(){ await 1 })
    /// => {}` and `async(a = async () => { await 1 }) => {}` are both legal:
    /// the inner `await` belongs to the inner function, not to the arrow
    /// parameters it happens to sit inside. Without this the record leaked out
    /// and the whole arrow was rejected.
    pub(crate) fn enter_fn_code(&mut self) -> (Vec<SyntaxError>, Vec<SyntaxError>) {
        (
            std::mem::take(&mut self.cover.yield_await),
            std::mem::take(&mut self.cover.await_ident),
        )
    }

    pub(crate) fn leave_fn_code(&mut self, saved: (Vec<SyntaxError>, Vec<SyntaxError>)) {
        self.cover.yield_await = saved.0;
        self.cover.await_ident = saved.1;
    }

    pub(crate) fn cover_expr_only(&mut self, e: SyntaxError) {
        if self.cover.expr_only.is_none() {
            self.cover.expr_only = Some(e);
        }
    }

    pub(crate) fn mark_parenthesized(&mut self) {
        self.parenthesized = true;
    }

    /// Consume the flag. Reading it clears it, so it can never leak onto a
    /// later, unparenthesized expression.
    pub(crate) fn take_parenthesized(&mut self) -> bool {
        std::mem::take(&mut self.parenthesized)
    }

    // ---- automatic semicolon insertion -------------------------------------

    /// Consume a statement terminator, inserting one where the spec allows.
    ///
    /// A semicolon is inserted when the offending token is on a new line, is
    /// `}`, or is EOF. That is the whole rule; the *restricted* productions
    /// (`return`/`throw`/`break`/`continue` operands, postfix `++`, `=>`) are
    /// handled where they occur, by testing `newline_before` directly.
    pub(crate) fn semicolon(&mut self) -> PResult<()> {
        if self.at(Punct::Semi) {
            self.bump_before_operand()?;
            return Ok(());
        }
        if self.at(Punct::RBrace) || self.at_eof() || self.tok.newline_before {
            return Ok(());
        }
        Err(self.err_here("SyntaxError: expected ';'"))
    }

    // ---- identifiers -------------------------------------------------------

    /// Is the current token usable as a BINDING identifier here?
    ///
    /// Three layers: always-reserved words never are; strict-mode reserved words
    /// are not in strict code; and `yield`/`await` are not where they are
    /// keywords. An escaped spelling (`await`) is an identifier, never a
    /// keyword — which is why the lexer records that.
    pub(crate) fn is_binding_ident(&self) -> bool {
        let TokenKind::Ident {
            kw,
            private,
            had_escape,
            name,
        } = &self.tok.kind
        else {
            return false;
        };
        if *private {
            return false;
        }
        // A ReservedWord is matched by its STRING VALUE, so an escaped spelling
        // is still the reserved word for this purpose: `var var = 1` is a
        // SyntaxError even though `var` is not the `var` KEYWORD.
        //
        // The lexer deliberately reports `kw = Keyword::None` for an escaped
        // identifier — that is what stops `if (x)` being an `if` statement,
        // and it is asserted by a test. So the classification has to be redone
        // HERE from the name, or every check below is structurally unreachable
        // for exactly the inputs it exists to reject (which is what it was).
        let kw = if *had_escape {
            Keyword::classify(name)
        } else {
            *kw
        };
        if kw.is_always_reserved() {
            return false;
        }
        if self.ctx.strict && kw.is_strict_reserved() {
            return false;
        }
        if self.ctx.yield_ && kw == Keyword::Yield {
            return false;
        }
        // 13.1.1: `Identifier : IdentifierName but not ReservedWord` is also a
        // Syntax Error "if the goal symbol of the syntactic grammar is Module
        // and the StringValue of IdentifierName is `await`" — independently of
        // the [Await] parameter, which a nested non-async `function` clears.
        // So `function f() { var await; }` is an error in a module and legal in
        // a script.
        if (self.ctx.await_ || self.goal == Goal::Module) && kw == Keyword::Await {
            return false;
        }
        true
    }

    /// Consume a binding identifier, applying the strict-mode `eval`/`arguments`
    /// rule.
    pub(crate) fn binding_ident(&mut self) -> PResult<(Name, u32)> {
        if !self.is_binding_ident() {
            return Err(self.err_here("SyntaxError: unexpected token, expected an identifier"));
        }
        let pos = self.tok.span.start;
        let tok = self.bump_after_operand()?;
        let TokenKind::Ident { name, .. } = tok.kind else {
            unreachable!()
        };
        if self.ctx.strict && (&*name == "eval" || &*name == "arguments") {
            return Err(SyntaxError::new(
                format!("SyntaxError: '{name}' cannot be used as a binding in strict mode"),
                pos,
            ));
        }
        Ok((name.into(), pos))
    }

    /// Consume a `LabelIdentifier`: same identifier rules as `is_binding_ident()`,
    /// except `eval` and `arguments` are valid labels even in strict mode (a label
    /// is not a binding or `IdentifierReference`).
    pub(crate) fn label_ident(&mut self) -> PResult<(Name, u32)> {
        if !self.is_binding_ident() {
            return Err(self.err_here("SyntaxError: unexpected token, expected a label"));
        }
        let pos = self.tok.span.start;
        let tok = self.bump_after_operand()?;
        let TokenKind::Ident { name, .. } = tok.kind else {
            unreachable!()
        };
        Ok((name.into(), pos))
    }

    /// Consume any identifier-shaped token as a PROPERTY name, where reserved
    /// words are legal (`x.default`, `{ if: 1 }`).
    pub(crate) fn ident_name(&mut self) -> PResult<Name> {
        let TokenKind::Ident { private: false, .. } = &self.tok.kind else {
            return Err(self.err_here("SyntaxError: expected a property name"));
        };
        let tok = self.bump_after_operand()?;
        let TokenKind::Ident { name, .. } = tok.kind else {
            unreachable!()
        };
        Ok(name.into())
    }

    /// Can the current token continue an ExpressionStatement whose expression
    /// is complete so far? ASI is defined negatively — a semicolon appears only
    /// where the offending token has no parse — so this is the exact test.
    ///
    /// The complement is listed because it is the short, closed one: everything
    /// that can follow a completed operand is an operator, a member/call
    /// opener, or a template (a StringLiteral is a MemberExpression, so
    /// `` "x"`y` `` is a tagged template).
    fn tok_continues_expression(&self) -> bool {
        use Punct as P;
        if matches!(self.tok.kind, TokenKind::Template { .. }) {
            return true;
        }
        if self.tok.is_kw(Keyword::In) || self.tok.is_kw(Keyword::Instanceof) {
            return true;
        }
        match self.tok.kind.as_punct() {
            Some(p) => !matches!(
                p,
                P::LBrace
                    | P::RBrace
                    | P::RParen
                    | P::RBracket
                    | P::Semi
                    | P::DotDotDot
                    | P::Colon
                    | P::Arrow
                    // `++`/`--` carry [no LineTerminator here], and this test is
                    // only reached with a newline in between.
                    | P::PlusPlus
                    | P::MinusMinus
                    | P::Bang
                    | P::Tilde
                    | P::At
            ),
            None => false,
        }
    }

    // ---- directive prologue ------------------------------------------------

    /// Parse a directive prologue, returning the directives and whether it
    /// turned strict mode on.
    ///
    /// The RAW text decides: `"use strict"` written with an escape is a normal
    /// string, not a directive. Comparing the cooked value would silently make
    /// a non-strict program strict.
    pub(crate) fn directive_prologue(&mut self) -> PResult<(Vec<Directive>, bool)> {
        let mut out = Vec::new();
        let mut strict = false;
        // A prologue directive is a string literal too, and a legacy escape in
        // one is a Syntax Error under the very strictness the prologue is still
        // deciding — in EITHER order, since `"use strict"` makes the whole
        // production strict retroactively. So collect the offending positions
        // and judge them once the prologue is closed.
        let mut legacy_at: Option<u32> = None;
        loop {
            let TokenKind::Str(_) = &self.tok.kind else {
                break;
            };
            if legacy_at.is_none() && self.tok.legacy_escape {
                legacy_at = Some(self.tok.span.start);
            }
            // A string is only a directive if the whole statement is just that
            // string — `"use strict" + x` is an expression.
            let start = self.tok.span.start as usize;
            let end = self.tok.span.end as usize;
            let raw = self.src.get(start..end).unwrap_or("");
            // Peek: the next token must end the statement.
            let save = self.tok.clone();
            let save_pos = self.lx.pos();
            let TokenKind::Str(value) = save.kind.clone() else {
                unreachable!()
            };
            self.bump_after_operand()?;
            // A newline is ASI's PRECONDITION, not its test: 11.9.1 inserts a
            // semicolon only before a token that cannot be parsed as part of
            // the production, and `in`, `instanceof`, `+`, `.`, `(` … all can.
            // Cutting the statement at the newline made `'a'\n+'b'` two
            // statements — a directive `'a'` and `+'b'` — so the program
            // silently evaluated to NaN instead of "ab".
            let terminated = self.at(Punct::Semi)
                || self.at(Punct::RBrace)
                || self.at_eof()
                || (self.tok.newline_before && !self.tok_continues_expression());
            if !terminated {
                // Not a directive after all; rewind so the expression parser
                // sees the string.
                self.lx.seek(save_pos);
                self.tok = save;
                break;
            }
            let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or("");
            if inner == "use strict" {
                strict = true;
            }
            out.push(Directive {
                raw: inner.into(),
                value,
            });
            let _ = self.eat(Punct::Semi, true)?;
        }
        if let Some(pos) = legacy_at {
            if strict || self.ctx.strict {
                return Err(SyntaxError::new(
                    "SyntaxError: legacy octal escape sequences are not allowed in strict mode",
                    pos,
                ));
            }
        }
        Ok((out, strict))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(src: &str) -> Parser<'_> {
        Parser::new(src, ParseOptions::script()).expect("lexes")
    }

    #[test]
    fn asi_inserts_only_where_the_spec_allows() {
        // A newline before the offending token allows insertion.
        let mut a = p("x\ny");
        a.bump_after_operand().unwrap();
        assert!(a.semicolon().is_ok(), "newline allows ASI");

        // `}` allows it.
        let mut b = p("x}");
        b.bump_after_operand().unwrap();
        assert!(b.semicolon().is_ok());

        // EOF allows it.
        let mut c = p("x");
        c.bump_after_operand().unwrap();
        assert!(c.semicolon().is_ok());

        // Same line, more tokens: no insertion, so this is an error.
        let mut d = p("x y");
        d.bump_after_operand().unwrap();
        assert!(d.semicolon().is_err(), "no ASI on the same line");
    }

    #[test]
    fn reserved_words_track_strictness_and_escapes() {
        // Always reserved.
        assert!(!p("class").is_binding_ident());
        assert!(!p("if").is_binding_ident());
        // Reserved only in strict mode.
        assert!(
            p("let").is_binding_ident(),
            "sloppy: `let` is a valid binding"
        );
        let mut strict = p("let");
        strict.ctx.strict = true;
        assert!(!strict.is_binding_ident(), "strict: `let` is reserved");
        // `await` is contextual: a binding at script top level, a keyword in an
        // async function.
        assert!(p("await").is_binding_ident());
        let mut in_async = p("await");
        in_async.ctx.await_ = true;
        assert!(!in_async.is_binding_ident());
    }

    #[test]
    fn strict_mode_rejects_eval_and_arguments_as_bindings() {
        let mut sloppy = p("eval");
        assert!(sloppy.binding_ident().is_ok());
        let mut strict = p("arguments");
        strict.ctx.strict = true;
        assert!(strict.binding_ident().is_err());
    }

    #[test]
    fn directive_prologue_compares_raw_text() {
        let mut a = p(r#""use strict"; x"#);
        let (dirs, strict) = a.directive_prologue().unwrap();
        assert_eq!(dirs.len(), 1);
        assert!(strict);

        // Escaped: the cooked value is "use strict" but the RAW text is not, so
        // this does NOT enable strict mode. Comparing cooked values here is a
        // classic way to silently mis-compile a program.
        let esc = format!("\"use{}u0020strict\"; x", '\\');
        let mut b = p(&esc);
        let (dirs, strict) = b.directive_prologue().unwrap();
        assert_eq!(dirs.len(), 1, "still a directive");
        assert!(!strict, "but not THE directive");

        // Not a directive: the string is part of a larger expression.
        let mut c = p(r#""use strict" + x"#);
        let (dirs, strict) = c.directive_prologue().unwrap();
        assert!(dirs.is_empty() && !strict);
    }

    #[test]
    fn scope_stack_catches_the_duplicate_declaration_families() {
        let mut s = ScopeStack::default();
        s.push(ScopeKind::Script);
        // let x; let x;
        s.declare_lexical("x", BindKind::Let, 0, false).unwrap();
        assert!(s.declare_lexical("x", BindKind::Let, 5, false).is_err());
        // let y; var y;
        s.declare_lexical("y", BindKind::Let, 0, false).unwrap();
        assert!(s.declare_var("y", 5).is_err());
        // var z; var z; is fine.
        s.declare_var("z", 0).unwrap();
        assert!(s.declare_var("z", 5).is_ok());

        // A `var` inside a block still conflicts with an outer `let`, which is
        // what makes `let a; { var a; }` an error — and it is only caught when
        // the block pops and hoists its vars outward.
        let mut t = ScopeStack::default();
        t.push(ScopeKind::Script);
        t.declare_lexical("a", BindKind::Let, 0, false).unwrap();
        t.push(ScopeKind::Block);
        t.declare_var("a", 10).unwrap_err();
    }

    #[test]
    fn a_block_scope_does_not_leak_its_lexicals() {
        let mut s = ScopeStack::default();
        s.push(ScopeKind::Script);
        s.push(ScopeKind::Block);
        s.declare_lexical("b", BindKind::Let, 0, false).unwrap();
        s.pop().unwrap();
        // The inner `let b` is gone, so this is a fresh declaration.
        assert!(s.declare_lexical("b", BindKind::Let, 20, false).is_ok());
    }
}
