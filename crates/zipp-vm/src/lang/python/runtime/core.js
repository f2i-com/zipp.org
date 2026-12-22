/* ZIPP Python runtime — core object model. Apache-2.0.
 *
 * Trusted JavaScript compiled by ZIPP once per program. Guest Python is never
 * translated to JavaScript source; the Rust emitter lowers it to bytecode that
 * calls into the `__zipp_py` helper object defined here.
 *
 * Value model: int = BigInt, float = number, bool = boolean, str = string,
 * None = null, complex = `{cls, re, im}` (types.js). Everything else is a JS
 * object with a `cls` field pointing at its Python class object; instances
 * keep attributes in `dict` (a Map).
 *
 * Code ABI: every Python code object is called as a member of its Python
 * function object (`this`), with the bound values as its own parameters
 * (`invoke`; one array instead past `MAX_DIRECT`). Positional call sites call
 * a function's per-count entry (`f.c<n>`) directly and everything else binds
 * (`bindArgs`) first; calls stay on the VM's explicit frame stack. The
 * emitter's inline attribute, method and construction paths read per-class
 * cache tables kept here (`ga`, `sa`, `gm`, `gb`, `gp`, `sp`, `gx`, and the
 * classes' own `c<n>` construction entries), invalidated wherever the class
 * lookup cache is.
 */
var __zipp_py_line = 0;
var __zipp_py_ui = [];
var __zipp_py_input = { mx: 0, my: 0, down: false, clicked: false, keys: {}, w: 640, h: 480 };
var __zipp_py = (function () {
    "use strict";
    const R = {};                       // the helper object handed to the emitter
    const rt = {};                      // internal API shared with the other runtime files
    R.__rt = rt;
    const STOP = { stop: true };
    const UNBOUND = { unbound: true };
    const NOTIMPL = { notimplemented: true };
    const ELLIPSIS = { ellipsis: true };
    R.STOP = STOP; R.UNBOUND = UNBOUND; R.NI = NOTIMPL; R.ELLIPSIS = ELLIPSIS;
    const MAX_ITEMS = 1 << 24, MAX_TEXT = 1 << 26;
    const files = [];                   // module index -> file name (for tracebacks)
    let nextId = 1;
    rt.STOP = STOP; rt.UNBOUND = UNBOUND; rt.NOTIMPL = NOTIMPL; rt.ELLIPSIS = ELLIPSIS;
    rt.MAX_ITEMS = MAX_ITEMS; rt.MAX_TEXT = MAX_TEXT;
    // Python's whitespace, as the body of a RegExp class: the characters
    // str.isspace() is true for. strip() and split() without an argument go
    // by it, and so does `\s` in the `re` module. JavaScript's own `\s` and
    // trim() are another set: they have U+FEFF, and they lack U+001C to
    // U+001F and U+0085. Every member is one UTF-16 unit, so the class reads
    // the same with and without the `u` flag. `rt.WS_RUN` is a run of it,
    // which is where str.split() without a separator splits.
    rt.PY_WS = "\\t\\n\\x0b\\x0c\\r\\x1c-\\x1f \\x85\\xa0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";
    rt.WS_RUN = new RegExp("[" + rt.PY_WS + "]+");

    // ---- type objects -----------------------------------------------------------------------
    // A class is `{cls: TypeType, name, qualname, module, bases, mro, dict: Map, id}`.
    // Built-in value types (int, str, list, ...) are class objects too; their
    // `dict` holds builtin functions taking `(self, ...args)` as one array.
    // Direct entry points for the emitter's positional-call path (`fast`):
    // called as `f.fast(args)` with `this` = the callable.
    function typeFast(args) { return this.code([this, args, null]); }
    // A builtin called with a count its arity admits gets a positional entry
    // for that count (`c<n>`, the trampoline below), so the emitter's
    // positional call sites reach it without this frame next time.
    function builtinFast(args) {
        const n = args.length, arity = this.arity;
        if (arity < 0 ? n >= this.minArity : n <= arity && n >= this.minArity) {
            if (n < BUILTIN_ENTRY.length && this["c" + n] === undefined) this["c" + n] = BUILTIN_ENTRY[n];
            return this.code(args);
        }
        return this.code(builtinArgs(this, args, null));
    }
    const BUILTIN_ENTRY = [
        function () { return this.code([]); },
        function (a) { return this.code([a]); },
        function (a, b) { return this.code([a, b]); },
        function (a, b, c) { return this.code([a, b, c]); },
        function (a, b, c, d) { return this.code([a, b, c, d]); },
        function (a, b, c, d, e) { return this.code([a, b, c, d, e]); },
        function (a, b, c, d, e, f) { return this.code([a, b, c, d, e, f]); },
    ];
    // `ver` counts the changes to what the cache tables below (`ga`, ...,
    // `gv`, the `c<n>` entries) may answer for the class: it grows whenever
    // an entry leaves them (`clearFlags`, `forgetName`, `clearCtorEntries`),
    // so the engine's per-site caches of those answers (`vm::py_rt`) check
    // one number. A class record never loses a key (the engine reads `ver`
    // at the literal's slot).
    function makeType(name, bases, dict, module) {
        // `code` makes a class callable through the same member-call path as
        // functions (`prepare` returns self = the class, code = constructCode).
        const t = { cls: null, name: name, qualname: name, module: module || "builtins",
            bases: bases, mro: null, dict: dict || new Map(), id: nextId++, isType: true, code: constructCode, fast: typeFast,
            ga: Object.create(null), sa: Object.create(null), gm: Object.create(null), gb: Object.create(null),
            gp: Object.create(null), sp: Object.create(null), gx: Object.create(null),
            userClass: false, flagged: false, gs: Object.create(null), gv: Object.create(null),
            gc: Object.create(null), gt: Object.create(null), ver: 0, truthVer: -1, truthKind: 0, truthFn: undefined,
            _idHash: false, _iterM: undefined };
        t.mro = computeMro(t);
        return t;
    }
    // C3 linearisation, as CPython. Every class in it but `t` records `t` as
    // a subclass, so a change to one of them reaches `t`'s lookup cache (see
    // `typeChanged`).
    function computeMro(t) {
        const seqs = t.bases.map((b) => b.mro.slice());
        seqs.push(t.bases.slice());
        const result = [t];
        for (;;) {
            const live = seqs.filter((s) => s.length > 0);
            if (live.length === 0) { noteSubclass(t, result); return result; }
            let head = null;
            for (const s of live) {
                const cand = s[0];
                if (!live.some((o) => o.indexOf(cand) > 0)) { head = cand; break; }
            }
            if (head === null) fail(TypeError, "Cannot create a consistent method resolution order (MRO)");
            result.push(head);
            for (const s of live) if (s[0] === head) s.shift();
        }
    }
    // Each class keeps weak references to all its subclasses (direct or
    // not), so it never keeps a dynamically created class alive. Dead
    // entries are dropped when the list has doubled since the last sweep.
    const weakRef = typeof WeakRef === "function" ? (v) => new WeakRef(v) : (v) => ({ deref: () => v });
    function noteSubclass(t, mro) {
        for (let i = 1; i < mro.length; i++) {
            const c = mro[i];
            let subs = c.subclasses;
            if (subs === undefined) { subs = c.subclasses = []; c.subSweep = 16; }
            if (subs.length >= c.subSweep) { liveSubclasses(c, null); c.subSweep = 2 * subs.length + 16; }
            subs.push(weakRef(t));
        }
    }
    // Calls `visit` on every live subclass of `c` and compacts the list.
    rt.liveSubclasses = liveSubclasses;
    function liveSubclasses(c, visit) {
        const subs = c.subclasses;
        if (subs === undefined) return;
        let live = 0;
        for (let i = 0; i < subs.length; i++) {
            const s = subs[i].deref();
            if (s === undefined) continue;
            subs[live++] = subs[i];
            if (visit !== null) visit(s);
        }
        subs.length = live;
    }
    const TypeType = makeType("type", [], new Map());
    TypeType.cls = TypeType;
    const ObjectType = makeType("object", [], new Map());
    ObjectType.cls = TypeType;
    TypeType.bases = [ObjectType]; TypeType.mro = [TypeType, ObjectType]; noteSubclass(TypeType, TypeType.mro);
    function newType(name, bases, dict, module) {
        const t = makeType(name, bases.length ? bases : [ObjectType], dict, module);
        t.cls = TypeType;
        return t;
    }
    rt.TypeType = TypeType; rt.ObjectType = ObjectType; rt.newType = newType; rt.computeMro = computeMro;
    const T = {};                        // builtin type objects by name
    rt.T = T;
    for (const name of ["NoneType", "bool", "int", "float", "complex", "str", "list", "tuple", "dict", "set",
        "frozenset", "range", "function", "builtin_function_or_method", "method", "module",
        "generator", "coroutine", "coroutine_wrapper", "async_generator", "async_generator_asend",
        "NotImplementedType", "ellipsis", "slice", "property", "staticmethod",
        "classmethod", "super", "cell", "bytes", "memoryview", "list_iterator", "dict_keys", "dict_values",
        "dict_items", "enumerate", "zip", "map", "filter", "reversed", "iterator", "code", "traceback", "frame"]) {
        T[name] = newType(name, [], new Map());
    }
    T.bool.bases = [T.int]; T.bool.mro = [T.bool, T.int, ObjectType]; noteSubclass(T.bool, [T.bool, T.int]);
    ELLIPSIS.cls = T.ellipsis; NOTIMPL.cls = T.NotImplementedType;
    function typeOf(v) {
        const t = typeof v;
        if (t === "object") return v === null ? T.NoneType : (v.cls || ObjectType);
        if (t === "bigint") return T.int;
        if (t === "string") return T.str;
        if (t === "number") return T.float;
        if (t === "boolean") return T.bool;
        if (t === "function") return T.builtin_function_or_method;
        return T.NoneType;
    }
    rt.typeOf = typeOf;
    function isInstance(v, t) {
        const c = typeOf(v);
        if (c === t) return true;
        const mro = c.mro;
        for (let i = 0, n = mro.length; i < n; i++) if (mro[i] === t) return true;
        return false;
    }
    function isSubclass(a, b) {
        if (a === b) return true;
        const mro = a.mro;
        for (let i = 0, n = mro.length; i < n; i++) if (mro[i] === b) return true;
        return false;
    }
    rt.isInstance = isInstance; rt.isSubclass = isSubclass;
    // bytes, bytearray and their subclasses keep their bytes in `items`.
    function isBytes(v) { return isInstance(v, T.bytes) || isInstance(v, T.bytearray); }
    rt.isBytes = isBytes;
    function isType(v) { return v !== null && typeof v === "object" && v.isType === true; }
    rt.isType = isType;
    function ident(v) {
        if (v !== null && typeof v === "object") { if (!v.id) v.id = nextId++; return v.id; }
        return 0;
    }
    rt.ident = ident;

    // ---- exceptions ---------------------------------------------------------------------------
    // Exception instances are ordinary objects carrying `args`; one leaving
    // the program becomes a host Error in entry.js (`hostError`).
    const E = {};
    rt.E = E;
    function defExc(name, base) { E[name] = newType(name, [base || E.Exception], new Map()); return E[name]; }
    E.BaseException = newType("BaseException", [ObjectType], new Map());
    defExc("Exception", E.BaseException);
    defExc("SystemExit", E.BaseException); defExc("KeyboardInterrupt", E.BaseException); defExc("GeneratorExit", E.BaseException);
    for (const n of ["ArithmeticError", "AssertionError", "AttributeError", "EOFError", "ImportError", "LookupError",
        "MemoryError", "NameError", "OSError", "RuntimeError", "StopIteration", "SyntaxError", "TypeError",
        "ValueError", "Warning", "BufferError", "ReferenceError"]) defExc(n);
    defExc("ModuleNotFoundError", E.ImportError); E.ImportError.dict.set("name", null); E.ImportError.dict.set("path", null);
    defExc("IndexError", E.LookupError); defExc("KeyError", E.LookupError);
    defExc("UnboundLocalError", E.NameError); defExc("NotImplementedError", E.RuntimeError); defExc("RecursionError", E.RuntimeError);
    defExc("OverflowError", E.ArithmeticError); defExc("ZeroDivisionError", E.ArithmeticError); defExc("FloatingPointError", E.ArithmeticError);
    defExc("FileNotFoundError", E.OSError); defExc("PermissionError", E.OSError); defExc("TimeoutError", E.OSError);
    defExc("FileExistsError", E.OSError); defExc("IsADirectoryError", E.OSError); defExc("NotADirectoryError", E.OSError);
    defExc("UnicodeError", E.ValueError); defExc("UnicodeDecodeError", E.UnicodeError); defExc("UnicodeEncodeError", E.UnicodeError); defExc("UnicodeTranslateError", E.UnicodeError);
    defExc("IndentationError", E.SyntaxError);
    for (const w of ["DeprecationWarning", "PendingDeprecationWarning", "RuntimeWarning", "SyntaxWarning", "UserWarning", "FutureWarning", "ImportWarning", "UnicodeWarning", "BytesWarning", "EncodingWarning", "ResourceWarning"]) defExc(w, E.Warning);
    defExc("StopAsyncIteration"); defExc("JSONDecodeError", E.ValueError);
    defExc("BaseExceptionGroup", E.BaseException); defExc("ExceptionGroup", E.BaseExceptionGroup);
    E.ExceptionGroup.bases = [E.BaseExceptionGroup, E.Exception]; E.ExceptionGroup.mro = computeMro(E.ExceptionGroup);
    function locationText(enc) {
        if (!enc || enc < 0) return "";
        const file = files[Math.floor(enc / 1000000)] || "?";
        return " (" + file + ":" + (enc % 1000000) + ")";
    }
    // Runtime-raised exceptions take the exception being handled as their
    // __context__ (a `raise` statement sets it again at raise time). The
    // location is kept as the encoded line; its text, like the message, is
    // built only when the exception reaches the host (most are caught).
    // Python code keeps its current line in a register of its frame, not in
    // a global, so a new (or explicitly raised) exception's line is pending
    // (-1) until the frame it was raised in handles it (`R.caught`,
    // `R.withexit`) or lets it out (`R.addframe`): that frame's line register
    // still holds the raising statement's line then.
    // The engine builds the same record natively when it can
    // (`__zipp_py_exc`, set below once `R.EXCTMPL` exists); `undefined`
    // from it leaves the literal here to build it.
    let EXC_NATIVE = null;
    function makeExc(cls, args) {
        if (EXC_NATIVE !== null) { const e = EXC_NATIVE(cls, args, R); if (e !== undefined) return e; }
        // `frames` (the traceback `R.addframe` records) is in the literal,
        // `undefined` until the exception first leaves a frame: setting it
        // then keeps the record's layout.
        return { cls: cls, dict: new Map(), args: sequence(T.tuple, args), cause: null,
            context: excStack.length ? excStack[excStack.length - 1] : null, tbline: -1, suppress: false,
            tbfn: null, tbcl: 0, frames: undefined };
    }
    rt.makeExc = makeExc;
    // The innermost recorded frame holds the line its own frame was running;
    // the global line is only re-stamped when a line changes, so after a call
    // returns it can still name the callee's last line (another module).
    // Lazily expand raw `[encLine, fn, ...]` frame pairs written natively by
    // `Vm::py_addframe` into `{file, line, name, fn}` objects only when a
    // traceback or location is actually inspected (or JS `R.addframe` runs).
    function normFrames(exc) {
        if (exc === null || exc === undefined || typeof exc !== "object") return undefined;
        const fr = exc.frames;
        if (fr === undefined || fr.length === 0 || typeof fr[0] !== "number") return fr;
        const out = [];
        for (let i = 0; i + 1 < fr.length; i += 2) {
            const enc = fr[i], f = fr[i + 1];
            out.push({ file: files[Math.floor(enc / 1000000)] || "?", line: enc % 1000000,
                name: f !== null && typeof f === "object" && typeof f.name === "string" ? f.name : "<module>", fn: f });
        }
        exc.frames = out;
        return out;
    }
    rt.normFrames = normFrames;
    rt.excLocation = function (e) {
        const list = normFrames(e);
        const fr = list !== undefined && list.length ? list[0] : null;
        if (fr !== null && fr.file !== "?" && fr.line > 0) return " (" + fr.file + ":" + fr.line + ")";
        return locationText(e.tbline);
    };
    // Loop forms of map/filter/findIndex/every for callbacks that may run
    // guest code: a native array builtin would run each callback in a nested
    // interpreter loop, and the hardened wasm profile caps that nesting.
    function amap(arr, fn) { const out = []; for (let i = 0; i < arr.length; i++) out.push(fn(arr[i], i)); return out; }
    function afilter(arr, fn) { const out = []; for (let i = 0; i < arr.length; i++) if (fn(arr[i], i)) out.push(arr[i]); return out; }
    function aindex(arr, fn) { for (let i = 0; i < arr.length; i++) if (fn(arr[i], i)) return i; return -1; }
    function aevery(arr, fn) { for (let i = 0; i < arr.length; i++) if (!fn(arr[i], i)) return false; return true; }
    function acount(arr, fn) { let n = 0; for (let i = 0; i < arr.length; i++) if (fn(arr[i], i)) n++; return n; }
    rt.amap = amap; rt.afilter = afilter; rt.aindex = aindex; rt.aevery = aevery; rt.acount = acount;
    function fail(cls, message) { throw makeExc(cls, message === undefined ? [] : [message]); }
    rt.fail = fail;
    const TypeError = E.TypeError, ValueError = E.ValueError;
    // Errors thrown by the VM itself (a JS TypeError from a helper bug, the
    // call-stack RangeError) become Python exceptions on the way to a handler.
    function normexc(e) {
        if (e !== null && typeof e === "object" && e.cls && isSubclass(e.cls, E.BaseException)) return e;
        if (e instanceof RangeError && /call stack/i.test(String(e.message))) {
            return makeExc(E.RecursionError, ["maximum recursion depth exceeded"]);
        }
        // More text or more items than the engine holds.
        if (e instanceof RangeError && /^Invalid (string|array) length$|allocation failed$/.test(String(e.message))) {
            return makeExc(E.MemoryError, [String(e.message)]);
        }
        if (e instanceof Error) {
            const kind = e.name === "RangeError" ? E.OverflowError : e.name === "TypeError" ? E.TypeError : E.RuntimeError;
            return makeExc(kind, [String(e.message)]);
        }
        return makeExc(E.RuntimeError, [String(e)]);
    }
    R.normexc = normexc; rt.normexc = normexc;
    // An exception entering a handler of the frame it was raised in (see
    // `makeExc`): its pending line is that frame's current line.
    R.caught = function (e, line) {
        // `normexc`'s own first test, inline: a Python exception is itself.
        const exc = e !== null && typeof e === "object" && e.tbline !== undefined && e.cls !== undefined && e.cls.mro !== undefined && e.cls.mro.indexOf(E.BaseException) >= 0 ? e : normexc(e);
        if (exc.tbline === -1) exc.tbline = line;
        return exc;
    };
    // Frame guards (one per function and module body) call this while an
    // exception propagates: it records the frame, innermost first; a runaway
    // recursion keeps the innermost frames and the outermost ones (the rest
    // are counted).
    // The frame that last caught the exception (`tbfn`, at line `tbcl`, set
    // by the engine when the exception meets a handler of a Python frame,
    // `vm::py_rt`) is where CPython's traceback of a caught exception
    // begins. Leaving that frame again (a bare `raise`, the end of a
    // `finally` or `with`) records it at the line it was caught at, as
    // CPython keeps it; raising the exception anew (`raise e`) records it
    // first, and then the raising frame (`commitCatch`).
    const KEEP_INNER = 1000, KEEP_OUTER = 12;
    // What the engine needs to record a frame as `R.addframe` does, when it
    // does that natively while it unwinds (`vm::py_rt`): the file names, a
    // frame entry's literal (its keys in this order) and the limit.
    R.FILES = files;
    R.FRAMETMPL = { file: null, line: null, name: null, fn: null };
    R.TBKEEP = KEEP_INNER;
    const frameName = (f) => f !== null && typeof f === "object" && typeof f.name === "string" ? f.name : "<module>";
    function pushFrame(exc, frame) {
        let frames = normFrames(exc);
        if (frames === undefined) frames = exc.frames = [];
        if (frames.length < KEEP_INNER) frames.push(frame);
        else {
            let outer = exc.outerFrames;
            if (outer === undefined) outer = exc.outerFrames = [];
            outer.push(frame);
            if (outer.length > KEEP_OUTER) { outer.shift(); exc.dropped = (exc.dropped || 0) + 1; }
        }
    }
    function caughtFrame(exc) {
        const enc = exc.tbcl;
        return { file: files[Math.floor(enc / 1000000)] || "?", line: enc % 1000000, name: frameName(exc.tbfn), fn: exc.tbfn };
    }
    // A caught frame's entry keeps the line it was caught at; its frame's
    // `f_lineno` is the line the frame was left at (`fline`), known when it
    // is left (`open` until then: the frame raised the exception anew).
    function commitCatch(exc, fline) {
        if (exc.tbfn === null || exc.tbfn === undefined) return;
        const frame = caughtFrame(exc);
        if (fline !== undefined) frame.fline = fline; else frame.open = exc.tbfn;
        pushFrame(exc, frame);
        exc.tbfn = null;
    }
    // Every frame an exception leaves calls this: the common case (no catch
    // pending, room left) is inline, without further calls. (The engine
    // does that case itself while unwinding, without entering the frame's
    // guard; it must record exactly what this does.)
    R.addframe = function (e, f, line) {
        const exc = normexc(e);
        const enc = typeof line === "number" ? line : 0;
        if (exc.tbline === -1) exc.tbline = enc;
        let frames = normFrames(exc);
        if (frames === undefined) frames = exc.frames = [];
        else if (frames.length !== 0 && frames[frames.length - 1].open === f) {
            const last = frames[frames.length - 1];
            last.fline = enc % 1000000; last.open = undefined;
        }
        if (exc.tbfn !== null && exc.tbfn !== undefined && exc.tbfn === f) { commitCatch(exc, enc % 1000000); return exc; }
        const frame = { file: files[Math.floor(enc / 1000000)] || "?", line: enc % 1000000,
            name: f !== null && typeof f === "object" && typeof f.name === "string" ? f.name : "<module>", fn: f };
        if (frames.length < KEEP_INNER) frames.push(frame); else pushFrame(exc, frame);
        return exc;
    };
    // The traceback's entries, outermost first: the frame that caught the
    // exception, then the frames it left (a runaway recursion's middle is
    // gone, see `pushFrame`).
    function tbEntries(exc) {
        const out = [];
        if (exc === null || typeof exc !== "object") return out;
        if (exc.tbfn !== null && exc.tbfn !== undefined) out.push(caughtFrame(exc));
        const outer = exc.outerFrames || [];
        for (let i = outer.length - 1; i >= 0; i--) out.push(outer[i]);
        const frames = normFrames(exc) || [];
        for (let i = frames.length - 1; i >= 0; i--) out.push(frames[i]);
        return out;
    }
    rt.tbEntries = tbEntries;
    // `e.__traceback__` (and `sys.exc_info()[2]`): traceback records
    // (`tb_frame`, `tb_lineno`, `tb_next`) over frame records (`f_code`,
    // `f_lineno`, `f_globals`, `f_back`), built from those entries and kept
    // while the entries stay the same.
    rt.tracebackOf = function (exc) {
        if (exc === null || typeof exc !== "object") return null;
        const entries = tbEntries(exc);
        if (entries.length === 0) return null;
        const key = entries.length + ":" + (exc.tbfn === null || exc.tbfn === undefined ? "-" : exc.tbcl);
        if (exc.tbkey === key) return exc.tbobj;
        const frames = [];
        for (let i = 0; i < entries.length; i++) {
            const en = entries[i], fn = en.fn;
            const own = fn !== null && typeof fn === "object";
            const qual = own && typeof fn.qualname === "string" ? fn.qualname : en.name;
            const code = { cls: T.code, name: en.name, argcount: 0, varnames: [], dict: new Map([
                ["co_name", en.name], ["co_qualname", qual], ["co_filename", en.file]]) };
            const g = own && fn.globals instanceof Map ? rt.namespaceView(fn.globals) : rt.dict();
            const locals = own && frameName(fn) === "<module>" ? g : rt.dict();
            frames.push({ cls: T.frame, dict: new Map([["f_code", code], ["f_lineno", BigInt(en.fline !== undefined ? en.fline : en.line)], ["f_globals", g],
                ["f_locals", locals], ["f_builtins", rt.namespaceView(rt.builtins)], ["f_back", i === 0 ? null : frames[i - 1]], ["f_lasti", -1n]]) });
        }
        let next = null;
        for (let i = entries.length - 1; i >= 0; i--) {
            next = { cls: T.traceback, dict: new Map([["tb_frame", frames[i]], ["tb_lineno", BigInt(entries[i].line)], ["tb_next", next], ["tb_lasti", -1n]]) };
        }
        exc.tbkey = key; exc.tbobj = next;
        return next;
    };
    // The lines of `file`, the program's copy of it (what CPython's
    // `linecache` reads), each ending in a newline; `null` when there is no
    // such file.
    const sourceCache = new Map();
    rt.sourceLines = function (file) {
        const name = String(file);
        const bytes = rt.vfs.get(name);
        if (bytes === undefined) return null;
        const hit = sourceCache.get(name);
        if (hit !== undefined && hit.bytes === bytes) return hit.lines;
        const parts = rt.decodeBytes({ items: bytes }, "utf-8", "replace").split(/\r\n|\r|\n/);
        if (parts.length && parts[parts.length - 1] === "") parts.pop();
        const lines = parts.map((l) => l + "\n");
        sourceCache.set(name, { bytes: bytes, lines: lines });
        return lines;
    };
    rt.sourceLine = function (file, lineno) {
        const lines = rt.sourceLines(file);
        return lines !== null && lineno >= 1 && lineno <= lines.length ? lines[lineno - 1] : "";
    };
    // The exception as CPython prints it when it leaves the program (and as
    // lib/traceback.py's `format_exception` formats it): each exception of
    // its `__cause__` / `__context__` chain, earliest first, with its
    // traceback, then its type and message.
    const RECURSIVE_CUTOFF = 3;
    // CPython's name suggestions (Python/suggestions.c): the candidate
    // closest to `name` by a Levenshtein distance where a case flip costs
    // half a change, if no more than a third of the characters change.
    const MOVE_COST = 2, CASE_COST = 1, MAX_CANDIDATE_ITEMS = 750, MAX_STRING_SIZE = 40;
    function substitutionCost(a, b) {
        if ((a & 31) !== (b & 31)) return MOVE_COST;
        if (a === b) return 0;
        if (a >= 65 && a <= 90) a += 32;
        if (b >= 65 && b <= 90) b += 32;
        return a === b ? CASE_COST : MOVE_COST;
    }
    function levenshtein(a, b, maxCost) {
        if (a === b) return 0;
        let s = 0, ae = a.length, be = b.length;
        while (s < ae && s < be && a.charCodeAt(s) === b.charCodeAt(s)) s++;
        while (ae > s && be > s && a.charCodeAt(ae - 1) === b.charCodeAt(be - 1)) { ae--; be--; }
        a = a.slice(s, ae); b = b.slice(s, be);
        if (a.length === 0 || b.length === 0) return (a.length + b.length) * MOVE_COST;
        if (a.length > MAX_STRING_SIZE || b.length > MAX_STRING_SIZE) return maxCost + 1;
        if (b.length < a.length) { const t = a; a = b; b = t; }
        if ((b.length - a.length) * MOVE_COST > maxCost) return maxCost + 1;
        const row = [];
        for (let i = 0; i < a.length; i++) row.push((i + 1) * MOVE_COST);
        let result = 0;
        for (let bi = 0; bi < b.length; bi++) {
            const code = b.charCodeAt(bi);
            let distance = result = bi * MOVE_COST, minimum = Infinity;
            for (let i = 0; i < a.length; i++) {
                const substitute = distance + substitutionCost(code, a.charCodeAt(i));
                distance = row[i];
                const insertDelete = Math.min(result, distance) + MOVE_COST;
                result = Math.min(insertDelete, substitute);
                row[i] = result;
                if (result < minimum) minimum = result;
            }
            if (minimum > maxCost) return maxCost + 1;
        }
        return result;
    }
    function generateSuggestion(candidates, name) {
        if (candidates.length >= MAX_CANDIDATE_ITEMS) return null;
        let best = null, bestDistance = Infinity;
        for (const item of candidates) {
            if (typeof item !== "string" || item === name) continue;
            const maxDistance = Math.min(Math.floor((name.length + item.length + 3) * MOVE_COST / 6), bestDistance - 1);
            const d = levenshtein(name, item, maxDistance);
            if (d > maxDistance) continue;
            if (best === null || d < bestDistance) { best = item; bestDistance = d; }
        }
        return best;
    }
    const STDLIB_NAMES = new Set("__future__ _abc _aix_support _android_support _apple_support _ast _asyncio _bisect _blake2 _bz2 _codecs _codecs_cn _codecs_hk _codecs_iso2022 _codecs_jp _codecs_kr _codecs_tw _collections _collections_abc _colorize _compat_pickle _compression _contextvars _csv _ctypes _curses _curses_panel _datetime _dbm _decimal _elementtree _frozen_importlib _frozen_importlib_external _functools _gdbm _hashlib _heapq _imp _interpchannels _interpqueues _interpreters _io _ios_support _json _locale _lsprof _lzma _markupbase _md5 _multibytecodec _multiprocessing _opcode _opcode_metadata _operator _osx_support _overlapped _pickle _posixshmem _posixsubprocess _py_abc _pydatetime _pydecimal _pyio _pylong _pyrepl _queue _random _scproxy _sha1 _sha2 _sha3 _signal _sitebuiltins _socket _sqlite3 _sre _ssl _stat _statistics _string _strptime _struct _suggestions _symtable _sysconfig _thread _threading_local _tkinter _tokenize _tracemalloc _typing _uuid _warnings _weakref _weakrefset _winapi _wmi _zoneinfo abc antigravity argparse array ast asyncio atexit base64 bdb binascii bisect builtins bz2 cProfile calendar cmath cmd code codecs codeop collections colorsys compileall concurrent configparser contextlib contextvars copy copyreg csv ctypes curses dataclasses datetime dbm decimal difflib dis doctest email encodings ensurepip enum errno faulthandler fcntl filecmp fileinput fnmatch fractions ftplib functools gc genericpath getopt getpass gettext glob graphlib grp gzip hashlib heapq hmac html http idlelib imaplib importlib inspect io ipaddress itertools json keyword linecache locale logging lzma mailbox marshal math mimetypes mmap modulefinder msvcrt multiprocessing netrc nt ntpath nturl2path numbers opcode operator optparse os pathlib pdb pickle pickletools pkgutil platform plistlib poplib posix posixpath pprint profile pstats pty pwd py_compile pyclbr pydoc pydoc_data pyexpat queue quopri random re readline reprlib resource rlcompleter runpy sched secrets select selectors shelve shlex shutil signal site smtplib socket socketserver sqlite3 sre_compile sre_constants sre_parse ssl stat statistics string stringprep struct subprocess symtable sys sysconfig syslog tabnanny tarfile tempfile termios textwrap this threading time timeit tkinter token tokenize tomllib trace traceback tracemalloc tty turtle turtledemo types typing unicodedata unittest urllib uuid venv warnings wave weakref webbrowser winreg winsound wsgiref xml xmlrpc zipapp zipfile zipimport zlib zoneinfo".split(" "));
    rt.stdlibModuleNames = function () { return Array.from(STDLIB_NAMES); };
    // What CPython's traceback adds to the message of a NameError,
    // AttributeError or ImportError naming what was missing ("Did you
    // mean"), as lib/traceback.py's `_compute_suggestion_error` computes it.
    function suggestionText(exc, entries) {
        const own = (k) => exc.dict !== null && exc.dict !== undefined && typeof exc.dict.get === "function" ? exc.dict.get(k) : undefined;
        const sortedStrs = (xs) => xs.filter((x) => typeof x === "string").sort(rt.compareStrings);
        const dirOf = (o) => { const d = rt.call(rt.builtins.get("dir"), [o], null); return d !== null && typeof d === "object" && Array.isArray(d.items) ? d.items : []; };
        try {
            if (isInstance(exc, E.ImportError)) {
                const from = own("name_from"), modName = own("name");
                if (typeof from !== "string" || typeof modName !== "string") return "";
                let d = sortedStrs(dirOf(R.import(modName, null)));
                if (from.charAt(0) !== "_") d = d.filter((x) => x.charAt(0) !== "_");
                const s = generateSuggestion(d, from);
                return s === null ? "" : ". Did you mean: '" + s + "'?";
            }
            const wrong = own("name");
            if (typeof wrong !== "string") return "";
            if (isInstance(exc, E.AttributeError)) {
                const obj = own("obj");
                if (obj === undefined) return "";
                let d = sortedStrs(dirOf(obj));
                if (wrong.charAt(0) !== "_") d = d.filter((x) => x.charAt(0) !== "_");
                const s = generateSuggestion(d, wrong);
                return s === null ? "" : ". Did you mean: '" + s + "'?";
            }
            if (isInstance(exc, E.NameError)) {
                if (entries.length === 0) return "";
                const fn = entries[entries.length - 1].fn;
                const d = [];
                // CPython's candidates: the frame's locals (at module level
                // its globals again), its globals, the builtins.
                if (fn !== null && typeof fn === "object" && fn.globals instanceof Map) {
                    if (frameName(fn) === "<module>") for (const k of fn.globals.keys()) d.push(k);
                    for (const k of fn.globals.keys()) d.push(k);
                }
                for (const k of rt.builtins.keys()) d.push(k);
                const s = generateSuggestion(d.filter((x) => typeof x === "string"), wrong);
                let out = s === null ? "" : ". Did you mean: '" + s + "'?";
                if (STDLIB_NAMES.has(wrong)) out += s === null ? ". Did you forget to import '" + wrong + "'?" : " Or did you forget to import '" + wrong + "'?";
                return out;
            }
        } catch (e) { return ""; }
        return "";
    }
    function safeStr(v, what) { try { return rt.str(v); } catch (e) { return "<" + what + " str() failed>"; } }
    function excTypeName(t) {
        let q, m;
        try { q = rt.getattr(t, "__qualname__"); } catch (e) { q = t.name; }
        try { m = rt.getattr(t, "__module__"); } catch (e) { m = null; }
        if (typeof q !== "string") q = String(t.name);
        if (m !== "__main__" && m !== "builtins") q = (typeof m === "string" ? m : "<unknown>") + "." + q;
        return q;
    }
    function formatStack(entries) {
        const out = [];
        let last = null, count = 0;
        const repeated = (n) => "  [Previous line repeated " + n + " more time" + (n > 1 ? "s" : "") + "]\n";
        for (let i = 0; i < entries.length; i++) {
            const en = entries[i];
            if (last === null || last.file !== en.file || last.line !== en.line || last.name !== en.name) {
                if (count > RECURSIVE_CUTOFF) out.push(repeated(count - RECURSIVE_CUTOFF));
                last = en; count = 0;
            }
            count++;
            if (count > RECURSIVE_CUTOFF) continue;
            let row = "  File \"" + en.file + "\", line " + en.line + ", in " + en.name + "\n";
            const src = rt.sourceLine(en.file, en.line).trim();
            if (src) row += "    " + src + "\n";
            out.push(row);
        }
        if (count > RECURSIVE_CUTOFF) out.push(repeated(count - RECURSIVE_CUTOFF));
        return out;
    }
    function formatExcOnly(exc, entries) {
        const s = safeStr(exc, "exception") + suggestionText(exc, entries), t = excTypeName(typeOf(exc));
        let out = s ? t + ": " + s + "\n" : t + "\n";
        const notes = exc.dict !== null && exc.dict !== undefined && typeof exc.dict.get === "function" ? exc.dict.get("__notes__") : undefined;
        if (notes !== undefined && notes !== null) {
            if (typeof notes === "object" && (notes.cls === T.list || notes.cls === T.tuple)) {
                for (const n of notes.items) out += safeStr(n, "note").split("\n").map((l) => l + "\n").join("");
            } else out += safeStr(notes, "__notes__") + "\n";
        }
        return out;
    }
    rt.formatException = function (exc) {
        const chain = [], seen = new Set();
        let e = exc, msg = null;
        while (e !== null && e !== undefined && typeof e === "object" && !seen.has(e)) {
            seen.add(e);
            chain.push([msg, e]);
            if (e.cause !== null && e.cause !== undefined) { msg = "\nThe above exception was the direct cause of the following exception:\n\n"; e = e.cause; }
            else if (e.context !== null && e.context !== undefined && !e.suppress) { msg = "\nDuring handling of the above exception, another exception occurred:\n\n"; e = e.context; }
            else e = null;
        }
        let out = "";
        for (let i = chain.length - 1; i >= 0; i--) {
            const m = chain[i][0], x = chain[i][1];
            const entries = tbEntries(x);
            if (entries.length) out += "Traceback (most recent call last):\n" + formatStack(entries).join("");
            out += formatExcOnly(x, entries);
            if (m !== null) out += m;
        }
        return out;
    };
    rt.tracebackText = function (exc) {
        const entries = tbEntries(exc);
        if (entries.length === 0) return "";
        return "Traceback (most recent call last):\n" + formatStack(entries).join("");
    };
    const excStack = [];
    R.pushexc = function (e) { excStack.push(e); return null; };
    // The emitter pushes and pops this array itself (never replaced).
    R.EXCSTACK = excStack;
    // The record `makeExc` copies natively (`PyMakeExc`, `__zipp_py_exc`):
    // one its own literal made, so the copies share its layout.
    R.EXCTMPL = makeExc(E.BaseException, []);
    // What the emitter raises for a missing key of an exact dict.
    R.KEYERROR = E.KeyError;
    try { if (typeof __zipp_py_exc === "function") EXC_NATIVE = __zipp_py_exc; } catch (e) { EXC_NATIVE = null; }
    // What the emitter's native `raise` / handler entry (`PyRaise`,
    // `PyCaught`) test exceptions against.
    R.EBASE = E.BaseException;
    R.popexc = function () { excStack.pop(); return null; };
    rt.currentExc = function () { return excStack.length ? excStack[excStack.length - 1] : null; };
    R.excmatch = function (e, spec) {
        if (isType(spec)) {
            if (!isSubclass(spec, E.BaseException)) fail(TypeError, "catching classes that do not inherit from BaseException is not allowed");
            return isInstance(e, spec);
        }
        if (spec !== null && typeof spec === "object" && spec.cls === T.tuple) {
            for (const t of spec.items) if (R.excmatch(e, t)) return true;
            return false;
        }
        fail(TypeError, "catching classes that do not inherit from BaseException is not allowed");
    };
    R.raise = function (exc, cause) {
        if (exc === null) {
            const cur = rt.currentExc();
            if (cur === null) fail(E.RuntimeError, "No active exception to reraise");
            throw cur;
        }
        let e = exc;
        if (isType(exc)) {
            if (!isSubclass(exc, E.BaseException)) fail(TypeError, "exceptions must derive from BaseException");
            e = rt.call(exc, [], null);
        } else if (!(exc !== null && typeof exc === "object" && exc.cls && isSubclass(exc.cls, E.BaseException))) {
            fail(TypeError, "exceptions must derive from BaseException");
        }
        if (cause !== undefined) {
            e.cause = cause === null ? null : isType(cause) ? rt.call(cause, [], null) : cause;
            e.suppress = true;
        }
        const cur = rt.currentExc();
        if (cur !== null && cur !== e) e.context = cur;
        e.tbline = -1;
        commitCatch(e);
        throw e;
    };
    R.assertfail = function (msg) { throw makeExc(E.AssertionError, msg === null ? [] : [msg]); };
    R.unboundfree = function (name) {
        const e = makeExc(E.NameError, ["cannot access free variable '" + name + "' where it is not associated with a value in enclosing scope"]);
        e.dict.set("name", name);
        throw e;
    };
    R.unboundlocal = function (name) {
        fail(E.UnboundLocalError, "cannot access local variable '" + name + "' where it is not associated with a value");
    };

    // ---- sequences and the primitive helpers the other files share -------------------------------
    function sequence(type, items) {
        if (items.length > MAX_ITEMS) fail(E.MemoryError, "sequence limit exceeded");
        return { cls: type, items: items };
    }
    rt.sequence = sequence;
    function list(items) { return sequence(T.list, items); }
    function tuple(items) { return sequence(T.tuple, items); }
    rt.list = list; rt.tuple = tuple;
    // The emitter's literal builders; a comprehension starts from an empty one.
    R.list = function (items) { return sequence(T.list, items === undefined ? [] : items); };
    R.tuple = function (items) { return sequence(T.tuple, items === undefined ? [] : items); };
    function isSeq(v, t) { return v !== null && typeof v === "object" && v.cls === t; }
    rt.isList = (v) => isSeq(v, T.list); rt.isTuple = (v) => isSeq(v, T.tuple);
    function checkedText(s) { if (s.length > MAX_TEXT) fail(E.MemoryError, "string limit exceeded"); return s; }
    rt.checkedText = checkedText;

    // ---- attribute protocol -------------------------------------------------------------------
    // MRO lookups are cached per type (`lcache`, which also holds the
    // construction plan). Setting or deleting a class attribute drops that
    // one name from the class's cache and its subclasses' (`typeChanged`),
    // so a class-attribute counter leaves every other lookup cached. The
    // global epoch drops every cache, for the runtime's own bulk edits of a
    // class dict (`rt.bumpEpoch`).
    let typeEpoch = 1;
    const MISSING_ATTR = { missing: true };
    const CTOR_PLAN = { ctorPlan: true };  // the `lcache` key of `ctorPlan`
    // The `lcache` key of the instance-attribute store plan: true when a
    // plain `obj.dict.set` is exactly what `setattr` ends up doing for this
    // class (no `__setattr__` override, an instance dict), false otherwise.
    const SET_PLAN = { setPlan: true };
    // The `lcache` key of the instance-attribute get plan: true when `t` uses
    // object's own `__getattribute__` (no custom override).
    const GET_PLAN = { getPlan: true };
    // Inline-cache tables the emitter's fast paths read with plain property
    // loads (`obj.cls.ga.x`), set by the slow helpers once they know a name's
    // answer for a class and cleared wherever `lcache` entries are:
    //   ga[name] === true  instances of this user class may answer `name`
    //                      from their own dict (no data descriptor on the
    //                      type), so a dict hit is `getattr`'s result;
    //   sa[name] === true  storing `name` on an instance is exactly
    //                      `obj.dict.set` (see the plain store in `setattr`);
    //   gm[name] = f       `obj.name(...)` finds the plain Python function f
    //                      on the type (the call still checks the instance
    //                      dict first).
    //   gp[name] = g       `name` is a property whose getter is the Python
    //                      function g, which takes the instance as its one
    //                      positional value (`g.c1`);
    //   sp[name] = s       likewise a property whose setter s takes
    //                      (instance, value) (`s.c2`);
    //   gx[name] === true  nothing on the type answers `name` (no class
    //                      attribute, no special attribute, no __getattr__):
    //                      an instance's dict alone does.
    // Only user classes (`makeClass`) get those: their instances always
    // carry a Map dict. The dict-less builtin containers and str (see
    // `R.mfind`) get one more:
    //   gb[name#n] = b     `obj.name(n values)` calls the builtin method b
    //                      with the receiver first; its arity admits n + 1.
    // A false/undefined entry means "ask the helper".
    const flagged = [];
    function noteFlagged(t) {
        if (t.flagged !== true) { t.flagged = true; flagged.push(weakRef(t)); }
    }
    function clearFlags(t) {
        t.ga = Object.create(null); t.sa = Object.create(null); t.gm = Object.create(null); t.gb = Object.create(null);
        t.gp = Object.create(null); t.sp = Object.create(null); t.gx = Object.create(null);
        t.gs = Object.create(null); t.gv = Object.create(null); t.gc = Object.create(null); t.gt = Object.create(null);
        if (t._subCache !== undefined) t._subCache = undefined;
        t._idHash = false; t._iterM = undefined;
        t.flagged = false; t.ver++;
        if (t.ctorEntries !== undefined) clearCtorEntries(t);
    }
    rt.noteFlagged = noteFlagged;
    rt.builtinsTouched = false;
    rt.bumpEpoch = function () {
        typeEpoch++;
        for (let i = 0; i < flagged.length; i++) { const t = flagged[i].deref(); if (t !== undefined) clearFlags(t); }
        flagged.length = 0;
    };
    function forgetName(t, name) {
        t.ver++;
        if (name === "__hash__" || name === "__eq__") t._idHash = false;
        else if (name === "__iter__" || name === "__getitem__") t._iterM = undefined;
        if (t.flagged === true) {
            if (name === "__setattr__" || name === "__getattribute__") clearFlags(t);
            else {
                t.ga[name] = undefined; t.sa[name] = undefined; t.gm[name] = undefined; t.gb = Object.create(null);
                t.gp[name] = undefined; t.sp[name] = undefined; t.gx[name] = undefined; t.gs[name] = undefined; t.gv[name] = undefined;
                t.gc[name] = undefined; t.gt[name] = undefined;
                if (name === "__getattr__") t.gx = Object.create(null);
                if ((name === "__class_getitem__" || name === "__getitem__") && t._subCache !== undefined) t._subCache = undefined;
            }
        }
        if ((name === "__init__" || name === "__new__") && t.ctorEntries !== undefined) clearCtorEntries(t);
        const cache = t.lcache;
        if (cache === undefined) return;
        cache.delete(name);
        if (name === "__init__" || name === "__new__") cache.delete(CTOR_PLAN);
        else if (name === "__setattr__") cache.delete(SET_PLAN);
        else if (name === "__getattribute__") cache.delete(GET_PLAN);
    }
    function typeChanged(t, name) {
        // A builtin type changed (the runtime's own types are never changed
        // otherwise): the comparisons' shortcut for exact tuples and lists
        // (`R.richcmp`) stops assuming their dunders are the base ones.
        if (t.userClass !== true) rt.builtinsTouched = true;
        // Changing a descriptor's protocol can affect unrelated classes
        // that store its instances as attributes, including dict shadowing.
        if (name === "__get__" || name === "__set__" ||
            (name === "__getattribute__" && t !== TypeType && isSubclass(t, TypeType))) {
            rt.bumpEpoch();
            return;
        }
        forgetName(t, name);
        liveSubclasses(t, (s) => forgetName(s, name));
    }
    function lookupType(t, name) {
        let cache = t.lcache;
        if (cache === undefined || t.lepoch !== typeEpoch) { cache = t.lcache = new Map(); t.lepoch = typeEpoch; }
        const hit = cache.get(name);
        if (hit !== undefined) return hit === MISSING_ATTR ? undefined : hit;
        let found;
        const mro = t.mro;
        for (let i = 0, n = mro.length; i < n; i++) { const v = mro[i].dict.get(name); if (v !== undefined) { found = v; break; } }
        cache.set(name, found === undefined ? MISSING_ATTR : found);
        return found;
    }
    rt.lookupType = lookupType;
    // `lookupType`'s answer through a valid cache without the call: the
    // attribute, `undefined` for a cached miss, or MISSING_ATTR when the
    // cache has no entry (or is stale) and `lookupType` must run. The hot
    // attribute paths below start with this, and one call per lookup is
    // what an interpreted frame costs here.
    function cachedType(t, name) {
        const cache = t.lcache;
        if (cache === undefined || t.lepoch !== typeEpoch) return MISSING_ATTR;
        const hit = cache.get(name);
        if (hit === undefined) return MISSING_ATTR;
        return hit === MISSING_ATTR ? undefined : hit;
    }
    // Whether `setattr` on an instance of `t` is exactly `obj.dict.set`
    // once the name is known to be no data descriptor: no `__setattr__`
    // other than object's, and instances carry a dict. Cached in `lcache`
    // (`forgetName` drops it with `__setattr__`).
    function setPlan(t) {
        let cache = t.lcache;
        if (cache === undefined || t.lepoch !== typeEpoch) { cache = t.lcache = new Map(); t.lepoch = typeEpoch; }
        let plain = cache.get(SET_PLAN);
        if (plain === undefined) {
            const sa = lookupType(t, "__setattr__");
            plain = (sa === undefined || sa === ObjectType.dict.get("__setattr__")) && t.noDict !== true;
            cache.set(SET_PLAN, plain);
        }
        return plain;
    }
    function getPlan(t) {
        let cache = t.lcache;
        if (cache === undefined || t.lepoch !== typeEpoch) { cache = t.lcache = new Map(); t.lepoch = typeEpoch; }
        let plain = cache.get(GET_PLAN);
        if (plain === undefined) {
            const ga = lookupType(t, "__getattribute__");
            plain = ga === undefined || ga === ObjectType.dict.get("__getattribute__");
            cache.set(GET_PLAN, plain);
        }
        return plain;
    }
    rt.getPlan = getPlan;
    function isFunction(v) { return v !== null && typeof v === "object" && (v.cls === T.function || v.cls === T.builtin_function_or_method); }
    rt.isFunction = isFunction;
    function bound(func, self) { return { cls: T.method, func: func, self: self }; }
    rt.bound = bound;
    // An instance of a subclass of int, float or str boxes the primitive:
    // `{cls, pyval, dict}`. The builtin methods of those types (flagged
    // `unboxSelf`) receive the primitive as self.
    function unbox(v) { return v !== null && typeof v === "object" && v.pyval !== undefined ? v.pyval : v; }
    rt.unbox = unbox;
    // Descriptor GET of a class attribute found for `obj` (an instance) or for
    // the class itself when `obj` is null.
    function descrGet(attr, obj, owner) {
        if (attr === null || typeof attr !== "object") return attr;
        const c = attr.cls;
        if (c === T.function) return obj === null ? attr : bound(attr, obj);
        if (c === T.builtin_function_or_method) return obj === null ? attr : bound(attr, attr.unboxSelf === true && typeof obj === "object" ? unbox(obj) : obj);
        if (c === T.classmethod) return bound(attr.func, owner);
        if (c === T.staticmethod) return attr.func;
        if (c === T.property) {
            if (obj === null) return attr;
            const fget = attr.fget;
            if (fget === null) fail(E.AttributeError, "property has no getter");
            // The positional entry the emitter's own calls use; `rt.call`
            // binds the same single argument for anything without one.
            if (fget !== undefined && typeof fget === "object") {
                const c1 = fget.c1;
                if (c1 !== undefined) return fget.c1(obj);
                if (fget.fast !== undefined) return fget.fast([obj]);
            }
            return rt.call(fget, [obj], null);
        }
        // A user-defined descriptor: __get__ on its type (a class-valued
        // attribute is not itself looked up on `type`).
        const get = attr.isType ? undefined : lookupType(c, "__get__");
        if (get !== undefined) return rt.call(get, [attr, obj === null ? null : obj, owner], null);
        return attr;
    }
    function isDataDescriptor(attr) {
        if (attr === null || typeof attr !== "object") return false;
        if (attr.cls === T.property) return true;
        const c = attr.cls;
        return c !== undefined && c !== T.function && lookupType(c, "__set__") !== undefined;
    }
    function typeAttr(t, name, missing) {
        // Attributes of a class object: its own MRO, then the metaclass (type).
        if (name === "__name__") return t.name;
        if (name === "__qualname__") return t.qualname;
        if (name === "__module__") return t.module;
        if (name === "__mro__") return tuple(t.mro.slice());
        if (name === "__bases__") return tuple(t.bases.slice());
        if (name === "__dict__") return rt.mappingProxy(t.dict);
        if (name === "__class__") return t.cls;
        if (name === "__type_params__") { const tp = t.dict.get("__type_params__"); return tp === undefined ? tuple([]) : tp; }
        if (name === "__doc__") { const d = t.dict.get("__doc__"); return d === undefined ? null : d; }
        const attr = lookupType(t, name);
        if (attr !== undefined) {
            const res = descrGet(attr, null, t);
            if (res !== undefined && t.cls !== null && (t.cls === TypeType || getPlan(t.cls))) {
                const ta = typeof attr;
                if (attr === null || ta !== "object" || attr.cls === T.staticmethod
                    || (attr.cls !== T.function && attr.cls !== T.builtin_function_or_method && attr.cls !== T.classmethod && attr.cls !== T.property && lookupType(attr.cls || ObjectType, "__get__") === undefined)) {
                    t.gt[name] = res; if (t.flagged !== true) noteFlagged(t);
                }
            }
            return res;
        }
        const meta = lookupType(t.cls, name);
        if (meta !== undefined) {
            if (meta !== null && typeof meta === "object" && meta.cls === T.property && t.cls !== null && t.cls !== TypeType && getPlan(t.cls)) {
                const g = meta.fget;
                if (g !== null && typeof g === "object" && (g.cls === T.function || g.cls === T.builtin_function_or_method) && typeof g.c1 === "function") {
                    t.cls.gp[name] = g; if (t.cls.flagged !== true) noteFlagged(t.cls);
                }
            }
            return descrGet(meta, t, t.cls);
        }
        if (missing !== undefined) return missing;
        attrError("type object '" + t.name + "' has no attribute '" + name + "'", t, name);
    }
    // `object.__getattribute__(obj, name)` without custom `__getattribute__`
    // dispatch or `__getattr__` fallback (so overriding `__getattribute__` can
    // call `super().__getattribute__(name)` or `object.__getattribute__(self, name)`).
    function objectGetattr(obj, name, missing) {
        let t, dict;
        if (obj !== null && typeof obj === "object") {
            if (obj.isType) return typeAttr(obj, name, missing);
            t = obj.cls || ObjectType;
            if (t === T.module) return rt.moduleAttr(obj, name, missing);
            if (t === T.super) return rt.superAttr(obj, name);
            if (t === TypeType) return typeAttr(obj, name, missing);
            dict = obj.dict;
        } else {
            t = typeOf(obj);
        }
        if (name === "__class__") return t;
        let attr = cachedType(t, name);
        if (attr === MISSING_ATTR) attr = lookupType(t, name);
        if (attr !== undefined && attr !== null && typeof attr === "object") {
            const ac = attr.cls;
            if (ac === T.property || (ac !== undefined && ac !== T.function && lookupType(ac, "__set__") !== undefined)) {
                return descrGet(attr, obj, t);
            }
        }
        if (dict !== undefined && dict !== null) {
            const v = dict.get(name);
            if (v !== undefined) return v;
            if (name === "__dict__" && t.noDict !== true) return rt.instanceDict(obj);
        } else if (dict === null && t === T.function && name === "__dict__") {
            obj.dict = new Map();
            return rt.instanceDict(obj);
        }
        if (attr !== undefined) return descrGet(attr, obj, t);
        const special = rt.specialAttr(obj, t, name);
        if (special !== undefined) return special;
        if (missing !== undefined) return missing;
        attrError("'" + t.name + "' object has no attribute '" + name + "'", obj, name);
    }
    rt.objectGetattr = objectGetattr;
    // `missing` (hasattr, getattr with a default, imports): returned instead
    // of raising when the lookup itself finds nothing, so a miss allocates no
    // exception. An AttributeError raised by a descriptor or __getattr__
    // still propagates.
    function getattr(obj, name, missing) {
        let t, dict;
        if (obj !== null && typeof obj === "object") {
            if (obj.isType) {
                const mc = obj.cls;
                if (mc !== undefined && mc !== TypeType && !getPlan(mc)) {
                    const mga = lookupType(mc, "__getattribute__");
                    try { return rt.call(mga, [obj, name], null); }
                    catch (e) {
                        if (e !== null && typeof e === "object" && isInstance(e, E.AttributeError)) {
                            const mfb = lookupType(mc, "__getattr__");
                            if (mfb !== undefined) return rt.call(mfb, [obj, name], null);
                            if (missing !== undefined) return missing;
                        }
                        throw e;
                    }
                }
                return typeAttr(obj, name, missing);
            }
            t = obj.cls || ObjectType;
            if (t === T.module) return rt.moduleAttr(obj, name, missing);
            if (t === T.super) return rt.superAttr(obj, name);
            if (t === TypeType) return typeAttr(obj, name, missing);
            dict = obj.dict;
        } else {
            t = typeOf(obj);
        }
        if (!getPlan(t)) {
            const gaFn = lookupType(t, "__getattribute__");
            try { return rt.call(gaFn, [obj, name], null); }
            catch (e) {
                if (e !== null && typeof e === "object" && isInstance(e, E.AttributeError)) {
                    const fb = lookupType(t, "__getattr__");
                    if (fb !== undefined) return rt.call(fb, [obj, name], null);
                    if (missing !== undefined) return missing;
                }
                throw e;
            }
        }
        if (name === "__class__") return t;
        if (dict !== undefined && dict !== null) {
            // Standard-bytecode callers reach this helper on every read.
            // Reuse the same class plans as PyGetAttr, invalidated by
            // forgetName and clearFlags on descriptor or lookup changes.
            if (t.ga[name] === true) {
                const v = dict.get(name);
                if (v !== undefined) return v;
                if (missing !== undefined && t.gx[name] === true) return missing;
            } else {
                const getter = t.gp[name];
                if (getter !== undefined && typeof getter.c1 === "function") return getter.c1(obj);
            }
        }
        let attr = cachedType(t, name);
        if (attr === MISSING_ATTR) attr = lookupType(t, name);
        // `isDataDescriptor`, inline: a property, or a class-valued
        // attribute other than a function whose type defines `__set__`.
        if (attr !== undefined && attr !== null && typeof attr === "object") {
            const ac = attr.cls;
            if (ac === T.property || (ac !== undefined && ac !== T.function && lookupType(ac, "__set__") !== undefined)) {
                if (ac === T.property && t.userClass === true && dict !== undefined && dict !== null) {
                    const g = attr.fget;
                    if (g !== null && typeof g === "object" && (g.cls === T.function || g.cls === T.builtin_function_or_method) && typeof g.c1 === "function") { t.gp[name] = g; if (t.flagged !== true) noteFlagged(t); }
                }
                return descrGet(attr, obj, t);
            }
        }
        if (dict !== undefined && dict !== null) {
            // No data descriptor (line 935 already returned on any data
            // descriptor): a dict hit wins from now on, until the name
            // changes on the class (`forgetName`).
            if (t.userClass === true && name !== "__dict__") {
                t.ga[name] = true; if (t.flagged !== true) noteFlagged(t);
            }
            const v = dict.get(name);
            if (v !== undefined) return v;
            if (name === "__dict__" && t.noDict !== true) return rt.instanceDict(obj);
            // Any non-descriptor class attribute (None, primitive, or plain
            // object lacking `__get__`, such as a class-level list/set/dict/
            // compiled regex): the answer when the instance dict lacks the
            // name, until the name changes on the class (`gv`, read by
            // `PyClassAttr` / `PyGetAttr`).
            if (t.userClass === true && t.ga[name] === true && attr !== undefined) {
                const ta = typeof attr;
                if (attr === null || ta !== "object") {
                    t.gv[name] = attr; if (t.flagged !== true) noteFlagged(t);
                } else if (attr.cls === T.staticmethod) {
                    t.gv[name] = attr.func; if (t.flagged !== true) noteFlagged(t);
                } else if (attr.cls !== T.function && attr.cls !== T.builtin_function_or_method && attr.cls !== T.classmethod && attr.cls !== T.property && lookupType(attr.cls || ObjectType, "__get__") === undefined) {
                    t.gv[name] = attr; if (t.flagged !== true) noteFlagged(t);
                }
            }
        } else if (dict === null && t === T.function && name === "__dict__") {
            obj.dict = new Map();
            return rt.instanceDict(obj);
        }
        if (attr !== undefined) {
            if (t.userClass === true && dict !== undefined && dict !== null && name !== "__dict__" && name !== "__class__"
                && attr !== null && typeof attr === "object" && attr.cls === T.function) {
                t.gm[name] = attr; if (t.flagged !== true) noteFlagged(t);
            }
            return descrGet(attr, obj, t);
        }
        const special = rt.specialAttr(obj, t, name);
        if (special !== undefined) return special;
        const ga = lookupType(t, "__getattr__");
        if (ga !== undefined) return rt.call(ga, [obj, name], null);
        if (t.userClass === true && dict !== undefined && dict !== null && name !== "__dict__") { t.gx[name] = true; if (t.flagged !== true) noteFlagged(t); }
        if (missing !== undefined) return missing;
        attrError("'" + t.name + "' object has no attribute '" + name + "'", obj, name);
    }
    // An AttributeError naming the object and the attribute (`name`, `obj`),
    // which CPython's traceback turns into a suggestion.
    function attrError(message, obj, name) {
        const e = makeExc(E.AttributeError, [message]);
        e.dict.set("name", name); e.dict.set("obj", obj);
        throw e;
    }
    function setattr(obj, name, value) {
        if (obj !== null && typeof obj === "object") {
            if (obj.cls === T.function) {
                if (name === "__defaults__" || name === "__kwdefaults__") { setFuncDefaults(obj, name, value); return null; }
                if (obj.dict === null) obj.dict = new Map();
            }
            if (obj.isType) {
                if (name === "__name__") { obj.name = str(value); return null; }
                // An enum class's members are fixed.
                if (obj.enumData !== undefined && obj.enumData.byName.has(name)) fail(E.AttributeError, "cannot reassign member '" + name + "'");
                obj.dict.set(name, value); typeChanged(obj, name); return null;
            }
            if (name === "__dict__" && obj.dict !== undefined && obj.dict !== null && obj.cls !== T.module && (obj.cls || ObjectType).noDict !== true) { rt.setInstanceDict(obj, value); return null; }
            // The common store: an instance whose class has no attribute of
            // that name, or one that is no data descriptor (a primitive, None
            // or a plain function), and no `__setattr__` of its own. The
            // general path below reaches the same `dict.set` after the same
            // two lookups; MISSING_ATTR (nothing cached yet) takes it.
            const dict = obj.dict;
            if (dict !== undefined && dict !== null) {
                const t = obj.cls || ObjectType;
                if (t !== T.module) {
                    if (t.sa[name] === true) {
                        dict.set(name, value);
                        return null;
                    }
                    const attr = cachedType(t, name);
                    if ((attr === undefined || attr === null || typeof attr !== "object" || attr.cls === T.function) && setPlan(t)) {
                        if (t.userClass === true) { t.sa[name] = true; if (t.flagged !== true) noteFlagged(t); }
                        dict.set(name, value);
                        return null;
                    }
                }
            }
        }
        const t = typeOf(obj);
        if (obj === null || typeof obj !== "object" || obj.dict === undefined || obj.dict === null) {
            if (obj !== null && typeof obj === "object" && obj.cls === T.module) { obj.globals.set(name, value); return null; }
            if (lookupType(t, name) !== undefined) fail(E.AttributeError, "'" + t.name + "' object attribute '" + name + "' is read-only");
            fail(E.AttributeError, "'" + t.name + "' object has no attribute '" + name + "' and no __dict__ for setting new attributes");
        }
        const attr = lookupType(t, name);
        if (attr !== undefined && attr !== null && typeof attr === "object") {
            if (attr.cls === T.property) {
                const fs = attr.fset;
                if (fs === null) fail(E.AttributeError, "property '" + name + "' of '" + t.name + "' object has no setter");
                if (t.userClass === true && typeof fs === "object" && fs.cls === T.function && typeof fs.c2 === "function") { t.sp[name] = fs; if (t.flagged !== true) noteFlagged(t); }
                rt.call(fs, [obj, value], null); return null;
            }
            const set = attr.isType ? undefined : lookupType(attr.cls, "__set__");
            if (set !== undefined && attr.cls !== T.function) { rt.call(set, [attr, obj, value], null); return null; }
        }
        const sa = lookupType(t, "__setattr__");
        if (sa !== undefined && sa !== ObjectType.dict.get("__setattr__")) { rt.call(sa, [obj, name, value], null); return null; }
        if (t.noDict && !t.slots.has(name)) fail(E.AttributeError, "'" + t.name + "' object has no attribute '" + name + "' and no __dict__ for setting new attributes");
        obj.dict.set(name, value);
        return null;
    }
    function delattr(obj, name) {
        if (obj !== null && typeof obj === "object" && obj.cls === T.function && (name === "__defaults__" || name === "__kwdefaults__")) { setFuncDefaults(obj, name, null); return null; }
        if (obj !== null && typeof obj === "object" && obj.isType) {
            if (obj.enumData !== undefined && obj.enumData.byName.has(name)) fail(E.AttributeError, "'" + obj.name + "' cannot delete member '" + name + "'.");
            if (!obj.dict.delete(name)) fail(E.AttributeError, "type object '" + obj.name + "' has no attribute '" + name + "'");
            typeChanged(obj, name);
            return null;
        }
        const t = typeOf(obj);
        if (obj !== null && typeof obj === "object" && obj.cls === T.module) {
            if (!obj.globals.delete(name)) fail(E.AttributeError, "module '" + obj.name + "' has no attribute '" + name + "'");
            return null;
        }
        if (obj === null || typeof obj !== "object" || obj.dict === undefined || obj.dict === null) fail(E.AttributeError, "'" + t.name + "' object has no attribute '" + name + "'");
        const attr = lookupType(t, name);
        if (attr !== undefined && attr !== null && typeof attr === "object" && attr.cls === T.property) {
            if (attr.fdel === null) fail(E.AttributeError, "property has no deleter");
            rt.call(attr.fdel, [obj], null); return null;
        }
        const da = lookupType(t, "__delattr__");
        if (da !== undefined && da !== ObjectType.dict.get("__delattr__")) { rt.call(da, [obj, name], null); return null; }
        if (!obj.dict.delete(name)) fail(E.AttributeError, "'" + t.name + "' object has no attribute '" + name + "'");
        return null;
    }
    R.getattr = getattr; R.setattr = setattr; R.delattr = delattr;
    rt.getattr = getattr; rt.setattr = setattr; rt.descrGet = descrGet; rt.MISSING_ATTR = MISSING_ATTR;
    // Attribute lookup that skips the instance dict: for dunder dispatch.
    function typeMethod(obj, name) {
        return lookupType(typeOf(obj), name);
    }
    rt.typeMethod = typeMethod;
    function callMethod(obj, name, args) {
        const m = typeMethod(obj, name);
        if (m === undefined) return undefined;
        return rt.call(descrGet(m, obj, typeOf(obj)), args, null);
    }
    rt.callMethod = callMethod;

    // ---- functions, binding and calls ----------------------------------------------------------
    // The code ABI. A code object takes its bound values as its own JS
    // parameters, in signature order (positionals and keyword-only names,
    // then the `*args` tuple, then the `**kwargs` dict), and is called as a
    // member of its function object (`this`). A code object with more than
    // MAX_DIRECT bound values takes them as one array instead (`f.arr`).
    // A function whose signature has only positional parameters also gets
    // one entry per positional count it accepts, `f.c0`..`f.cN`: the code
    // object itself, which loads the defaults of the parameters a shorter
    // call leaves undefined (no Python value is `undefined`). The emitter's
    // positional call sites probe `f.c<argc>` and call it directly, so the
    // arity check is the probe; anything else binds and then `invoke`s.
    const MAX_DIRECT = 18;
    rt.MAX_DIRECT = MAX_DIRECT;
    // `f.code(...bound)` without a spread call, which the VM would run on a
    // nested native interpreter (a recursion limit the wasm build keeps low).
    function invoke(f, a) {
        if (f.arr === true) return f.code(a);
        switch (a.length) {
            case 0: return f.code();
            case 1: return f.code(a[0]);
            case 2: return f.code(a[0], a[1]);
            case 3: return f.code(a[0], a[1], a[2]);
            case 4: return f.code(a[0], a[1], a[2], a[3]);
            case 5: return f.code(a[0], a[1], a[2], a[3], a[4]);
            case 6: return f.code(a[0], a[1], a[2], a[3], a[4], a[5]);
            case 7: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6]);
            case 8: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]);
            case 9: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8]);
            case 10: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9]);
            case 11: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10]);
            case 12: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11]);
            case 13: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11], a[12]);
            case 14: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11], a[12], a[13]);
            case 15: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11], a[12], a[13], a[14]);
            case 16: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11], a[12], a[13], a[14], a[15]);
            case 17: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11], a[12], a[13], a[14], a[15], a[16]);
            case 18: return f.code(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8], a[9], a[10], a[11], a[12], a[13], a[14], a[15], a[16], a[17]);
        }
        fail(E.RuntimeError, "internal: bad bound argument count");
    }
    rt.invoke = invoke;
    // Generator functions: `code` creates the generator (the body runs up
    // to its GenStart, binding the parameters, now) from `this.real`, the
    // generator code object, forwarding the bound values as they came.
    const GEN_ENTRY = [
        function () { return this.wrap(this.real(), this); },
        function (a) { return this.wrap(this.real(a), this); },
        function (a, b) { return this.wrap(this.real(a, b), this); },
        function (a, b, c) { return this.wrap(this.real(a, b, c), this); },
        function (a, b, c, d) { return this.wrap(this.real(a, b, c, d), this); },
        function (a, b, c, d, e) { return this.wrap(this.real(a, b, c, d, e), this); },
        function (a, b, c, d, e, g) { return this.wrap(this.real(a, b, c, d, e, g), this); },
        function (a, b, c, d, e, g, h) { return this.wrap(this.real(a, b, c, d, e, g, h), this); },
        function (a, b, c, d, e, g, h, i) { return this.wrap(this.real(a, b, c, d, e, g, h, i), this); },
        function (a, b, c, d, e, g, h, i, j) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j), this); },
        function (a, b, c, d, e, g, h, i, j, k) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k), this); },
        function (a, b, c, d, e, g, h, i, j, k, l) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m, n), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m, n, o), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, r) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, r), this); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, r, s) { return this.wrap(this.real(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, r, s), this); },
    ];
    function genEntryArr(a) { return this.wrap(this.real(a), this); }
    // Direct positional entries for `def f(a, b=..., **kwargs)` (no `*args`, no
    // kw-only params): passes a fresh empty dict as the trailing `**kwargs` arg
    // while `this.code`'s prologue (or `py_fill_defaults`) fills omitted defaults.
    const VARKW_ENTRY = [
        function () { return this.code(rt.dict()); },
        function (a) { return this.code(a, rt.dict()); },
        function (a, b) { return this.code(a, b, rt.dict()); },
        function (a, b, c) { return this.code(a, b, c, rt.dict()); },
        function (a, b, c, d) { return this.code(a, b, c, d, rt.dict()); },
        function (a, b, c, d, e) { return this.code(a, b, c, d, e, rt.dict()); },
        function (a, b, c, d, e, g) { return this.code(a, b, c, d, e, g, rt.dict()); },
        function (a, b, c, d, e, g, h) { return this.code(a, b, c, d, e, g, h, rt.dict()); },
        function (a, b, c, d, e, g, h, i) { return this.code(a, b, c, d, e, g, h, i, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j) { return this.code(a, b, c, d, e, g, h, i, j, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k) { return this.code(a, b, c, d, e, g, h, i, j, k, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l) { return this.code(a, b, c, d, e, g, h, i, j, k, l, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l, m) { return this.code(a, b, c, d, e, g, h, i, j, k, l, m, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n) { return this.code(a, b, c, d, e, g, h, i, j, k, l, m, n, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o) { return this.code(a, b, c, d, e, g, h, i, j, k, l, m, n, o, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p) { return this.code(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q) { return this.code(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, rt.dict()); },
        function (a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, r) { return this.code(a, b, c, d, e, g, h, i, j, k, l, m, n, o, p, q, r, rt.dict()); },
    ];
    // Direct positional entries for `def f(p0..p_{npos-1}, *args)` (and with
    // `**kwargs`): packs extra positional arguments into a tuple directly
    // without building an intermediate args array or entering `bindArgs`.
    // Only installed for `argc >= positional`, so `f.defaults` is never read
    // and mutations to `f.__defaults__` never invalidate these entries.
    const EMPTY_TUPLE = tuple([]);
    const VARARGS_ENTRY = [
        [
            function () { return this.code(EMPTY_TUPLE); },
            function (a) { return this.code(tuple([a])); },
            function (a, b) { return this.code(tuple([a, b])); },
            function (a, b, c) { return this.code(tuple([a, b, c])); },
        ],
        [
            function (p0) { return this.code(p0, EMPTY_TUPLE); },
            function (p0, a) { return this.code(p0, tuple([a])); },
            function (p0, a, b) { return this.code(p0, tuple([a, b])); },
            function (p0, a, b, c) { return this.code(p0, tuple([a, b, c])); },
        ],
        [
            function (p0, p1) { return this.code(p0, p1, EMPTY_TUPLE); },
            function (p0, p1, a) { return this.code(p0, p1, tuple([a])); },
            function (p0, p1, a, b) { return this.code(p0, p1, tuple([a, b])); },
            function (p0, p1, a, b, c) { return this.code(p0, p1, tuple([a, b, c])); },
        ],
        [
            function (p0, p1, p2) { return this.code(p0, p1, p2, EMPTY_TUPLE); },
            function (p0, p1, p2, a) { return this.code(p0, p1, p2, tuple([a])); },
            function (p0, p1, p2, a, b) { return this.code(p0, p1, p2, tuple([a, b])); },
            function (p0, p1, p2, a, b, c) { return this.code(p0, p1, p2, tuple([a, b, c])); },
        ],
        [
            function (p0, p1, p2, p3) { return this.code(p0, p1, p2, p3, EMPTY_TUPLE); },
            function (p0, p1, p2, p3, a) { return this.code(p0, p1, p2, p3, tuple([a])); },
            function (p0, p1, p2, p3, a, b) { return this.code(p0, p1, p2, p3, tuple([a, b])); },
            function (p0, p1, p2, p3, a, b, c) { return this.code(p0, p1, p2, p3, tuple([a, b, c])); },
        ],
    ];
    const VARARGS_VARKW_ENTRY = [
        [
            function () { return this.code(EMPTY_TUPLE, rt.dict()); },
            function (a) { return this.code(tuple([a]), rt.dict()); },
            function (a, b) { return this.code(tuple([a, b]), rt.dict()); },
        ],
        [
            function (p0) { return this.code(p0, EMPTY_TUPLE, rt.dict()); },
            function (p0, a) { return this.code(p0, tuple([a]), rt.dict()); },
            function (p0, a, b) { return this.code(p0, tuple([a, b]), rt.dict()); },
        ],
        [
            function (p0, p1) { return this.code(p0, p1, EMPTY_TUPLE, rt.dict()); },
            function (p0, p1, a) { return this.code(p0, p1, tuple([a]), rt.dict()); },
            function (p0, p1, a, b) { return this.code(p0, p1, tuple([a, b]), rt.dict()); },
        ],
    ];
    // The positional-array entry every callable has (`f.fast(args)`).
    function funcFast(args) { return invoke(this, bindArgs(this, args, null)); }
    function setFuncC(f, n, e) {
        switch (n) {
            case 0: f.c0 = e; break;
            case 1: f.c1 = e; break;
            case 2: f.c2 = e; break;
            case 3: f.c3 = e; break;
            case 4: f.c4 = e; break;
            case 5: f.c5 = e; break;
            case 6: f.c6 = e; break;
            case 7: f.c7 = e; break;
            default: f["c" + n] = e; break;
        }
    }
    R.func = function (code, name, qualname, argnames, posonly, positional, varargs, varkw,
                       defaults, kwdefNames, kwdefValues, cells, globals, isgen, doc, module) {
        const mode = isgen === true ? 1 : (isgen === false || isgen === 0 ? 0 : isgen);
        // 32 pre-declared slots fit in one `ValStore::Slab` class-32 block and
        // keep the planned static `Arc<PropKeys>` + `PropIndex` shared across
        // all Python functions (including generators and 0..7-arg entries)
        // without triggering `PropKeys::make_owned` / `PropIndex::build` or
        // eagerly allocating `dict: new Map()`.
        const f = { cls: T.function, code: code, name: name, qualname: qualname, argnames: argnames,
            posonly: posonly, positional: positional, varargs: varargs, varkw: varkw,
            defaults: defaults, kwdefaults: null, cells: cells, globals: globals,
            isgen: mode === 1, iscoro: mode === 2, isagen: mode === 3,
            doc: doc, module: module, dict: null, simple: false, arr: false, fast: funcFast,
            c0: undefined, c1: undefined, c2: undefined, c3: undefined,
            c4: undefined, c5: undefined, c6: undefined, c7: undefined,
            real: undefined, wrap: undefined };
        if (kwdefNames.length) { f.kwdefaults = new Map(); for (let i = 0; i < kwdefNames.length; i++) f.kwdefaults.set(kwdefNames[i], kwdefValues[i]); }
        f.simple = !varargs && !varkw && argnames.length === positional && defaults.length === 0;
        const nbound = argnames.length + (varargs ? 1 : 0) + (varkw ? 1 : 0);
        f.arr = nbound > MAX_DIRECT;
        if (mode !== 0) {
            f.real = code;
            f.wrap = mode === 1 ? rt.makeGenerator : mode === 2 ? rt.makeCoroutine : rt.makeAsyncGenerator;
            f.code = f.arr ? genEntryArr : GEN_ENTRY[nbound];
        }
        if (!f.arr && !varargs && argnames.length === positional) {
            const entry = varkw ? VARKW_ENTRY[positional] : f.code;
            for (let n = positional - defaults.length; n <= positional; n++) setFuncC(f, n, entry);
        } else if (!f.arr && varargs && !varkw && argnames.length === positional && positional < VARARGS_ENTRY.length) {
            const row = VARARGS_ENTRY[positional];
            for (let k = 0; k < row.length && positional + k <= MAX_DIRECT; k++) setFuncC(f, positional + k, row[k]);
        } else if (!f.arr && varargs && varkw && argnames.length === positional && positional < VARARGS_VARKW_ENTRY.length) {
            const row = VARARGS_VARKW_ENTRY[positional];
            for (let k = 0; k < row.length && positional + k <= MAX_DIRECT; k++) setFuncC(f, positional + k, row[k]);
        }
        return f;
    };
    function clearFuncKwEntries(f) {
        const keys = Object.keys(f);
        for (let i = 0; i < keys.length; i++) if (keys[i].charCodeAt(0) === 107 && keys[i].indexOf(":") > 0) f[keys[i]] = undefined;
        for (let i = 0; i < flagged.length; i++) {
            const t = flagged[i].deref();
            if (t !== undefined && (t.ctorInit === f || t.ctorNew === f)) clearCtorEntries(t);
        }
    }
    // `f.__defaults__ = ...` / `f.__kwdefaults__ = ...` (and `del`, which
    // sets None): the fields every call binds from. A positional entry
    // `c<n>` runs the code object, whose prologue loads a missing
    // positional's default by its index among the defaults the signature
    // had, so the entries below the full count stay only while the defaults
    // have that count; the keyword entries `bindArgs` records (`k<n>:...`)
    // are those entries and go with them. A cleared entry is set undefined
    // in place, as `clearCtorEntries` does (its slot keeps its position for
    // the engine's per-site caches), and a call without it binds.
    function setFuncDefaults(f, name, value) {
        if (name === "__kwdefaults__") {
            if (value !== null && !isInstance(value, T.dict)) fail(TypeError, "__kwdefaults__ must be set to a dict object");
            let m = null;
            if (value !== null) { m = new Map(); for (const [k, v] of rt.dictEntries(value)) m.set(k, v); }
            f.kwdefaults = m;
            clearFuncKwEntries(f);
            rt.bumpEpoch();
            return;
        }
        if (value !== null && !isInstance(value, T.tuple)) fail(TypeError, "__defaults__ must be set to a tuple object");
        if (f.ndef0 === undefined) f.ndef0 = f.defaults.length;
        f.defaults = value === null ? [] : value.items.slice();
        const positionalOnly = !f.varargs && !f.varkw && f.argnames.length === f.positional;
        f.simple = positionalOnly && f.defaults.length === 0;
        if (!f.arr && !f.varargs && f.argnames.length === f.positional) {
            const entry = f.defaults.length === f.ndef0 ? (f.varkw ? VARKW_ENTRY[f.positional] : f.code) : undefined;
            for (let n = f.positional - f.ndef0; n < f.positional; n++) f["c" + n] = entry;
        }
        clearFuncKwEntries(f);
        rt.bumpEpoch();
    }
    R.arity = function (f, args) { arityError(f, args.length); };
    R.fannotate = function (f, names, values) { const m = new Map(); for (let i = 0; i < names.length; i++) m.set(names[i], values[i]); f.annotations = m; return null; };
    // A builtin: `code(args)` with `this` unused; `arity` -1 for variadic.
    // `unboxSelf` is an own field on every builtin (set true later for the
    // int/float/str methods) so method calls read it without a shape miss.
    function builtin(name, arity, code, minArity) {
        return { cls: T.builtin_function_or_method, name: name, qualname: name, arity: arity,
            minArity: minArity === undefined ? arity : minArity, code: code, module: "builtins", dict: undefined, fast: builtinFast,
            unboxSelf: false };
    }
    rt.builtin = builtin;
    // Keyword records: a Map from name to value (null when absent).
    R.kwnew = function () { return new Map(); };
    R.kwset = function (kw, name, value) {
        if (kw.has(name)) fail(TypeError, "keyword argument repeated: " + name);
        kw.set(name, value); return kw;
    };
    R.kwmerge = function (kw, mapping) {
        const d = rt.asDict(mapping, "argument after ** must be a mapping");
        for (const [k, v] of rt.dictEntries(d)) {
            if (typeof k !== "string") fail(TypeError, "keywords must be strings");
            if (kw.has(k)) fail(TypeError, "got multiple values for keyword argument '" + k + "'");
            kw.set(k, v);
        }
        return kw;
    };
    R.extend = function (arr, iterable) {
        const it = iter(iterable);
        for (;;) { const v = fornext(it); if (v === STOP) break; arr.push(v); }
        return arr;
    };
    R.append = function (arr, v) { arr.push(v); return arr; };
    // Bind `args`/`kwargs` to a Python function's signature: the bound array.
    // Keyword name -> parameter index, built on the first keyword call.
    function argIndex(f) {
        let m = f.argIndex;
        if (m === undefined) { m = f.argIndex = new Map(); for (let i = 0; i < f.argnames.length; i++) m.set(f.argnames[i], i); }
        return m;
    }
    // Scratch input array for `makeKwEntry` when `npos > 8`: filled, read into
    // locals, and cleared before `this.code(...)` runs, so it is re-entrant,
    // retains no references for GC, and avoids allocating two Arrays per call
    // (critical for large constructors like BS4 `Tag.__init__` with 17 params).
    const KW_INP = new Array(18);
    // Cached keyword-argument entry for a direct Python function when keywords
    // skip defaulted parameters or arrive out of parameter order: passes
    // `undefined` for skipped defaults so `this.code`'s prologue loads the
    // live `this.defaults[...]` without allocating an `args` Array or `Map`.
    function makeKwEntry(npos, src, hasVarkw, argc) {
        const s0 = src[0], s1 = src[1], s2 = src[2], s3 = src[3], s4 = src[4], s5 = src[5], s6 = src[6], s7 = src[7];
        if (!hasVarkw) {
            if (npos === 2) return function (a0, a1) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : a1,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : a1
                );
            };
            if (npos === 3) return function (a0, a1, a2) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : a2,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : a2,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : a2
                );
            };
            if (npos === 4) return function (a0, a1, a2, a3) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : a3,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : a3,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : a3,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : a3
                );
            };
            if (npos === 5) return function (a0, a1, a2, a3, a4) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : a4,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : a4,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : a4,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : a4,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : a4
                );
            };
            if (npos === 6) return function (a0, a1, a2, a3, a4, a5) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : a5,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : a5,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : a5,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : a5,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : a5,
                    s5 < 0 ? undefined : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : a5
                );
            };
            if (npos === 7) return function (a0, a1, a2, a3, a4, a5, a6) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : s0 === 5 ? a5 : a6,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : s1 === 5 ? a5 : a6,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : s2 === 5 ? a5 : a6,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : s3 === 5 ? a5 : a6,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : s4 === 5 ? a5 : a6,
                    s5 < 0 ? undefined : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : s5 === 5 ? a5 : a6,
                    s6 < 0 ? undefined : s6 === 0 ? a0 : s6 === 1 ? a1 : s6 === 2 ? a2 : s6 === 3 ? a3 : s6 === 4 ? a4 : s6 === 5 ? a5 : a6
                );
            };
            if (npos === 8) return function (a0, a1, a2, a3, a4, a5, a6, a7) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : s0 === 5 ? a5 : s0 === 6 ? a6 : a7,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : s1 === 5 ? a5 : s1 === 6 ? a6 : a7,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : s2 === 5 ? a5 : s2 === 6 ? a6 : a7,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : s3 === 5 ? a5 : s3 === 6 ? a6 : a7,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : s4 === 5 ? a5 : s4 === 6 ? a6 : a7,
                    s5 < 0 ? undefined : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : s5 === 5 ? a5 : s5 === 6 ? a6 : a7,
                    s6 < 0 ? undefined : s6 === 0 ? a0 : s6 === 1 ? a1 : s6 === 2 ? a2 : s6 === 3 ? a3 : s6 === 4 ? a4 : s6 === 5 ? a5 : s6 === 6 ? a6 : a7,
                    s7 < 0 ? undefined : s7 === 0 ? a0 : s7 === 1 ? a1 : s7 === 2 ? a2 : s7 === 3 ? a3 : s7 === 4 ? a4 : s7 === 5 ? a5 : s7 === 6 ? a6 : a7
                );
            };
        } else {
            if (npos === 2) return function (a0, a1) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : a1,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : a1,
                    rt.dict()
                );
            };
            if (npos === 3) return function (a0, a1, a2) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : a2,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : a2,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : a2,
                    rt.dict()
                );
            };
            if (npos === 4) return function (a0, a1, a2, a3) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : a3,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : a3,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : a3,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : a3,
                    rt.dict()
                );
            };
            if (npos === 5) return function (a0, a1, a2, a3, a4) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : a4,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : a4,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : a4,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : a4,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : a4,
                    rt.dict()
                );
            };
            if (npos === 6) return function (a0, a1, a2, a3, a4, a5) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : a5,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : a5,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : a5,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : a5,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : a5,
                    s5 < 0 ? undefined : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : a5,
                    rt.dict()
                );
            };
            if (npos === 7) return function (a0, a1, a2, a3, a4, a5, a6) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : s0 === 5 ? a5 : a6,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : s1 === 5 ? a5 : a6,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : s2 === 5 ? a5 : a6,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : s3 === 5 ? a5 : a6,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : s4 === 5 ? a5 : a6,
                    s5 < 0 ? undefined : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : s5 === 5 ? a5 : a6,
                    s6 < 0 ? undefined : s6 === 0 ? a0 : s6 === 1 ? a1 : s6 === 2 ? a2 : s6 === 3 ? a3 : s6 === 4 ? a4 : s6 === 5 ? a5 : a6,
                    rt.dict()
                );
            };
            if (npos === 8) return function (a0, a1, a2, a3, a4, a5, a6, a7) {
                return this.code(
                    s0 < 0 ? undefined : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : s0 === 5 ? a5 : s0 === 6 ? a6 : a7,
                    s1 < 0 ? undefined : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : s1 === 5 ? a5 : s1 === 6 ? a6 : a7,
                    s2 < 0 ? undefined : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : s2 === 5 ? a5 : s2 === 6 ? a6 : a7,
                    s3 < 0 ? undefined : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : s3 === 5 ? a5 : s3 === 6 ? a6 : a7,
                    s4 < 0 ? undefined : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : s4 === 5 ? a5 : s4 === 6 ? a6 : a7,
                    s5 < 0 ? undefined : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : s5 === 5 ? a5 : s5 === 6 ? a6 : a7,
                    s6 < 0 ? undefined : s6 === 0 ? a0 : s6 === 1 ? a1 : s6 === 2 ? a2 : s6 === 3 ? a3 : s6 === 4 ? a4 : s6 === 5 ? a5 : s6 === 6 ? a6 : a7,
                    s7 < 0 ? undefined : s7 === 0 ? a0 : s7 === 1 ? a1 : s7 === 2 ? a2 : s7 === 3 ? a3 : s7 === 4 ? a4 : s7 === 5 ? a5 : s7 === 6 ? a6 : a7,
                    rt.dict()
                );
            };
        }
        const s8 = npos > 8 ? src[8] : -1, s9 = npos > 9 ? src[9] : -1, s10 = npos > 10 ? src[10] : -1,
              s11 = npos > 11 ? src[11] : -1, s12 = npos > 12 ? src[12] : -1, s13 = npos > 13 ? src[13] : -1,
              s14 = npos > 14 ? src[14] : -1, s15 = npos > 15 ? src[15] : -1, s16 = npos > 16 ? src[16] : -1,
              s17 = npos > 17 ? src[17] : -1;
        return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16, a17) {
            const inp = KW_INP;
            inp[0] = a0; inp[1] = a1; inp[2] = a2; inp[3] = a3; inp[4] = a4; inp[5] = a5;
            inp[6] = a6; inp[7] = a7; inp[8] = a8; inp[9] = a9; inp[10] = a10; inp[11] = a11;
            inp[12] = a12; inp[13] = a13; inp[14] = a14; inp[15] = a15; inp[16] = a16; inp[17] = a17;
            const v0 = s0 < 0 ? undefined : inp[s0], v1 = s1 < 0 ? undefined : inp[s1],
                  v2 = s2 < 0 ? undefined : inp[s2], v3 = s3 < 0 ? undefined : inp[s3],
                  v4 = s4 < 0 ? undefined : inp[s4], v5 = s5 < 0 ? undefined : inp[s5],
                  v6 = s6 < 0 ? undefined : inp[s6], v7 = s7 < 0 ? undefined : inp[s7],
                  v8 = s8 < 0 ? undefined : inp[s8], v9 = s9 < 0 ? undefined : inp[s9],
                  v10 = s10 < 0 ? undefined : inp[s10], v11 = s11 < 0 ? undefined : inp[s11],
                  v12 = s12 < 0 ? undefined : inp[s12], v13 = s13 < 0 ? undefined : inp[s13],
                  v14 = s14 < 0 ? undefined : inp[s14], v15 = s15 < 0 ? undefined : inp[s15],
                  v16 = s16 < 0 ? undefined : inp[s16], v17 = s17 < 0 ? undefined : inp[s17];
            for (let i = 0; i < argc; i++) inp[i] = undefined;
            if (hasVarkw) {
                const d = rt.dict();
                switch (npos) {
                    case 9: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, d);
                    case 10: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, d);
                    case 11: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, d);
                    case 12: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, d);
                    case 13: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, d);
                    case 14: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, d);
                    case 15: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, d);
                    case 16: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15, d);
                    case 17: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15, v16, d);
                }
            }
            switch (npos) {
                case 9: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8);
                case 10: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9);
                case 11: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10);
                case 12: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11);
                case 13: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12);
                case 14: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13);
                case 15: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14);
                case 16: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15);
                case 17: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15, v16);
                case 18: return this.code(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15, v16, v17);
            }
            const out = new Array(hasVarkw ? npos + 1 : npos);
            for (let i = 0; i < npos; i++) { const p = src[i]; out[i] = p < 0 ? undefined : [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16, a17][p]; }
            if (hasVarkw) out[npos] = rt.dict();
            return invoke(this, out);
        };
    }
    function makeKwOnlyEntry(nall, npos, src, names, hasVarkw) {
        if (!hasVarkw && nall >= 2 && nall <= 6) {
            const s0 = src[0], s1 = src[1], s2 = src[2], s3 = src[3], s4 = src[4], s5 = src[5];
            const n0 = names[0], n1 = names[1], n2 = names[2], n3 = names[3], n4 = names[4], n5 = names[5];
            if (nall === 2) return function (a0, a1) {
                const kwd = this.kwdefaults;
                return this.code(
                    s0 < 0 ? (0 < npos ? undefined : kwd.get(n0)) : s0 === 0 ? a0 : a1,
                    s1 < 0 ? (1 < npos ? undefined : kwd.get(n1)) : s1 === 0 ? a0 : a1
                );
            };
            if (nall === 3) return function (a0, a1, a2) {
                const kwd = this.kwdefaults;
                return this.code(
                    s0 < 0 ? (0 < npos ? undefined : kwd.get(n0)) : s0 === 0 ? a0 : s0 === 1 ? a1 : a2,
                    s1 < 0 ? (1 < npos ? undefined : kwd.get(n1)) : s1 === 0 ? a0 : s1 === 1 ? a1 : a2,
                    s2 < 0 ? (2 < npos ? undefined : kwd.get(n2)) : s2 === 0 ? a0 : s2 === 1 ? a1 : a2
                );
            };
            if (nall === 4) return function (a0, a1, a2, a3) {
                const kwd = this.kwdefaults;
                return this.code(
                    s0 < 0 ? (0 < npos ? undefined : kwd.get(n0)) : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : a3,
                    s1 < 0 ? (1 < npos ? undefined : kwd.get(n1)) : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : a3,
                    s2 < 0 ? (2 < npos ? undefined : kwd.get(n2)) : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : a3,
                    s3 < 0 ? (3 < npos ? undefined : kwd.get(n3)) : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : a3
                );
            };
            if (nall === 5) return function (a0, a1, a2, a3, a4) {
                const kwd = this.kwdefaults;
                return this.code(
                    s0 < 0 ? (0 < npos ? undefined : kwd.get(n0)) : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : a4,
                    s1 < 0 ? (1 < npos ? undefined : kwd.get(n1)) : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : a4,
                    s2 < 0 ? (2 < npos ? undefined : kwd.get(n2)) : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : a4,
                    s3 < 0 ? (3 < npos ? undefined : kwd.get(n3)) : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : a4,
                    s4 < 0 ? (4 < npos ? undefined : kwd.get(n4)) : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : a4
                );
            };
            if (nall === 6) return function (a0, a1, a2, a3, a4, a5) {
                const kwd = this.kwdefaults;
                return this.code(
                    s0 < 0 ? (0 < npos ? undefined : kwd.get(n0)) : s0 === 0 ? a0 : s0 === 1 ? a1 : s0 === 2 ? a2 : s0 === 3 ? a3 : s0 === 4 ? a4 : a5,
                    s1 < 0 ? (1 < npos ? undefined : kwd.get(n1)) : s1 === 0 ? a0 : s1 === 1 ? a1 : s1 === 2 ? a2 : s1 === 3 ? a3 : s1 === 4 ? a4 : a5,
                    s2 < 0 ? (2 < npos ? undefined : kwd.get(n2)) : s2 === 0 ? a0 : s2 === 1 ? a1 : s2 === 2 ? a2 : s2 === 3 ? a3 : s2 === 4 ? a4 : a5,
                    s3 < 0 ? (3 < npos ? undefined : kwd.get(n3)) : s3 === 0 ? a0 : s3 === 1 ? a1 : s3 === 2 ? a2 : s3 === 3 ? a3 : s3 === 4 ? a4 : a5,
                    s4 < 0 ? (4 < npos ? undefined : kwd.get(n4)) : s4 === 0 ? a0 : s4 === 1 ? a1 : s4 === 2 ? a2 : s4 === 3 ? a3 : s4 === 4 ? a4 : a5,
                    s5 < 0 ? (5 < npos ? undefined : kwd.get(n5)) : s5 === 0 ? a0 : s5 === 1 ? a1 : s5 === 2 ? a2 : s5 === 3 ? a3 : s5 === 4 ? a4 : a5
                );
            };
        }
        return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16, a17) {
            const inp = [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16, a17];
            const out = new Array(hasVarkw ? nall + 1 : nall);
            for (let i = 0; i < npos; i++) { const p = src[i]; out[i] = p < 0 ? undefined : inp[p]; }
            const kwd = this.kwdefaults;
            for (let i = npos; i < nall; i++) { const p = src[i]; out[i] = p < 0 ? kwd.get(names[i]) : inp[p]; }
            if (hasVarkw) out[nall] = rt.dict();
            return invoke(this, out);
        };
    }
    function makeCtorKwEntry(initKwKey, argc) {
        if (argc === 1) return function (a0) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 2) return function (a0, a1) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 3) return function (a0, a1, a2) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 4) return function (a0, a1, a2, a3) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 5) return function (a0, a1, a2, a3, a4) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 6) return function (a0, a1, a2, a3, a4, a5) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 7) return function (a0, a1, a2, a3, a4, a5, a6) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 8) return function (a0, a1, a2, a3, a4, a5, a6, a7) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6, a7);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 9) return function (a0, a1, a2, a3, a4, a5, a6, a7, a8) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6, a7, a8);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 10) return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6, a7, a8, a9);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 11) return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10);
            if (r !== null) initReturned(r);
            return obj;
        };
        if (argc === 12) return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11);
            if (r !== null) initReturned(r);
            return obj;
        };
        return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16) {
            const obj = { cls: this, dict: ATTRS(23) };
            const r = this.ctorInit[initKwKey](obj, a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16);
            if (r !== null) initReturned(r);
            return obj;
        };
    }
    function methodKwFallback(m, na, kwNames, args) {
        const pos = [m.self];
        for (let i = 0; i < na; i++) pos.push(args[i]);
        const kw = new Map();
        for (let i = 0; i < kwNames.length; i++) kw.set(kwNames[i], args[na + i]);
        return call(m.func, pos, kw);
    }
    function makeMethodKwEntry(innerKey, na, kwNames) {
        const argc = na + kwNames.length;
        if (argc === 1) return function (a0) {
            const f = this.func;
            if (f[innerKey] !== undefined) return f[innerKey](this.self, a0);
            return methodKwFallback(this, na, kwNames, [a0]);
        };
        if (argc === 2) return function (a0, a1) {
            const f = this.func;
            if (f[innerKey] !== undefined) return f[innerKey](this.self, a0, a1);
            return methodKwFallback(this, na, kwNames, [a0, a1]);
        };
        if (argc === 3) return function (a0, a1, a2) {
            const f = this.func;
            if (f[innerKey] !== undefined) return f[innerKey](this.self, a0, a1, a2);
            return methodKwFallback(this, na, kwNames, [a0, a1, a2]);
        };
        if (argc === 4) return function (a0, a1, a2, a3) {
            const f = this.func;
            if (f[innerKey] !== undefined) return f[innerKey](this.self, a0, a1, a2, a3);
            return methodKwFallback(this, na, kwNames, [a0, a1, a2, a3]);
        };
        if (argc === 5) return function (a0, a1, a2, a3, a4) {
            const f = this.func;
            if (f[innerKey] !== undefined) return f[innerKey](this.self, a0, a1, a2, a3, a4);
            return methodKwFallback(this, na, kwNames, [a0, a1, a2, a3, a4]);
        };
        return function (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16) {
            const f = this.func;
            if (f[innerKey] !== undefined) return f[innerKey](this.self, a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16);
            return methodKwFallback(this, na, kwNames, [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16]);
        };
    }
    // The error paths below follow CPython's order: keyword problems, then
    // too many positionals, then missing arguments.
    function bindArgs(f, args, kwargs) {
        const nkw = kwargs === null ? 0 : kwargs.size;
        if (nkw === 0) {
            if (f.simple) {
                if (args.length !== f.positional) arityError(f, args.length);
                return args;
            }
            if (!f.varargs && f.argnames.length === f.positional) {
                const npos = f.positional, na = args.length, defs = f.defaults;
                if (na <= npos && na >= npos - defs.length) {
                    if (na === npos && !f.varkw) return args;
                    const out = new Array(f.varkw ? npos + 1 : npos);
                    for (let i = 0; i < na; i++) out[i] = args[i];
                    const first = npos - defs.length;
                    for (let i = na; i < npos; i++) out[i] = defs[i - first];
                    if (f.varkw) out[npos] = rt.dict();
                    return out;
                }
            }
        }
        // Only positional-or-keyword parameters (with or without `**kwargs`),
        // and keywords that all name parameters the positionals left (none
        // positional-only): each fills its own slot and defaults fill the rest.
        if (nkw !== 0 && !f.varargs && f.argnames.length === f.positional) {
            const names = f.argnames, npos = f.positional, na = args.length;
            if (na <= npos && na >= f.posonly) {
                const defaults = f.defaults, first = npos - defaults.length, out = args.slice();
                let used = 0, i = na;
                for (; i < npos; i++) {
                    const v = kwargs.get(names[i]);
                    if (v !== undefined) { out.push(v); used++; }
                    else if (i >= first) out.push(defaults[i - first]);
                    else break;
                }
                if (i === npos && used === nkw) {
                    const entry = f.arr ? undefined : f["c" + npos];
                    if (entry !== undefined && npos + (f.varkw ? 1 : 0) <= MAX_DIRECT
                        && (f.ndef0 === undefined || f.defaults.length === f.ndef0)) {
                        const kwNames = [];
                        let j = na, inOrder = true;
                        for (const k of kwargs.keys()) {
                            kwNames.push(k);
                            if (k !== names[j]) inOrder = false;
                            j++;
                        }
                        const kkey = "k" + na + ":" + kwNames.join(",");
                        if (inOrder) {
                            f[kkey] = entry;
                        } else if (f[kkey] === undefined) {
                            const src = new Array(npos);
                            for (let p = 0; p < na; p++) src[p] = p;
                            for (let p = na; p < npos; p++) {
                                const ki = kwNames.indexOf(names[p]);
                                src[p] = ki >= 0 ? na + ki : -1;
                            }
                            f[kkey] = makeKwEntry(npos, src, f.varkw, na + kwNames.length);
                        }
                    }
                    if (f.varkw) out.push(rt.dict());
                    return out;
                }
            }
        }
        const names = f.argnames, npos = f.positional, nall = names.length;
        const out = new Array(nall);
        const n = args.length < npos ? args.length : npos;
        for (let i = 0; i < n; i++) out[i] = args[i];
        let kwrest = null;
        if (nkw !== 0) {
            // The common case, looked up per parameter without iterating the
            // Map: every keyword names a parameter not already filled.
            let matched = 0;
            for (let i = f.posonly; i < nall && matched !== nkw; i++) {
                const v = kwargs.get(names[i]);
                if (v === undefined) continue;
                if (out[i] !== undefined) { matched = -1; break; }
                out[i] = v; matched++;
            }
            if (matched !== nkw) kwrest = bindKeywordsInOrder(f, kwargs, out, n);
        }
        let extra = null;
        if (args.length > npos) {
            if (!f.varargs) tooManyPositional(f, args.length, out);
            extra = args.slice(npos);
        }
        const firstDefault = npos - f.defaults.length;
        let missing = false;
        for (let i = 0; i < nall; i++) {
            if (out[i] !== undefined) continue;
            if (i < npos) {
                if (i >= firstDefault) out[i] = f.defaults[i - firstDefault];
                else missing = true;
            } else {
                const d = f.kwdefaults === null ? undefined : f.kwdefaults.get(names[i]);
                if (d !== undefined) out[i] = d; else missing = true;
            }
        }
        if (missing) missingArguments(f, out);
        if (nkw !== 0 && !f.arr && !f.varargs && kwrest === null && nall > npos && args.length <= npos
            && nall + (f.varkw ? 1 : 0) <= MAX_DIRECT
            && (f.ndef0 === undefined || f.defaults.length === f.ndef0)) {
            const kwNames = [];
            for (const k of kwargs.keys()) kwNames.push(k);
            const kkey = "k" + args.length + ":" + kwNames.join(",");
            if (f[kkey] === undefined) {
                const src = new Array(nall);
                for (let p = 0; p < args.length; p++) src[p] = p;
                for (let p = args.length; p < nall; p++) {
                    const ki = kwNames.indexOf(names[p]);
                    src[p] = ki >= 0 ? args.length + ki : -1;
                }
                f[kkey] = makeKwOnlyEntry(nall, npos, src, names, f.varkw);
            }
        }
        if (f.varargs) out.push(tuple(extra || []));
        if (f.varkw) out.push(kwrest || rt.dict());
        return out;
    }
    // Keywords bound in call order (extras for **kwargs, or an error named
    // for the first offending keyword, as CPython reports it); `out` holds
    // the first `n` positionals.
    function bindKeywordsInOrder(f, kwargs, out, n) {
        for (let i = n; i < out.length; i++) out[i] = undefined;
        const index = argIndex(f);
        let kwrest = null;
        for (const [k, v] of kwargs) {
            const idx = index.get(k);
            if (idx !== undefined && idx >= f.posonly) {
                if (out[idx] !== undefined) fail(TypeError, f.qualname + "() got multiple values for argument '" + k + "'");
                out[idx] = v;
            } else {
                if (!f.varkw) {
                    if (idx !== undefined) posonlyAsKeyword(f, kwargs);
                    fail(TypeError, f.qualname + "() got an unexpected keyword argument '" + k + "'");
                }
                if (kwrest === null) kwrest = rt.dict();
                rt.dictSet(kwrest, k, v);
            }
        }
        return kwrest;
    }
    function posonlyAsKeyword(f, kwargs) {
        const bad = [];
        for (const k of kwargs.keys()) { const i = argIndex(f).get(k); if (i !== undefined && i < f.posonly) bad.push(k); }
        fail(TypeError, f.qualname + "() got some positional-only arguments passed as keyword arguments: '" + bad.join(", ") + "'");
    }
    function tooManyPositional(f, got, out) {
        const npos = f.positional, ndef = f.defaults.length;
        let kwonly = 0;
        for (let i = npos; i < f.argnames.length; i++) if (out[i] !== undefined) kwonly++;
        const takes = ndef ? "from " + (npos - ndef) + " to " + npos + " positional arguments" : npos + " positional argument" + (npos === 1 ? "" : "s");
        const given = kwonly ? got + " positional argument" + (got === 1 ? "" : "s") + " (and " + kwonly + " keyword-only argument" + (kwonly === 1 ? "" : "s") + ") were" : got + (got === 1 ? " was" : " were");
        fail(TypeError, f.qualname + "() takes " + takes + " but " + given + " given");
    }
    function missingArguments(f, out) {
        const npos = f.positional, names = f.argnames, firstDefault = npos - f.defaults.length;
        const missing = [], missingKw = [];
        for (let i = 0; i < names.length; i++) {
            if (out[i] !== undefined) continue;
            if (i < npos) { if (i < firstDefault) missing.push(names[i]); }
            else if (f.kwdefaults === null || f.kwdefaults.get(names[i]) === undefined) missingKw.push(names[i]);
        }
        if (missing.length) fail(TypeError, f.qualname + "() missing " + missing.length + " required positional argument" + (missing.length === 1 ? "" : "s") + ": " + listNames(missing));
        fail(TypeError, f.qualname + "() missing " + missingKw.length + " required keyword-only argument" + (missingKw.length === 1 ? "" : "s") + ": " + listNames(missingKw));
    }
    function arityError(f, got) {
        if (got < f.positional) {
            const missing = f.argnames.slice(got, f.positional);
            fail(TypeError, f.qualname + "() missing " + missing.length + " required positional argument" + (missing.length === 1 ? "" : "s") + ": " + listNames(missing));
        }
        fail(TypeError, f.qualname + "() takes " + f.positional + " positional argument" + (f.positional === 1 ? "" : "s") + " but " + got + " " + (got === 1 ? "was" : "were") + " given");
    }
    const listNames = (m) => m.length === 1 ? "'" + m[0] + "'" : m.length === 2 ? "'" + m[0] + "' and '" + m[1] + "'" : m.slice(0, -1).map((x) => "'" + x + "'").join(", ") + ", and '" + m[m.length - 1] + "'";
    // A builtin that names its parameters (`f.params`) takes each keyword in
    // its parameter's place; one left out in between is `undefined`.
    function namedArgs(f, args, kwargs) {
        const names = f.params, out = args.slice(), self = names[0] === "self" ? 1 : 0;
        for (const [k, v] of kwargs) {
            let i = names.indexOf(k);
            if (i < 0) i = names.indexOf("*" + k);
            if (i < 0 || (i === 0 && self === 1)) fail(TypeError, f.name + "() got an unexpected keyword argument '" + k + "'");
            if (i < args.length) fail(TypeError, "argument for " + f.name + "() given by name ('" + k + "') and position (" + (i + 1 - self) + ")");
            while (out.length < i) out.push(undefined);
            out[i] = v;
        }
        for (let i = 0; i < f.minArity; i++) {
            if (out[i] !== undefined) continue;
            if (names[i] === "-") fail(TypeError, f.name + "() takes at least " + (f.minArity - self) + " positional argument" + (f.minArity - self === 1 ? "" : "s") + " (" + (args.length - self) + " given)");
            fail(TypeError, f.name + "() missing required argument '" + names[i] + "' (pos " + (i + 1 - self) + ")");
        }
        return out;
    }
    function builtinArgs(f, args, kwargs) {
        if (kwargs !== null && kwargs.size) {
            if (f.params !== undefined && args.length <= f.arity) return namedArgs(f, args, kwargs);
            if (!f.kwnames) fail(TypeError, f.name + "() takes no keyword arguments");
            // A builtin that accepts keywords takes them as a trailing Map.
            args = args.slice(); args.push(kwargs);
            return args;
        }
        if (f.arity >= 0 && (args.length > f.arity || args.length < f.minArity)) {
            // Builtins that unpack a tuple of arguments word it CPython's other way.
            if (f.unpackArgs === true) {
                const bound = f.minArity === f.arity ? "" : args.length < f.minArity ? "at least " : "at most ";
                const k = args.length < f.minArity ? f.minArity : f.arity;
                fail(TypeError, f.name + " expected " + bound + k + " argument" + (k === 1 ? "" : "s") + ", got " + args.length);
            }
            fail(TypeError, f.name + "() takes " + (f.minArity === f.arity ? "exactly " + (f.arity === 1 ? "one" : f.arity) : "from " + f.minArity + " to " + f.arity) + " argument" + (f.arity === 1 ? "" : "s") + " (" + args.length + " given)");
        }
        return args;
    }
    // The prepared-call record the emitter calls through. ONE scratch object:
    // the emitter (and `call` below) read `code`, `self` and `args` before
    // any other code can run, so no allocation per call is needed.
    const PREP = { code: null, self: null, args: null };
    function prepared(code, self, args) { PREP.code = code; PREP.self = self; PREP.args = args; return PREP; }
    function prepare(f, args, kwargs) {
        if (f !== null && typeof f === "object") {
            const c = f.cls;
            if (c === T.function) return prepared(f.code, f, bindArgs(f, args, kwargs));
            if (c === T.builtin_function_or_method) return prepared(f.code, f, builtinArgs(f, args, kwargs));
            if (c === T.method) {
                const withSelf = [f.self]; for (let i = 0; i < args.length; i++) withSelf.push(args[i]);
                const res = prepare(f.func, withSelf, kwargs);
                if (kwargs !== null && kwargs.size > 0 && f.func !== null && typeof f.func === "object"
                    && f.func.cls === T.function && args.length + kwargs.size < MAX_DIRECT) {
                    const kwNames = [];
                    for (const k of kwargs.keys()) kwNames.push(k);
                    const kwJoined = kwNames.join(",");
                    const innerKey = "k" + (args.length + 1) + ":" + kwJoined;
                    if (typeof f.func[innerKey] === "function") {
                        const mkey = "k" + args.length + ":" + kwJoined;
                        if (f[mkey] === undefined) f[mkey] = makeMethodKwEntry(innerKey, args.length, kwNames);
                    }
                }
                return res;
            }
            if (f.isType) return prepared(constructCode, f, [f, args, kwargs]);
            const call = typeMethod(f, "__call__");
            if (call !== undefined) {
                const withSelf = [f]; for (let i = 0; i < args.length; i++) withSelf.push(args[i]);
                return prepare(call, withSelf, kwargs);
            }
        }
        fail(TypeError, "'" + typeOf(f).name + "' object is not callable");
    }
    // `prepare`'s record, for the runtime's own callers (`call` below); a
    // function's `code` takes the bound values as parameters (`invoke`).
    R.bind = prepare;
    // `obj.name(args)` resolved and called in one step, for the runtime's
    // own callers. The callee runs as a member call, a VM frame below this
    // one; the emitter resolves methods itself (`R.mfind` and the inline
    // caches) and calls the callee's entry directly.
    R.callmethod = function (obj, name, args, kwargs) {
        let t;
        if (obj !== null && typeof obj === "object") {
            if (obj.cls === T.module) {
                // `math.sqrt(x)`, `F.relu(x)`: a module global, called through
                // its positional entry (functions, builtins and classes).
                let v = obj.globals.get(name);
                if (v === undefined) v = rt.moduleAttr(obj, name);
                if (kwargs === null && v !== null && typeof v === "object" && v.fast !== undefined) return v.fast(args);
                return call(v, args, kwargs);
            }
            if (obj.isType || obj.cls === T.super) return call(getattr(obj, name), args, kwargs);
            t = obj.cls || ObjectType;
        } else {
            t = typeOf(obj);
        }
        if (!getPlan(t)) return call(getattr(obj, name), args, kwargs);
        let attr = cachedType(t, name);
        if (attr === MISSING_ATTR) attr = lookupType(t, name);
        if (attr !== undefined && attr !== null && typeof attr === "object") {
            const ac = attr.cls;
            if (ac === T.function || ac === T.builtin_function_or_method) {
                const inst = obj !== null && typeof obj === "object" && obj.dict != null ? obj.dict.get(name) : undefined;
                if (inst === undefined) {
                    // Positional entries take the receiver directly. Avoid a
                    // second argument array for common bound method calls.
                    if (kwargs === null && attr.unboxSelf !== true) {
                        switch (args.length) {
                            case 0: if (typeof attr.c1 === "function") return attr.c1(obj); break;
                            case 1: if (typeof attr.c2 === "function") return attr.c2(obj, args[0]); break;
                            case 2: if (typeof attr.c3 === "function") return attr.c3(obj, args[0], args[1]); break;
                            case 3: if (typeof attr.c4 === "function") return attr.c4(obj, args[0], args[1], args[2]); break;
                        }
                    }
                    const withSelf = [obj]; for (let i = 0; i < args.length; i++) withSelf.push(args[i]);
                    if (ac === T.function) return invoke(attr, bindArgs(attr, withSelf, kwargs));
                    if (attr.unboxSelf === true && typeof obj === "object") withSelf[0] = unbox(obj);
                    // `builtinArgs` with no keywords and a count the arity
                    // admits returns the array itself.
                    if (kwargs === null) {
                        const arity = attr.arity;
                        if (arity < 0 || (withSelf.length <= arity && withSelf.length >= attr.minArity)) return attr.code(withSelf);
                    }
                    return attr.code(builtinArgs(attr, withSelf, kwargs));
                }
            }
        }
        return call(getattr(obj, name), args, kwargs);
    };
    R.callv = function (f, args, kwargs) { return call(f, args, kwargs); };
    // Calling from JS (helpers, dunder dispatch). `prepare` guarantees that
    // `p.self.code === p.code`, so this is a member call the VM runs on its
    // own frame stack — never `Function.prototype.call`, which re-enters the
    // interpreter natively (and the wasm build allows only one such level).
    function call(f, args, kwargs) {
        if (f !== null && typeof f === "object") {
            if (kwargs === null || kwargs === undefined || kwargs.size === 0) {
                const n = args.length;
                if (n <= 6) {
                    const cn = f["c" + n];
                    if (typeof cn === "function") {
                        switch (n) {
                            case 0: return f.c0();
                            case 1: return f.c1(args[0]);
                            case 2: return f.c2(args[0], args[1]);
                            case 3: return f.c3(args[0], args[1], args[2]);
                            case 4: return f.c4(args[0], args[1], args[2], args[3]);
                            case 5: return f.c5(args[0], args[1], args[2], args[3], args[4]);
                            case 6: return f.c6(args[0], args[1], args[2], args[3], args[4], args[5]);
                        }
                    }
                }
            }
            if (f.cls === T.function) return invoke(f, bindArgs(f, args, kwargs === undefined ? null : kwargs));
        }
        const p = prepare(f, args, kwargs === undefined ? null : kwargs);
        const self = p.self;
        return self.cls === T.function ? invoke(self, p.args) : self.code(p.args);
    }
    rt.call = call;
    // `call(f, [x], null)` through `f`'s one-argument entry when it has one
    // (what a positional call site calls: the same binding, no array).
    function call1(f, x) {
        if (f !== null && typeof f === "object") { const c1 = f.c1; if (typeof c1 === "function") return f.c1(x); }
        return call(f, [x], null);
    }
    rt.call1 = call1;
    // `Class(args)`: __new__/__init__.
    function constructCode(payload) {
        const cls = payload[0], args = payload[1], kwargs = payload[2];
        return construct(cls, args, kwargs);
    }
    function construct(cls, args, kwargs) {
        // A metaclass with its own __call__ takes over instance creation.
        const meta = cls.cls;
        if (meta !== null && meta !== TypeType && meta !== undefined) {
            const mc = lookupType(meta, "__call__");
            if (mc !== undefined && mc !== TypeType.dict.get("__call__")) return call(descrGet(mc, cls, meta), args, kwargs);
        }
        return constructDefault(cls, args, kwargs);
    }
    rt.constructDefault = constructDefault;
    function abstractNames(cls) {
        const seen = new Set(), abstract = [];
        for (const c of cls.mro) {
            for (const [k, v] of c.dict) {
                if (seen.has(k)) continue;
                seen.add(k);
                const f = v !== null && typeof v === "object" ? (v.cls === T.staticmethod || v.cls === T.classmethod ? v.func : v.cls === T.property ? v.fget : v) : v;
                if (f !== null && typeof f === "object" && f.isabstract) abstract.push(k);
            }
        }
        return abstract.sort(rt.compareStrings);
    }
    function constructDefault(cls, args, kwargs) {
        if (cls === TypeType) {
            if (args.length === 1 && (kwargs === null || kwargs.size === 0)) return typeOf(args[0]);
            if (args.length === 3) return rt.makeClass(TypeType, args[0], args[1], args[2], kwargs);
            fail(TypeError, "type() takes 1 or 3 arguments");
        }
        if (cls.isABC) {
            const names = abstractNames(cls);
            if (names.length) fail(TypeError, "Can't instantiate abstract class " + cls.name + " without an implementation for abstract method" + (names.length === 1 ? "" : "s") + " " + names.map((n) => "'" + n + "'").join(", "));
        }
        const plan = ctorPlan(cls);
        if (plan.ctor !== undefined) return plan.ctor(args, kwargs, cls);
        const init = plan.init;
        // The plain case (a user class of `type` whose instance is a fresh
        // record handed to a Python __init__ taking exactly these values,
        // or to no __init__ at all) gets a positional entry for the count.
        if (cls.cls === TypeType && !cls.isABC && (kwargs === null || kwargs.size === 0)) {
            if (cls.userClass === true && plan.builtinBase === undefined && plan.newf === undefined && plan.alloc === undefined) {
                const n = args.length;
                if (n < CTOR_ENTRY.length) {
                    if (init === undefined && n === 0) setCtorEntry(cls, 0, null);
                    else if (init !== undefined && init !== null && (init.cls === T.function || init.cls === T.builtin_function_or_method) && typeof init["c" + (n + 1)] === "function") setCtorEntry(cls, n, init);
                }
            } else if (cls.userClass === true && plan.builtinBase === T.str && args.length === 1 && (init === undefined || (init !== null && init.isBase))) {
                setSpecialCtorEntry(cls, 1, STR_SUB_CTOR1, null);
            } else if (plan.builtinBase === undefined && plan.newf === undefined && plan.alloc !== undefined && plan.alloc !== rt.excAlloc) {
                const n = args.length;
                if (init === undefined && n === 0) {
                    setAllocCtorEntry(cls, 0, plan.alloc, null, ALLOC_CTOR0);
                } else if (init !== undefined && init !== null) {
                    if ((init.cls === T.function || init.cls === T.builtin_function_or_method) && n < ALLOC_INIT_CTOR_ENTRY.length && typeof init["c" + (n + 1)] === "function") {
                        setAllocCtorEntry(cls, n, plan.alloc, init, ALLOC_INIT_CTOR_ENTRY[n]);
                    } else if (init.cls === T.builtin_function_or_method && n < ALLOC_BUILTIN_INIT_CTOR_ENTRY.length
                        && (init.arity < 0 ? n + 1 >= init.minArity : n + 1 <= init.arity && n + 1 >= init.minArity)) {
                        setAllocCtorEntry(cls, n, plan.alloc, init, ALLOC_BUILTIN_INIT_CTOR_ENTRY[n]);
                    }
                }
            } else if (cls.userClass === true && plan.builtinBase === undefined && plan.newf !== undefined && args.length < NEW_CTOR_ENTRY.length) {
                const n = args.length;
                const nf = plan.newf.cls === T.staticmethod ? plan.newf.func : plan.newf;
                if (nf !== null && typeof nf === "object" && nf.cls === T.function && typeof nf["c" + (n + 1)] === "function") {
                    if (init === undefined) {
                        setNewCtorEntry(cls, n, nf, null, NEW_CTOR_ENTRY[n]);
                    } else if (init !== null && init.cls === T.function && typeof init["c" + (n + 1)] === "function") {
                        setNewCtorEntry(cls, n, nf, init, NEW_INIT_CTOR_ENTRY[n]);
                    }
                }
            }
        }
        // An exception class with the base allocation and __init__ (a
        // builtin one, or a user subclass adding neither): the positional
        // entry builds the instance the path below builds.
        if (plan.alloc === rt.excAlloc && plan.init === rt.excInit && plan.newf === undefined && plan.builtinBase === undefined
            && cls.cls === TypeType && !cls.isABC && (kwargs === null || kwargs.size === 0) && args.length < EXC_ENTRY.length) {
            setExcEntry(cls, args.length);
        }
        // A subclass of an immutable builtin (int, str, tuple, ...) takes its
        // value from that builtin's __new__; a user __init__ then runs.
        if (plan.builtinBase !== undefined) {
            const obj = rt.builtinNew(cls, plan.builtinBase, args, kwargs);
            if (init !== undefined && (init === null || !init.isBase)) call(descrGet(init, obj, cls), args, kwargs);
            return obj;
        }
        let obj;
        if (plan.newf !== undefined) {
            const newf = plan.newf, withCls = [cls]; for (let i = 0; i < args.length; i++) withCls.push(args[i]);
            obj = call(newf.cls === T.staticmethod ? newf.func : newf, withCls, kwargs);
            if (!isInstance(obj, cls)) return obj;
        } else if (plan.alloc !== undefined) {
            // A subclass of a builtin container inherits its storage.
            obj = plan.alloc(cls);
            if (obj.dict === undefined || obj.dict === null) obj.dict = ATTRS(23);
        } else {
            obj = { cls: cls, dict: ATTRS(23) };
        }
        if (init !== undefined) {
            let r;
            if (init !== null && init.cls === T.function && (kwargs === null || kwargs.size === 0)) {
                const na = args.length;
                const entry = init["c" + (na + 1)];
                if (typeof entry === "function") {
                    if (na === 0) r = entry.call(init, obj);
                    else if (na === 1) r = entry.call(init, obj, args[0]);
                    else if (na === 2) r = entry.call(init, obj, args[0], args[1]);
                    else if (na === 3) r = entry.call(init, obj, args[0], args[1], args[2]);
                    else if (na === 4) r = entry.call(init, obj, args[0], args[1], args[2], args[3]);
                    else {
                        const withSelf = [obj]; for (let i = 0; i < na; i++) withSelf.push(args[i]);
                        r = invoke(init, bindArgs(init, withSelf, kwargs));
                    }
                } else {
                    const withSelf = [obj]; for (let i = 0; i < na; i++) withSelf.push(args[i]);
                    r = invoke(init, bindArgs(init, withSelf, kwargs));
                }
            } else {
                const withSelf = [obj]; for (let i = 0; i < args.length; i++) withSelf.push(args[i]);
                // A Python __init__ is entered as `callmethod` does.
                r = init === null || init.cls !== T.function ? call(init, withSelf, kwargs)
                    : invoke(init, bindArgs(init, withSelf, kwargs));
            }
            if (r !== null) fail(TypeError, "__init__() should return None, not '" + typeOf(r).name + "'");
            // Cache direct keyword constructor `cls["k<na>:<names>"]` when `bindArgs`
            // just cached `init["k<na+1>:<names>"]` for a plain user class.
            if (cls.userClass === true && cls.cls === TypeType && !cls.isABC && kwargs !== null && kwargs.size > 0
                && plan.builtinBase === undefined && plan.newf === undefined && plan.alloc === undefined
                && init !== null && (init.cls === T.function || init.cls === T.builtin_function_or_method) && args.length + kwargs.size < MAX_DIRECT) {
                const kwNames = [];
                for (const k of kwargs.keys()) kwNames.push(k);
                const kwJoined = kwNames.join(",");
                const initKwKey = "k" + (args.length + 1) + ":" + kwJoined;
                if (typeof init[initKwKey] === "function") {
                    const ckey = "k" + args.length + ":" + kwJoined;
                    if (cls[ckey] === undefined) setCtorKwEntry(cls, ckey, init, initKwKey, args.length + kwargs.size);
                }
            }
        } else if (args.length || (kwargs !== null && kwargs.size)) {
            if (plan.newf === undefined) fail(TypeError, cls.name + "() takes no arguments");
        }
        return obj;
    }
    // Positional entries of classes (`cls.c<n>`, see `constructDefault`):
    // exactly the plain construction path, with the __init__ found then.
    function initReturned(r) { fail(TypeError, "__init__() should return None, not '" + typeOf(r).name + "'"); }
    // An instance's attribute storage (`vm::py_table::layout`, op 23).
    const ATTRS = __zipp_py_table;
    rt.attrs = ATTRS;
    function STR_SUB_CTOR1(a) {
        if (typeof a === "string") return { cls: this, pyval: a, dict: ATTRS(23) };
        return constructDefault(this, [a], null);
    }
    function ALLOC_CTOR0() {
        const o = this.ctorAlloc(this);
        if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23);
        return o;
    }
    const ALLOC_INIT_CTOR_ENTRY = [
        function () { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.c1(o); if (r !== null) initReturned(r); return o; },
        function (a) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.c2(o, a); if (r !== null) initReturned(r); return o; },
        function (a, b) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.c3(o, a, b); if (r !== null) initReturned(r); return o; },
        function (a, b, c) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.c4(o, a, b, c); if (r !== null) initReturned(r); return o; },
        function (a, b, c, d) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.c5(o, a, b, c, d); if (r !== null) initReturned(r); return o; },
    ];
    const ALLOC_BUILTIN_INIT_CTOR_ENTRY = [
        function () { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.code([o]); if (r !== null) initReturned(r); return o; },
        function (a) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.code([o, a]); if (r !== null) initReturned(r); return o; },
        function (a, b) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.code([o, a, b]); if (r !== null) initReturned(r); return o; },
        function (a, b, c) { const o = this.ctorAlloc(this); if (o.dict === undefined || o.dict === null) o.dict = ATTRS(23); const r = this.ctorInit.code([o, a, b, c]); if (r !== null) initReturned(r); return o; },
    ];
    const NEW_CTOR_ENTRY = [
        function () { return this.ctorNew.c1(this); },
        function (a) { return this.ctorNew.c2(this, a); },
        function (a, b) { return this.ctorNew.c3(this, a, b); },
        function (a, b, c) { return this.ctorNew.c4(this, a, b, c); },
        function (a, b, c, d) { return this.ctorNew.c5(this, a, b, c, d); },
        function (a, b, c, d, e) { return this.ctorNew.c6(this, a, b, c, d, e); },
        function (a, b, c, d, e, f) { return this.ctorNew.c7(this, a, b, c, d, e, f); },
        function (a, b, c, d, e, f, g) { return this.ctorNew.c8(this, a, b, c, d, e, f, g); },
    ];
    const NEW_INIT_CTOR_ENTRY = [
        function () { const o = this.ctorNew.c1(this); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c1(o); if (r !== null) initReturned(r); } return o; },
        function (a) { const o = this.ctorNew.c2(this, a); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c2(o, a); if (r !== null) initReturned(r); } return o; },
        function (a, b) { const o = this.ctorNew.c3(this, a, b); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c3(o, a, b); if (r !== null) initReturned(r); } return o; },
        function (a, b, c) { const o = this.ctorNew.c4(this, a, b, c); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c4(o, a, b, c); if (r !== null) initReturned(r); } return o; },
        function (a, b, c, d) { const o = this.ctorNew.c5(this, a, b, c, d); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c5(o, a, b, c, d); if (r !== null) initReturned(r); } return o; },
        function (a, b, c, d, e) { const o = this.ctorNew.c6(this, a, b, c, d, e); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c6(o, a, b, c, d, e); if (r !== null) initReturned(r); } return o; },
        function (a, b, c, d, e, f) { const o = this.ctorNew.c7(this, a, b, c, d, e, f); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c7(o, a, b, c, d, e, f); if (r !== null) initReturned(r); } return o; },
        function (a, b, c, d, e, f, g) { const o = this.ctorNew.c8(this, a, b, c, d, e, f, g); if (o !== null && typeof o === "object" && (o.cls === this || isInstance(o, this))) { const r = this.ctorInit.c8(o, a, b, c, d, e, f, g); if (r !== null) initReturned(r); } return o; },
    ];
    const CTOR_ENTRY = [
        function () { const obj = { cls: this, dict: ATTRS(23) }; const init = this.ctorInit; if (init !== null) { const r = init.c1(obj); if (r !== null) initReturned(r); } return obj; },
        function (a) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c2(obj, a); if (r !== null) initReturned(r); return obj; },
        function (a, b) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c3(obj, a, b); if (r !== null) initReturned(r); return obj; },
        function (a, b, c) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c4(obj, a, b, c); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c5(obj, a, b, c, d); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c6(obj, a, b, c, d, e); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c7(obj, a, b, c, d, e, f); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c8(obj, a, b, c, d, e, f, g); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c9(obj, a, b, c, d, e, f, g, h); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c10(obj, a, b, c, d, e, f, g, h, i); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c11(obj, a, b, c, d, e, f, g, h, i, j); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j, k) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c12(obj, a, b, c, d, e, f, g, h, i, j, k); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j, k, l) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c13(obj, a, b, c, d, e, f, g, h, i, j, k, l); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j, k, l, m) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c14(obj, a, b, c, d, e, f, g, h, i, j, k, l, m); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j, k, l, m, n) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c15(obj, a, b, c, d, e, f, g, h, i, j, k, l, m, n); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j, k, l, m, n, o) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c16(obj, a, b, c, d, e, f, g, h, i, j, k, l, m, n, o); if (r !== null) initReturned(r); return obj; },
        function (a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p) { const obj = { cls: this, dict: ATTRS(23) }; const r = this.ctorInit.c17(obj, a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p); if (r !== null) initReturned(r); return obj; },
    ];
    const EXC_ENTRY = [
        function () { const e = makeExc(this, []); e.context = null; return e; },
        function (a) { const e = makeExc(this, [a]); e.context = null; return e; },
        function (a, b) { const e = makeExc(this, [a, b]); e.context = null; return e; },
        function (a, b, c) { const e = makeExc(this, [a, b, c]); e.context = null; return e; },
    ];
    // The engine runs these itself for a call it would make of one (a
    // `PyCall` of an exception class: `vm::py_ops`), as `makeExc` would.
    R.EXCENTRY = EXC_ENTRY;
    function setExcEntry(cls, n) {
        if (cls.ctorInit !== rt.excInit) { clearCtorEntries(cls); cls.ctorInit = rt.excInit; }
        if (cls.ctorEntries === undefined || cls.ctorEntries === null) cls.ctorEntries = [];
        cls["c" + n] = EXC_ENTRY[n];
        cls.ctorEntries.push(n);
        noteFlagged(cls);
    }
    // What the emitter's inline construction (`PyNew`) checks a class's
    // `c<n>` against (one by one, for its call sites' compare), the record it
    // copies, and its `__init__` result check.
    R.CTORS = CTOR_ENTRY;
    for (let n = 0; n < CTOR_ENTRY.length; n++) R["CTOR" + n] = CTOR_ENTRY[n];
    R.INSTTMPL = { cls: null, dict: null };
    R.initret = initReturned;
    function setCtorEntry(cls, n, init) {
        if (cls.ctorInit !== init) { clearCtorEntries(cls); cls.ctorInit = init; }
        if (cls.ctorEntries === undefined || cls.ctorEntries === null) cls.ctorEntries = [];
        cls["c" + n] = CTOR_ENTRY[n];
        cls.ctorEntries.push(n);
        noteFlagged(cls);
    }
    function setSpecialCtorEntry(cls, n, fn, init) {
        if (cls.ctorInit !== init) { clearCtorEntries(cls); cls.ctorInit = init; }
        if (cls.ctorEntries === undefined || cls.ctorEntries === null) cls.ctorEntries = [];
        cls["c" + n] = fn;
        cls.ctorEntries.push(n);
        noteFlagged(cls);
    }
    function setAllocCtorEntry(cls, n, alloc, init, fn) {
        if (cls.ctorAlloc !== alloc || cls.ctorInit !== init) { clearCtorEntries(cls); cls.ctorAlloc = alloc; cls.ctorInit = init; }
        if (cls.ctorEntries === undefined || cls.ctorEntries === null) cls.ctorEntries = [];
        cls["c" + n] = fn;
        cls.ctorEntries.push(n);
        noteFlagged(cls);
    }
    function setNewCtorEntry(cls, n, newf, init, fn) {
        if (cls.ctorNew !== newf || cls.ctorInit !== init) { clearCtorEntries(cls); cls.ctorNew = newf; cls.ctorInit = init; }
        if (cls.ctorEntries === undefined || cls.ctorEntries === null) cls.ctorEntries = [];
        cls["c" + n] = fn;
        cls.ctorEntries.push(n);
        noteFlagged(cls);
    }
    function setCtorKwEntry(cls, ckey, init, initKwKey, argc) {
        if (cls.ctorInit !== init) { clearCtorEntries(cls); cls.ctorInit = init; }
        if (cls.ctorEntries === undefined || cls.ctorEntries === null) cls.ctorEntries = [];
        if (cls.ctorKwKeys === undefined || cls.ctorKwKeys === null) cls.ctorKwKeys = [];
        cls[ckey] = makeCtorKwEntry(initKwKey, argc);
        cls.ctorKwKeys.push(ckey);
        noteFlagged(cls);
    }
    function clearCtorEntries(cls) {
        cls.ver++;
        cls.ctorNew = null;
        cls.ctorAlloc = null;
        const set = cls.ctorEntries;
        if (set !== undefined && set !== null) {
            for (let i = 0; i < set.length; i++) cls["c" + set[i]] = undefined;
            cls.ctorEntries = null;
        }
        const kw = cls.ctorKwKeys;
        if (kw !== undefined && kw !== null) {
            for (let i = 0; i < kw.length; i++) cls[kw[i]] = undefined;
            cls.ctorKwKeys = null;
        }
    }
    // What `constructDefault` needs to know about a class, cached with its
    // attribute lookups (`lcache`); a change to `__init__` or `__new__`
    // anywhere in its MRO drops it (`forgetName`).
    function ctorPlan(cls) {
        let cache = cls.lcache;
        if (cache === undefined || cls.lepoch !== typeEpoch) { cache = cls.lcache = new Map(); cls.lepoch = typeEpoch; }
        let plan = cache.get(CTOR_PLAN);
        if (plan !== undefined) return plan;
        const newf = lookupType(cls, "__new__"), init = lookupType(cls, "__init__");
        let alloc;
        for (const c of cls.mro) { alloc = rt.allocators.get(c); if (alloc !== undefined) break; }
        plan = { ctor: cls.enumData !== undefined ? rt.enumCall : rt.constructors.get(cls),
            builtinBase: newf !== undefined && newf !== null ? newf.builtinBase : undefined,
            newf: newf !== undefined && newf !== ObjectType.dict.get("__new__") ? newf : undefined,
            init: init !== undefined && init !== ObjectType.dict.get("__init__") ? init : undefined,
            alloc: alloc };
        cache.set(CTOR_PLAN, plan);
        return plan;
    }
    rt.construct = construct;
    // `base.__new__(cls, *args)` for an immutable builtin base: the builtin's
    // constructor, re-classed (containers) or boxed (int/float/str).
    rt.builtinNew = function (cls, base, args, kwargs) {
        if (!isType(cls)) fail(TypeError, base.name + ".__new__(X): X is not a type object (" + typeOf(cls).name + ")");
        if (!isSubclass(cls, base)) fail(TypeError, base.name + ".__new__(" + cls.name + "): " + cls.name + " is not a subtype of " + base.name);
        const v = rt.constructors.get(base)(args, kwargs, cls);
        if (cls === base) return v;
        if (v === null || typeof v !== "object") return { cls: cls, pyval: v, dict: ATTRS(23) };
        if (v.cls !== cls) v.cls = cls;
        if (v.dict === undefined || v.dict === null) v.dict = ATTRS(23);
        return v;
    };
    rt.constructors = new Map();          // builtin type -> (args, kwargs, cls) => value
    rt.newAttrs = function () { return ATTRS(23); };
    rt.allocInstance = function (cls) {
        // A subclass of a builtin container inherits its storage.
        for (const c of cls.mro) {
            const alloc = rt.allocators.get(c);
            if (alloc !== undefined) { const o = alloc(cls); o.dict = ATTRS(23); return o; }
        }
        return { cls: cls, dict: ATTRS(23) };
    };
    rt.allocators = new Map();

    // ---- names -------------------------------------------------------------------------------
    R.cell = function (v) { return { v: v }; };
    R.gload = function (g, name) {
        const v = g.get(name);
        if (v !== undefined) return v;
        const b = rt.builtins.get(name);
        if (b !== undefined) return b;
        if (name === "__builtins__") return R.import("builtins", g);
        const e = makeExc(E.NameError, ["name '" + name + "' is not defined"]);
        e.dict.set("name", name);
        throw e;
    };
    R.gstore = function (g, name, v) { g.set(name, v); return null; };
    R.gdel = function (g, name) { if (!g.delete(name)) fail(E.NameError, "name '" + name + "' is not defined"); return null; };
    R.newns = function () { return new Map(); };
    R.nsinit = function (ns, name, qualname, module) { ns.set("__module__", module); ns.set("__qualname__", qualname); return null; };
    // A class body's namespace is a Map; one that must see its names stored
    // (an enumeration's, or what a metaclass's `__prepare__` returned) has
    // `store`, and `load` when it answers for them too.
    R.nsload = function (ns, g, name) {
        const v = ns.load === undefined ? ns.get(name) : ns.load(name);
        if (v !== undefined) return v;
        return R.gload(g, name);
    };
    R.nsstore = function (ns, name, v) { if (ns.store === undefined) ns.set(name, v); else ns.store(name, v); return null; };
    R.annotate = function (container, name, value) {
        let ann = container.get("__annotations__");
        if (ann === undefined) { ann = rt.dict(); container.set("__annotations__", ann); }
        rt.dictSet(ann, name, value);
        return null;
    };
    R.nsdel = function (ns, name) {
        if (!ns.delete(name)) fail(E.NameError, "name '" + name + "' is not defined");
        if (ns.mapping !== undefined) rt.delitem(ns.mapping, name);
        return null;
    };
    // The body's names go to the mapping `__prepare__` made as well.
    function useMapping(ns, mapping) {
        const put = (name, v) => { ns.set(name, v); rt.setitem(mapping, name, v); };
        for (const [k, v] of Array.from(ns)) put(k, v);
        ns.mapping = mapping;
        ns.store = put;
        ns.load = (name) => { try { return rt.getitem(mapping, name); } catch (e) { if (!isInstance(e, E.KeyError)) throw e; return undefined; } };
    }

    // ---- classes -----------------------------------------------------------------------------------
    // `type.__new__(metaclass, name, bases, namespace, **kw)`: the class
    // object itself. `ns` is the body's Map or a dict; `kw` are the class
    // keywords, handed on to `__init_subclass__`.
    rt.makeClass = function (metaclass, name, bases, ns, kw) {
        if (typeof name !== "string") fail(TypeError, "type.__new__() argument 1 must be str, not " + typeOf(name).name);
        if (bases !== null && typeof bases === "object" && bases.items !== undefined) bases = bases.items;
        else if (!Array.isArray(bases)) fail(TypeError, "type.__new__() argument 2 must be tuple, not " + typeOf(bases).name);
        if (!(ns instanceof Map)) ns = rt.mapFromDict(rt.asDict(ns, "type.__new__() argument 3 must be dict, not " + typeOf(ns).name));
        for (const b of bases) if (!isType(b)) fail(TypeError, "bases must be types");
        const cls = newType(name, bases.slice(), ns, ns.get("__module__") || "main");
        cls.cls = metaclass;
        // Instances always carry a Map dict: the inline caches may serve them.
        // A metaclass's instances are classes, which never take that path.
        cls.userClass = !isSubclass(cls, TypeType);
        cls.qualname = ns.get("__qualname__") || name;
        // __slots__: instances of an all-slotted hierarchy accept only those names.
        const slots = ns.get("__slots__");
        if (slots !== undefined) {
            const names = typeof slots === "string" ? [slots] : rt.drain(slots).map((s) => { if (typeof s !== "string") fail(TypeError, "__slots__ items must be strings, not '" + typeOf(s).name + "'"); return s; });
            // A private name is the class's own, as in its methods.
            const owner = name.replace(/^_+/, "");
            if (owner !== "") names.forEach((s, i) => { if (s.startsWith("__") && !s.endsWith("__")) names[i] = "_" + owner + s; });
            const all = new Set(names);
            let sealed = true;
            for (const b of bases) {
                if (b === ObjectType || rt.constructors.has(b)) continue;
                if (b.slots === undefined || !b.noDict) sealed = false;
                if (b.slots !== undefined) for (const s of b.slots) all.add(s);
            }
            cls.slots = all;
            cls.noDict = sealed && !all.has("__dict__");
        } else {
            for (const b of bases) if (b.slots !== undefined) cls.slots = new Set(b.slots);
            cls.noDict = false;
        }
        for (const b of bases) if (b.isABC) cls.isABC = true;
        // Functions named __new__ are implicitly static methods.
        const nw = ns.get("__new__");
        if (nw !== undefined && nw !== null && typeof nw === "object" && nw.cls === T.function) ns.set("__new__", { cls: T.staticmethod, func: nw });
        for (const implicit of ["__init_subclass__", "__class_getitem__"]) {
            const f = ns.get(implicit);
            if (f !== undefined && f !== null && typeof f === "object" && f.cls === T.function) ns.set(implicit, { cls: T.classmethod, func: f });
        }
        for (const b of bases) if (b.enumData !== undefined) { rt.enumFinish(cls, ns, kw); break; }
        // Descriptors learn their attribute name.
        for (const [k, v] of ns) {
            if (v === null || typeof v !== "object" || v.cls === undefined || v.isType) continue;
            const sn = lookupType(typeOf(v), "__set_name__");
            if (sn !== undefined) call(descrGet(sn, v, typeOf(v)), [cls, k], null);
        }
        // The nearest base's __init_subclass__ (a classmethod) sees the class keywords.
        for (let i = 1; i < cls.mro.length; i++) {
            const hook = cls.mro[i].dict.get("__init_subclass__");
            if (hook === undefined) continue;
            if (hook !== ObjectType.dict.get("__init_subclass__")) call(descrGet(hook.cls === T.classmethod ? hook : { cls: T.classmethod, func: hook }, null, cls), [], kw);
            else if (kw !== null && kw.size) fail(TypeError, cls.name + ".__init_subclass__() takes no keyword arguments");
            break;
        }
        return cls;
    };
    R.buildclass = function (bodyFn, ns, name, bases, kwargs) {
        let metaclass = null, kw = null;
        if (kwargs !== null && kwargs.size) {
            for (const [k, v] of kwargs) {
                if (k === "metaclass") metaclass = v;
                else { if (kw === null) kw = new Map(); kw.set(k, v); }
            }
        }
        // PEP 560: resolve non-type bases via __mro_entries__ and record __orig_bases__.
        let origBases = null;
        const resolved = [];
        const rawTuple = tuple(bases.slice());
        for (let i = 0; i < bases.length; i++) {
            const b = bases[i];
            if (!isType(b)) {
                const me = lookupType(typeOf(b), "__mro_entries__");
                if (me !== undefined) {
                    if (origBases === null) origBases = bases.slice();
                    const entries = call(descrGet(me, b, typeOf(b)), [rawTuple], null);
                    for (const e of rt.drain(entries)) {
                        if (!isType(e)) fail(TypeError, "bases must be types");
                        resolved.push(e);
                    }
                    continue;
                }
                fail(TypeError, "bases must be types");
            }
            resolved.push(b);
        }
        if (origBases !== null && !ns.has("__orig_bases__")) ns.set("__orig_bases__", tuple(origBases));
        bases = resolved;
        // The metaclass: explicit, else the most derived metaclass of the bases.
        if (metaclass === null) {
            metaclass = TypeType;
            for (const b of bases) {
                const m = b.cls || TypeType;
                if (isSubclass(m, metaclass)) metaclass = m;
                else if (!isSubclass(metaclass, m)) fail(TypeError, "metaclass conflict: the metaclass of a derived class must be a (non-strict) subclass of the metaclasses of all its bases");
            }
        }
        const prep = bodyFn === null || metaclass === TypeType || !isType(metaclass) ? undefined : lookupType(metaclass, "__prepare__");
        if (prep !== undefined && prep !== TypeType.dict.get("__prepare__")) {
            const mapping = call(descrGet(prep, null, metaclass), [name, tuple(bases.slice())], kw);
            if (rt.lookupType(typeOf(mapping), "__getitem__") === undefined) fail(TypeError, metaclass.name + ".__prepare__() must return a mapping, not " + typeOf(mapping).name);
            useMapping(ns, mapping);
        } else if (bodyFn !== null) {
            for (const b of bases) if (b.enumData !== undefined) { rt.enumBody(ns, name, bases); break; }
        }
        // The body runs with its namespace as the only argument and returns
        // its `__class__` cell, or None.
        const cell = bodyFn === null ? null : prepare(bodyFn, [], null).self.code(ns);
        if (ns.mapping !== undefined && ns.has("__annotations__")) rt.setitem(ns.mapping, "__annotations__", ns.get("__annotations__"));
        let cls;
        if (metaclass === TypeType) cls = rt.makeClass(TypeType, name, bases, ns, kw);
        else cls = call(metaclass, [name, tuple(bases.slice()), ns.mapping !== undefined ? ns.mapping : rt.dictFromMap(ns)], kw);
        if (cell !== null && typeof cell === "object" && "v" in cell) cell.v = cls;
        return cls;
    };
    rt.buildclass = R.buildclass;
    // ---- with statements ----------------------------------------------------------------------------
    R.withenter = function (mgr) {
        const t = typeOf(mgr);
        const enter = lookupType(t, "__enter__"), exit = lookupType(t, "__exit__");
        if (enter === undefined) fail(TypeError, "'" + t.name + "' object does not support the context manager protocol");
        if (exit === undefined) fail(TypeError, "'" + t.name + "' object does not support the context manager protocol (missed __exit__ method)");
        return [descrGet(exit, mgr, t), call(descrGet(enter, mgr, t), [], null)];
    };
    R.withexit = function (exit, e, line) {
        const exc = normexc(e);
        if (exc.tbline === -1) exc.tbline = line;
        // __exit__ runs while `exc` is being handled: it is the context of
        // anything __exit__ raises.
        excStack.push(exc);
        let r;
        try { r = call(exit, [typeOf(exc), exc, null], null); } finally { excStack.pop(); }
        if (!rt.truth(r)) throw e;
        return null;
    };
    R.withexitnormal = function (exit) { call(exit, [null, null, null], null); return null; };
    R.superof = function (cls, self) {
        // `super()` in a metaclass method: `self` is a class that is an
        // INSTANCE of `cls`, so the MRO walked is that of its metaclass.
        const objtype = isType(self) && isSubclass(self, cls) ? self : typeOf(self);
        return { cls: T.super, type: cls, obj: self, objtype: objtype };
    };
    rt.superAttr = function (sup, name) {
        const mro = sup.objtype.mro;
        const start = mro.indexOf(sup.type) + 1;
        for (let i = start; i < mro.length; i++) {
            const v = mro[i].dict.get(name);
            if (v !== undefined) return descrGet(v, isType(sup.obj) && sup.obj === sup.objtype ? null : sup.obj, sup.objtype);
        }
        fail(E.AttributeError, "'super' object has no attribute '" + name + "'");
    };

    // ---- iteration ----------------------------------------------------------------------------------
    // A class-level dunder (a classmethod such as Enum.__iter__), bound to the
    // class: the nearest classmethod on the MRO. An instance method of the
    // same name nearer the class (Flag.__iter__) serves the instances and
    // does not hide it.
    function classDunder(t, name) {
        for (const c of t.mro) {
            const m = c.dict.get(name);
            if (m !== undefined && m !== null && typeof m === "object" && m.cls === T.classmethod) return bound(m.func, t);
        }
        return undefined;
    }
    rt.classDunder = classDunder;
    function listIterNext() {
        const i = this.i;
        if (i >= 0 && i < this.seq.items.length) {
            this.i = i + 1;
            return this.seq.items[i];
        }
        this.i = -1;
        return STOP;
    }
    let LIST_ITER_NEXT = listIterNext;
    try { if (typeof __zipp_py_gen === "function") LIST_ITER_NEXT = __zipp_py_gen; } catch (e) { LIST_ITER_NEXT = listIterNext; }
    let STR_ITER_STEP = null;
    try { if (typeof __zipp_py_iter === "function") STR_ITER_STEP = __zipp_py_iter; } catch (e) { STR_ITER_STEP = null; }
    function strIterFallback() {
        const s = this.a, i = this.i;
        if (i >= s.length) return STOP;
        const cp = s.codePointAt(i);
        const ch = String.fromCodePoint(cp);
        this.i = i + ch.length;
        return ch;
    }
    function makeStrIter(s) {
        return STR_ITER_STEP !== null
            ? { cls: T.iterator, next: STR_ITER_STEP, jnext: strIterFallback, kind: 5, a: s, i: 0, b: null }
            : { cls: T.iterator, next: stringIter(s) };
    }
    // Structural iteration for the builtin containers and their subclasses.
    function baseIter(v) {
        if (typeof v === "string") return makeStrIter(v);
        // An exhausted list iterator stays exhausted when the list grows.
        if (v.items !== undefined && (isInstance(v, T.list) || isInstance(v, T.tuple))) return { cls: T.list_iterator, seq: v, i: 0, next: LIST_ITER_NEXT };
        if (v.map !== undefined && isInstance(v, T.dict)) return rt.dictKeyIter(v);
        if (v.map !== undefined) return rt.setIter(v);
        if (v.pyval !== undefined) return baseIter(v.pyval);
        if (isInstance(v, T.range)) return rangeIter(v);
        if (rt.isBytes(v)) { let i = 0; return { cls: T.iterator, next: () => i < v.items.length ? BigInt(v.items[i++]) : STOP }; }
        fail(TypeError, "'" + typeOf(v).name + "' object is not iterable");
    }
    rt.baseIter = baseIter;
    function iter(v) {
        if (typeof v === "string") return makeStrIter(v);
        if (v !== null && typeof v === "object") {
            const c = v.cls;
            if (c === T.list || c === T.tuple) return { cls: T.list_iterator, seq: v, i: 0, next: LIST_ITER_NEXT };
            if (c !== undefined && c.userClass === true) {
                let m = c._iterM;
                if (m === undefined) {
                    const found = lookupType(c, "__iter__");
                    m = found === undefined ? MISSING_ATTR : found;
                    c._iterM = m;
                    if (c.flagged !== true) noteFlagged(c);
                }
                if (m !== MISSING_ATTR) {
                    if (m.isBase) return baseIter(v);
                    const it = m.cls === T.function && m.c1 !== undefined ? m.c1(v) : call(descrGet(m, v, c), [], null);
                    if (it !== null && typeof it === "object" && it.next !== undefined) return it;
                    return { cls: T.iterator, next: () => { const n = callMethod(it, "__next__", []); return n; }, wrapped: it };
                }
                const gi = typeMethod(v, "__getitem__");
                if (gi !== undefined && !gi.isBase) {
                    let i = 0n;
                    return { cls: T.iterator, next: () => {
                        try { return call(descrGet(gi, v, c), [i++], null); }
                        catch (e) { if (e && e.cls === E.IndexError) return STOP; throw e; }
                    } };
                }
                fail(TypeError, "'" + typeOf(v).name + "' object is not iterable");
            }
            if (c === T.generator || c === T.iterator || c === T.list_iterator) return v;
            if (c === T.dict) return rt.dictKeyIter(v);
            if (c === T.set || c === T.frozenset) return rt.setIter(v);
            if (c === T.dict_keys || c === T.dict_values || c === T.dict_items) return v.iter();
            if (c === T.range) return rangeIter(v);
            if (c === T.enumerate || c === T.zip || c === T.map || c === T.filter || c === T.reversed) return v;
            if (c === T.bytes) return baseIter(v);
            if (v.isType) {
                const m = classDunder(v, "__iter__");
                if (m !== undefined) return iter(call(m, [], null));
            }
            let m;
            if (c !== undefined) {
                m = c._iterM;
                if (m === undefined) {
                    const found = lookupType(c, "__iter__");
                    m = found === undefined ? MISSING_ATTR : found;
                    c._iterM = m;
                    if (c.flagged !== true) noteFlagged(c);
                }
                if (m === MISSING_ATTR) m = undefined;
            } else {
                m = typeMethod(v, "__iter__");
            }
            if (m !== undefined) {
                if (m.isBase) return baseIter(v);
                const it = m.cls === T.function && m.c1 !== undefined ? m.c1(v) : call(descrGet(m, v, c), [], null);
                if (it !== null && typeof it === "object" && it.next !== undefined) return it;
                return { cls: T.iterator, next: () => { const n = callMethod(it, "__next__", []); return n; }, wrapped: it };
            }
            const gi = typeMethod(v, "__getitem__");
            if (gi !== undefined && !gi.isBase) {
                let i = 0n;
                return { cls: T.iterator, next: () => {
                    try { return call(descrGet(gi, v, c), [i++], null); }
                    catch (e) { if (e && e.cls === E.IndexError) return STOP; throw e; }
                } };
            }
        }
        fail(TypeError, "'" + typeOf(v).name + "' object is not iterable");
    }
    function stringIter(s) {
        let i = 0;
        return () => {
            if (i >= s.length) return STOP;
            const cp = s.codePointAt(i); const ch = String.fromCodePoint(cp); i += ch.length; return ch;
        };
    }
    function rangeIter(r) {
        let v = r.start;
        return { cls: T.iterator, next: () => {
            if (r.step > 0n ? v >= r.stop : v <= r.stop) return STOP;
            const out = v; v += r.step; return out;
        } };
    }
    // One step: the next value or the STOP sentinel. Python-level
    // StopIteration raised by a __next__ becomes STOP. A generator never
    // lets one out (PEP 479, see makeGenerator), so only wrapped user
    // iterators pay for the handler.
    function fornext(it) {
        if (it.next !== undefined) {
            if (it.wrapped === undefined) return it.next();
            try { return it.next(); }
            catch (e) { if (e !== null && typeof e === "object" && e.cls === E.StopIteration) return STOP; throw e; }
        }
        fail(TypeError, "'" + typeOf(it).name + "' object is not an iterator");
    }
    R.iter = iter; R.fornext = fornext; rt.iter = iter; rt.fornext = fornext;
    // Whether iter() failing on `v` means it is not iterable at all (rather
    // than a TypeError raised by its own __iter__).
    function isIterable(v) {
        if (typeof v === "string") return true;
        if (v === null || typeof v !== "object") return false;
        if (v.next !== undefined || v.iter !== undefined) return true;
        return typeMethod(v, "__iter__") !== undefined || typeMethod(v, "__getitem__") !== undefined || (v.isType === true && classDunder(v, "__iter__") !== undefined);
    }
    rt.isIterable = isIterable;
    R.unpack = function (v, count, star) {
        // An exact list or tuple of the right length needs no iterator (the
        // emitter only reads the result). A list is copied: storing the first
        // target can run user code that mutates it before the next is read.
        if (star < 0 && v !== null && typeof v === "object" && v.items !== undefined && v.items.length === count) {
            if (v.cls === T.tuple) return v.items;
            if (v.cls === T.list) return v.items.slice();
        }
        let it;
        try { it = iter(v); }
        catch (e) {
            if (isExcOf(e, TypeError) && !isIterable(v)) fail(TypeError, "cannot unpack non-iterable " + typeOf(v).name + " object");
            throw e;
        }
        const items = [];
        if (star < 0) {
            for (let i = 0; i <= count; i++) {
                const x = fornext(it);
                if (x === STOP) {
                    if (i !== count) fail(ValueError, "not enough values to unpack (expected " + count + ", got " + i + ")");
                    return items;
                }
                if (i === count) fail(ValueError, "too many values to unpack (expected " + count + ")");
                items.push(x);
            }
        }
        for (;;) { const x = fornext(it); if (x === STOP) break; items.push(x); }
        const after = count - star - 1;
        if (items.length < count - 1) fail(ValueError, "not enough values to unpack (expected at least " + (count - 1) + ", got " + items.length + ")");
        const out = items.slice(0, star);
        out.push(list(items.slice(star, items.length - after)));
        for (let i = items.length - after; i < items.length; i++) out.push(items[i]);
        return out;
    };
    // ---- match statement ---------------------------------------------------------------------
    // The emitter compiles patterns to tests over these helpers; each returns
    // the sub-values to match next, or null when the subject does not match.
    R.meq = function (subject, value) { return rt.eq(subject, value); };
    function sequenceItems(subject) {
        if (subject === null || typeof subject !== "object") return null;
        if (subject.items !== undefined && Array.isArray(subject.items) && !rt.isBytes(subject)) return subject.items;
        if (isInstance(subject, T.range)) return rt.drain(subject);
        return null;
    }
    R.mseq = function (subject, n, star) {
        const items = sequenceItems(subject);
        if (items === null) return null;
        if (star < 0) return items.length === n ? items : null;
        if (items.length < n - 1) return null;
        const out = [];
        for (let i = 0; i < star; i++) out.push(items[i]);
        const tail = n - 1 - star;
        out.push(R.list(items.slice(star, items.length - tail)));
        for (let i = items.length - tail; i < items.length; i++) out.push(items[i]);
        return out;
    };
    function isMapping(subject) {
        if (subject === null || typeof subject !== "object") return false;
        if (subject.map !== undefined && isInstance(subject, T.dict)) return true;
        return !subject.isType && typeMethod(subject, "keys") !== undefined && typeMethod(subject, "__getitem__") !== undefined;
    }
    R.mmap = function (subject, keys) {
        if (!isMapping(subject)) return null;
        const isDict = subject.map !== undefined && isInstance(subject, T.dict);
        const out = [];
        for (const k of keys) {
            if (isDict) { const v = rt.dictGet(subject, k); if (v === undefined) return null; out.push(v); }
            else { if (!rt.contains(subject, k)) return null; out.push(rt.getitem(subject, k)); }
        }
        return out;
    };
    R.mrest = function (subject, keys) {
        const out = rt.dict();
        const skip = new Set(); for (const k of keys) skip.add(rt.keyOf(k));
        if (subject.map !== undefined && isInstance(subject, T.dict)) {
            for (const [k, v] of rt.dictEntries(subject)) if (!skip.has(rt.keyOf(k))) rt.dictSet(out, k, v);
        } else {
            for (const k of rt.drain(callMethod(subject, "keys", []))) if (!skip.has(rt.keyOf(k))) rt.dictSet(out, k, rt.getitem(subject, k));
        }
        return out;
    };
    R.mattr = function (subject, name) {
        try { return getattr(subject, name, UNBOUND); }
        catch (e) { if (e !== null && typeof e === "object" && isInstance(e, E.AttributeError)) return UNBOUND; throw e; }
    };
    R.mcls = function (subject, cls, npos) {
        if (!isType(cls)) fail(TypeError, "called match pattern must be a class");
        if (!rt.isinstanceCheck(subject, cls)) return null;
        if (npos === 0) return [];
        let names = lookupType(cls, "__match_args__");
        if (names === undefined) names = lookupType(cls, "_fields");
        if (names === undefined) {
            // Builtin types (and their subclasses) match the whole subject.
            for (const t of [T.bool, T.bytes, T.dict, T.float, T.frozenset, T.int, T.list, T.set, T.str, T.tuple]) {
                if (isSubclass(cls, t)) {
                    if (npos > 1) fail(TypeError, cls.name + "() accepts 1 positional sub-pattern (" + npos + " given)");
                    return [subject];
                }
            }
            fail(TypeError, cls.name + "() accepts 0 positional sub-patterns (" + npos + " given)");
        }
        if (names === null || typeof names !== "object" || names.cls !== T.tuple) fail(TypeError, cls.name + ".__match_args__ must be a tuple (got " + typeOf(names).name + ")");
        const items = names.items;
        if (npos > items.length) fail(TypeError, cls.name + "() accepts " + items.length + " positional sub-pattern" + (items.length === 1 ? "" : "s") + " (" + npos + " given)");
        const out = [];
        for (let i = 0; i < npos; i++) {
            const name = items[i];
            if (typeof name !== "string") fail(TypeError, "__match_args__ elements must be strings (got " + typeOf(name).name + ")");
            const v = R.mattr(subject, name);
            if (v === UNBOUND) return null;
            out.push(v);
        }
        return out;
    };
    // The counted `for i in range(...)` loop: only for the builtin itself.
    R.rangecheck = function (f) { return f === T.range; };
    R.rangeargs = function (args) {
        const r = rt.construct(T.range, args, null);
        return [r.start, r.stop, r.step, r.step > 0n];
    };
    R.accumulate = function (acc, v) {
        if (acc.cls === T.list) acc.items.push(v); else rt.setAdd(acc, v);
        return null;
    };
    R.genreturned = function (it) { return it.returned === undefined ? null : it.returned; };

    // ---- generators ----------------------------------------------------------------------------------
    // The protocol lives in four shared functions called as members of the
    // generator record (`g.next()`), so creating a generator allocates one
    // object. `returned` holds the return value only for the step that
    // finished the generator (a later next() has no value, as in CPython).
    function isExcOf(e, cls) { return e !== null && typeof e === "object" && e.cls !== undefined && e.cls.mro !== undefined && e.cls.mro.indexOf(cls) >= 0; }
    // PEP 479: a StopIteration escaping the body becomes a RuntimeError.
    function genEscape(g, e) {
        g.running = false; g.done = true; g.returned = null;
        if (!isExcOf(e, E.StopIteration)) return e;
        const err = makeExc(E.RuntimeError, ["generator raised StopIteration"]);
        err.cause = e; err.context = e; err.suppress = true;
        return err;
    }
    function genFinish(g, r) {
        g.running = false; g.done = true;
        g.returned = r.value === undefined ? null : r.value;
    }
    // One resumption. The exceptions a generator is handling are its own
    // frame's state: they go back on the current-exception stack (above the
    // caller's) while it runs, and whatever is still pushed when it yields
    // is taken off again and kept for the next resumption, so the caller's
    // sys.exc_info() and __context__ never see them. `throwing` raises `v`
    // at the paused yield, where it chains to the generator's own exception.
    function genStep(g, throwing, v) {
        const depth = excStack.length, saved = g.excs;
        if (saved !== null) { g.excs = null; for (let i = 0; i < saved.length; i++) excStack.push(saved[i]); }
        if (throwing && v !== null && typeof v === "object") { const cur = rt.currentExc(); if (cur !== null && cur !== v) v.context = cur; }
        let r;
        try { r = throwing ? g.js.throw(v) : g.js.next(v); }
        catch (e) { excStack.length = depth; throw genEscape(g, e); }
        if (!r.done && excStack.length > depth) g.excs = excStack.splice(depth);
        else excStack.length = depth;
        return r;
    }
    // `genStep(g, false, undefined)` written out: this is every `for` step.
    function genNext() {
        const g = this;
        if (g.done) { g.returned = null; return STOP; }
        if (g.running) fail(ValueError, "generator already executing");
        g.running = true; g.started = true;
        const depth = excStack.length, saved = g.excs;
        if (saved !== null) { g.excs = null; for (let i = 0; i < saved.length; i++) excStack.push(saved[i]); }
        let r;
        try { r = g.js.next(undefined); }
        catch (e) { excStack.length = depth; throw genEscape(g, e); }
        if (!r.done && excStack.length > depth) g.excs = excStack.splice(depth);
        else if (excStack.length !== depth) excStack.length = depth;
        if (r.done) { genFinish(g, r); return STOP; }
        g.running = false;
        return r.value;
    }
    function genSend(v) {
        const g = this;
        if (g.running) fail(ValueError, "generator already executing");
        if (g.done) { g.returned = null; throw makeExc(E.StopIteration, []); }
        if (!g.started && v !== null) fail(TypeError, "can't send non-None value to a just-started generator");
        g.running = true; g.started = true;
        const r = genStep(g, false, v);
        if (r.done) { genFinish(g, r); throw makeExc(E.StopIteration, g.returned === null ? [] : [g.returned]); }
        g.running = false;
        return r.value;
    }
    function genThrow(exc) {
        const g = this;
        if (g.running) fail(ValueError, "generator already executing");
        if (g.done) throw exc;
        g.running = true; g.started = true;
        const r = genStep(g, true, exc);
        if (r.done) { genFinish(g, r); throw makeExc(E.StopIteration, g.returned === null ? [] : [g.returned]); }
        g.running = false;
        return r.value;
    }
    // close(): GeneratorExit raised at the paused yield. Returning (or letting
    // GeneratorExit out) closes it; yielding again is an error; any other
    // exception propagates.
    function genClose() {
        const g = this;
        if (g.done) return null;
        if (g.running) fail(ValueError, "generator already executing");
        if (!g.started) { g.done = true; g.js.return(undefined); return null; }
        g.running = true;
        let r;
        try { r = genStep(g, true, makeExc(E.GeneratorExit, [])); }
        catch (e) {
            if (isExcOf(e, E.GeneratorExit)) return null;
            throw e;
        }
        g.running = false;
        if (!r.done) fail(E.RuntimeError, "generator ignored GeneratorExit");
        g.done = true; g.returned = null;
        return r.value === undefined ? null : r.value;
    }
    // In a Python program `next` is the engine's native form of genNext
    // (`vm::py_gen`, `__zipp_py_gen`): it resumes a plain suspended
    // generator itself and calls genNext (`grt[0]`) for every other state.
    // `grt` is what it needs of this runtime, shared by every record.
    let GEN_NEXT = genNext;
    try { if (typeof __zipp_py_gen === "function") { GEN_NEXT = __zipp_py_gen; rt.NATIVE_GEN_NEXT = __zipp_py_gen; } } catch (e) { GEN_NEXT = genNext; }
    const GEN_RT = [genNext, excStack, STOP, genEscape];
    rt.makeGenerator = function (jsgen, f) {
        return { cls: T.generator, js: jsgen, done: false, started: false, running: false, returned: null, excs: null,
            name: f.name, qualname: f.qualname, next: GEN_NEXT, send: genSend, throwIn: genThrow, close: genClose, grt: GEN_RT };
    };
    R.GENENTRY = GEN_ENTRY;
    R.MAKEGEN = rt.makeGenerator;
    R.GENTMPL = rt.makeGenerator(null, { name: "", qualname: "" });

    // ---- coroutines & async generators (PEP 492 / 525) --------------------------------------
    function coroEscape(c, e) {
        c.running = false; c.done = true; c.returned = null;
        if (!isExcOf(e, E.StopIteration)) return e;
        const err = makeExc(E.RuntimeError, ["coroutine raised StopIteration"]);
        err.cause = e; err.context = e; err.suppress = true;
        return err;
    }
    function coroStep(c, throwing, v) {
        const depth = excStack.length, saved = c.excs;
        if (saved !== null) { c.excs = null; for (let i = 0; i < saved.length; i++) excStack.push(saved[i]); }
        if (throwing && v !== null && typeof v === "object") { const cur = rt.currentExc(); if (cur !== null && cur !== v) v.context = cur; }
        let r;
        try { r = throwing ? c.js.throw(v) : c.js.next(v); }
        catch (e) { excStack.length = depth; throw coroEscape(c, e); }
        if (!r.done && excStack.length > depth) c.excs = excStack.splice(depth);
        else excStack.length = depth;
        return r;
    }
    function coroNext() {
        const c = this;
        if (c.running) fail(E.RuntimeError, "coroutine is being awaited already");
        if (c.done) fail(E.RuntimeError, "cannot reuse already awaited coroutine");
        c.running = true; c.started = true;
        const r = coroStep(c, false, undefined);
        if (r.done) { genFinish(c, r); return STOP; }
        c.running = false;
        return r.value;
    }
    function coroSend(v) {
        const c = this;
        if (c.running) fail(E.RuntimeError, "coroutine is being awaited already");
        if (c.done) fail(E.RuntimeError, "cannot reuse already awaited coroutine");
        if (!c.started && v !== null) fail(TypeError, "can't send non-None value to a just-started coroutine");
        c.running = true; c.started = true;
        const r = coroStep(c, false, v);
        if (r.done) { genFinish(c, r); throw makeExc(E.StopIteration, c.returned === null ? [] : [c.returned]); }
        c.running = false;
        return r.value;
    }
    function coroThrow(exc) {
        const c = this;
        if (c.running) fail(E.RuntimeError, "coroutine is being awaited already");
        if (c.done) fail(E.RuntimeError, "cannot reuse already awaited coroutine");
        c.running = true; c.started = true;
        const r = coroStep(c, true, exc);
        if (r.done) { genFinish(c, r); throw makeExc(E.StopIteration, c.returned === null ? [] : [c.returned]); }
        c.running = false;
        return r.value;
    }
    function coroClose() {
        const c = this;
        if (c.done) return null;
        if (c.running) fail(E.RuntimeError, "cannot close a running coroutine");
        if (!c.started) { c.done = true; c.js.return(undefined); return null; }
        c.running = true;
        let r;
        try { r = coroStep(c, true, makeExc(E.GeneratorExit, [])); }
        catch (e) {
            if (isExcOf(e, E.GeneratorExit)) return null;
            throw e;
        }
        c.running = false;
        if (!r.done) fail(E.RuntimeError, "coroutine ignored GeneratorExit");
        c.done = true; c.returned = null;
        return null;
    }
    rt.makeCoroutine = function (jsgen, f) {
        return { cls: T.coroutine, js: jsgen, done: false, started: false, running: false, returned: null, excs: null,
            name: f.name, qualname: f.qualname, next: coroNext, send: coroSend, throwIn: coroThrow, close: coroClose };
    };
    rt.makeCoroutineWrapper = function (c) {
        return {
            cls: T.coroutine_wrapper,
            coro: c,
            next: function () { const r = this.coro.next(); if (r === STOP) { this.returned = this.coro.returned; return STOP; } return r; },
            send: function (v) { return this.coro.send(v); },
            throwIn: function (e) { return this.coro.throwIn(e); },
            close: function () { return this.coro.close(); },
            returned: null,
        };
    };

    const AYIELD_TAG = { ayield: true };
    R.ayield = function (val) { return { tag: AYIELD_TAG, val: val }; };
    function agenEscape(ag, e) {
        ag.running = false; ag.done = true;
        if (isExcOf(e, E.StopAsyncIteration)) {
            const err = makeExc(E.RuntimeError, ["async generator raised StopAsyncIteration"]);
            err.cause = e; err.context = e; err.suppress = true;
            return err;
        }
        if (isExcOf(e, E.StopIteration)) {
            const err = makeExc(E.RuntimeError, ["async generator raised StopIteration"]);
            err.cause = e; err.context = e; err.suppress = true;
            return err;
        }
        return e;
    }
    function makeAgStep(ag, mode, initVal) {
        // mode: 0 = anext/asend, 1 = athrow, 2 = aclose
        const step = {
            cls: T.async_generator_asend,
            ag: ag,
            mode: mode,
            initVal: initVal,
            state: 0, // 0 = created, 1 = iterating (awaiting inside ag), 2 = finished
            returned: null,
            _drive: function (throwing, v) {
                const s = this, g = s.ag;
                if (s.state === 2) fail(E.RuntimeError, "cannot reuse already awaited " + (s.mode === 0 ? "asend" : s.mode === 1 ? "athrow" : "aclose"));
                if (s.state === 0) {
                    if (g.running) fail(E.RuntimeError, "asend(): asynchronous generator is already running");
                    if (g.done) {
                        s.state = 2;
                        if (s.mode === 2) { s.returned = null; return STOP; }
                        if (s.mode === 1) throw s.initVal;
                        throw makeExc(E.StopAsyncIteration, []);
                    }
                    if (s.mode === 0 && !g.started && s.initVal !== null) {
                        s.state = 2;
                        fail(TypeError, "can't send non-None value to a just-started async generator");
                    }
                    if (s.mode === 2 && !g.started) {
                        s.state = 2; g.done = true; g.js.return(undefined);
                        s.returned = null; return STOP;
                    }
                    s.state = 1;
                    g.running = true; g.started = true;
                    throwing = s.mode !== 0;
                    v = s.mode === 2 ? makeExc(E.GeneratorExit, []) : s.initVal;
                }
                const depth = excStack.length, saved = g.excs;
                if (saved !== null) { g.excs = null; for (let i = 0; i < saved.length; i++) excStack.push(saved[i]); }
                if (throwing && v !== null && typeof v === "object") { const cur = rt.currentExc(); if (cur !== null && cur !== v) v.context = cur; }
                let r;
                try { r = throwing ? g.js.throw(v) : g.js.next(v); }
                catch (e) {
                    excStack.length = depth;
                    s.state = 2;
                    if (s.mode === 2 && isExcOf(e, E.GeneratorExit)) {
                        g.running = false; g.done = true; s.returned = null; return STOP;
                    }
                    throw agenEscape(g, e);
                }
                if (!r.done && excStack.length > depth) g.excs = excStack.splice(depth);
                else excStack.length = depth;
                if (r.done) {
                    g.running = false; g.done = true; s.state = 2;
                    if (s.mode === 2) { s.returned = null; return STOP; }
                    throw makeExc(E.StopAsyncIteration, []);
                }
                const val = r.value;
                if (val !== null && typeof val === "object" && val.tag === AYIELD_TAG) {
                    g.running = false; s.state = 2;
                    if (s.mode === 2) { g.done = true; fail(E.RuntimeError, "async generator ignored GeneratorExit"); }
                    s.returned = val.val;
                    return STOP;
                }
                return val;
            },
            next: function () { return this._drive(false, null); },
            send: function (v) {
                const r = this._drive(false, v);
                if (r === STOP) throw makeExc(E.StopIteration, this.returned === null ? [] : [this.returned]);
                return r;
            },
            throwIn: function (e) {
                const r = this._drive(true, e);
                if (r === STOP) throw makeExc(E.StopIteration, this.returned === null ? [] : [this.returned]);
                return r;
            },
            close: function () {
                if (this.state === 1) {
                    this.state = 2;
                    this.ag.running = false;
                } else {
                    this.state = 2;
                }
                return null;
            },
        };
        return step;
    }
    rt.makeAgStep = makeAgStep;
    rt.makeAsyncGenerator = function (jsgen, f) {
        return { cls: T.async_generator, js: jsgen, done: false, started: false, running: false, excs: null,
            name: f.name, qualname: f.qualname };
    };

    // Async protocol helpers for `await`, `async for`, `async with`.
    R.awaititer = function (obj) {
        if (obj !== null && typeof obj === "object") {
            if (obj.cls === T.coroutine || obj.cls === T.async_generator_asend || obj.cls === T.coroutine_wrapper) return obj;
            const m = typeMethod(obj, "__await__");
            if (m !== undefined) {
                const it = call(descrGet(m, obj, typeOf(obj)), [], null);
                if (it === null || typeof it !== "object" || it.cls === T.coroutine || (it.next === undefined && typeMethod(it, "__next__") === undefined)) {
                    fail(TypeError, "__await__() returned non-iterator of type '" + typeOf(it).name + "'");
                }
                if (it.next !== undefined) return it;
                return { cls: T.iterator, next: () => callMethod(it, "__next__", []), wrapped: it };
            }
        }
        fail(TypeError, "object " + typeOf(obj).name + " can't be used in 'await' expression");
    };
    R.aiter = function (obj) {
        const m = typeMethod(obj, "__aiter__");
        if (m === undefined) fail(TypeError, "'async for' requires an object with __aiter__ method, got " + typeOf(obj).name);
        const ait = call(descrGet(m, obj, typeOf(obj)), [], null);
        if (typeMethod(ait, "__anext__") === undefined) fail(TypeError, "'async for' received an object from __aiter__ that does not implement __anext__: " + typeOf(ait).name);
        return ait;
    };
    R.anext_awaitable = function (ait) {
        const m = typeMethod(ait, "__anext__");
        if (m === undefined) fail(TypeError, "'" + typeOf(ait).name + "' object is not an async iterator");
        return call(descrGet(m, ait, typeOf(ait)), [], null);
    };
    R.is_stop_async = function (e) { return isExcOf(normexc(e), E.StopAsyncIteration); };
    R.awithenter = function (mgr) {
        const t = typeOf(mgr);
        const aenter = lookupType(t, "__aenter__"), aexit = lookupType(t, "__aexit__");
        if (aenter === undefined) fail(TypeError, "'" + t.name + "' object does not support the asynchronous context manager protocol");
        if (aexit === undefined) fail(TypeError, "'" + t.name + "' object does not support the asynchronous context manager protocol (missed __aexit__ method)");
        return [descrGet(aexit, mgr, t), call(descrGet(aenter, mgr, t), [], null)];
    };
    R.awithexit_call = function (aexit, e, line) {
        const exc = normexc(e);
        if (exc.tbline === -1) exc.tbline = line;
        return [exc, call(aexit, [typeOf(exc), exc, null], null)];
    };
    R.awithexit_check = function (res, e) {
        if (!rt.truth(res)) throw e;
        return null;
    };
    R.awithexit_normal = function (aexit) { return call(aexit, [null, null, null], null); };

    // ---- modules ----------------------------------------------------------------------------------------
    const inits = new Map(), modules = new Map(), builtinModules = new Map();
    let entryName = "main";
    rt.builtinModules = builtinModules; rt.modules = modules;
    function newModule(name, file) {
        return { cls: T.module, name: name, file: file || null, globals: new Map(), dict: null };
    }
    rt.newModule = newModule;
    rt.constructors.set(T.module, (args, kw, cls) => {
        const nameVal = args.length >= 1 ? args[0] : (kw && kw.has("name") ? kw.get("name") : undefined);
        if (typeof nameVal !== "string") fail(E.TypeError, "module.__init__() argument 1 must be str");
        const doc = args.length >= 2 ? args[1] : (kw && kw.has("doc") ? kw.get("doc") : null);
        const m = { cls: cls || T.module, name: nameVal, file: null, globals: new Map(), dict: null };
        m.globals.set("__name__", nameVal);
        m.globals.set("__doc__", doc);
        m.globals.set("__package__", null);
        m.globals.set("__loader__", null);
        m.globals.set("__spec__", null);
        return m;
    });
    rt.moduleAttr = function (m, name, missing) {
        const v = m.globals.get(name);
        if (v !== undefined) return v;
        if (name === "__name__") return m.name;
        if (name === "__file__") return m.file;
        if (name === "__dict__") return rt.namespaceView(m.globals);
        if (m.submodules !== undefined && m.submodules.has(name)) return m.submodules.get(name);
        if (missing !== undefined) return missing;
        attrError("module '" + m.name + "' has no attribute '" + name + "'", m, name);
    };
    R.module = function (name, code, file) { inits.set(name, { code: code, file: file }); files.push(file); return null; };
    // The library modules the program may import, one name per line, at
    // module indices 0.. (before the eager modules'): each gets its record,
    // without code, when first looked up (`initOf`), and compiles on its
    // first import (`vm::py_lazy`).
    let lazyNames = "\n";
    R.lazy = function (names, count) { lazyNames = "\n" + names + "\n"; files.length = count; return null; };
    function initOf(name) {
        let init = inits.get(name);
        if (init === undefined && lazyNames.length > 1) {
            const at = lazyNames.indexOf("\n" + name + "\n");
            if (at >= 0) {
                let index = 0;
                for (let i = lazyNames.indexOf("\n", 1); i >= 0 && i <= at; i = lazyNames.indexOf("\n", i + 1)) index++;
                const file = name.split(".").join("/") + ".py";
                init = { code: null, file: file };
                inits.set(name, init);
                files[index] = file;
            }
        }
        return init;
    }
    rt.moduleInits = inits;
    R.entry = function (name) { entryName = name; return null; };
    // Dotted names are packages: `a.b.c` imports `a`, then `a.b`, then `a.b.c`
    // (each from the project or the bundled library), and each submodule
    // becomes an attribute of its parent. A folder without `__init__.py` is a
    // namespace package. Builtin modules with dotted names (`os.path`) are
    // attributes of their parent.
    function hasSubmodules(name) {
        const prefix = name + ".";
        for (const k of inits.keys()) if (k.startsWith(prefix)) return true;
        return lazyNames.indexOf("\n" + prefix) >= 0;
    }
    R.import = function (name, importerGlobals) {
        if (modules.has(name)) return modules.get(name);
        const dot = name.lastIndexOf(".");
        let parent = null, leaf = name;
        if (dot >= 0) {
            parent = R.import(name.slice(0, dot), importerGlobals);
            leaf = name.slice(dot + 1);
            if (modules.has(name)) return modules.get(name);
        }
        let m;
        const init = initOf(name);
        if (init !== undefined) {
            // A library module registered without code compiles now, on its
            // first import (`vm::py_lazy`); its code object is kept.
            if (init.code === null) init.code = __zipp_py_compile(name);
            m = runModule(name, init, name === entryName ? "__main__" : name);
        }
        else {
            const b = builtinModules.get(name);
            if (b !== undefined) { m = typeof b === "function" ? b() : b; modules.set(name, m); }
            else {
                let dynCode = undefined;
                try { dynCode = __zipp_py_compile(name); } catch (e) { dynCode = undefined; }
                if (dynCode !== undefined) {
                    const dynInit = { code: dynCode, file: name.replace(/\./g, "/") + ".py" };
                    inits.set(name, dynInit);
                    m = runModule(name, dynInit, name === entryName ? "__main__" : name);
                }
                else if (hasSubmodules(name)) { m = newModule(name, null); m.globals.set("__name__", name); m.globals.set("__path__", rt.list([name.replace(/\./g, "/")])); modules.set(name, m); }
                else if (parent !== null && parent.submodules !== undefined && parent.submodules.has(leaf)) { m = parent.submodules.get(leaf); modules.set(name, m); }
                else { const e = makeExc(E.ModuleNotFoundError, ["No module named '" + name + "'"]); e.dict.set("name", name); throw e; }
            }
        }
        if (parent !== null && parent.globals.get(leaf) === undefined) parent.globals.set(leaf, m);
        return m;
    };
    // ---- the virtual filesystem ------------------------------------------------------------
    // Files the host gave the program (root-relative paths, bytes) plus
    // whatever it writes. Nothing here touches a real disk; the host reads
    // the changes back through `__zipp_py_vfs_changed`. A host file is held
    // as its index until the program first reads it (`__zipp_py_vfs_read`):
    // a project folder's files cost nothing unless they are opened. One the
    // host can no longer read reads as missing.
    const vfs = new Map(), vfsChanged = new Set();
    const vfsRead = function (n) {
        let bytes = vfs.get(n);
        if (typeof bytes === "number") {
            bytes = __zipp_py_vfs_read(bytes);
            if (bytes !== undefined) vfs.set(n, bytes);
        }
        return bytes;
    };
    const vfsNorm = function (p) {
        if (typeof p === "string" && p.length > 0 && p.charCodeAt(0) !== 47 && p.charCodeAt(0) !== 46 && p.charCodeAt(p.length - 1) !== 47 && p.indexOf("\\") < 0 && p.indexOf("//") < 0 && p.indexOf("/.") < 0) return p;
        p = String(p).replace(/\\/g, "/");
        const parts = [], segs = p.split("/");
        for (const s of segs) { if (s === "" || s === ".") continue; if (s === "..") { parts.pop(); continue; } parts.push(s); }
        return parts.join("/");
    };
    rt.vfs = {
        norm: vfsNorm,
        has: (p) => vfs.has(vfsNorm(p)),
        get: (p) => vfsRead(vfsNorm(p)),
        set: (p, bytes) => { const n = vfsNorm(p); vfs.set(n, bytes); vfsChanged.add(n); return n; },
        remove: (p) => { const n = vfsNorm(p); const had = vfs.delete(n); if (had) vfsChanged.add(n); return had; },
        isDir: (p) => { const n = vfsNorm(p); if (n === "") return true; const prefix = n + "/"; for (const k of vfs.keys()) if (k.startsWith(prefix)) return true; return dirs.has(n); },
        list: () => Array.from(vfs.keys()),
        listDir: (p) => {
            const n = vfsNorm(p), prefix = n === "" ? "" : n + "/", out = new Set();
            for (const k of vfs.keys()) if (k.startsWith(prefix)) { const rest = k.slice(prefix.length); const i = rest.indexOf("/"); out.add(i < 0 ? rest : rest.slice(0, i)); }
            for (const d of dirs) if (d.startsWith(prefix) && d !== n) { const rest = d.slice(prefix.length); const i = rest.indexOf("/"); out.add(i < 0 ? rest : rest.slice(0, i)); }
            return Array.from(out).sort(rt.compareStrings);
        },
        mkdir: (p) => { dirs.add(vfsNorm(p)); },
        // Removes an empty directory; otherwise says why not: "missing",
        // "file" or "full" (a directory implied by the files under it is never empty).
        rmdir: (p) => { const n = vfsNorm(p); if (vfs.has(n)) return "file"; if (!rt.vfs.isDir(n)) return "missing"; if (n === "" || rt.vfs.listDir(n).length) return "full"; dirs.delete(n); return null; },
        changed: () => { const out = Array.from(vfsChanged); vfsChanged.clear(); return out; },
    };
    const dirs = new Set();
    // `linecache` over the program's own files (`rt.sourceLines`), for
    // lib/traceback.py: a line is `""` when the file or the line is not there.
    builtinModules.set("linecache", () => {
        const m = newModule("linecache", null), g = m.globals;
        g.set("__name__", "linecache");
        g.set("cache", rt.dict());
        const lineno = (v) => typeof v === "bigint" ? Number(v) : typeof v === "boolean" ? Number(v) : NaN;
        g.set("getline", builtin("getline", 3, (a) => {
            if (typeof a[0] !== "string") return "";
            return rt.sourceLine(a[0], lineno(a[1]));
        }, 2));
        g.set("getlines", builtin("getlines", 2, (a) => {
            const lines = typeof a[0] === "string" ? rt.sourceLines(a[0]) : null;
            return list(lines === null ? [] : lines.slice());
        }, 1));
        g.set("updatecache", g.get("getlines"));
        g.set("clearcache", builtin("clearcache", 0, () => null));
        g.set("checkcache", builtin("checkcache", 1, () => null, 0));
        g.set("lazycache", builtin("lazycache", 2, () => false));
        return m;
    });
    // `_suggestions`, as CPython's lib/traceback.py uses it.
    builtinModules.set("_suggestions", () => {
        const m = newModule("_suggestions", null);
        m.globals.set("__name__", "_suggestions");
        m.globals.set("_generate_suggestions", builtin("_generate_suggestions", 2, (a) => {
            const items = a[0] !== null && typeof a[0] === "object" && Array.isArray(a[0].items) ? a[0].items : [];
            return typeof a[1] === "string" ? generateSuggestion(items, a[1]) : null;
        }));
        return m;
    });
    R.vfs = function (path, index) {
        vfs.set(vfsNorm(path), index);
        return null;
    };
    rt.argv = [];
    rt.version = "0.0.17";
    R.argv = function (items) { rt.argv = items.slice(); return null; };
    function runModule(name, init, dunderName) {
        const m = newModule(name, init.file);
        m.globals.set("__name__", dunderName);
        m.globals.set("__file__", init.file);
        m.globals.set("__doc__", null);
        modules.set(name, m);
        const fn = R.func(init.code, "<module>", "<module>", [], 0, 0, false, false, [], [], [], [], m.globals, false, null, name);
        try {
            fn.code();
        } catch (e) {
            modules.delete(name);
            throw e;
        }
        return m;
    }
    // ---- host requests -----------------------------------------------------------------------
    // A program hands work to its embedder as plain data (`kind`, `payload`)
    // with a callback; the host drains the queue after a call returns and
    // delivers each answer later through `__zipp_py_deliver`. Without a host
    // (`hosted` false) modules settle requests themselves.
    rt.hosted = false;
    R.hosted = function (v) { rt.hosted = v === true; return null; };
    const hostRequests = [], hostCallbacks = new Map();
    let nextRequest = 1;
    const MAX_HOST_PENDING = 64;
    rt.postHost = function (kind, payload, callback) {
        if (hostCallbacks.size >= MAX_HOST_PENDING) fail(E.RuntimeError, "too many host requests are pending (" + MAX_HOST_PENDING + ")");
        const id = nextRequest++;
        hostCallbacks.set(id, callback);
        hostRequests.push({ id: id, kind: kind, payload: payload });
        return id;
    };
    rt.takeHostRequests = function () { const out = hostRequests.slice(); hostRequests.length = 0; return out; };
    rt.deliverHost = function (id, reply) {
        const callback = hostCallbacks.get(id);
        if (callback === undefined) return false;
        hostCallbacks.delete(id);
        call(callback, [reply], null);
        return true;
    };
    rt.pendingHostRequests = function () { return hostCallbacks.size; };
    R.runmain = function (name) {
        const init = inits.get(name);
        if (init === undefined) fail(E.ModuleNotFoundError, name);
        const m = runModule(name, init, "__main__");
        // A test file as the entry runs its tests, as `pytest file.py` would.
        const base = String(init.file || "").split("/").pop();
        if ((/^test_.*\.py$/.test(base) || /_test\.py$/.test(base)) && initOf("pytest") !== undefined) {
            const pytest = R.import("pytest", null);
            const run = pytest.globals.get("run_module");
            if (run !== undefined) {
                const status = call(run, [rt.dictFromMap(m.globals), base], null);
                if (rt.truth(status)) throw makeExc(E.SystemExit, [status]);
            }
        }
        return m;
    };
    R.importfrom = function (m, name) {
        const v = getattr(m, name, MISSING_ATTR);
        if (v !== MISSING_ATTR) return v;
        // `from pkg import sub`: a submodule that is not an attribute yet.
        if (m !== null && typeof m === "object" && m.globals !== undefined && typeof m.name === "string") {
            const full = m.name + "." + name;
            if (initOf(full) !== undefined || builtinModules.has(full) || hasSubmodules(full)) return R.import(full, null);
            try { return R.import(full, null); }
            catch (e) { if (!isInstance(e, E.ModuleNotFoundError) || e.dict.get("name") !== full) throw e; }
        }
        const e = makeExc(E.ImportError, ["cannot import name '" + name + "' from '" + m.name + "'"]);
        e.dict.set("name", m.name);
        e.dict.set("name_from", name);
        throw e;
    };
    R.importstar = function (m, g) {
        const all = m.globals.get("__all__");
        if (all !== undefined && all !== null && all.items) {
            for (const n of all.items) g.set(n, getattr(m, n));
        } else {
            for (const [k, v] of m.globals) if (!k.startsWith("_")) g.set(k, v);
            if (m.exports) for (const [k, v] of m.exports) if (!k.startsWith("_")) g.set(k, v);
        }
        return null;
    };
    rt.entryModule = function () { return modules.get(entryName) || null; };
    rt.execModuleSource = function (mod, name, source, file) {
        const code = __zipp_py_compile(name, source, file);
        if (code === undefined) fail(E.ImportError, "cannot compile module " + name);
        const g = mod.globals !== undefined ? mod.globals : mod.dict;
        if (mod.cls === T.module && file) mod.file = file;
        const fn = R.func(code, "<module>", "<module>", [], 0, 0, false, false, [], [], [], [], g, false, null, name);
        fn.code();
    };

    // ---- forward declarations filled by the other runtime files ------------------------------------------
    let str = null, repr = null;
    rt.setStrRepr = function (s, r) { str = s; repr = r; };
    rt.builtins = new Map();
    return R;
})();
