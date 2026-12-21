//! The Python runtime's registry, per VM (`Vm::py_rt`), and the fused
//! instructions' per-site caches.
//!
//! The runtime (`lang/python/runtime/*.js`) ends its initialisation with
//! `__zipp_py_bind(R, pins, dict)` (entry.js), handing the engine its helper
//! object once. What the fused instructions (`vm::py_ops`, `vm::py_attr`)
//! need from it is read then and kept here: the builtin type objects and
//! sentinels `R` publishes, the runtime's template records and the shapes of
//! the records made like them (a list or tuple `{cls, items}`, an instance
//! `{cls, dict}`, an exception, a dict), and the slots of a class record's
//! fields (`makeType`'s literal). "Is this a list" is then one shape compare
//! and one bits compare. Every value kept is also pushed onto `pins` (an
//! array `R` holds), so none is collected while this registry names it.
//!
//! Shapes are the thread's (`shape::TABLE`): a VM runs on one thread for its
//! life, which is what makes keeping them per VM sound.
//!
//! ## Per-site caches (`PyIc`)
//!
//! Each function holding fused instructions gets, on first use, one entry
//! per instruction that caches (attribute, method, global and `isinstance`
//! sites). An entry records what the instruction's ordinary path found and
//! the facts that make it still true:
//!
//! * a class by its bits, its heap version (`Heap::version_of`: a key added
//!   to or removed from the record, or its slot swept and reused, changes
//!   it) and its `ver` (the runtime bumps it whenever its cache tables lose
//!   an entry, see core.js `makeType`), so "the class's table said `name` is
//!   a plain instance attribute" holds for as long as the three match;
//! * a `Map` entry by its position and its key there: the key's bits and a
//!   stamp (`Vm::py_key_stamp`: the site's rooted constant, else the key's
//!   slot version). A `Map`'s keys only append and a deleted entry's key
//!   becomes a hole, but a key that is not a rooted constant can die with
//!   its `Map` and its slot hold another `Map`'s key at the same position,
//!   so the bits alone do not name the entry;
//! * a name's absence from a `Map` by the Map's bits, heap version and key
//!   count (no key appended since the lookup that missed).
//!
//! Entries are not GC roots: every Value an entry names is compared by bits
//! against a live one before anything is read through it, or read afresh
//! from a live, guard-checked holder.

use super::*;
use crate::heap::HeapObj;
use crate::value::Value;
use std::cell::Cell;

/// Per-VM slot hints for runtime records read by name (see
/// [`Vm::py_hint_field`]); hints only: every use checks the key.
pub(crate) mod hint {
    pub const CTOR_INIT: usize = 0;
    pub const HIT_CLS: usize = 1;
    pub const HIT_F: usize = 2;
    pub const STROP: usize = 3;
    pub const LTMPL: usize = 4;
    pub const TTYPE: usize = 5;
    pub const IKIND: usize = 6;
    pub const IA: usize = 7;
    pub const II: usize = 8;
    pub const IB: usize = 9;
    pub const ISIZE: usize = 10;
    pub const IPICK: usize = 11;
    pub const ITMPL: usize = 12;
    pub const ITTYPE: usize = 13;
    pub const ISIZE_DICT: usize = 14;
    pub const IITEMS: usize = 15;
    pub const JNEXT: usize = 16;
    pub const MAP: usize = 17;
    pub const GS: usize = 18;
    pub const GLOBALS: usize = 19;
    pub const DEFAULTS: usize = 20;
    pub const CELLS: usize = 21;
    pub const REAL: usize = 22;
    pub const WRAP: usize = 23;
    pub const NAME: usize = 24;
    pub const QUALNAME: usize = 25;
    pub const YFRET: usize = 26;
    pub const COUNT: usize = 27;
}

/// Kinds of [`PyIc`] entries.
pub(super) mod ic {
    /// `PyGetAttr`: `a` class, `b` dict key bits, `d` its stamp (the key's
    /// slot version, or `KEY_ROOTED`: bits alone can name a later key, see
    /// `py_map_at`), `c` class `ver`, `pos`.
    pub const ATTR_GET: u8 = 1;
    /// `PySetAttr` replacing an entry: as [`ATTR_GET`].
    pub const ATTR_SET: u8 = 2;
    /// `PySetAttr` appending the name to a dict of `pos` entries.
    pub const ATTR_APPEND: u8 = 3;
    /// `PyGlobal` from the module globals: `a` the Map, `b` the key bits,
    /// `d` the key's stamp (as [`ATTR_GET`]), `pos`.
    pub const GLOBAL: u8 = 4;
    /// `PyGlobal` from the builtins: `a` the globals Map (absent there at
    /// `c` keys), `b` the builtins key bits, `d` its stamp, `pos` in the
    /// builtins.
    pub const BUILTIN: u8 = 5;
    /// `PyMethod` from a class's `gm`: `a` class, `b` the table's bits,
    /// `c` class `ver`, `pos` the table slot.
    pub const METHOD: u8 = 6;
    /// `PyClassAttr` from `gv`: as [`METHOD`].
    pub const CLASS_ATTR: u8 = 7;
    /// `PyAttrFn` from `gp` / `sp`: as [`METHOD`].
    pub const ATTR_FN: u8 = 8;
    /// `PyIsInstance`: `a` a class record found to be a type.
    pub const IS_TYPE: u8 = 9;
    /// `PyMethod` from a type's `gb` (a str's, or a dict-less builtin
    /// container's): as [`METHOD`].
    pub const BUILTIN_METHOD: u8 = 10;
    /// `PyNew`: slot hints only, `pos` the class's entry, `hver` the
    /// `__init__`'s.
    pub const NEW: u8 = 11;
    /// `PyCallEntry` / `PyCall`: `a` the function record, `hver` its heap
    /// version, `pos` the entry's slot; `d`, for a `PyCall` whose entry is
    /// `__zipp_py_strm`, the slot of the record's `strop` plus one (0: not
    /// looked up; a hint, see `Vm::py_strm_site`).
    pub const CALL_ENTRY: u8 = 12;
    /// `PyGetAttr` / `PyClassAttr` (`ga`) or `PySetAttr` (`sa`) where the
    /// class's table did not say `true` for the name: `a` class, `c` its
    /// `ver`, `b` the table's bits, `pos` the name's slot in it (`u32::MAX`
    /// when absent, then `d` the table's key count). The instruction takes
    /// its slow edge while that still holds.
    pub const NOT_PLAIN: u8 = 13;
    /// `PyGetAttr` from layout-mode storage (`vm::py_table::layout`): `a`
    /// class, `c` its `ver`, `d` the layout, `pos` the slot.
    pub const ATTR_GET_L: u8 = 14;
    /// `PySetAttr` replacing a value in layout-mode storage: as
    /// [`ATTR_GET_L`].
    pub const ATTR_SET_L: u8 = 15;
    /// `PySetAttr` appending to layout-mode storage of layout `d` holding
    /// `pos` values, making layout `b`.
    pub const ATTR_APPEND_L: u8 = 16;
    /// `PyGetAttr` answering a class's plain attribute (`gv`, `b` the
    /// table's bits, `pos` its slot) for an instance whose layout `d` lacks
    /// the name. (`METHOD` and `CLASS_ATTR` entries keep in `d` a layout
    /// proven to lack their name, 0 for none.)
    pub const GET_CLASS_L: u8 = 17;
    /// `PyGetAttr` / `PySetAttr` of a property whose getter / setter is a
    /// Python function the class's `gp` / `sp` names: `a` class, `c` its
    /// `ver`, `b` that table's bits, `pos` the name's slot in it, `d` the
    /// slot of the function record's entry (`c1` / `c2`). The instruction
    /// pushes the accessor's frame while that still holds.
    pub const ATTR_PROP: u8 = 18;
    /// [`NOT_PLAIN`] at a `PyGetAttr` / `PySetAttr` whose class had no such
    /// accessor for the name when the site asked (it asks once per entry:
    /// the runtime fills `gp` / `sp` on its own first read or write, after
    /// the site's first decline).
    pub const NOT_PLAIN_ASKED: u8 = 19;
    /// `PyNew` at a site whose callee `a` (heap version `hver`) had an
    /// entry for the count that is not the runtime's plain construction:
    /// the instruction takes its slow edge while that record is unchanged.
    pub const NEW_NO: u8 = 20;
    /// `PyModGet`: as [`GLOBAL`], over the module's globals Map.
    pub const MOD_GET: u8 = 21;
    /// `PyCall` plain Python callee classified once at IC fill time so hot
    /// call sites skip irrelevant fast-path probes in one byte match:
    /// `CALL_PLAIN` (regular frame push), `CALL_STORE` (`py_store_call`),
    /// `CALL_LEAF` (`py_leaf_exec`), `CALL_REC` (`py_rec_exec`).
    pub const CALL_PLAIN: u8 = 22;
    pub const CALL_STORE: u8 = 23;
    pub const CALL_LEAF: u8 = 24;
    pub const CALL_REC: u8 = 25;
    /// `PyDictGet` on layout-mode storage where layout `d` is proven to lack
    /// the key (`PyAttrs` only; layouts are immutable per id).
    pub const DICT_GET_ABSENT: u8 = 26;
    /// `PyCall` targeting an exception class's positional entry (`R.EXCENTRY[argc]`).
    pub const CALL_EXC: u8 = 27;
    /// `PyModGet` on an instance resolving a cached `@classmethod` bound to its class (`cls.gc`).
    pub const CLASS_METHOD: u8 = 28;
    /// `PyModGet` on a class object (`o.isType == true`) resolving a cached callable (`o.gt`).
    pub const TYPE_CALL_ATTR: u8 = 29;
    /// `PyMethod` proven negative (`t_module`, or name already proven in `gv`/`gc`/`gp`):
    /// `a` class, `c` class `ver`, `d` receiver shape (`shape::DICT` if unguardable).
    pub const METHOD_MISS: u8 = 30;
    /// `PyCall` targeting a bound Python method (`{ cls: T.method, func, self }`):
    /// `a` inner `func` record bits, `hver` its heap version, `pos` slot of `c<argc+1>`,
    /// `b` entry bits, `c` packed `(fid, regs, params)`, `d` closure.
    #[allow(dead_code)]
    pub const CALL_BOUND: u8 = 31;
    /// `PyCall` targeting a sync Python generator function (`GEN_ENTRY[n]` + `makeGenerator`):
    /// `a` function record bits, `hver` its heap version, `pos` slot of `c<argc>`,
    /// `b` entry bits (`GEN_ENTRY[n]`), `c` packed `(real_fid, real_regs, real_params)`, `d` real closure.
    pub const CALL_GEN: u8 = 32;
    /// `PyGetAttr` / `PyClassAttr` on a class object (`o.isType == true`) serving
    /// a cached non-descriptor or `@staticmethod` from `o.gt`: `a` class object,
    /// `b` `gt` table bits, `c` class `ver`, `pos` slot in `gt`.
    pub const TYPE_CLASS_ATTR: u8 = 33;
    /// `PyAttrFn` on a class object (`o.isType == true`) serving a metaclass
    /// `@property` getter from `o.cls.gp`: `a` class object, `hver` class heap ver,
    /// `pos` metaclass heap index, `d` metaclass heap ver, `c` packed
    /// `(o_ver_u32 | (meta_ver_u32 << 32))`, `b` getter function bits.
    pub const TYPE_ATTR_FN: u8 = 34;
    /// `PyCall` targeting a bound sync Python generator method (`{ cls: T.method, func, self }`):
    /// `a` inner `func` record bits, `hver` its heap version, `pos` slot of `c<argc+1>`,
    /// `b` entry bits (`GEN_ENTRY[n]`), `c` packed `(real_fid, real_regs, real_params)`, `d` real closure.
    #[allow(dead_code)]
    pub const CALL_BOUND_GEN: u8 = 35;
}

/// Alternate entries a site keeps (see `Vm::py_ic_class`).
const ALT_WAYS: usize = 3;

/// Whether entries of `kind` name, in `a`, the class they hold for: the
/// kinds a site meeting several classes in turn keeps alternates of.
fn keyed_by_a(kind: u8) -> bool {
    matches!(
        kind,
        ic::ATTR_GET
            | ic::ATTR_SET
            | ic::ATTR_APPEND
            | ic::METHOD
            | ic::CLASS_ATTR
            | ic::ATTR_FN
            | ic::BUILTIN_METHOD
            | ic::NEW
            | ic::NOT_PLAIN
            | ic::ATTR_GET_L
            | ic::ATTR_SET_L
            | ic::ATTR_APPEND_L
            | ic::GET_CLASS_L
            | ic::ATTR_PROP
            | ic::NOT_PLAIN_ASKED
            | ic::NEW_NO
            | ic::CLASS_METHOD
            | ic::TYPE_CALL_ATTR
            | ic::METHOD_MISS
            | ic::TYPE_CLASS_ATTR
            | ic::TYPE_ATTR_FN
    )
}

env_off_switch! {
    /// Whether sites keep alternate entries (`Vm::py_ic_class`). On unless
    /// `ZIPP_NO_PY_IC_ALTS` is set (the same-binary A/B). Read once per process.
    fn py_ic_alts_enabled() = "ZIPP_NO_PY_IC_ALTS"
}

/// One per-site cache entry (see the module comment); kind 0 is empty.
#[derive(Clone, Copy, Default)]
pub(super) struct PyIc {
    pub kind: u8,
    pub pos: u32,
    pub hver: u32,
    pub a: u64,
    pub b: u64,
    pub c: u64,
    pub d: u32,
}

/// A function's entries: the entry of each caching instruction by ip.
pub(super) struct FnIc {
    slot_of: Box<[u16]>,
    ents: Box<[PyIc]>,
    /// Each site's alternates: the entries it held before its current one,
    /// for a site that meets several classes (see [`Vm::py_ic_class`]),
    /// the most recent first. Made when a site first needs them.
    alts: Option<Box<[[PyIc; ALT_WAYS]]>>,
}

/// The slots of a class record's fields (`makeType`'s literal).
#[derive(Clone, Copy)]
pub(super) struct TySlots {
    pub mro: usize,
    pub is_type: usize,
    pub ga: usize,
    pub sa: usize,
    pub gm: usize,
    pub gb: usize,
    pub gp: usize,
    pub sp: usize,
    pub gv: usize,
    pub gc: usize,
    pub gt: usize,
    pub ver: usize,
    pub truth_ver: usize,
    pub truth_kind: usize,
    pub truth_fn: usize,
    pub dict: usize,
}

/// Bitmask cached in `PyRt::sub_kind_cache` for builtin subclasses whose
/// dunders are unmodified along the MRO ahead of the builtin base.
pub(super) const SUB_DICT_GET: u16 = 1 << 0;
pub(super) const SUB_DICT_SET: u16 = 1 << 1;
pub(super) const SUB_DICT_LEN: u16 = 1 << 2;
pub(super) const SUB_STR_GET: u16 = 1 << 3;
pub(super) const SUB_STR_LEN: u16 = 1 << 4;
/// `dict` subclass that does not override `__getitem__`, even if it defines
/// `__missing__` (e.g. `collections.Counter`, `defaultdict`): key HITS bypass
/// `__missing__`, while misses take the slow edge.
pub(super) const SUB_DICT_GET_HIT: u16 = 1 << 5;
/// `str` subclass that inherits `str.__hash__` and `str.__eq__` (e.g. `bs4.NavigableString`).
pub(super) const SUB_STR_HASH_EQ: u16 = 1 << 6;
/// `list` subclass with unmodified `__getitem__` / `__setitem__` / `__len__`&`__bool__`
/// (e.g. `bs4.AttributeValueList`).
pub(super) const SUB_LIST_GET: u16 = 1 << 7;
pub(super) const SUB_LIST_SET: u16 = 1 << 8;
pub(super) const SUB_LIST_LEN: u16 = 1 << 9;
/// `tuple` subclass with unmodified `__getitem__` / `__len__`&`__bool__` / `__hash__`&`__eq__`
/// (e.g. `NamedTuple` classes in `soupsieve`).
pub(super) const SUB_TUPLE_GET: u16 = 1 << 10;
pub(super) const SUB_TUPLE_LEN: u16 = 1 << 11;
pub(super) const SUB_TUPLE_HASH_EQ: u16 = 1 << 12;
/// Builtin container/str subclasses with unmodified `__contains__`
/// (e.g. `bs4.AttributeDict`, `bs4.AttributeValueList`, `NavigableString`).
pub(super) const SUB_DICT_IN: u16 = 1 << 13;
pub(super) const SUB_SEQ_IN: u16 = 1 << 14;
pub(super) const SUB_STR_IN: u16 = 1 << 15;

/// Direct-mapped builtin-subclass capability cache size (power of two).
pub(crate) const SUB_KIND_CACHE_LEN: usize = 64;

/// Cached builtin-subclass dunder flags keyed by `(cls, cls_hver, cls_ver)`.
#[derive(Clone, Copy, Default)]
pub(crate) struct SubKindEntry {
    pub cls: u64,
    pub hver: u32,
    pub ver: u64,
    /// `0` = empty slot, else `1 + flags` (so a validated `0` flags is `1`).
    pub tag: u32,
}

/// Direct-mapped string hash cache size (power of two).
pub(crate) const STR_HASH_CACHE_LEN: usize = 512;

/// Direct-mapped `super().method()` (`py_smfind`) cache size (power of two).
pub(crate) const SMFIND_CACHE_LEN: usize = 64;

/// Direct-mapped `isinstance` / `issubclass` MRO cache size (power of two).
pub(crate) const ISINST_CACHE_LEN: usize = 64;

/// The first five slots cache one result per operation. The remaining
/// power-of-two number of slots cache strip() across token streams.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub(super) const STRIP_CACHE_LEN: usize = 128;

/// Weak entries for pure operations on primitive strings. Each slot must
/// still have the same occupant, including the result. No GC roots are added.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[derive(Clone, Copy, Default)]
pub(super) struct StringOpEntry {
    pub argc: usize,
    pub inputs: [(u32, u32); 3],
    pub result: (u32, u32),
}

/// One recently split string. Only immutable field handles are remembered;
/// the list and its backing array are private to each call.
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
#[derive(Default)]
pub(super) struct SplitEntry {
    pub inputs: [(u32, u32); 2],
    pub fields: [(u32, u32); 8],
    pub len: usize,
}

/// Cached Python `hash(s)` for a flat string `(heap_idx, heap_version)`.
#[derive(Clone, Copy)]
pub(crate) struct StrHashEntry {
    pub idx: u32,
    pub ver: u32,
    pub hash: i64,
}

impl Default for StrHashEntry {
    fn default() -> Self {
        Self { idx: u32::MAX, ver: 0, hash: 0 }
    }
}

/// Cached `py_smfind(cls, self, name)` entry keyed by `(cls, cls_hver, t, t_hver, t_ver, name, name_ver)`.
#[derive(Clone, Copy, Default)]
pub(crate) struct SmfindEntry {
    pub cls: u64,
    pub cls_hver: u32,
    pub t: u64,
    pub t_hver: u32,
    pub t_ver: u64,
    pub name: u64,
    pub name_ver: u32,
    pub f: u64,
}

/// Cached MRO membership check `(c, t) -> result` (1 = false, 2 = true, 0 = empty).
#[derive(Clone, Copy, Default)]
pub(crate) struct IsInstEntry {
    pub c: u64,
    pub c_hver: u32,
    pub c_ver: u64,
    pub t: u64,
    pub t_hver: u32,
    pub result: u8,
}

/// Cached validated store-body plan for fresh layout-0 instances (`Vm::py_store_call`).
#[derive(Clone, Copy)]
pub(crate) struct StorePlan {
    pub cls_bits: u64,
    pub cls_hver: u32,
    pub cls_ver: u64,
    pub final_layout: u32,
    pub count: u8,
    pub arg_idx: [u8; 8],
}

/// Pre-resolved plan for fused `PyNew` + `StorePlan` `__init__` (`Vm::jit_py_new_fused_fast`).
#[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
#[derive(Clone, Copy)]
pub(crate) struct NewFusedPlan {
    pub cls_bits: u64,
    pub cls_hver: u32,
    pub cls_ver: u64,
    pub ver_slot: u16,
    pub ctor_slot: u16,
    pub want_bits: u64,
    pub init_slot: u16,
    pub init_bits: u64,
    pub init_hver: u32,
    pub init_entry_slot: u16,
    pub entry_bits: u64,
    pub inst_tmpl: Value,
    pub inst_tmpl_hver: u32,
    pub inst_shape: u32,
    pub final_layout: u32,
    pub count: u8,
    /// Validated, zero-based offsets into the constructor's argument window.
    pub arg_offsets: [u8; 8],
}

/// The registry.
pub(crate) struct PyRt {
    /// The runtime's helper object `R`.
    pub(super) r: Value,
    pub(super) t_list: Value,
    pub(super) t_tuple: Value,
    pub(super) t_dict: Value,
    pub(super) t_set: Value,
    pub(super) t_frozenset: Value,
    pub(super) t_str: Value,
    pub(super) t_slice: Value,
    pub(super) t_module: Value,
    pub(super) t_method: Value,
    pub(super) t_list_iter: Value,
    pub(super) t_type: Value,
    pub(super) stop: Value,
    pub(super) ebase: Value,
    /// `R.ISTYPES`: the types of None, bool, int, float and str, and bytes.
    pub(super) istypes: [Value; 6],
    /// `R.BUILTINS` (a Map), `R.EXCSTACK` and `R.CTORS` (Arrays).
    pub(super) builtins: Value,
    pub(super) excstack: Value,
    pub(super) ctors: Value,
    /// The template records (`R.SEQTMPL`, `R.EXCTMPL`, `R.INSTTMPL`).
    pub(super) seq_tmpl: Value,
    pub(super) exc_tmpl: Value,
    pub(super) inst_tmpl: Value,
    /// Shapes of records laid out as the templates (`shape::DICT`: none).
    pub(super) seq_shape: u32,
    pub(super) inst_shape: u32,
    pub(super) exc_shape: u32,
    pub(super) slice_shape: u32,
    /// Lazily learned shape of a bound method record `{ cls: T.method, func, self }`.
    #[allow(dead_code)]
    pub(super) bound_shape: Cell<u32>,
    /// A dict record's shape and its `map`, `size` slots.
    pub(super) dict_shape: u32,
    pub(super) dict_slots: [usize; 2],
    /// A class record's field slots (`None`: the literal's keys not found).
    pub(super) ty: Option<TySlots>,
    /// `R.mself`'s slot.
    pub(super) mself_slot: Option<usize>,
    /// `R.SMFNATIVE` (cached for O(1) `super()` lookup inside `py_leaf`).
    pub(super) smfnative: Value,
    /// Constants published alongside the list type for the append intrinsic.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(super) list_append: (Value, Value),
    /// Heap versions of `seq_tmpl` / `inst_tmpl` / `exc_tmpl` when validated
    /// plain for `py_alloc_like_ready` (`u32::MAX` when unvalidated).
    pub(super) seq_tmpl_hver: u32,
    pub(super) inst_tmpl_hver: u32,
    pub(super) exc_tmpl_hver: u32,
    /// Indices into `plans` for `seq_tmpl` / `inst_tmpl` / `exc_tmpl` (`u16::MAX` when uncached).
    #[cfg(not(feature = "safe-sandbox"))]
    pub(super) seq_plan_idx: u16,
    #[cfg(not(feature = "safe-sandbox"))]
    pub(super) inst_plan_idx: u16,
    #[cfg(not(feature = "safe-sandbox"))]
    #[allow(dead_code)]
    pub(super) exc_plan_idx: u16,
    /// For recording a frame as `R.addframe` does (see
    /// [`Vm::py_addframe`]): `R.FILES` (file names by module index), the
    /// frame entry template `R.FRAMETMPL` and its shape (`shape::DICT`:
    /// none), and `R.TBKEEP` (0: unknown).
    pub(super) files: Value,
    /// `R.EXCENTRY`: the exception classes' positional entries (an Array,
    /// by count; see [`Vm::py_exc_entry`]).
    pub(super) exc_entries: Value,
    /// `R.GENENTRY`, `R.MAKEGEN`, `R.GENTMPL` and its shape (`shape::DICT`: none)
    /// for direct native sync generator creation in `PyCall` (`ic::CALL_GEN`).
    pub(super) gen_entries: Value,
    pub(super) make_gen: Value,
    pub(super) gen_tmpl: Value,
    pub(super) gen_tmpl_shape: u32,
    pub(super) frame_tmpl: Value,
    pub(super) frame_shape: u32,
    pub(super) tb_keep: usize,
    /// The generator record shape `vm::py_gen` found plain.
    pub(super) gen_shape: Cell<u32>,
    /// The `T.list_iterator` record shape (`cls`, `seq`, `i`, `next`) `vm::py_gen` found plain.
    pub(super) list_iter_shape: Cell<u32>,
    /// Lazily learned module record shape (`cls` at 0, `globals` at `mod_globals_slot`)
    /// for inline `PyModGet` / `PyGetAttr` (`ic::MOD_GET`).
    pub(super) mod_shape: Cell<u32>,
    pub(super) mod_globals_slot: Cell<u16>,
    /// Shapes of function records (`R.func`'s literal, and the shapes its
    /// appends lead to) seen with their `globals` at `func_globals_slot`
    /// (`shape::DICT`: an empty place), for `Vm::py_globals_of`.
    pub(super) func_shapes: Cell<[u32; 4]>,
    pub(super) func_globals_slot: Cell<u16>,
    /// The generator records' runtime array (`grt`) `vm::py_gen` last
    /// validated, by bits, and what it holds (the array is in `pins`).
    pub(super) gen_rt: Cell<Option<(u64, super::py_gen::GenRuntime)>>,
    pub(super) hints: [Cell<u16>; hint::COUNT],
    /// Interned attribute and global names (see `Vm::py_intern`).
    names: rustc_hash::FxHashMap<Box<[u8]>, Value>,
    ics: Vec<Option<Box<FnIc>>>,
    /// Frame tables by function id, read on first use (see [`PyFrame`]).
    frames: Vec<FrameSlot>,
    /// The `pins` array `R` holds, which keeps the values named here alive.
    pub(super) pins: Value,
    /// Instance attribute layouts (`vm::py_table::layout`).
    pub(crate) layouts: super::py_table::layout::Layouts,
    /// Per code object: 0 not looked at yet, 1 not a store body, `k + 1` a
    /// store body of `k` stores (`Vm::py_store_call`).
    pub(super) store_bodies: Vec<u8>,
    /// Cached validated store-body plans per code object (`Vm::py_store_call`).
    pub(super) store_plans: Vec<Option<StorePlan>>,
    /// Pre-resolved fused `PyNew` + `StorePlan` entries for JIT (`jit_py_new_fused_fast`).
    #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
    pub(super) new_fused_plans: std::cell::RefCell<Vec<NewFusedPlan>>,
    /// Cached acyclic leaf-body scans per code object (`vm::py_leaf`).
    pub(super) leaf_bodies: Vec<super::py_attr::py_leaf::LeafSlot>,
    /// Compiled native x86-64 micro-JIT bodies for pure-int self-recursive
    /// Python functions (`jit::py_rec`).
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(super) rec_jits: Vec<crate::codegen::PyRecSlot>,
    /// The static key plans of the templates `Vm::py_alloc_like` has
    /// copied (a few), matched to a template's own plan by pointer: a
    /// record is then allocated from this reference, where a clone of the
    /// template's `Arc` changed its count twice per record.
    #[cfg(not(feature = "safe-sandbox"))]
    pub(super) plans: Vec<crate::bytecode::StaticKeyPlan>,
    /// One-shot flag set when `jit_py_leaf_noalloc` (or `py_leaf_call_site`)
    /// bailed out of a leaf call so the immediate fallback (`jit_py_call` /
    /// `py_step_call`) pushes the frame directly instead of re-running `py_leaf`.
    pub(super) skip_leaf_once: Cell<bool>,
    /// Direct-mapped cache of Python `hash(s)` keyed by `(heap_idx, version)`.
    pub(crate) str_hashes: Box<[Cell<StrHashEntry>]>,
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(super) string_ops: Box<[Cell<StringOpEntry>]>,
    /// Weak (slot, version) and the ASCII character set of the last strip mask.
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(super) strip_mask: Option<((u32, u32), [u64; 2])>,
    #[cfg(all(feature = "jit", target_arch = "x86_64"))]
    pub(super) split: SplitEntry,
    /// Direct-mapped cache of `super().method()` lookups (`Vm::py_smfind`).
    pub(super) smfind_cache: Box<[Cell<SmfindEntry>]>,
    /// Direct-mapped cache of MRO membership checks (`py_isinstance`, `py_exc_record`).
    pub(super) isinstance_cache: Box<[Cell<IsInstEntry>]>,
    /// Direct-mapped cache of unmodified `dict`/`str` subclass dunder flags.
    pub(super) sub_kind_cache: Box<[Cell<SubKindEntry>]>,
}

/// The first bytes of the string constant a Python code object's frame
/// table is (the emitter's `FRAME_TABLE_TAG`, which must agree).
const FRAME_TABLE_TAG: &str = "\u{1}pyframe:";

/// A Python code object's frame table, which the emitter leaves as the
/// code object's last string constant (`Emitter::finish`): the frame guard
/// and the line of each ip.
pub(super) struct PyFrame {
    /// `(from, start, end, exception register)`: an exception leaving the
    /// frame from an ip in `from..` outside `start..end` enters the guard
    /// block at `start` (the handler the emitter's `frame_guard` lays out),
    /// the exception in the register.
    guard: Option<(u32, u32, u32, u16)>,
    /// The register the guard block and the handlers read the line from.
    line_reg: u16,
    /// `(ip, line)`: the encoded line from each ip on.
    lines: Box<[(u32, i32)]>,
}

#[derive(Default)]
enum FrameSlot {
    #[default]
    Unread,
    None,
    Some(Box<PyFrame>),
}

/// Where a Python code object's frame guard block starts (its main body
/// ends just before it, its out-of-line blocks follow it), from its frame
/// table; `None` for code without one.
#[cfg_attr(not(all(feature = "jit", target_arch = "x86_64")), allow(dead_code))]
pub(crate) fn py_frame_guard_start(proto: &crate::bytecode::FuncProto) -> Option<u32> {
    let body = proto.string_constants.last()?.strip_prefix(FRAME_TABLE_TAG)?;
    let head = body.split(';').next()?;
    let mut fields = head.split(',');
    fields.next()?.parse::<u32>().ok()?;
    fields.next()?.parse().ok()
}

impl PyFrame {
    #[inline(never)]
    fn parse(text: &str) -> Option<PyFrame> {
        let body = text.strip_prefix(FRAME_TABLE_TAG)?;
        let mut parts = body.split(';');
        let head: Vec<&str> = parts.next()?.split(',').collect();
        let (guard, line_reg) = match head.as_slice() {
            ["-", l] => (None, l.parse().ok()?),
            [f, s, e, x, l] => (Some((f.parse().ok()?, s.parse().ok()?, e.parse().ok()?, x.parse().ok()?)), l.parse().ok()?),
            _ => return None,
        };
        let (mut ip, mut line) = (0u32, 0i32);
        let mut lines = Vec::new();
        for entry in parts {
            let (a, b) = entry.split_once(',')?;
            ip = ip.checked_add(a.parse().ok()?)?;
            line = line.checked_add(b.parse().ok()?)?;
            lines.push((ip, line));
        }
        Some(PyFrame { guard, line_reg, lines: lines.into_boxed_slice() })
    }

    /// The encoded line of the instruction at `ip`.
    fn line(&self, ip: u32) -> Option<i32> {
        let n = self.lines.partition_point(|&(at, _)| at <= ip);
        n.checked_sub(1).map(|i| self.lines[i].1)
    }
}

/// The keys of a list or tuple record (`sequence`'s literal).
pub(super) const SEQ_KEYS: [&str; 2] = ["cls", "items"];
/// The keys of the record `makeExc` builds, in its literal's order.
pub(super) const EXC_KEYS: [&str; 10] = ["cls", "dict", "args", "cause", "context", "tbline", "suppress", "tbfn", "tbcl", "frames"];
/// An instance record's keys (the construction entries' literal).
pub(super) const INST_KEYS: [&str; 2] = ["cls", "dict"];
/// A traceback frame entry's keys (`R.addframe`'s literal, `R.FRAMETMPL`).
pub(super) const FRAME_KEYS: [&str; 4] = ["file", "line", "name", "fn"];
/// A slice record's keys (`R.slice`'s literal, `R.SLICETMPL`).
pub(super) const SLICE_KEYS: [&str; 4] = ["cls", "start", "stop", "step"];
/// A dict/set/frozenset record's keys.
#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
pub(super) const DICT_KEYS: [&str; 3] = ["cls", "map", "size"];
/// A Python sync generator wrapper record's keys (`rt.makeGenerator`'s literal).
pub(super) const GEN_KEYS: [&str; 14] = [
    "cls", "js", "done", "started", "running", "returned", "excs", "name", "qualname", "next",
    "send", "throwIn", "close", "grt",
];

#[inline]
pub(crate) fn py_seq_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &SEQ_KEYS)
}

#[inline]
pub(crate) fn py_inst_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &INST_KEYS)
}

#[inline]
pub(crate) fn py_exc_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &EXC_KEYS)
}

#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
#[inline]
pub(crate) fn py_dict_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &DICT_KEYS)
}

#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
#[inline]
pub(crate) fn py_slice_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &SLICE_KEYS)
}

#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
#[inline]
pub(crate) fn py_frame_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &FRAME_KEYS)
}

#[cfg_attr(feature = "safe-sandbox", allow(dead_code))]
#[inline]
pub(crate) fn py_gen_static_plan() -> &'static crate::bytecode::StaticKeyPlan {
    static PLAN: std::sync::OnceLock<crate::bytecode::StaticKeyPlan> = std::sync::OnceLock::new();
    crate::bytecode::StaticKeyPlan::get_or_init_keys(&PLAN, &GEN_KEYS)
}

/// Read a class record's own non-accessor field at `slot` expecting `name`.
#[inline]
fn py_ty_field_in(heap: &crate::heap::Heap, ci: u32, slot: usize, name: &str) -> Option<Value> {
    let HeapObj::Object(m) = heap.get(ci) else {
        return None;
    };
    if m.is_ctor || slot >= m.slot_len() || m.is_accessor_at(slot) || !key_eq(m.key_at(slot), name) {
        return None;
    }
    Some(m.val_at(slot))
}

/// Cached builtin-subclass dunder capability bitmask (`SUB_*`) for class `cls`,
/// callable with just `(&Heap, &PyRt)` (used by both `Vm::py_sub_kind` and
/// `py_table::classify`).
#[inline]
pub(super) fn py_sub_kind_in(heap: &crate::heap::Heap, p: &PyRt, cls: Value) -> u16 {
    if !cls.is_heap() {
        return 0;
    }
    let cb = cls.bits();
    let (t_dict, t_str, t_list, t_tuple) = (
        p.t_dict.bits(),
        p.t_str.bits(),
        p.t_list.bits(),
        p.t_tuple.bits(),
    );
    if cb == t_dict {
        return SUB_DICT_GET | SUB_DICT_GET_HIT | SUB_DICT_SET | SUB_DICT_LEN | SUB_DICT_IN;
    }
    if cb == t_str {
        return SUB_STR_GET | SUB_STR_LEN | SUB_STR_HASH_EQ | SUB_STR_IN;
    }
    if cb == t_list {
        return SUB_LIST_GET | SUB_LIST_SET | SUB_LIST_LEN | SUB_SEQ_IN;
    }
    if cb == t_tuple {
        return SUB_TUPLE_GET | SUB_TUPLE_LEN | SUB_TUPLE_HASH_EQ | SUB_SEQ_IN;
    }
    let Some(ty) = p.ty else {
        return 0;
    };
    let ci = cls.heap_index();
    let hver = heap.version_of(ci);
    let ver = match heap.get(ci) {
        HeapObj::Object(m)
            if !m.is_ctor && ty.ver < m.slot_len() && key_eq(m.key_at(ty.ver), "ver") =>
        {
            m.val_at(ty.ver).bits()
        }
        _ => return 0,
    };
    let slot = (ci as usize) & (SUB_KIND_CACHE_LEN - 1);
    let ce = p.sub_kind_cache[slot].get();
    if ce.tag != 0 && ce.cls == cb && ce.hver == hver && ce.ver == ver {
        return (ce.tag - 1) as u16;
    }
    py_sub_kind_slow_in(heap, p, cls, ci, hver, ver, slot, ty, t_dict, t_str, t_list, t_tuple)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn py_sub_kind_slow_in(
    heap: &crate::heap::Heap,
    p: &PyRt,
    cls: Value,
    ci: u32,
    hver: u32,
    ver: u64,
    slot: usize,
    ty: TySlots,
    t_dict: u64,
    t_str: u64,
    t_list: u64,
    t_tuple: u64,
) -> u16 {
    let mut flags = 0u16;
    if let Some(mro) = py_ty_field_in(heap, ci, ty.mro, "mro") {
        if mro.is_heap() {
            if let HeapObj::Array(items) = heap.get(mro.heap_index()) {
                // Scan MRO ancestors ahead of the matched builtin base to clear
                // any dunder overridden by a subclass.
                let check_ancestors = |ancs: &[Value], init: u16, mask: fn(&[u8], &mut u16)| -> u16 {
                    let mut f = init;
                    for &anc in ancs {
                        let Some(dval) = anc
                            .is_heap()
                            .then(|| py_ty_field_in(heap, anc.heap_index(), ty.dict, "dict"))
                            .flatten()
                        else {
                            return 0;
                        };
                        if !dval.is_heap() {
                            return 0;
                        }
                        let HeapObj::Map { keys, .. } = heap.get(dval.heap_index()) else {
                            return 0;
                        };
                        for &k in keys {
                            if k.is_hole() {
                                continue;
                            }
                            if !k.is_heap() {
                                return 0;
                            }
                            let HeapObj::Str(s) = heap.get(k.heap_index()) else {
                                return 0;
                            };
                            mask(s.as_bytes(), &mut f);
                        }
                        if f == 0 {
                            break;
                        }
                    }
                    f
                };
                if let Some(pos) = items.iter().position(|x| x.bits() == t_dict) {
                    flags = check_ancestors(
                        &items[..pos],
                        SUB_DICT_GET | SUB_DICT_GET_HIT | SUB_DICT_SET | SUB_DICT_LEN | SUB_DICT_IN,
                        |b, f| match b {
                            b"__getitem__" => *f &= !(SUB_DICT_GET | SUB_DICT_GET_HIT),
                            b"__missing__" => *f &= !SUB_DICT_GET,
                            b"__setitem__" => *f &= !SUB_DICT_SET,
                            b"__len__" | b"__bool__" => *f &= !SUB_DICT_LEN,
                            b"__contains__" => *f &= !SUB_DICT_IN,
                            _ => {}
                        },
                    );
                } else if let Some(pos) = items.iter().position(|x| x.bits() == t_str) {
                    flags = check_ancestors(
                        &items[..pos],
                        SUB_STR_GET | SUB_STR_LEN | SUB_STR_HASH_EQ | SUB_STR_IN,
                        |b, f| match b {
                            b"__getitem__" => *f &= !SUB_STR_GET,
                            b"__len__" | b"__bool__" => *f &= !SUB_STR_LEN,
                            b"__hash__" | b"__eq__" => *f &= !SUB_STR_HASH_EQ,
                            b"__contains__" => *f &= !SUB_STR_IN,
                            _ => {}
                        },
                    );
                } else if let Some(pos) = items.iter().position(|x| x.bits() == t_list) {
                    flags = check_ancestors(
                        &items[..pos],
                        SUB_LIST_GET | SUB_LIST_SET | SUB_LIST_LEN | SUB_SEQ_IN,
                        |b, f| match b {
                            b"__getitem__" => *f &= !SUB_LIST_GET,
                            b"__setitem__" => *f &= !SUB_LIST_SET,
                            b"__len__" | b"__bool__" => *f &= !SUB_LIST_LEN,
                            b"__contains__" => *f &= !SUB_SEQ_IN,
                            _ => {}
                        },
                    );
                } else if let Some(pos) = items.iter().position(|x| x.bits() == t_tuple) {
                    flags = check_ancestors(
                        &items[..pos],
                        SUB_TUPLE_GET | SUB_TUPLE_LEN | SUB_TUPLE_HASH_EQ | SUB_SEQ_IN,
                        |b, f| match b {
                            b"__getitem__" => *f &= !SUB_TUPLE_GET,
                            b"__len__" | b"__bool__" => *f &= !SUB_TUPLE_LEN,
                            b"__hash__" | b"__eq__" => *f &= !SUB_TUPLE_HASH_EQ,
                            b"__contains__" => *f &= !SUB_SEQ_IN,
                            _ => {}
                        },
                    );
                }
            }
        }
    }
    p.sub_kind_cache[slot].set(SubKindEntry {
        cls: cls.bits(),
        hver,
        ver,
        tag: flags as u32 + 1,
    });
    flags
}

impl PyRt {
    fn new(r: Value) -> PyRt {
        PyRt {
            r,
            t_list: Value::UNDEFINED,
            t_tuple: Value::UNDEFINED,
            t_dict: Value::UNDEFINED,
            t_set: Value::UNDEFINED,
            t_frozenset: Value::UNDEFINED,
            t_str: Value::UNDEFINED,
            t_slice: Value::UNDEFINED,
            t_module: Value::UNDEFINED,
            t_method: Value::UNDEFINED,
            t_list_iter: Value::UNDEFINED,
            t_type: Value::UNDEFINED,
            stop: Value::UNDEFINED,
            ebase: Value::UNDEFINED,
            istypes: [Value::UNDEFINED; 6],
            builtins: Value::UNDEFINED,
            excstack: Value::UNDEFINED,
            ctors: Value::UNDEFINED,
            seq_tmpl: Value::UNDEFINED,
            exc_tmpl: Value::UNDEFINED,
            inst_tmpl: Value::UNDEFINED,
            seq_shape: crate::shape::DICT,
            inst_shape: crate::shape::DICT,
            exc_shape: crate::shape::DICT,
            slice_shape: crate::shape::DICT,
            bound_shape: Cell::new(crate::shape::DICT),
            dict_shape: crate::shape::DICT,
            dict_slots: [1, 2],
            ty: None,
            mself_slot: None,
            smfnative: Value::UNDEFINED,
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            list_append: (Value::UNDEFINED, Value::UNDEFINED),
            seq_tmpl_hver: u32::MAX,
            inst_tmpl_hver: u32::MAX,
            exc_tmpl_hver: u32::MAX,
            #[cfg(not(feature = "safe-sandbox"))]
            seq_plan_idx: u16::MAX,
            #[cfg(not(feature = "safe-sandbox"))]
            inst_plan_idx: u16::MAX,
            #[cfg(not(feature = "safe-sandbox"))]
            exc_plan_idx: u16::MAX,
            files: Value::UNDEFINED,
            exc_entries: Value::UNDEFINED,
            gen_entries: Value::UNDEFINED,
            make_gen: Value::UNDEFINED,
            gen_tmpl: Value::UNDEFINED,
            gen_tmpl_shape: crate::shape::DICT,
            frame_tmpl: Value::UNDEFINED,
            frame_shape: crate::shape::DICT,
            tb_keep: 0,
            gen_shape: Cell::new(crate::shape::DICT),
            list_iter_shape: Cell::new(crate::shape::DICT),
            mod_shape: Cell::new(crate::shape::DICT),
            mod_globals_slot: Cell::new(0),
            func_shapes: Cell::new([crate::shape::DICT; 4]),
            func_globals_slot: Cell::new(0),
            gen_rt: Cell::new(None),
            hints: std::array::from_fn(|_| Cell::new(0)),
            names: rustc_hash::FxHashMap::default(),
            ics: Vec::new(),
            frames: Vec::new(),
            pins: Value::UNDEFINED,
            layouts: Default::default(),
            store_bodies: Vec::new(),
            store_plans: Vec::new(),
            #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
            new_fused_plans: std::cell::RefCell::new(Vec::new()),
            leaf_bodies: Vec::new(),
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            rec_jits: Vec::new(),
            #[cfg(not(feature = "safe-sandbox"))]
            plans: Vec::new(),
            skip_leaf_once: Cell::new(false),
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            string_ops: (0..5 + STRIP_CACHE_LEN).map(|_| Cell::default()).collect(),
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            strip_mask: None,
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            split: SplitEntry::default(),
            str_hashes: (0..STR_HASH_CACHE_LEN).map(|_| Cell::new(StrHashEntry::default())).collect(),
            smfind_cache: (0..SMFIND_CACHE_LEN).map(|_| Cell::new(SmfindEntry::default())).collect(),
            isinstance_cache: (0..ISINST_CACHE_LEN).map(|_| Cell::new(IsInstEntry::default())).collect(),
            sub_kind_cache: (0..SUB_KIND_CACHE_LEN).map(|_| Cell::new(SubKindEntry::default())).collect(),
        }
    }
}

/// Whether two short keys are equal, compared inline (the record keys
/// checked at a known slot are a few bytes; a `memcmp` call costs more).
#[inline(always)]
pub(super) fn key_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| x == y)
}

/// Whether an instruction gets a [`PyIc`] entry.
fn caches(i: &crate::bytecode::Instr) -> bool {
    use crate::bytecode::Instr;
    matches!(
        i,
        Instr::PyGetAttr { .. }
            | Instr::PySetAttr { .. }
            | Instr::PyGlobal { .. }
            | Instr::PyMethod { .. }
            | Instr::PyModGet { .. }
            | Instr::PyClassAttr { .. }
            | Instr::PyAttrFn { .. }
            | Instr::PyIsInstance { .. }
            | Instr::PyNew { .. }
            | Instr::PyCallEntry { .. }
            | Instr::PyCall { .. }
            | Instr::PyDictGet { .. }
    )
}

impl<'p> Vm<'p> {
    /// The frame table of function `func_id`, when it is a Python code
    /// object (read once per function).
    fn py_frame(&mut self, func_id: u32) -> Option<&PyFrame> {
        let f = func_id as usize;
        let proto = self.func(f);
        let p = self.py_rt.as_deref_mut()?;
        if p.frames.len() <= f {
            p.frames.resize_with(f + 1, FrameSlot::default);
        }
        if matches!(p.frames[f], FrameSlot::Unread) {
            p.frames[f] = match proto.string_constants.last().and_then(|t| PyFrame::parse(t)) {
                Some(frame) => FrameSlot::Some(Box::new(frame)),
                None => FrameSlot::None,
            };
        }
        match &p.frames[f] {
            FrameSlot::Some(frame) => Some(frame),
            _ => None,
        }
    }

    /// Whether frame `top` may be a Python code object's (the unwinder's
    /// quick test before [`Vm::py_unwind_frame`]: a function whose frame
    /// table was read and found absent is not).
    #[inline]
    pub(crate) fn py_unwind_candidate(&self, top: usize) -> bool {
        match self.py_rt.as_deref() {
            Some(p) => !matches!(p.frames.get(self.frames[top].func as usize), Some(FrameSlot::None)),
            None => false,
        }
    }

    /// The unwinder at the top frame (`vm::dispatch`'s `unwind_to_handler`),
    /// when it is a Python code object's: the ip the exception met it at is
    /// the frame's own (`exact`: it was raised by this frame's instruction)
    /// or the one before its resume point (a call it made). Entering one of
    /// the frame's handlers (`handler`), the line of that ip goes in the
    /// line register (`false`). Leaving it with no handler, the frame guard,
    /// when the ip is one it covers, is entered instead: the exception and
    /// the line in its registers, the frame resuming at the guard block
    /// (`true`).
    #[cold]
    #[inline(never)]
    pub(crate) fn py_unwind_frame(&mut self, top: usize, exact: bool, tv: Value, handler: bool) -> bool {
        let (func, base, ip) = {
            let f = &self.frames[top];
            (f.func, f.base, f.ip)
        };
        let at = if exact { ip } else { ip.saturating_sub(1) };
        let Ok(at) = u32::try_from(at) else {
            return false;
        };
        let Some(frame) = self.py_frame(func) else {
            return false;
        };
        let line = frame.line(at);
        let (line_reg, guard) = (frame.line_reg as usize, frame.guard);
        let write_line = |vm: &mut Self| {
            if let Some(l) = line {
                if base + line_reg < vm.regs.len() {
                    vm.regs[base + line_reg] = Value::int(l);
                }
            }
        };
        if handler {
            write_line(self);
            if let Some(l) = line {
                self.py_note_catch(tv, base, l);
            }
            return false;
        }
        let Some((from, start, end, ereg)) = guard else {
            return false;
        };
        if at < from || (start..end).contains(&at) || base + ereg as usize >= self.regs.len() {
            return false;
        }
        // The guard block records the frame (`R.addframe`) and throws the
        // exception on: done here instead when that is the common case, and
        // the frame is left as the guard's own throw leaves it.
        if let Some(l) = line {
            let f = self.regs[base];
            if self.py_addframe(tv, f, l) {
                return false;
            }
        }
        write_line(self);
        self.regs[base + ereg as usize] = tv;
        self.frames[top].ip = start as usize;
        true
    }

    /// `R.addframe(e, f, line)` for the frame of function record `f` that
    /// the exception `e` leaves at the encoded line `line`, natively, in the
    /// case that runtime function handles inline: `e` a Python exception
    /// record (extensible, its `tbline`, `tbfn` and any `frames` plain data
    /// properties) whose pending catch is not in this frame (`tbfn` is not
    /// `f`), whose `frames`, when it has them, is a plain Array with room
    /// left (`R.TBKEEP`) and does not end with an entry left open by `f`,
    /// the line's module having a file name and `f` an own string `name`.
    /// It then does what that case does: `tbline` set when pending (-1), a
    /// `frames` Array made when there is none, and the entry `{file, line,
    /// name, fn}` pushed onto it. `false` for anything else, with nothing
    /// changed (the guard block runs `R.addframe` itself).
    fn py_addframe(&mut self, e: Value, f: Value, line: i32) -> bool {
        let Some(p) = self.py_rt.as_deref() else {
            return false;
        };
        let (r, files, tmpl, shape, keep, exc_shape) = (p.r, p.files, p.frame_tmpl, p.frame_shape, p.tb_keep, p.exc_shape);
        if shape == crate::shape::DICT || keep == 0 || !files.is_heap() || !f.is_heap() || line < 0 {
            return false;
        }
        let Some((_, tb_slot)) = self.py_exc_record(e, r, false) else {
            return false;
        };
        let ei = e.heap_index();
        let HeapObj::Object(m) = self.heap.get(ei) else {
            return false;
        };
        if !m.extensible || m.sealed || m.frozen {
            return false;
        }
        // The record `makeExc` builds has them at known slots (its shape);
        // `frames` is `undefined` there until the first frame.
        let exc_layout = m.shape() == exc_shape && exc_shape != crate::shape::DICT;
        let own = |key: &str, slot: usize| -> Result<Option<Value>, ()> {
            if exc_layout {
                return Ok(Some(m.val_at(slot)));
            }
            match m.pos(key) {
                None => Ok(None),
                Some(s) if m.is_accessor_at(s) => Err(()),
                Some(s) => Ok(Some(m.val_at(s))),
            }
        };
        let (Ok(tbfn), Ok(frames)) = (own("tbfn", 7), own("frames", 9)) else {
            return false;
        };
        let frames = frames.filter(|v| !v.is_undefined());
        let tbline = m.val_at(tb_slot);
        // A catch pending in this very frame: `commitCatch` (the runtime's).
        if tbfn.is_some_and(|t| t.bits() == f.bits()) {
            return false;
        }
        // Fast lazy raw-pair path: for standard `exc_shape` records, record
        // raw `[Value::int(line), f]` pairs directly in slot 9 (`frames`)
        // without allocating `{file, line, name, fn}` Objects or calling
        // `set_prop`. `core.js:normFrames` expands them lazily only when a
        // traceback/location is actually inspected.
        if exc_layout {
            match frames {
                None => {
                    if tbline.is_number() && tbline.as_f64() == -1.0 {
                        if let HeapObj::Object(m) = self.heap.get_mut(ei) {
                            m.set_val_at(tb_slot, Value::int(line));
                        }
                    }
                    let mut buf = self.heap.take_arr_buf(4);
                    buf.push(Value::int(line));
                    buf.push(f);
                    let arr_idx = self.heap.alloc_array_settled(buf);
                    let arr = Value::heap(arr_idx);
                    self.heap.write_barrier_val(ei, arr);
                    if let HeapObj::Object(m) = self.heap.get_mut(ei) {
                        m.set_val_at(9, arr);
                    }
                    return true;
                }
                Some(fr) if fr.is_heap()
                    && (self.array_js_len.is_empty() || !self.array_js_len.contains_key(&fr.heap_index()))
                    && (self.arr_props.is_empty() || !self.arr_props.contains_key(&fr.heap_index())) =>
                {
                    let fi = fr.heap_index();
                    let raw_ok = matches!(
                        self.heap.get(fi),
                        HeapObj::Array(items) if (items.is_empty() || items[0].is_int()) && items.len() / 2 < keep
                    );
                    if raw_ok {
                        if tbline.is_number() && tbline.as_f64() == -1.0 {
                            if let HeapObj::Object(m) = self.heap.get_mut(ei) {
                                m.set_val_at(tb_slot, Value::int(line));
                            }
                        }
                        self.heap.write_barrier_val(fi, f);
                        if let HeapObj::Array(items) = self.heap.get_mut(fi) {
                            items.push(Value::int(line));
                            items.push(f);
                        }
                        return true;
                    }
                }
                _ => {}
            }
        }
        // `frames`: none yet, or an Array with room whose last entry was not
        // left open by `f` (else the runtime closes that entry).
        if !self.py_alloc_like_ok(tmpl, shape) {
            return false;
        }
        if let Some(fr) = frames {
            if !fr.is_heap() || self.array_js_len.contains_key(&fr.heap_index()) || self.arr_props.contains_key(&fr.heap_index()) {
                return false;
            }
            let HeapObj::Array(items) = self.heap.get(fr.heap_index()) else {
                return false;
            };
            if items.len() >= keep {
                return false;
            }
            if let Some(&last) = items.last() {
                if !self.py_plain_rec(last) {
                    return false;
                }
                let HeapObj::Object(lm) = self.heap.get(last.heap_index()) else {
                    return false;
                };
                match lm.pos("open") {
                    None => {}
                    Some(s) if lm.is_accessor_at(s) => return false,
                    Some(s) if lm.val_at(s).bits() == f.bits() => return false,
                    Some(_) => {}
                }
            }
        }
        // The entry's fields: the module's file name and `f.name`.
        let module = (line / 1_000_000) as usize;
        let file = match self.heap.get(files.heap_index()) {
            HeapObj::Array(items) if !self.array_js_len.contains_key(&files.heap_index()) => match items.get(module) {
                Some(&v) if v.is_heap() && self.heap.is_str_like(v.heap_index()) => v,
                _ => return false,
            },
            _ => return false,
        };
        if !self.py_plain_rec(f) {
            return false;
        }
        let name = match self.py_own_data(f.heap_index(), "name") {
            Some(v) if v.is_heap() && self.heap.is_str_like(v.heap_index()) => v,
            _ => return false,
        };
        // As the runtime: `tbline`, then `frames`, then the entry.
        if tbline.is_number() && tbline.as_f64() == -1.0 {
            if let HeapObj::Object(m) = self.heap.get_mut(ei) {
                m.set_val_at(tb_slot, Value::int(line));
            }
        }
        let frames = match frames {
            Some(fr) => fr,
            None => {
                let arr = Value::heap(self.heap.alloc(HeapObj::Array(Vec::new())));
                if self.set_prop(e, "frames", arr, true).is_err() {
                    return false;
                }
                arr
            }
        };
        let Some(entry) = self.py_alloc_like(tmpl, shape, &[file, Value::int(line % 1_000_000), name, f]) else {
            return false;
        };
        let fi = frames.heap_index();
        self.heap.write_barrier_val(fi, entry);
        if let HeapObj::Array(items) = self.heap.get_mut(fi) {
            items.push(entry);
        }
        true
    }

    /// An exception record `tv` meeting a handler of the Python frame at
    /// `base` at line `line`: that frame caught it, and CPython's traceback
    /// begins there (the frame and the line the exception passed). Recorded
    /// as the record's `tbfn` (the frame's function) and `tbcl` (the line)
    /// unless an earlier catch is still pending; `R.addframe` turns it into
    /// the frame's entry when the exception leaves that frame again (a bare
    /// `raise`, the end of a `finally` or `with`), and `rt.tracebackOf`
    /// lists it first while it is caught.
    fn py_note_catch(&mut self, tv: Value, base: usize, line: i32) {
        if !tv.is_heap() || base >= self.regs.len() {
            return;
        }
        let this = self.regs[base];
        if !this.is_heap() {
            return;
        }
        let exc_shape = self.py_rt.as_deref().map(|p| p.exc_shape);
        let idx = tv.heap_index();
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return;
        };
        if m.is_ctor {
            return;
        }
        let shape = m.shape();
        let (fn_slot, line_slot) = if shape != crate::shape::DICT && exc_shape == Some(shape) {
            (7, 8)
        } else {
            let own = |key: &str| m.pos(key).filter(|&s| !m.attr_at(s).accessor);
            match (own("tbfn"), own("tbcl")) {
                (Some(a), Some(b)) => (a, b),
                _ => return,
            }
        };
        if m.val_at(fn_slot) != Value::NULL {
            return;
        }
        self.heap.write_barrier_val(idx, this);
        if let HeapObj::Object(m) = self.heap.get_mut(idx) {
            m.set_val_at(fn_slot, this);
            m.set_val_at(line_slot, Value::int(line));
        }
    }

    /// `__zipp_py_bind(R, pins, dict)`: take the runtime's registry (`dict`
    /// a fresh dict record, for its layout). `undefined`.
    pub(crate) fn py_bind(&mut self, args: &[Value]) -> Value {
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::UNDEFINED);
        let (r, pins, dict) = (arg(0), arg(1), arg(2));
        if !self.py_plain_rec(r) || !pins.is_heap() || !matches!(self.heap.get(pins.heap_index()), HeapObj::Array(_)) {
            return Value::UNDEFINED;
        }
        if super::prof_py::on() {
            self.py_bind_publish(r);
        }
        let mut rt = PyRt::new(r);
        rt.pins = pins;
        let ri = r.heap_index();
        let own = |vm: &Self, key: &str| -> Value { vm.py_own_data(ri, key).unwrap_or(Value::UNDEFINED) };
        rt.t_list = own(self, "TLIST");
        rt.t_tuple = own(self, "TTUPLE");
        rt.t_dict = own(self, "TDICT");
        rt.t_set = own(self, "TSET");
        rt.t_frozenset = own(self, "TFROZENSET");
        rt.t_str = own(self, "TSTR");
        rt.t_slice = own(self, "TSLICE");
        rt.t_module = own(self, "TMODULE");
        rt.t_method = own(self, "TMETHOD");
        rt.t_list_iter = own(self, "TLISTITER");
        rt.t_type = own(self, "TTYPE");
        rt.stop = own(self, "STOP");
        rt.ebase = own(self, "EBASE");
        rt.builtins = own(self, "BUILTINS");
        rt.excstack = own(self, "EXCSTACK");
        rt.ctors = own(self, "CTORS");
        rt.seq_tmpl = own(self, "SEQTMPL");
        rt.exc_tmpl = own(self, "EXCTMPL");
        rt.inst_tmpl = own(self, "INSTTMPL");
        let istypes = own(self, "ISTYPES");
        if istypes.is_heap() && !self.array_js_len.contains_key(&istypes.heap_index()) {
            if let HeapObj::Array(a) = self.heap.get(istypes.heap_index()) {
                if a.len() == 6 {
                    for (i, &v) in a.iter().enumerate() {
                        rt.istypes[i] = v;
                    }
                }
            }
        }
        if let HeapObj::Object(m) = self.heap.get(ri) {
            rt.mself_slot = m.pos("mself").filter(|&s| {
                let a = m.attr_at(s);
                !a.accessor && a.writable
            });
        }
        rt.seq_shape = self.py_template_shape(rt.seq_tmpl, &SEQ_KEYS);
        rt.inst_shape = self.py_template_shape(rt.inst_tmpl, &INST_KEYS);
        rt.exc_shape = self.py_template_shape(rt.exc_tmpl, &EXC_KEYS);
        #[cfg(not(feature = "safe-sandbox"))]
        let mut cache_plan = |tmpl: Value, shape: u32| -> (u32, u16) {
            if !self.py_alloc_like_ok(tmpl, shape) {
                return (u32::MAX, u16::MAX);
            }
            let hver = self.heap.version_of(tmpl.heap_index());
            let idx = match self.heap.get(tmpl.heap_index()) {
                HeapObj::Object(m) => match m.prop_keys() {
                    crate::heap::PropKeys::Planned { all, .. } => {
                        if let Some(i) = rt.plans.iter().position(|k| all.is(k)) {
                            i as u16
                        } else if rt.plans.len() < 8 {
                            let i = rt.plans.len() as u16;
                            rt.plans.push(all.to_plan());
                            i
                        } else {
                            u16::MAX
                        }
                    }
                    _ => u16::MAX,
                },
                _ => u16::MAX,
            };
            (hver, idx)
        };
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let (sh, si) = cache_plan(rt.seq_tmpl, rt.seq_shape);
            rt.seq_tmpl_hver = sh;
            rt.seq_plan_idx = si;
            let (ih, ii) = cache_plan(rt.inst_tmpl, rt.inst_shape);
            rt.inst_tmpl_hver = ih;
            rt.inst_plan_idx = ii;
            let (eh, ei) = cache_plan(rt.exc_tmpl, rt.exc_shape);
            rt.exc_tmpl_hver = eh;
            rt.exc_plan_idx = ei;
        }
        #[cfg(feature = "safe-sandbox")]
        {
            if self.py_alloc_like_ok(rt.seq_tmpl, rt.seq_shape) {
                rt.seq_tmpl_hver = self.heap.version_of(rt.seq_tmpl.heap_index());
            }
            if self.py_alloc_like_ok(rt.inst_tmpl, rt.inst_shape) {
                rt.inst_tmpl_hver = self.heap.version_of(rt.inst_tmpl.heap_index());
            }
            if self.py_alloc_like_ok(rt.exc_tmpl, rt.exc_shape) {
                rt.exc_tmpl_hver = self.heap.version_of(rt.exc_tmpl.heap_index());
            }
        }
        rt.smfnative = own(self, "SMFNATIVE");
        let slice_tmpl = own(self, "SLICETMPL");
        rt.slice_shape = self.py_template_shape(slice_tmpl, &SLICE_KEYS);
        rt.dict_shape = self.py_template_shape(dict, &["cls", "map", "size"]);
        rt.files = own(self, "FILES");
        rt.exc_entries = own(self, "EXCENTRY");
        rt.gen_entries = own(self, "GENENTRY");
        rt.make_gen = own(self, "MAKEGEN");
        rt.gen_tmpl = own(self, "GENTMPL");
        rt.gen_tmpl_shape = self.py_template_shape(rt.gen_tmpl, &GEN_KEYS);
        if rt.gen_tmpl_shape != crate::shape::DICT {
            rt.gen_shape.set(rt.gen_tmpl_shape);
        }
        rt.frame_tmpl = own(self, "FRAMETMPL");
        rt.frame_shape = self.py_template_shape(rt.frame_tmpl, &FRAME_KEYS);
        let keep = own(self, "TBKEEP");
        if keep.is_number() && keep.as_f64() >= 1.0 && keep.as_f64() <= 1e9 && keep.as_f64().fract() == 0.0 {
            rt.tb_keep = keep.as_f64() as usize;
        }
        if rt.t_list.is_heap() {
            rt.ty = self.py_type_slots(rt.t_list.heap_index());
        }
        // The values above stay reachable through `pins` (held by `R`).
        let mut keep = vec![
            rt.t_list, rt.t_tuple, rt.t_dict, rt.t_set, rt.t_frozenset, rt.t_str, rt.t_slice, rt.t_module, rt.t_method, rt.t_list_iter, rt.t_type, rt.stop, rt.ebase, rt.builtins, rt.excstack,
            rt.ctors, rt.seq_tmpl, rt.exc_tmpl, rt.inst_tmpl, rt.files, rt.frame_tmpl, rt.exc_entries, rt.gen_entries, rt.make_gen, rt.gen_tmpl, rt.smfnative,
        ];
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            rt.list_append = (own(self, "LAPPEND"), own(self, "MAX_ITEMS"));
            keep.extend([rt.list_append.0, rt.list_append.1]);
        }
        keep.extend_from_slice(&rt.istypes);
        let pi = pins.heap_index();
        for v in keep {
            if v.is_heap() {
                self.heap.write_barrier_val(pi, v);
                if let HeapObj::Array(a) = self.heap.get_mut(pi) {
                    a.push(v);
                }
            }
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if self.py_rt.is_none()
            && !self.gc_stress
            && self.gc_can_run_now()
            && rt.ty.is_some()
            && rt.inst_shape != crate::shape::DICT
        {
            self.heap.promote_py_bootstrap();
        }
        // Names interned before binding stay interned.
        if let Some(old) = self.py_rt.take() {
            rt.names = old.names;
            rt.layouts = old.layouts;
            // The layouts' keys stay alive through the new `pins`.
            for k in rt.layouts.keys() {
                self.heap.write_barrier_val(pi, k);
                if let HeapObj::Array(a) = self.heap.get_mut(pi) {
                    a.push(k);
                }
            }
        }
        self.py_rt = Some(Box::new(rt));
        Value::UNDEFINED
    }

    /// Whether `v` is a plain object record.
    #[inline]
    pub(super) fn py_plain_rec(&self, v: Value) -> bool {
        v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Object(m) if !m.is_ctor)
    }

    /// An own data property of the plain object `idx` (a scan of its keys).
    pub(super) fn py_own_data(&self, idx: u32, key: &str) -> Option<Value> {
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let slot = m.pos(key)?;
        (!m.is_accessor_at(slot)).then(|| m.val_at(slot))
    }

    /// The shape of `tmpl` when its own properties are exactly `keys`, in
    /// order, all plain data properties; `shape::DICT` otherwise.
    fn py_template_shape(&self, tmpl: Value, keys: &[&str]) -> u32 {
        if !tmpl.is_heap() {
            return crate::shape::DICT;
        }
        let HeapObj::Object(m) = self.heap.get(tmpl.heap_index()) else {
            return crate::shape::DICT;
        };
        let plain = !m.is_ctor
            && m.shape_guardable()
            && m.slot_len() == keys.len()
            && keys.iter().enumerate().all(|(i, k)| {
                let a = m.attr_at(i);
                m.key_at(i) == *k && a.writable && a.enumerable && a.configurable && !a.accessor
            });
        if plain {
            m.shape()
        } else {
            crate::shape::DICT
        }
    }

    /// A class record's field slots, from one made by `makeType`.
    fn py_type_slots(&self, t: u32) -> Option<TySlots> {
        let HeapObj::Object(m) = self.heap.get(t) else {
            return None;
        };
        let at = |k: &str| m.pos(k).filter(|&s| !m.is_accessor_at(s));
        Some(TySlots {
            mro: at("mro")?,
            is_type: at("isType")?,
            ga: at("ga")?,
            sa: at("sa")?,
            gm: at("gm")?,
            gb: at("gb")?,
            gp: at("gp")?,
            sp: at("sp")?,
            gv: at("gv")?,
            gc: at("gc")?,
            gt: at("gt")?,
            ver: at("ver")?,
            truth_ver: at("truthVer")?,
            truth_kind: at("truthKind")?,
            truth_fn: at("truthFn")?,
            dict: at("dict")?,
        })
    }

    /// The registry, when the runtime bound one and `rt` is its `R`.
    #[inline]
    pub(super) fn py_rt_for(&self, rt: Value) -> Option<&PyRt> {
        let p = self.py_rt.as_deref()?;
        (p.r.bits() == rt.bits()).then_some(p)
    }

    /// An own data property of the plain record `idx` at the slot the VM's
    /// hint `h` remembers for `key`, else found (and remembered).
    #[inline]
    pub(super) fn py_hint_field(&self, h: usize, idx: u32, key: &str) -> Option<Value> {
        self.py_hint_slot(h, idx, key).map(|(v, _)| v)
    }

    /// [`Vm::py_hint_field`] with the slot.
    pub(super) fn py_hint_slot(&self, h: usize, idx: u32, key: &str) -> Option<(Value, usize)> {
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let cell = self.py_rt.as_deref().map(|p| &p.hints[h]);
        let at = cell.map_or(usize::MAX, |c| c.get() as usize);
        let slot = if at < m.slot_len() && key_eq(m.key_at(at), key) {
            at
        } else {
            let s = m.pos(key)?;
            if let (Some(c), Ok(s16)) = (cell, u16::try_from(s)) {
                c.set(s16);
            }
            s
        };
        (!m.is_accessor_at(slot)).then(|| (m.val_at(slot), slot))
    }

    /// A record's `cls` and `dict` (`undefined` when it has none), read at
    /// their slots when the record has one of the runtime's layouts: an
    /// instance's or an exception's (`cls`, `dict`, ...), or a list's,
    /// tuple's, dict's or set's (`cls` first and no `dict`: `{cls, items}`,
    /// `{cls, map, size}`). Found by name in a record of any other layout
    /// (an instance of a class that subclasses a builtin container carries
    /// its `dict` after the container's fields).
    #[inline]
    pub(super) fn py_inst_parts(&self, o: Value) -> Option<(Value, Value)> {
        if !o.is_heap() {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(o.heap_index()) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let by_name = || {
            let slen = m.slot_len();
            let c = if slen > 0 && !m.is_accessor_at(0) && key_eq(m.key_at(0), "cls") {
                0
            } else {
                m.pos("cls").filter(|&s| !m.is_accessor_at(s))?
            };
            let d = if slen > 1 && !m.is_accessor_at(1) && key_eq(m.key_at(1), "dict") {
                Some(1)
            } else if slen > 2 && !m.is_accessor_at(2) && key_eq(m.key_at(2), "dict") {
                Some(2)
            } else if slen > 3 && !m.is_accessor_at(3) && key_eq(m.key_at(3), "dict") {
                Some(3)
            } else {
                m.pos("dict").filter(|&s| !m.is_accessor_at(s))
            };
            Some((m.val_at(c), d.map_or(Value::UNDEFINED, |s| m.val_at(s))))
        };
        // `shape::DICT` is also what the registry holds for a template it
        // did not find plain, and what every dictionary-mode record has.
        let shape = m.shape();
        if shape != crate::shape::DICT {
            if let Some(p) = self.py_rt.as_deref() {
                let parts = if shape == p.inst_shape || shape == p.exc_shape {
                    Some((m.val_at(0), m.val_at(1)))
                } else if shape == p.seq_shape || shape == p.dict_shape {
                    Some((m.val_at(0), Value::UNDEFINED))
                } else {
                    None
                };
                if parts.is_some() {
                    debug_assert!(parts == by_name(), "a template-shaped record's cls/dict are not at the template's slots");
                    return parts;
                }
            }
        }
        by_name()
    }

    /// A record's own data `cls` (the first slot of a list, tuple, instance,
    /// exception or dict record of the usual layout).
    #[inline]
    pub(super) fn py_cls_of(&self, o: Value) -> Option<Value> {
        if !o.is_heap() {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(o.heap_index()) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let shape = m.shape();
        if shape != crate::shape::DICT {
            if let Some(p) = self.py_rt.as_deref() {
                if shape == p.inst_shape || shape == p.seq_shape || shape == p.exc_shape || shape == p.dict_shape {
                    return Some(m.val_at(0));
                }
            }
        }
        if m.slot_len() > 0 && !m.is_accessor_at(0) && key_eq(m.key_at(0), "cls") {
            return Some(m.val_at(0));
        }
        let c = m.pos("cls").filter(|&s| !m.is_accessor_at(s))?;
        Some(m.val_at(c))
    }

    /// A list or tuple record's `cls` and `items` (by name for a record of
    /// another layout).
    #[inline]
    pub(super) fn py_seq_parts(&self, o: Value) -> Option<(Value, Value)> {
        if !o.is_heap() {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(o.heap_index()) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let shape = m.shape();
        if shape != crate::shape::DICT && self.py_rt.as_deref().is_some_and(|p| p.seq_shape == shape) {
            return Some((m.val_at(0), m.val_at(1)));
        }
        let c = m.pos("cls").filter(|&s| !m.is_accessor_at(s))?;
        let i = m.pos("items").filter(|&s| !m.is_accessor_at(s))?;
        Some((m.val_at(c), m.val_at(i)))
    }

    /// A dict record's field (`which`: 0 `map`, 1 `size`) and its
    /// slot.
    #[inline]
    pub(super) fn py_dict_field(&self, idx: u32, which: usize) -> Option<(usize, Value)> {
        let HeapObj::Object(m) = self.heap.get(idx) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let shape = m.shape();
        if shape != crate::shape::DICT {
            if let Some(p) = self.py_rt.as_deref() {
                if p.dict_shape == shape {
                    let s = p.dict_slots[which];
                    return Some((s, m.val_at(s)));
                }
            }
        }
        let key = ["map", "size"][which];
        let s = m.pos(key).filter(|&s| !m.is_accessor_at(s))?;
        Some((s, m.val_at(s)))
    }

    /// A class record's field `key` (`slot` its [`TySlots`] slot, checked;
    /// found by name in a record of another layout).
    #[inline]
    pub(super) fn py_ty_field(&self, c: u32, slot: usize, key: &str) -> Option<Value> {
        let HeapObj::Object(m) = self.heap.get(c) else {
            return None;
        };
        if m.is_ctor {
            return None;
        }
        let s = if slot < m.slot_len() && key_eq(m.key_at(slot), key) { slot } else { m.pos(key)? };
        (!m.is_accessor_at(s)).then(|| m.val_at(s))
    }

    /// The class record `c`'s stamp `(heap version, ver bits)` for a cache
    /// entry: `c` a class record whose `ver` is at the literal's slot and
    /// holds a number.
    pub(super) fn py_cls_stamp(&self, c: Value) -> Option<(u32, u64)> {
        let ty = self.py_rt.as_deref()?.ty?;
        if !c.is_heap() {
            return None;
        }
        let HeapObj::Object(m) = self.heap.get(c.heap_index()) else {
            return None;
        };
        if m.is_ctor || ty.ver >= m.slot_len() || m.key_at(ty.ver) != "ver" || m.is_accessor_at(ty.ver) {
            return None;
        }
        let v = m.val_at(ty.ver);
        if !v.is_number() || v.as_f64().is_nan() {
            return None;
        }
        Some((self.heap.version_of(c.heap_index()), v.bits()))
    }

    /// Whether the class `c` (whose bits matched an entry's) still has the
    /// entry's stamp.
    #[inline]
    pub(super) fn py_cls_stamp_ok(&self, c: Value, hver: u32, ver: u64) -> bool {
        let Some(ty) = self.py_rt.as_deref().and_then(|p| p.ty) else {
            return false;
        };
        let ci = c.heap_index();
        if self.heap.version_of(ci) != hver {
            return false;
        }
        // The same heap version: the record's keys are as they were when
        // the stamp was taken, `ver` at its slot.
        match self.heap.get(ci) {
            HeapObj::Object(m) => ty.ver < m.slot_len() && m.val_at(ty.ver).bits() == ver,
            _ => false,
        }
    }

    /// Cached builtin-subclass dunder capability bitmask (`SUB_*`) for class
    /// `cls`. Returns 0 for non-subclasses or any class whose MRO ahead of the
    /// builtin base overrides the relevant dunder.
    #[inline]
    pub(super) fn py_sub_kind(&self, cls: Value) -> u16 {
        match self.py_rt.as_deref() {
            Some(p) => py_sub_kind_in(&self.heap, p, cls),
            None => 0,
        }
    }

    /// This site's cache entry (kind 0 when it has none).
    #[inline]
    pub(super) fn py_ic(&self, func_id: u32, ip: usize) -> PyIc {
        let Some(p) = self.py_rt.as_deref() else {
            return PyIc::default();
        };
        let Some(Some(f)) = p.ics.get(func_id as usize) else {
            return PyIc::default();
        };
        match f.slot_of.get(ip) {
            Some(&s) if s != u16::MAX => f.ents[s as usize],
            _ => PyIc::default(),
        }
    }

    /// The cache entries of the sites at `ip`, `ip + 1`, ... (one per
    /// element of `out`), each as [`Vm::py_ic`] answers it; `false` when the
    /// function has no table yet or one of those ips is not a site.
    #[cfg_attr(not(all(feature = "jit", target_arch = "x86_64")), allow(dead_code))]
    #[inline]
    pub(super) fn py_ic_run(&self, func_id: u32, ip: usize, out: &mut [PyIc]) -> bool {
        let Some(Some(f)) = self.py_rt.as_deref().and_then(|p| p.ics.get(func_id as usize)) else {
            return false;
        };
        for (i, slot) in out.iter_mut().enumerate() {
            match f.slot_of.get(ip + i) {
                Some(&s) if s != u16::MAX => *slot = f.ents[s as usize],
                _ => return false,
            }
        }
        true
    }

    /// Record this site's cache entry.
    pub(super) fn py_ic_put(&mut self, func_id: u32, ip: usize, e: PyIc) {
        let code = &self.func(func_id as usize).code;
        let Some(p) = self.py_rt.as_deref_mut() else {
            return;
        };
        let f = func_id as usize;
        if p.ics.len() <= f {
            p.ics.resize_with(f + 1, || None);
        }
        let fic = p.ics[f].get_or_insert_with(|| {
            let mut slot_of = vec![u16::MAX; code.len()].into_boxed_slice();
            let mut n = 0usize;
            for (i, ins) in code.iter().enumerate() {
                if caches(ins) && n < u16::MAX as usize {
                    slot_of[i] = n as u16;
                    n += 1;
                }
            }
            Box::new(FnIc { slot_of, ents: vec![PyIc::default(); n].into_boxed_slice(), alts: None })
        });
        let Some(&s) = fic.slot_of.get(ip) else {
            return;
        };
        if s == u16::MAX {
            return;
        }
        let n_sites = fic.ents.len();
        let old = std::mem::replace(&mut fic.ents[s as usize], e);
        // An entry for another class (or record) keeps its place among the
        // site's alternates (see `Vm::py_ic_class`), the most recent first.
        if old.kind != 0 && old.a != e.a && keyed_by_a(old.kind) && py_ic_alts_enabled() {
            let all = fic.alts.get_or_insert_with(|| vec![[PyIc::default(); ALT_WAYS]; n_sites].into_boxed_slice());
            let Some(ents) = all.get_mut(s as usize) else {
                return;
            };
            let mut kept = [PyIc::default(); ALT_WAYS];
            kept[0] = old;
            let mut n = 1;
            for a in ents.iter() {
                if n < ALT_WAYS && a.kind != 0 && a.a != old.a && a.a != e.a {
                    kept[n] = *a;
                    n += 1;
                }
            }
            *ents = kept;
        }
    }

    /// Read-only polymorphic lookup: returns the current entry when its `a`
    /// matches `key`, else any alternate way in `alts` matching `key`.
    #[inline]
    pub(super) fn py_ic_for_class(&self, func_id: u32, ip: usize, key: u64) -> PyIc {
        let Some(p) = self.py_rt.as_deref() else {
            return PyIc::default();
        };
        let Some(Some(fic)) = p.ics.get(func_id as usize) else {
            return PyIc::default();
        };
        let Some(&s) = fic.slot_of.get(ip) else {
            return PyIc::default();
        };
        if s == u16::MAX {
            return PyIc::default();
        }
        let s = s as usize;
        let e = fic.ents[s];
        if e.a == key || e.kind == 0 {
            return e;
        }
        if let Some(ents) = fic.alts.as_deref().and_then(|all| all.get(s)) {
            for a in ents {
                if a.kind != 0 && a.a == key {
                    return *a;
                }
            }
        }
        e
    }

    /// This site's cache entry for the class (or record) whose bits are
    /// `key`: the current entry when it names it (or none), else one of the
    /// site's alternates naming it, made the current entry (the current one
    /// becoming an alternate), so that a site meeting a few classes in turn
    /// finds each one's entry again instead of learning it again by name.
    /// What the entry says is checked by its user as before.
    #[inline]
    pub(super) fn py_ic_class(&mut self, func_id: u32, ip: usize, key: u64) -> PyIc {
        let e = self.py_ic(func_id, ip);
        if e.a == key || e.kind == 0 {
            return e;
        }
        self.py_ic_swap(func_id, ip, key).unwrap_or(e)
    }

    /// [`Vm::py_ic_class`] past the current entry: the alternate naming
    /// `key` exchanged with the current entry in place.
    #[inline(never)]
    fn py_ic_swap(&mut self, func_id: u32, ip: usize, key: u64) -> Option<PyIc> {
        let p = self.py_rt.as_deref_mut()?;
        let fic = p.ics.get_mut(func_id as usize)?.as_deref_mut()?;
        let s = *fic.slot_of.get(ip)? as usize;
        let ents = fic.alts.as_deref_mut()?.get_mut(s)?;
        let i = ents.iter().position(|a| a.kind != 0 && a.a == key)?;
        let cur = fic.ents.get_mut(s)?;
        let alt = ents[i];
        ents[i] = *cur;
        *cur = alt;
        Some(alt)
    }

    /// The per-VM copy of a name: the first heap string made for `text` in
    /// this VM once the runtime bound itself, which every later request for
    /// the same text gets instead of `fresh`. Called by `vm::const_cache`
    /// for the string constants it memoizes, which that cache keeps alive
    /// for the VM's life: an attribute stored under a name by one function
    /// and read under it by another then compares by bits.
    pub(crate) fn py_intern(&mut self, text: &str, fresh: Value) -> Value {
        let Some(p) = self.py_rt.as_deref_mut() else {
            return fresh;
        };
        if text.len() > 64 {
            return fresh;
        }
        if let Some(&v) = p.names.get(text.as_bytes()) {
            return v;
        }
        if p.names.len() >= 1 << 16 {
            return fresh;
        }
        p.names.insert(text.as_bytes().into(), fresh);
        fresh
    }

    /// `ZIPP_PY_PROF`: name the runtime helpers by where `R` and `R.__rt`
    /// publish them.
    #[cold]
    fn py_bind_publish(&mut self, r: Value) {
        // `rt` first: a helper published on both is named by `R`.
        let mut tables = Vec::new();
        if let HeapObj::Object(m) = self.heap.get(r.heap_index()) {
            if let Some(s) = m.pos("__rt") {
                let v = m.val_at(s);
                if v.is_heap() {
                    tables.push(("rt", v.heap_index()));
                }
            }
        }
        tables.push(("R", r.heap_index()));
        let mut named = Vec::new();
        for (prefix, idx) in tables {
            let HeapObj::Object(m) = self.heap.get(idx) else {
                continue;
            };
            for (key, v, attr) in m.iter() {
                if attr.accessor || !v.is_heap() {
                    continue;
                }
                let f = match self.heap.get(v.heap_index()) {
                    HeapObj::Closure { func, .. } => *func,
                    HeapObj::Func(f) => *f,
                    _ => continue,
                };
                named.push((f, format!("{prefix}.{key}")));
            }
        }
        for (f, label) in named {
            self.py_prof_publish(f, label);
        }
    }
}
