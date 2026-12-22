/* ZIPP PHP runtime — ordered CoW PhpArray, path mutations, foreach, and array builtins. Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;

    // Canonical PHP array key: numeric string representing an exact i64 without
    // leading zeros or whitespace becomes a bigint key; booleans/floats/null coerce too.
    function arrKey(k) {
        k = rt.deref(k);
        if (typeof k === "bigint") return k;
        if (typeof k === "string") {
            if (k.length > 0 && k.length <= 20) {
                const c0 = k.charCodeAt(0);
                if ((c0 >= 48 && c0 <= 57) || c0 === 45) {
                    if (k === "0") return 0n;
                    if (/^(?:-?[1-9]\d*)$/.test(k)) {
                        const bi = BigInt(k);
                        if (bi >= rt.I64_MIN && bi <= rt.I64_MAX) return bi;
                    }
                }
            }
            return k;
        }
        if (typeof k === "number") return rt.floatToInt64(k);
        if (k === true) return 1n;
        if (k === false) return 0n;
        if (k === null || k === undefined) return "";
        if (typeof k === "object" && k.__php === 4) return BigInt(k.id || 1);
        rt.throwError("TypeError", "Cannot access offset of type " + rt.valueName(k) + " on array");
    }
    rt.arrKey = arrKey;

    function makeArr() {
        return { __php: 1, m: new Map(), next: 0n, shared: false, hasRefs: false, pos: 0, _list: true, _e: null, _kv: null };
    }
    rt.makeArr = makeArr;
    R.__newMap = function () { return new Map(); };
    R.__mapKv = typeof __zipp_php_map_kv === "function"
        ? __zipp_php_map_kv
        : function (m) {
            const ks = [], vs = [];
            m.forEach(function (v, k) { ks.push(k); vs.push(v); });
            return [ks, vs, false];
        };

    function cloneArr(a) {
        const out = makeArr();
        out.next = a.next;
        out.pos = a.pos;
        out.hasRefs = a.hasRefs;
        out._list = a._list;
        if (!a.hasRefs) {
            for (const [k, v] of a.m) {
                if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
                out.m.set(k, v);
            }
            return out;
        }
        // Both arrays keep a reference that something else holds too; a cell that only this
        // element holds (after `foreach (... as &$v)` or `sort($a[0])`) is copied as its value.
        out.hasRefs = false;
        for (const [k, v] of a.m) {
            if (rt.isRef(v) && v.n !== 1) {
                v.n++;
                out.m.set(k, v);
                out.hasRefs = true;
            } else {
                out.m.set(k, rt.share(v));
            }
        }
        return out;
    }
    rt.cloneArr = cloneArr;

    function cow(a) {
        if (!a.shared) return a;
        return cloneArr(a);
    }
    rt.cow = cow;

    // The first int key of an array sets the next one, also when it is negative (PHP 8.3):
    // after [-5 => x] comes -4. `next === 0n` means no int key yet, or that -1 was added.
    function negKey(a, k) {
        if (a.next === 0n && !a.m.has(-1n)) a.next = k + 1n;
        else if (a.next < 0n && k >= a.next) a.next = k + 1n;
    }

    function arrSetInPlace(a, key, val) {
        const k = arrKey(key);
        if (typeof k === "bigint" && k < 0n) negKey(a, k);
        const v = (val !== null && typeof val === "object") ? rt.share(val) : val;
        if (a._list && !(typeof k === "bigint" && k >= 0n && k < a.next)) a._list = false;
        a._e = null; a._kv = null;
        if (a.hasRefs) {
            const existing = a.m.get(k);
            if (rt.isRef(existing)) {
                existing.v = v;
            } else {
                a.m.set(k, v);
            }
        } else {
            a.m.set(k, v);
        }
        if (typeof k === "bigint" && k >= a.next) {
            a.next = k < rt.I64_MAX ? k + 1n : rt.I64_MAX;
        }
    }
    function arrPushInPlace(a, val) {
        const k = a.next;
        const v = (val !== null && typeof val === "object") ? rt.share(val) : val;
        if (k >= rt.I64_MAX) a._list = false;
        a._e = null; a._kv = null;
        a.m.set(k, v);
        a.next = k < rt.I64_MAX ? k + 1n : rt.I64_MAX;
    }
    rt.arrSetInPlace = arrSetInPlace;
    rt.arrPushInPlace = arrPushInPlace;
    // A PHP list of the values in `items`.
    rt.arrOf = function (items) {
        const a = makeArr();
        for (const v of items) arrPushInPlace(a, v);
        return a;
    };

    rt.toArray = function (v) {
        v = rt.deref(v);
        if (v && v.__php === 1) return rt.share(v);
        const out = makeArr();
        if (v === null || v === undefined) return out;
        if (v && v.__php === 2) {
            const props = rt.shown(v, false);
            if (props !== v.props) {
                if (props.__php === 1) return cloneArr(props);
                for (const k in props) arrSetInPlace(out, k, rt.deref(props[k]));
                return out;
            }
            const pkeys = rt.propKeys(v);
            for (let i = 0; i < pkeys.length; i++) {
                const k = pkeys[i], pm = v.cls.props.get(k);
                const nk = pm !== undefined && pm.vis === 1 ? "\0*\0" + k : k;
                arrSetInPlace(out, nk, rt.deref(v.props[k]));
            }
            return out;
        }
        arrPushInPlace(out, v);
        return out;
    };

    // ---- Literal builders ----
    R.arr = makeArr;
    function arrLitJs(vals) {
        const m = new Map();
        const n = vals.length;
        for (let i = 0; i < n; i++) {
            let v = vals[i];
            if (v !== null && typeof v === "object") {
                if (v.__php === 5) v = v.v;
                if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
            }
            m.set(BigInt(i), v);
        }
        return { __php: 1, m: m, next: BigInt(n), shared: false, hasRefs: false, pos: 0, _list: true, _e: null, _kv: null };
    }
    // Static-key associative literal: all `keys` proven non-integer strings at compile time!
    function arrMapLitJs(keys, vals) {
        const m = new Map();
        for (let i = 0, n = keys.length; i < n; i++) {
            let v = vals[i];
            if (v !== null && typeof v === "object") {
                if (v.__php === 5) v = v.v;
                if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
            }
            m.set(keys[i], v);
        }
        return { __php: 1, m: m, next: 0n, shared: false, hasRefs: false, pos: 0, _list: false, _e: null, _kv: null };
    }
    const EMPTY_COW_ARR_INIT = { __php: 1, m: new Map(), next: 0n, shared: true, hasRefs: false, pos: 0, _list: true, _e: null, _kv: null };
    rt.EMPTY_COW_ARR = EMPTY_COW_ARR_INIT;
    if (typeof __zipp_php_fast_init === "function") {
        __zipp_php_fast_init(makeArr(), EMPTY_COW_ARR_INIT);
    }
    R.arrLit = typeof __zipp_php_arr_lit === "function" ? __zipp_php_arr_lit : arrLitJs;
    R.arrMapLit = typeof __zipp_php_arr_map_lit === "function" ? __zipp_php_arr_map_lit : arrMapLitJs;
    R.__nArrLit = typeof __zipp_php_arr_lit === "function"
        ? __zipp_php_arr_lit
        : function () { return arrLitJs(arguments); };
    R.__nArrMapLit = typeof __zipp_php_arr_map_lit === "function"
        ? __zipp_php_arr_map_lit
        : function () {
            const ks = [], vs = [];
            for (let i = 0; i < arguments.length; i += 2) { ks.push(arguments[i]); vs.push(arguments[i + 1]); }
            return arrMapLitJs(ks, vs);
        };
    R.__nArrGet = typeof __zipp_php_arr_get === "function" ? __zipp_php_arr_get : function () { return undefined; };
    R.__nUnpack = typeof __zipp_php_unpack === "function" ? __zipp_php_unpack : function () { return undefined; };
    R.__nJsonEnc = typeof __zipp_php_json_encode === "function" ? __zipp_php_json_encode : function () { return undefined; };
    R.__nJsonDec = typeof __zipp_php_json_decode === "function" ? __zipp_php_json_decode : function () { return undefined; };
    R.__nStrRep = typeof __zipp_php_str_replace === "function" ? __zipp_php_str_replace : function () { return undefined; };
    R.__nPregMatch = typeof __zipp_php_preg_match === "function" ? __zipp_php_preg_match : function () { return undefined; };
    R.__nOsslEnc = typeof __zipp_php_openssl_enc === "function" ? __zipp_php_openssl_enc : function () { return undefined; };
    R.__nOsslDec = typeof __zipp_php_openssl_dec === "function" ? __zipp_php_openssl_dec : function () { return undefined; };
    R.__nStrlen = typeof __zipp_php_strlen === "function" ? __zipp_php_strlen : function () { return undefined; };
    R.__nCount = typeof __zipp_php_count === "function" ? __zipp_php_count : function () { return undefined; };
    // The PHP int of each small length, which compiled code reads instead of converting a number.
    R.ints = [];
    for (let i = 0; i < 1024; i++) R.ints.push(BigInt(i));
    R.arrPush = function (a, val) {
        arrPushInPlace(a, val);
        return a;
    };
    R.arrSetLit = function (a, key, val) {
        arrSetInPlace(a, key, val);
        return a;
    };
    R.arrRefLit = function (a, key, ref) {
        const r = rt.hold(ref);
        a.hasRefs = true;
        a._e = null; a._kv = null;
        if (key === undefined) {
            const k = a.next;
            if (k >= rt.I64_MAX) a._list = false;
            a.m.set(k, r);
            a.next = k < rt.I64_MAX ? k + 1n : rt.I64_MAX;
        } else {
            const k = arrKey(key);
            if (typeof k === "bigint" && k < 0n) negKey(a, k);
            if (a._list && !(typeof k === "bigint" && k >= 0n && k < a.next)) a._list = false;
            a.m.set(k, r);
            if (typeof k === "bigint" && k >= a.next) a.next = k + 1n;
        }
        return a;
    };
    R.arrSpread = function (a, src) {
        src = rt.deref(src);
        if (src && src.__php === 1) {
            for (const [k, v] of src.m) {
                if (typeof k === "string") {
                    arrSetInPlace(a, k, v);
                } else {
                    arrPushInPlace(a, v);
                }
            }
            return a;
        }
        const it = R.iterStart(src, false);
        while (R.iterNext(it)) {
            if (typeof it.key === "string") arrSetInPlace(a, it.key, it.val);
            else arrPushInPlace(a, it.val);
        }
        return a;
    };

    // ---- Element read / isset / CoW write / nested path write ----
    // A string offset: ints, int strings (also with text after the digits) and scalars.
    function strOffset(key) {
        if (typeof key === "bigint") return Number(key);
        if (typeof key === "string" ? !/^[ \t\n\r\v\f]*[+-]?\d+(?![\d.eE])/.test(key) : (key !== null && typeof key === "object")) {
            rt.throwError("TypeError", "Cannot access offset of type " + rt.valueName(key) + " on string");
        }
        return Number(rt.toInt(key));
    }
    // The offset that isset() accepts, or NaN.
    function strIssetOffset(key) {
        if (typeof key === "bigint") return Number(key);
        if (key !== null && typeof key === "object") return NaN;
        if (typeof key === "string") {
            const p = rt.parseNumericString(key);
            return p !== null && p.isInt ? Number(p.iv) : NaN;
        }
        return Number(rt.toInt(key));
    }
    R.idxGet = function (target, key, quiet) {
        if (target !== null && typeof target === "object" && target.__php === 1) {
            if (typeof key === "bigint") {
                const raw = target.m.get(key);
                if (raw === undefined) return null;
                return (raw !== null && typeof raw === "object" && raw.__php === 5) ? raw.v : raw;
            }
            if (typeof key === "string") {
                const len = key.length;
                if (len === 0 || len > 20) {
                    const raw = target.m.get(key);
                    if (raw === undefined) return null;
                    return (raw !== null && typeof raw === "object" && raw.__php === 5) ? raw.v : raw;
                }
                const c0 = key.charCodeAt(0);
                if (c0 > 57 || (c0 < 48 && c0 !== 45)) {
                    const raw = target.m.get(key);
                    if (raw === undefined) return null;
                    return (raw !== null && typeof raw === "object" && raw.__php === 5) ? raw.v : raw;
                }
            }
            const k = arrKey(key);
            const raw = target.m.get(k);
            if (raw === undefined) return null;
            return (raw !== null && typeof raw === "object" && raw.__php === 5) ? raw.v : raw;
        }
        target = rt.deref(target);
        key = rt.deref(key);
        if (target === null || target === undefined || typeof target === "boolean" || typeof target === "bigint" || typeof target === "number") {
            return null;
        }
        if (target.__php === 1) {
            const k = arrKey(key);
            const raw = target.m.get(k);
            if (raw === undefined) return null;
            return target.hasRefs ? rt.deref(raw) : raw;
        }
        if (typeof target === "string") {
            let idx = strOffset(key);
            if (idx < 0) idx = target.length + idx;
            if (idx < 0 || idx >= target.length) return "";
            return target.charAt(idx);
        }
        if (target.__php === 2) {
            const m = rt.findMethod(target.cls, "offsetget");
            if (m) return rt.invokeMethod(target, m, [key], null, target.cls, target.cls, false);
            rt.throwError("Error", "Cannot use object of type " + target.cls.name + " as array");
        }
        return null;
    };

    R.idxIsset = function (target, key) {
        if (target !== null && typeof target === "object" && target.__php === 1) {
            let raw;
            if (typeof key === "bigint") {
                raw = target.m.get(key);
            } else if (typeof key === "string") {
                const len = key.length;
                if (len === 0 || len > 20) {
                    raw = target.m.get(key);
                } else {
                    const c0 = key.charCodeAt(0);
                    raw = (c0 > 57 || (c0 < 48 && c0 !== 45)) ? target.m.get(key) : target.m.get(arrKey(key));
                }
            } else {
                raw = target.m.get(arrKey(key));
            }
            if (raw === undefined || raw === null) return false;
            return (typeof raw === "object" && raw.__php === 5) ? raw.v !== null : true;
        }
        target = rt.deref(target);
        key = rt.deref(key);
        if (target === null || target === undefined) return false;
        if (target.__php === 1) {
            const raw = target.m.get(arrKey(key));
            if (raw === undefined || raw === null) return false;
            return (typeof raw === "object" && raw.__php === 5) ? raw.v !== null : true;
        }
        if (typeof target === "string") {
            let idx = strIssetOffset(key);
            if (idx < 0) idx = target.length + idx;
            return idx >= 0 && idx < target.length;
        }
        if (target.__php === 2) {
            const m = rt.findMethod(target.cls, "offsetexists");
            if (m) return rt.truthy(rt.invokeMethod(target, m, [key], null, target.cls, target.cls, false));
        }
        return false;
    };

    // A read inside `??`, `isset` or `empty`: an ArrayAccess object is asked with offsetExists() first.
    R.idxPeek = function (target, key) {
        if (target !== null && typeof target === "object" && target.__php !== 1) {
            target = rt.deref(target);
            if (target !== null && typeof target === "object" && target.__php === 2 && rt.findMethod(target.cls, "offsetget")) {
                const v = R.idxCoalesce(target, key);
                return v === undefined ? null : v;
            }
        }
        return R.idxGet(target, key, true);
    };

    // Combined single-lookup `$target[$key] ?? ...`: returns `undefined` sentinel when unset/null.
    R.idxCoalesce = function (target, key) {
        if (target !== null && typeof target === "object" && target.__php === 1) {
            let raw;
            if (typeof key === "bigint") {
                raw = target.m.get(key);
            } else if (typeof key === "string") {
                const len = key.length;
                if (len === 0 || len > 20) {
                    raw = target.m.get(key);
                } else {
                    const c0 = key.charCodeAt(0);
                    raw = (c0 > 57 || (c0 < 48 && c0 !== 45)) ? target.m.get(key) : target.m.get(arrKey(key));
                }
            } else {
                raw = target.m.get(arrKey(key));
            }
            if (raw === undefined || raw === null) return undefined;
            if (typeof raw === "object" && raw.__php === 5) return raw.v === null ? undefined : raw.v;
            return raw;
        }
        target = rt.deref(target);
        key = rt.deref(key);
        if (target === null || target === undefined) return undefined;
        if (target.__php === 1) {
            const raw = target.m.get(arrKey(key));
            if (raw === undefined || raw === null) return undefined;
            if (typeof raw === "object" && raw.__php === 5) return raw.v === null ? undefined : raw.v;
            return raw;
        }
        if (typeof target === "string") {
            let idx = strIssetOffset(key);
            if (idx < 0) idx = target.length + idx;
            return (idx >= 0 && idx < target.length) ? target.charAt(idx) : undefined;
        }
        if (target.__php === 2) {
            const me = rt.findMethod(target.cls, "offsetexists");
            if (!me || !rt.truthy(rt.invokeMethod(target, me, [key], null, target.cls, target.cls, false))) {
                return undefined;
            }
            const mg = rt.findMethod(target.cls, "offsetget");
            if (!mg) return undefined;
            const v = rt.deref(rt.invokeMethod(target, mg, [key], null, target.cls, target.cls, false));
            return v === null ? undefined : v;
        }
        return undefined;
    };

    R.idxSet = function (container, key, val) {
        if (container !== null && typeof container === "object" && container.__php === 1) {
            const a = container.shared ? cloneArr(container) : container;
            if (!a.hasRefs) {
                if (typeof key === "string") {
                    const len = key.length;
                    const c0 = len > 0 ? key.charCodeAt(0) : 0;
                    if (len === 0 || len > 20 || c0 > 57 || (c0 < 48 && c0 !== 45)) {
                        if (val !== null && typeof val === "object") {
                            if (val.__php === 5) val = val.v;
                            if (val !== null && typeof val === "object" && val.__php === 1) val.shared = true;
                        }
                        a._list = false;
                        a._e = null; a._kv = null;
                        a.m.set(key, val);
                        return a;
                    }
                } else if (typeof key === "bigint") {
                    if (val !== null && typeof val === "object") {
                        if (val.__php === 5) val = val.v;
                        if (val !== null && typeof val === "object" && val.__php === 1) val.shared = true;
                    }
                    if (key < 0n) negKey(a, key);
                    if (a._list && (key < 0n || key >= a.next)) a._list = false;
                    a._e = null; a._kv = null;
                    a.m.set(key, val);
                    if (key >= a.next) a.next = key < rt.I64_MAX ? key + 1n : rt.I64_MAX;
                    return a;
                }
            }
            arrSetInPlace(a, key, val);
            return a;
        }
        container = rt.deref(container);
        val = (val !== null && typeof val === "object") ? rt.share(val) : val;
        if (container === null || container === undefined || container === false) {
            container = makeArr();
        }
        if (container.__php === 1) {
            const a = cow(container);
            arrSetInPlace(a, key, val);
            return a;
        }
        if (typeof container === "string") {
            let idx = strOffset(rt.deref(key));
            if (idx < 0) idx = container.length + idx;
            if (idx < 0) return container;
            const s = rt.toStr(val);
            if (s.length === 0) rt.throwError("Error", "Cannot assign an empty string to a string offset");
            const ch = s.charAt(0);
            if (idx >= container.length) {
                return container + " ".repeat(idx - container.length) + ch;
            }
            return container.slice(0, idx) + ch + container.slice(idx + 1);
        }
        if (container.__php === 2) {
            const m = rt.findMethod(container.cls, "offsetset");
            if (m) {
                rt.invokeMethod(container, m, [rt.deref(key), val], null, container.cls, container.cls, false);
                return container;
            }
            rt.throwError("Error", "Cannot use object of type " + container.cls.name + " as array");
        }
        rt.throwError("Error", "Cannot use a scalar value as an array");
    };

    R.idxPush = function (container, val) {
        if (container !== null && typeof container === "object" && container.__php === 1) {
            const a = container.shared ? cloneArr(container) : container;
            if (val !== null && typeof val === "object") {
                if (val.__php === 5) val = val.v;
                if (val !== null && typeof val === "object" && val.__php === 1) val.shared = true;
            }
            const k = a.next;
            if (k >= rt.I64_MAX) a._list = false;
            a._e = null; a._kv = null;
            a.m.set(k, val);
            a.next = k < rt.I64_MAX ? k + 1n : rt.I64_MAX;
            return a;
        }
        container = rt.deref(container);
        val = rt.share(rt.deref(val));
        if (container === null || container === undefined || container === false) {
            container = makeArr();
        }
        if (typeof container === "string") rt.throwError("Error", "[] operator not supported for strings");
        if (container.__php === 1) {
            const a = cow(container);
            arrPushInPlace(a, val);
            return a;
        }
        if (container.__php === 2) {
            const m = rt.findMethod(container.cls, "offsetset");
            if (m) {
                rt.invokeMethod(container, m, [null, val], null, container.cls, container.cls, false);
                return container;
            }
            rt.throwError("Error", "Cannot use object of type " + container.cls.name + " as array");
        }
        rt.throwError("Error", "Cannot use a scalar value as an array");
    };

    R.idxUnset = function (container, key) {
        container = rt.deref(container);
        if (!container) return container;
        if (container.__php === 1) {
            const k = arrKey(key);
            if (!container.m.has(k)) return container;
            const a = cow(container);
            if (a.hasRefs) {
                const old = a.m.get(k);
                if (rt.isRef(old)) old.n--;
            }
            a._list = false;
            a._e = null; a._kv = null;
            a.m.delete(k);
            return a;
        }
        if (container.__php === 2) {
            const m = rt.findMethod(container.cls, "offsetunset");
            if (!m) rt.throwError("Error", "Cannot use object of type " + container.cls.name + " as array");
            rt.invokeMethod(container, m, [rt.deref(key)], null, container.cls, container.cls, false);
            return container;
        }
        rt.throwError("Error", typeof container === "string" ? "Cannot unset string offsets" : "Cannot unset offset in a non-array variable");
    };

    // Writes `leaf(last container, last key, val)` below `cur`, copying shared arrays on the way.
    function writePath(cur, keys, depth, val, leaf) {
        const k = keys[depth];
        if (depth === keys.length - 1) return leaf(cur, k, val);
        cur = rt.deref(cur);
        if (cur === null || cur === undefined || cur === false) {
            cur = makeArr();
        }
        if (cur.__php === 1) {
            const a = cow(cur);
            const ck = k === undefined ? a.next : arrKey(k);
            const child = a.m.get(ck);
            if (rt.isRef(child)) {
                child.v = writePath(child.v, keys, depth + 1, val, leaf);
                return a;
            }
            const updated = writePath(child === undefined ? null : child, keys, depth + 1, val, leaf);
            a._e = null; a._kv = null;
            if (updated === child) return a;
            if (typeof ck === "bigint" && ck < 0n) negKey(a, ck);
            if (a._list && !(typeof ck === "bigint" && ck >= 0n && ck <= a.next && ck < rt.I64_MAX)) a._list = false;
            a.m.set(ck, updated);
            if (typeof ck === "bigint" && ck >= a.next) a.next = ck + 1n;
            return a;
        }
        if (cur.__php === 2) {
            const m = rt.findMethod(cur.cls, "offsetget");
            R.dropRef();
            const child = m && !m.builtin
                ? R.takeRef(rt.invokeMethod(cur, m, [k === undefined ? null : rt.deref(k)], null, cur.cls, cur.cls, false))
                : R.idxGet(cur, k, true);
            const updated = writePath(rt.deref(child), keys, depth + 1, val, leaf);
            // offsetGet() of a user class returns a copy, so the write is lost unless it
            // returns by reference; the built-in containers hand out their own element.
            if (rt.isRef(child)) child.v = updated;
            else if (!m || m.builtin) return R.idxSet(cur, k, updated);
            return cur;
        }
        if (typeof cur === "string") rt.throwError("Error", "Cannot use string offset as an array");
        rt.throwError("Error", "Cannot use a scalar value as an array");
    }
    function putLeaf(cur, k, val) {
        return k === undefined ? R.idxPush(cur, val) : R.idxSet(cur, k, val);
    }
    function bindLeaf(cur, k, ref) {
        cur = rt.deref(cur);
        if (cur === null || cur === undefined || cur === false) cur = makeArr();
        if (cur.__php !== 1) return putLeaf(cur, k, ref);
        const a = cow(cur);
        const old = k === undefined ? undefined : a.m.get(arrKey(k));
        R.arrRefLit(a, k, ref);
        if (rt.isRef(old)) old.n--;
        return a;
    }
    // `$a[$k0][$k1]... = $val` (a last key of `undefined` means `[]`): the array to store in `$a`.
    R.idxSetPath = function (container, keys, val) { return writePath(container, keys, 0, val, putLeaf); };
    // `$a[$k0]... = &$x`: the element shares the variable's cell.
    R.idxBindPath = function (container, keys, ref) { return writePath(container, keys, 0, ref, bindLeaf); };

    R.idxUnsetPath = function (container, keys) {
        function rec(cur, depth) {
            cur = rt.deref(cur);
            if (!cur) return cur;
            const k = keys[depth];
            if (depth === keys.length - 1) return R.idxUnset(cur, k);
            if (cur.__php === 1) {
                const ck = arrKey(k);
                if (!cur.m.has(ck)) return cur;
                const a = cow(cur);
                const child = a.m.get(ck);
                const updated = rec(child, depth + 1);
                if (rt.isRef(child)) child.v = updated;
                else { a._e = null; a._kv = null; a.m.set(ck, updated); }
                return a;
            }
            if (cur.__php === 2) {
                const m = rt.findMethod(cur.cls, "offsetget");
                R.dropRef();
                const cell = R.takeRef(m ? rt.invokeMethod(cur, m, [rt.deref(k)], null, cur.cls, cur.cls, false) : R.idxGet(cur, k, true));
                cell.v = rec(cell.v, depth + 1);
            }
            return cur;
        }
        return rec(container, 0);
    };

    // The cell of an array element `$ref[$k0][$k1]...`, which becomes a reference if it is none.
    R.idxRefPath = function (containerRef, keys) {
        let cell = null;
        containerRef.v = writePath(containerRef.v, keys, 0, null, function (cur, k) {
            cur = rt.deref(cur);
            if (cur === null || cur === undefined || cur === false) cur = makeArr();
            if (cur.__php === 2) {
                // ArrayAccess: a reference only if offsetGet() returns one, else a detached copy.
                const m = rt.findMethod(cur.cls, "offsetget");
                if (!m) rt.throwError("Error", "Cannot use object of type " + cur.cls.name + " as array");
                R.dropRef();
                cell = R.takeRef(rt.invokeMethod(cur, m, [k === undefined ? null : rt.deref(k)], null, cur.cls, cur.cls, false));
                return cur;
            }
            if (typeof cur === "string") {
                rt.throwError("Error", k === undefined ? "[] operator not supported for strings" : "Cannot create references to/from string offsets");
            }
            if (cur.__php !== 1) rt.throwError("Error", "Cannot use a scalar value as an array");
            const a = cow(cur);
            const entry = k === undefined ? undefined : a.m.get(arrKey(k));
            if (rt.isRef(entry)) {
                cell = entry;
            } else {
                cell = rt.mkRef(entry === undefined ? null : entry);
                R.arrRefLit(a, k, cell);
                cell.n = 1;
            }
            return a;
        });
        return cell;
    };

    // ---- Zero-copy, zero-allocation Foreach iterator ----
    // Mutates `it.key` and `it.val` in place and returns `true` (has item) or `false` (done).
    R.iterStart = function (expr, byRef, scopeCls) {
        const v = rt.deref(expr);
        if (v && v.__php === 1) {
            if (byRef) {
                // Walks the live array of the variable, so elements added in the loop are visited.
                const ref = rt.isRef(expr) ? expr : rt.mkRef(v);
                return { kind: 1, ref: ref, arr: null, walk: null, started: false, key: null, val: null };
            }
            // By-value foreach: mark `v.shared = true` and flatten once via Rust native
            // `__zipp_php_map_kv`, caching `[keys, vals]` on `v._kv` when `!v.hasRefs` so
            // subsequent `foreach` passes run with ZERO JS calls and ZERO allocations!
            v.shared = true;
            if (!v.hasRefs) {
                if (v._kv !== null) {
                    return { kind: 4, keys: v._kv[0], vals: v._kv[1], len: v._kv[0].length, idx: 0, key: null, val: null };
                }
            } else {
                // The loop sees what is written to an element through another reference meanwhile.
                for (const e of v.m.values()) {
                    if (rt.isRef(e) && e.n > 1) return { kind: 0, miter: Array.from(v.m)[Symbol.iterator](), key: null, val: null };
                }
            }
            if (typeof __zipp_php_map_kv === "function") {
                const kv = __zipp_php_map_kv(v.m);
                const keys = kv[0], vals = kv[1];
                if (kv[2]) {
                    for (let i = 0, n = vals.length; i < n; i++) {
                        let val = vals[i];
                        if (val !== null && typeof val === "object") {
                            if (val.__php === 5) { val = val.v; vals[i] = val; }
                            if (val !== null && typeof val === "object" && val.__php === 1) val.shared = true;
                        }
                    }
                }
                if (!v.hasRefs) v._kv = [keys, vals];
                return { kind: 4, keys: keys, vals: vals, len: keys.length, idx: 0, key: null, val: null };
            }
            const keys = [], vals = [];
            v.m.forEach(function (val, k) {
                if (val !== null && typeof val === "object") {
                    if (val.__php === 5) val = val.v;
                    if (val !== null && typeof val === "object" && val.__php === 1) val.shared = true;
                }
                keys.push(k);
                vals.push(val);
            });
            if (!v.hasRefs) v._kv = [keys, vals];
            return { kind: 4, keys: keys, vals: vals, len: keys.length, idx: 0, key: null, val: null };
        }
        if (v && v.__php === 2) {
            if (v.__gen) {
                rt.genRewind(v, true);
                return { kind: 2, gen: v, started: false, byRef: byRef, key: null, val: null };
            }
            const getIt = rt.findMethod(v.cls, "getiterator");
            if (getIt) {
                const sub = rt.invokeMethod(v, getIt, [], null, v.cls, v.cls, false);
                return R.iterStart(sub, byRef, null);
            }
            if (rt.findMethod(v.cls, "valid") && rt.findMethod(v.cls, "current")) {
                const rew = rt.findMethod(v.cls, "rewind");
                if (rew) rt.invokeMethod(v, rew, [], null, v.cls, v.cls, false);
                return { kind: 3, obj: v, first: true, key: null, val: null };
            }
            // The properties that the current class scope can access.
            const slots = rt.visibleProps(v, scopeCls || null);
            const keys = [], vals = [];
            for (let i = 0; i < slots.length; i++) {
                const k = slots[i];
                keys.push(rt.propName(k));
                if (v.cls.hasHooks) {
                    vals.push(rt.share(rt.readProp(v, k)));
                } else if (byRef) {
                    let cell = v.props[k];
                    if (!rt.isRef(cell)) { cell = rt.mkRef(cell); v.props[k] = cell; rt.dropViews(v); }
                    vals.push(cell);
                } else {
                    vals.push(rt.share(rt.deref(v.props[k])));
                }
            }
            return { kind: 4, keys: keys, vals: vals, len: keys.length, idx: 0, key: null, val: null };
        }
        return { kind: 4, keys: [], vals: [], len: 0, idx: 0, key: null, val: null };
    };

    R.iterNext = function (it) {
        const kind = it.kind;
        if (kind === 0) {
            const step = it.miter.next();
            if (step.done) return false;
            const pair = step.value;
            it.key = pair[0];
            let v = pair[1];
            if (v !== null && typeof v === "object") {
                if (v.__php === 5) v = v.v;
                if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
            }
            it.val = v;
            return true;
        }
        if (kind === 4) {
            if (it.idx >= it.keys.length) return false;
            it.key = it.keys[it.idx];
            it.val = it.vals[it.idx];
            it.idx++;
            return true;
        }
        if (kind === 1) {
            let a = it.ref.v;
            if (a === null || typeof a !== "object" || a.__php !== 1) return false;
            if (a.shared) { a = cloneArr(a); it.ref.v = a; }
            if (a !== it.arr) {
                // First step, or a write in the loop copied the array: go on after the current key.
                it.arr = a;
                it.walk = a.m.keys();
                if (it.started && a.m.has(it.key)) {
                    while (it.walk.next().value !== it.key) { }
                }
                it.started = true;
            }
            const step = it.walk.next();
            if (step.done) return false;
            const k = step.value;
            let entry = a.m.get(k);
            if (!rt.isRef(entry)) {
                entry = rt.mkRef(entry);
                a.hasRefs = true;
                a._e = null;
                a._kv = null;
                a.m.set(k, entry);
            }
            it.key = k;
            it.val = entry;
            return true;
        }
        if (kind === 2) {
            const g = it.gen;
            if (!it.started) it.started = true;
            else rt.genAdvance(g, null);
            if (g.__gen.done) return false;
            it.key = g.__gen.key;
            it.val = it.byRef ? g.__gen.val : rt.deref(g.__gen.val);
            return true;
        }
        if (kind === 3) {
            const o = it.obj;
            if (!it.first) {
                const nm = rt.findMethod(o.cls, "next");
                if (nm) rt.invokeMethod(o, nm, [], null, o.cls, o.cls, false);
            }
            it.first = false;
            const vm = rt.findMethod(o.cls, "valid");
            if (!rt.truthy(rt.invokeMethod(o, vm, [], null, o.cls, o.cls, false))) return false;
            const km = rt.findMethod(o.cls, "key");
            const cm = rt.findMethod(o.cls, "current");
            it.key = km ? rt.invokeMethod(o, km, [], null, o.cls, o.cls, false) : null;
            it.val = rt.invokeMethod(o, cm, [], null, o.cls, o.cls, false);
            return true;
        }
        return false;
    };

    // ---- Register array built-in functions ----
    function reg(name, fn, refMask) {
        rt.funcs.set(name.toLowerCase(), {
            __php: 3, name: name, builtin: fn, refMask: refMask || 0
        });
        if (refMask) rt.refNames[name.toLowerCase()] = true;
    }
    rt.regFn = reg;

    // Argument `pos` of the built-in function `fname`, which must be an array.
    function asArr(v, fname, pos) {
        v = rt.deref(v);
        if (!v || v.__php !== 1) badArg(fname, pos || 1, "array", v);
        return v;
    }
    const VARIADIC = new Set(["arrays", "args", "values", "replacements", "rest"]);
    function badArg(fname, pos, want, v) {
        const names = rt.builtinParams(fname) || [];
        const rest = VARIADIC.has(names[pos - 1]) && fname !== "array_combine";
        const name = pos <= names.length && !rest ? " ($" + names[pos - 1] + ")" : "";
        rt.throwError("TypeError", fname + "(): Argument #" + pos + name + " must be of type " + want
            + ", " + rt.getDebugType(v) + " given");
    }
    rt.asArr = asArr;
    rt.badArg = badArg;

    function countDeep(a) {
        let n = a.m.size;
        for (const v of a.m.values()) {
            const e = rt.deref(v);
            if (e !== null && e.__php === 1) n += countDeep(e);
        }
        return n;
    }
    for (const fname of ["count", "sizeof"]) reg(fname, function (a, mode) {
        a = rt.deref(a);
        if (a && a.__php === 1) {
            if (mode === undefined) return BigInt(a.m.size);
            const m = rt.toInt(mode);
            if (m !== 0n && m !== 1n) rt.throwError("ValueError", fname + "(): Argument #2 ($mode) must be either COUNT_NORMAL or COUNT_RECURSIVE");
            return BigInt(m === 1n ? countDeep(a) : a.m.size);
        }
        if (a && a.__php === 2) {
            const m = rt.findMethod(a.cls, "count");
            if (m) return rt.toInt(rt.invokeMethod(a, m, [], null, a.cls, a.cls, false));
        }
        badArg(fname, 1, "Countable|array", a);
    });
    reg("is_array", function (v) { v = rt.deref(v); return !!(v && v.__php === 1); });

    reg("array_key_exists", function (key, arr) {
        const a = asArr(arr, "array_key_exists", 2);
        return a.m.has(arrKey(key));
    });
    reg("key_exists", function (key, arr) {
        const a = asArr(arr, "key_exists", 2);
        return a.m.has(arrKey(key));
    });
    reg("in_array", function (needle, haystack, strict) {
        const a = asArr(haystack, "in_array", 2);
        const st = strict !== undefined && rt.truthy(strict);
        for (const v of a.m.values()) {
            if (st ? rt.strictEq(needle, v) : rt.looseEq(needle, v)) return true;
        }
        return false;
    });
    reg("array_search", function (needle, haystack, strict) {
        const a = asArr(haystack, "array_search", 2);
        const st = strict !== undefined && rt.truthy(strict);
        for (const [k, v] of a.m) {
            if (st ? rt.strictEq(needle, v) : rt.looseEq(needle, v)) return k;
        }
        return false;
    });
    reg("array_keys", function (arr, filter, strict) {
        const a = asArr(arr, "array_keys");
        const out = makeArr();
        const hasFilter = arguments.length >= 2 && filter !== undefined;
        const st = strict !== undefined && rt.truthy(strict);
        for (const [k, v] of a.m) {
            if (!hasFilter || (st ? rt.strictEq(v, filter) : rt.looseEq(v, filter))) {
                arrPushInPlace(out, k);
            }
        }
        return out;
    });
    reg("array_values", function (arr) {
        const a = asArr(arr, "array_values");
        const out = makeArr();
        for (const v of a.m.values()) arrPushInPlace(out, v);
        return out;
    });
    reg("array_key_first", function (arr) {
        const a = asArr(arr, "array_key_first");
        for (const k of a.m.keys()) return k;
        return null;
    });
    reg("array_key_last", function (arr) {
        const a = asArr(arr, "array_key_last");
        if (a.m.size === 0) return null;
        if (a._list) return a.next - 1n;
        if (a._e !== null && a._e !== undefined) return a._e[a._e.length - 1][0];
        let last = null;
        for (const k of a.m.keys()) last = k;
        return last;
    });
    reg("array_is_list", function (arr) {
        const a = asArr(arr, "array_is_list");
        if (a._list) return true;
        let i = 0n;
        for (const k of a.m.keys()) {
            if (k !== i) return false;
            i++;
        }
        return true;
    });

    // Mutating array functions take arg 0 by reference (`refMask = 1`)!
    reg("array_push", function (arrRef) {
        const a = cow(asArr(arrRef, "array_push"));
        for (let i = 1; i < arguments.length; i++) arrPushInPlace(a, arguments[i]);
        if (rt.isRef(arrRef)) arrRef.v = a;
        return BigInt(a.m.size);
    }, 1);
    reg("array_pop", function (arrRef) {
        const a = cow(asArr(arrRef, "array_pop"));
        if (a.m.size === 0) return null;
        a._e = null; a._kv = null;
        let lastKey, lastVal;
        if (a._list) {
            lastKey = a.next - 1n;
            lastVal = a.m.get(lastKey);
            a.m.delete(lastKey);
            a.next = lastKey;
        } else {
            for (const [k, v] of a.m) { lastKey = k; lastVal = v; }
            a.m.delete(lastKey);
            if (typeof lastKey === "bigint" && lastKey + 1n === a.next) a.next = lastKey;
        }
        a.pos = 0;
        if (rt.isRef(arrRef)) arrRef.v = a;
        return rt.share(rt.deref(lastVal));
    }, 1);
    reg("array_shift", function (arrRef) {
        const a = asArr(arrRef, "array_shift");
        if (a.m.size === 0) return null;
        const out = makeArr();
        let first = true, res = null;
        for (const [k, v] of a.m) {
            if (first) { first = false; res = rt.share(rt.deref(v)); continue; }
            if (typeof k === "bigint") arrPushInPlace(out, v);
            else arrSetInPlace(out, k, v);
        }
        if (rt.isRef(arrRef)) arrRef.v = out;
        return res;
    }, 1);
    reg("array_unshift", function (arrRef) {
        const a = asArr(arrRef, "array_unshift");
        const out = makeArr();
        for (let i = 1; i < arguments.length; i++) arrPushInPlace(out, arguments[i]);
        for (const [k, v] of a.m) {
            if (typeof k === "bigint") arrPushInPlace(out, v);
            else arrSetInPlace(out, k, v);
        }
        if (rt.isRef(arrRef)) arrRef.v = out;
        return BigInt(out.m.size);
    }, 1);

    reg("array_merge", function () {
        const out = makeArr();
        for (let i = 0; i < arguments.length; i++) {
            const a = asArr(arguments[i], "array_merge", i + 1);
            for (const [k, v] of a.m) {
                if (typeof k === "string") arrSetInPlace(out, k, v);
                else arrPushInPlace(out, v);
            }
        }
        return out;
    });
    reg("array_replace", function () {
        const out = makeArr();
        for (let i = 0; i < arguments.length; i++) {
            const a = asArr(arguments[i], "array_replace", i + 1);
            for (const [k, v] of a.m) arrSetInPlace(out, k, v);
        }
        return out;
    });
    reg("array_slice", function (arr, offset, length, preserve) {
        const a = asArr(arr, "array_slice");
        const entries = Array.from(a.m.entries());
        const n = entries.length;
        let off = Number(rt.toInt(offset));
        if (off < 0) off = Math.max(0, n + off);
        if (off > n) off = n;
        let end = n;
        if (length !== undefined && rt.deref(length) !== null) {
            const l = Number(rt.toInt(length));
            end = l < 0 ? Math.max(off, n + l) : Math.min(n, off + l);
        }
        const pk = preserve !== undefined && rt.truthy(preserve);
        const out = makeArr();
        for (let i = off; i < end; i++) {
            const [k, v] = entries[i];
            if (pk || typeof k === "string") arrSetInPlace(out, k, v);
            else arrPushInPlace(out, v);
        }
        return out;
    });
    reg("array_splice", function (arrRef, offset, length, replacement) {
        const a = asArr(arrRef, "array_splice");
        const entries = Array.from(a.m.entries());
        const n = entries.length;
        let off = Number(rt.toInt(offset));
        if (off < 0) off = Math.max(0, n + off);
        if (off > n) off = n;
        let end = n;
        if (length !== undefined && rt.deref(length) !== null) {
            const l = Number(rt.toInt(length));
            end = l < 0 ? Math.max(off, n + l) : Math.min(n, off + l);
        }
        const removed = makeArr();
        const kept = makeArr();
        for (let i = 0; i < off; i++) {
            const [k, v] = entries[i];
            if (typeof k === "string") arrSetInPlace(kept, k, v); else arrPushInPlace(kept, v);
        }
        if (replacement !== undefined) {
            const rep = rt.toArray(replacement);
            for (const v of rep.m.values()) arrPushInPlace(kept, v);
        }
        for (let i = off; i < end; i++) {
            const [k, v] = entries[i];
            if (typeof k === "string") arrSetInPlace(removed, k, v); else arrPushInPlace(removed, v);
        }
        for (let i = end; i < n; i++) {
            const [k, v] = entries[i];
            if (typeof k === "string") arrSetInPlace(kept, k, v); else arrPushInPlace(kept, v);
        }
        if (rt.isRef(arrRef)) arrRef.v = kept;
        return removed;
    }, 1);

    reg("array_map", function (cb) {
        cb = rt.deref(cb);
        const arrs = [];
        rt.needCallable(cb, "array_map", 1, true);
        for (let i = 1; i < arguments.length; i++) arrs.push(asArr(arguments[i], "array_map", i + 1));
        const out = makeArr();
        if (arrs.length === 1) {
            for (const [k, v] of arrs[0].m) {
                const res = cb === null ? rt.share(rt.deref(v)) : rt.call(cb, [rt.deref(v)], null, null, false);
                arrSetInPlace(out, k, res);
            }
            return out;
        }
        const lists = arrs.map(a => Array.from(a.m.values()));
        let maxLen = 0;
        for (const l of lists) if (l.length > maxLen) maxLen = l.length;
        for (let i = 0; i < maxLen; i++) {
            const callArgs = lists.map(l => i < l.length ? rt.deref(l[i]) : null);
            const res = cb === null ? (function () { const r = makeArr(); for (const x of callArgs) arrPushInPlace(r, x); return r; })() : rt.call(cb, callArgs, null, null, false);
            arrPushInPlace(out, res);
        }
        return out;
    });
    reg("array_filter", function (arr, cb, mode) {
        const a = asArr(arr, "array_filter");
        rt.needCallable(cb, "array_filter", 2, true);
        cb = cb !== undefined ? rt.deref(cb) : null;
        const m = mode !== undefined ? Number(rt.toInt(mode)) : 0;
        const out = makeArr();
        for (const [k, v] of a.m) {
            const dv = rt.deref(v);
            let keep;
            if (cb === null) keep = rt.truthy(dv);
            else if (m === 2) keep = rt.truthy(rt.call(cb, [k], null, null, false)); // ARRAY_FILTER_USE_KEY
            else if (m === 1) keep = rt.truthy(rt.call(cb, [dv, k], null, null, false)); // ARRAY_FILTER_USE_BOTH
            else keep = rt.truthy(rt.call(cb, [dv], null, null, false));
            if (keep) arrSetInPlace(out, k, dv);
        }
        return out;
    });
    reg("array_reduce", function (arr, cb, initial) {
        const a = asArr(arr, "array_reduce");
        rt.needCallable(cb, "array_reduce", 2);
        let acc = initial !== undefined ? rt.deref(initial) : null;
        for (const v of a.m.values()) {
            acc = rt.call(cb, [acc, rt.deref(v)], null, null, false);
        }
        return acc;
    });
    reg("array_walk", function (arrRef, cb, arg) {
        const a = cow(asArr(arrRef, "array_walk"));
        rt.needCallable(cb, "array_walk", 2);
        if (rt.isRef(arrRef)) arrRef.v = a;
        for (const [k, v] of a.m) {
            rt.walkItem(a, k, v, function (cell) {
                rt.call(cb, arg !== undefined ? [cell, k, rt.deref(arg)] : [cell, k], null, null, false);
            });
        }
        return true;
    }, 1);
    // Calls `fn` with a cell for the element and stores what it leaves there. The element stays a
    // reference only if it was one or the callback kept the cell.
    rt.walkItem = function (a, k, v, fn) {
        if (rt.isRef(v)) { fn(v); return; }
        const cell = rt.mkRef(v);
        fn(cell);
        if (cell.n === 1 && cell.v === v) return;
        a._e = null; a._kv = null;
        if (cell.n === 1) a.m.set(k, rt.share(cell.v));
        else { a.m.set(k, cell); a.hasRefs = true; }
    };

    reg("array_reverse", function (arr, preserve) {
        const a = asArr(arr, "array_reverse");
        const pk = preserve !== undefined && rt.truthy(preserve);
        const entries = Array.from(a.m.entries()).reverse();
        const out = makeArr();
        for (const [k, v] of entries) {
            if (pk || typeof k === "string") arrSetInPlace(out, k, v);
            else arrPushInPlace(out, v);
        }
        return out;
    });
    reg("array_unique", function (arr, flags) {
        const a = asArr(arr, "array_unique");
        const out = makeArr();
        const fl = flags === undefined ? 2 : Number(rt.toInt(flags));
        if (fl !== 2) {
            // Sort, then keep the first of each run of equal values, as PHP does.
            const cmp = sortCmp(fl);
            const entries = Array.from(a.m.entries());
            const order = entries.map(function (_, i) { return i; });
            const val = entries.map(function (e) { return rt.deref(e[1]); });
            order.sort(function (i, j) { return cmp(val[i], val[j]) || i - j; });
            const drop = new Set();
            let kept = order[0];
            for (let n = 1; n < order.length; n++) {
                if (cmp(val[kept], val[order[n]]) !== 0) { kept = order[n]; continue; }
                drop.add(Math.max(kept, order[n]));
                kept = Math.min(kept, order[n]);
            }
            for (let i = 0; i < entries.length; i++) if (!drop.has(i)) arrSetInPlace(out, entries[i][0], entries[i][1]);
            return out;
        }
        const seen = new Set();
        for (const [k, v] of a.m) {
            const s = rt.toStr(v);
            if (!seen.has(s)) {
                seen.add(s);
                arrSetInPlace(out, k, v);
            }
        }
        return out;
    });
    reg("array_flip", function (arr) {
        const a = asArr(arr, "array_flip");
        const out = makeArr();
        for (const [k, v] of a.m) arrSetInPlace(out, rt.deref(v), k);
        return out;
    });
    reg("array_chunk", function (arr, len, preserve) {
        const a = asArr(arr, "array_chunk");
        const n = Number(rt.toInt(len));
        if (n < 1) rt.throwError("ValueError", "array_chunk(): Argument #2 ($length) must be greater than 0");
        const pk = preserve !== undefined && rt.truthy(preserve);
        const out = makeArr();
        let cur = null, c = 0;
        for (const [k, v] of a.m) {
            if (cur === null) { cur = makeArr(); c = 0; }
            if (pk) arrSetInPlace(cur, k, v); else arrPushInPlace(cur, v);
            if (++c === n) { arrPushInPlace(out, cur); cur = null; }
        }
        if (cur !== null) arrPushInPlace(out, cur);
        return out;
    });
    reg("array_combine", function (keys, vals) {
        const ka = asArr(keys, "array_combine"), va = asArr(vals, "array_combine", 2);
        if (ka.m.size !== va.m.size) {
            rt.throwError("ValueError", "array_combine(): Argument #1 ($keys) and argument #2 ($values) must have the same number of elements");
        }
        const out = makeArr();
        const kv = Array.from(ka.m.values()), vv = Array.from(va.m.values());
        for (let i = 0; i < kv.length; i++) arrSetInPlace(out, kv[i], vv[i]);
        return out;
    });
    reg("array_column", function (arr, colKey, idxKey) {
        const a = asArr(arr, "array_column");
        const ck = rt.deref(colKey);
        const ik = idxKey !== undefined ? rt.deref(idxKey) : null;
        const out = makeArr();
        for (const row of a.m.values()) {
            const r = rt.deref(row);
            let val;
            if (ck === null) val = r;
            else if (r && r.__php === 1) {
                const k = arrKey(ck);
                if (!r.m.has(k)) continue;
                val = rt.deref(r.m.get(k));
            } else if (r && r.__php === 2) {
                val = R.propGet(r, rt.toStr(ck), false, null, true);
            } else continue;
            if (ik !== null) {
                let k2 = null;
                if (r && r.__php === 1 && r.m.has(arrKey(ik))) k2 = rt.deref(r.m.get(arrKey(ik)));
                else if (r && r.__php === 2) k2 = R.propGet(r, rt.toStr(ik), false, null, true);
                if (k2 !== null) { arrSetInPlace(out, k2, val); continue; }
            }
            arrPushInPlace(out, val);
        }
        return out;
    });
    reg("array_diff", function (first) {
        const a = asArr(first, "array_diff");
        const excl = new Set();
        for (let i = 1; i < arguments.length; i++) {
            const b = asArr(arguments[i], "array_diff", i + 1);
            for (const v of b.m.values()) excl.add(rt.toStr(v));
        }
        const out = makeArr();
        for (const [k, v] of a.m) if (!excl.has(rt.toStr(v))) arrSetInPlace(out, k, v);
        return out;
    });
    reg("array_diff_key", function (first) {
        const a = asArr(first, "array_diff_key");
        const out = makeArr();
        for (const [k, v] of a.m) {
            let found = false;
            for (let i = 1; i < arguments.length; i++) {
                if (asArr(arguments[i], "array_diff_key", i + 1).m.has(k)) { found = true; break; }
            }
            if (!found) arrSetInPlace(out, k, v);
        }
        return out;
    });
    reg("array_intersect", function (first) {
        const a = asArr(first, "array_intersect");
        const sets = [];
        for (let i = 1; i < arguments.length; i++) {
            const s = new Set();
            for (const v of asArr(arguments[i], "array_intersect", i + 1).m.values()) s.add(rt.toStr(v));
            sets.push(s);
        }
        const out = makeArr();
        for (const [k, v] of a.m) {
            const sv = rt.toStr(v);
            if (sets.every(s => s.has(sv))) arrSetInPlace(out, k, v);
        }
        return out;
    });
    reg("array_intersect_key", function (first) {
        const a = asArr(first, "array_intersect_key");
        const out = makeArr();
        for (const [k, v] of a.m) {
            let ok = true;
            for (let i = 1; i < arguments.length; i++) {
                if (!asArr(arguments[i], "array_intersect_key", i + 1).m.has(k)) { ok = false; break; }
            }
            if (ok) arrSetInPlace(out, k, v);
        }
        return out;
    });
    reg("array_fill", function (start, count, val) {
        let s = rt.toInt(start);
        const c = Number(rt.toInt(count));
        if (c < 0) rt.throwError("ValueError", "array_fill(): Argument #2 ($count) must be greater than or equal to 0");
        const out = makeArr();
        for (let i = 0; i < c; i++, s++) arrSetInPlace(out, s, val);
        return out;
    });
    reg("array_fill_keys", function (keys, val) {
        const ka = asArr(keys, "array_fill_keys");
        const out = makeArr();
        for (const k of ka.m.values()) arrSetInPlace(out, k, val);
        return out;
    });
    reg("array_pad", function (arr, size, val) {
        const a = asArr(arr, "array_pad");
        const sz = Number(rt.toInt(size));
        const absSz = Math.abs(sz);
        if (absSz <= a.m.size) return cloneArr(a);
        const padCount = absSz - a.m.size;
        const out = makeArr();
        if (sz < 0) {
            for (let i = 0; i < padCount; i++) arrPushInPlace(out, val);
            for (const [k, v] of a.m) { if (typeof k === "string") arrSetInPlace(out, k, v); else arrPushInPlace(out, v); }
        } else {
            for (const [k, v] of a.m) { if (typeof k === "string") arrSetInPlace(out, k, v); else arrPushInPlace(out, v); }
            for (let i = 0; i < padCount; i++) arrPushInPlace(out, val);
        }
        return out;
    });
    // array_sum() and array_product() count a non-numeric string as 0 and skip arrays and objects.
    function foldNumbers(a, acc, op) {
        for (let v of a.m.values()) {
            v = rt.deref(v);
            let n = rt.numOperand(v);
            if (n === undefined) {
                if (typeof v !== "string") continue;
                n = 0n;
            }
            acc = op(acc, n);
        }
        return acc;
    }
    reg("array_sum", function (arr) { return foldNumbers(asArr(arr, "array_sum"), 0n, R.add); });
    reg("array_product", function (arr) { return foldNumbers(asArr(arr, "array_product"), 1n, R.mul); });
    reg("array_any", function (arr, cb) {
        const a = asArr(arr, "array_any");
        rt.needCallable(cb, "array_any", 2);
        for (const [k, v] of a.m) if (rt.truthy(rt.call(cb, [rt.deref(v), k], null, null, false))) return true;
        return false;
    });
    reg("array_all", function (arr, cb) {
        const a = asArr(arr, "array_all");
        rt.needCallable(cb, "array_all", 2);
        for (const [k, v] of a.m) if (!rt.truthy(rt.call(cb, [rt.deref(v), k], null, null, false))) return false;
        return true;
    });
    reg("array_find", function (arr, cb) {
        const a = asArr(arr, "array_find");
        rt.needCallable(cb, "array_find", 2);
        for (const [k, v] of a.m) if (rt.truthy(rt.call(cb, [rt.deref(v), k], null, null, false))) return rt.deref(v);
        return null;
    });
    reg("range", function (start, end, step) {
        start = rt.deref(start); end = rt.deref(end);
        const out = makeArr();
        const argErr = function (msg) { rt.throwError("ValueError", "range(): Argument #3 ($step) " + msg); };
        let st = step !== undefined ? rt.numOperand(rt.deref(step)) : 1n;
        if (st === undefined) st = 0n;
        if (typeof st === "number") {
            if (!Number.isFinite(st)) argErr("must be a finite number, " + rt.formatFloat(st) + " provided");
            if (Number.isInteger(st) && Math.abs(st) < 9223372036854775808) st = BigInt(st);
        }
        if (Number(st) === 0) argErr("cannot be 0");
        const down = st < 0;
        if (down) st = -st;
        // A bound is an int, a float, or a byte (a string that is not a number).
        const bound = function (v, n) {
            if (typeof v === "string") {
                if (v === "") return 0n;
                const p = rt.parseNumericString(v);
                return p === null ? v.charAt(0) : p.isInt ? p.iv : p.fv;
            }
            const x = rt.numOperand(v);
            if (x === undefined) rt.throwError("TypeError", "range(): Argument #" + n + " must be of type string|int|float, " + rt.getDebugType(v) + " given");
            if (typeof x === "number" && !Number.isFinite(x)) rt.throwError("ValueError", "range(): Argument #" + n + " must be a finite number, " + rt.formatFloat(x) + " provided");
            return x;
        };
        let s = bound(start, "1 ($start)"), e = bound(end, "2 ($end)");
        // Two one-byte strings give bytes, also when they are digits.
        const byte = function (v, x) { return typeof x === "string" || (typeof v === "string" && v.length === 1); };
        if (typeof st === "bigint" && byte(start, s) && byte(end, e)) {
            s = start.charCodeAt(0); e = end.charCodeAt(0);
            const d = Number(st);
            if (s !== e && Math.abs(e - s) < d) argErr("must be less than the range spanned by argument #1 ($start) and argument #2 ($end)");
            if (s < e && down) argErr("must be greater than 0 for increasing ranges");
            for (let i = 0, n = Math.floor(Math.abs(e - s) / d); i <= n; i++) {
                arrPushInPlace(out, String.fromCharCode(s <= e ? s + i * d : s - i * d));
            }
            return out;
        }
        if (typeof s === "string") s = 0n;
        if (typeof e === "string") e = 0n;
        const isFloat = typeof s === "number" || typeof e === "number" || typeof st === "number";
        if (isFloat) { s = Number(s); e = Number(e); st = Number(st); }
        if (s < e && down) argErr("must be greater than 0 for increasing ranges");
        if (s === e) { arrPushInPlace(out, s); return out; }
        const span = s < e ? e - s : s - e;
        if (span < st) argErr("must be less than the range spanned by argument #1 ($start) and argument #2 ($end)");
        const n = isFloat ? Math.floor(span / st + 0.5) : Number(span / st);
        if (n >= 0x3FFFFFFF) rt.throwError("ValueError", "The supplied range exceeds the maximum array size: start=" + rt.toStr(s) + " end=" + rt.toStr(e));
        for (let i = 0; i <= n; i++) {
            const x = isFloat ? (s < e ? s + i * st : s - i * st) : (s < e ? s + BigInt(i) * st : s - BigInt(i) * st);
            if (s < e ? x > e : x < e) break;
            arrPushInPlace(out, x);
        }
        return out;
    });

    // ---- Sorting (sort, rsort, asort, arsort, ksort, krsort, usort, uasort, uksort) ----
    // Comparison for the SORT_* flags: 0 regular, 1 numeric, 2 string, 5 locale string,
    // 6 natural; + 8 ignores case for strings.
    function sortCmp(flags) {
        const kind = flags & ~8, fold = (flags & 8) !== 0;
        const text = function (v) { const s = rt.toStr(v); return fold ? rt.asciiLower(s) : s; };
        if (kind === 1) return function (x, y) { const a = rt.toFloat(x), b = rt.toFloat(y); return a < b ? -1 : a > b ? 1 : 0; };
        if (kind === 2 || kind === 5) return function (x, y) { const a = text(x), b = text(y); return a < b ? -1 : a > b ? 1 : 0; };
        if (kind === 6) return function (x, y) { return rt.strnatcmp(text(x), text(y)); };
        return function (x, y) { const c = rt.phpCmp(x, y); return c === 0n ? 0 : c === -1n ? -1 : 1; };
    }
    rt.sortCmp = sortCmp;
    function userCmp(cb) {
        return function (x, y) {
            const r = rt.deref(rt.call(cb, [x, y], null, null, false));
            if (typeof r === "bigint") return r < 0n ? -1 : r > 0n ? 1 : 0;
            // `$a > $b` as a comparison only tells "greater": ask again with the operands swapped.
            if (r === false) return rt.truthy(rt.call(cb, [y, x], null, null, false)) ? -1 : 0;
            const n = rt.toInt(r);
            return n < 0n ? -1 : n > 0n ? 1 : 0;
        };
    }
    // Sorts plain values when all are ints, all floats or all non-numeric strings, without a
    // comparison callback. Returns null for other contents.
    function sortPlain(vals, kind) {
        const n = vals.length;
        if (n === 0) return vals;
        const t = typeof vals[0];
        if (t === "bigint" && kind <= 1) {
            const f = new Float64Array(n);
            for (let i = 0; i < n; i++) {
                const v = vals[i];
                if (typeof v !== "bigint" || v > 9007199254740991n || v < -9007199254740991n) return null;
                f[i] = Number(v);
            }
            f.sort();
            for (let i = 0; i < n; i++) vals[i] = BigInt(f[i]);
            return vals;
        }
        if (t === "number" && kind <= 1) {
            const f = new Float64Array(n);
            for (let i = 0; i < n; i++) {
                const v = vals[i];
                if (typeof v !== "number" || v !== v || (v === 0 && 1 / v < 0)) return null;
                f[i] = v;
            }
            f.sort();
            for (let i = 0; i < n; i++) vals[i] = f[i];
            return vals;
        }
        if (t === "string" && (kind === 0 || kind === 2)) {
            for (let i = 0; i < n; i++) {
                const v = vals[i];
                if (typeof v !== "string") return null;
                if (kind === 0 && v !== "") {
                    // A string that may be a number compares as one.
                    const c = v.charCodeAt(0);
                    if (c <= 57 && (c >= 48 || c === 45 || c === 43 || c === 46 || c === 32 || (c >= 9 && c <= 13))) return null;
                }
            }
            vals.sort();
            return vals;
        }
        return null;
    }
    function sortHelper(fname, arrRef, cmpFn, keepKeys, byKey, reverse, flags) {
        const a = asArr(arrRef, fname);
        if (cmpFn !== null) rt.needCallable(cmpFn, fname, 2);
        const out = makeArr();
        const kind = flags === undefined ? 0 : Number(rt.toInt(flags));
        if (cmpFn === null && !keepKeys && !a.hasRefs) {
            const vals = sortPlain(Array.from(a.m.values()), kind);
            if (vals !== null) {
                if (reverse) vals.reverse();
                for (let i = 0; i < vals.length; i++) arrPushInPlace(out, vals[i]);
                if (rt.isRef(arrRef)) arrRef.v = out;
                return true;
            }
        }
        const cmp = cmpFn !== null ? userCmp(cmpFn) : sortCmp(kind);
        const entries = Array.from(a.m.entries());
        if (byKey) {
            entries.sort(reverse
                ? function (x, y) { return cmp(y[0], x[0]); }
                : function (x, y) { return cmp(x[0], y[0]); });
        } else if (a.hasRefs) {
            entries.sort(reverse
                ? function (x, y) { return cmp(rt.deref(y[1]), rt.deref(x[1])); }
                : function (x, y) { return cmp(rt.deref(x[1]), rt.deref(y[1])); });
        } else {
            entries.sort(reverse
                ? function (x, y) { return cmp(y[1], x[1]); }
                : function (x, y) { return cmp(x[1], y[1]); });
        }
        for (let i = 0; i < entries.length; i++) {
            const e = entries[i];
            if (keepKeys) R.arrRefLitOrSet(out, e[0], e[1]);
            else R.arrRefLitOrSet(out, undefined, e[1]);
        }
        if (rt.isRef(arrRef)) arrRef.v = out;
        return true;
    }
    // Adds an entry of another array and keeps it a reference if something else holds it too.
    R.arrRefLitOrSet = function (a, k, v) {
        if (v !== null && typeof v === "object" && v.__php === 5 && v.n !== 1) R.arrRefLit(a, k, v);
        else if (k === undefined) arrPushInPlace(a, v);
        else arrSetInPlace(a, k, v);
    };
    reg("sort", function (a, fl) { return sortHelper("sort", a, null, false, false, false, fl); }, 1);
    reg("rsort", function (a, fl) { return sortHelper("rsort", a, null, false, false, true, fl); }, 1);
    reg("asort", function (a, fl) { return sortHelper("asort", a, null, true, false, false, fl); }, 1);
    reg("arsort", function (a, fl) { return sortHelper("arsort", a, null, true, false, true, fl); }, 1);
    reg("ksort", function (a, fl) { return sortHelper("ksort", a, null, true, true, false, fl); }, 1);
    reg("krsort", function (a, fl) { return sortHelper("krsort", a, null, true, true, true, fl); }, 1);
    reg("usort", function (a, cb) { return sortHelper("usort", a, cb, false, false, false); }, 1);
    reg("uasort", function (a, cb) { return sortHelper("uasort", a, cb, true, false, false); }, 1);
    reg("uksort", function (a, cb) { return sortHelper("uksort", a, cb, true, true, false); }, 1);
    reg("natsort", function (a) { return sortHelper("natsort", a, null, true, false, false, 6n); }, 1);
    reg("natcasesort", function (a) { return sortHelper("natcasesort", a, null, true, false, false, 14n); }, 1);
    // array_multisort(&$a, order, flags, &$b, ...): sorts rows by the first array, then the next.
    reg("array_multisort", function () {
        const cols = [];
        for (let i = 0; i < arguments.length; i++) {
            const v = rt.deref(arguments[i]);
            if (v && v.__php === 1) {
                cols.push({ ref: arguments[i], entries: Array.from(v.m.entries()), desc: false, flags: 0 });
            } else {
                const n = Number(rt.toInt(v)), c = cols[cols.length - 1];
                if (c === undefined) rt.throwError("TypeError", "array_multisort(): Argument #1 ($array) must be an array or a sort flag");
                if (n === 3 || n === 4) c.desc = n === 3;
                else c.flags = n;
            }
        }
        const n = cols[0].entries.length;
        const idx = [];
        for (let i = 0; i < n; i++) idx.push(i);
        for (const c of cols) {
            if (c.entries.length !== n) rt.throwError("ValueError", "Array sizes are inconsistent");
            c.cmp = sortCmp(c.flags);
            c.vals = c.entries.map(function (e) { return rt.deref(e[1]); });
        }
        idx.sort(function (i, j) {
            for (const c of cols) {
                const r = c.desc ? c.cmp(c.vals[j], c.vals[i]) : c.cmp(c.vals[i], c.vals[j]);
                if (r !== 0) return r;
            }
            return i - j;
        });
        for (const c of cols) {
            if (!rt.isRef(c.ref)) continue;
            const out = makeArr();
            for (let i = 0; i < n; i++) {
                const e = c.entries[idx[i]];
                R.arrRefLitOrSet(out, typeof e[0] === "string" ? e[0] : undefined, e[1]);
            }
            c.ref.v = out;
        }
        return true;
    }, 0x7FFFFFFF);

    // ---- Internal array cursor ----
    function cursorEntries(a) {
        if (a._e === null || a._e === undefined) a._e = Array.from(a.m.entries());
        return a._e;
    }
    reg("reset", function (arrRef) {
        const a = cow(asArr(arrRef, "reset"));
        a.pos = 0;
        if (rt.isRef(arrRef)) arrRef.v = a;
        const e = cursorEntries(a);
        return e.length > 0 ? rt.deref(e[0][1]) : false;
    }, 1);
    reg("end", function (arrRef) {
        const a = cow(asArr(arrRef, "end"));
        a.pos = Math.max(0, a.m.size - 1);
        if (rt.isRef(arrRef)) arrRef.v = a;
        const e = cursorEntries(a);
        return e.length > 0 ? rt.deref(e[e.length - 1][1]) : false;
    }, 1);
    reg("current", function (arr) {
        const a = asArr(arr, "current");
        const e = cursorEntries(a);
        return (a.pos >= 0 && a.pos < e.length) ? rt.deref(e[a.pos][1]) : false;
    });
    reg("key", function (arr) {
        const a = asArr(arr, "key");
        const e = cursorEntries(a);
        return (a.pos >= 0 && a.pos < e.length) ? e[a.pos][0] : null;
    });
    reg("next", function (arrRef) {
        const a = cow(asArr(arrRef, "next"));
        a.pos++;
        if (rt.isRef(arrRef)) arrRef.v = a;
        const e = cursorEntries(a);
        return (a.pos >= 0 && a.pos < e.length) ? rt.deref(e[a.pos][1]) : false;
    }, 1);
    reg("prev", function (arrRef) {
        const a = cow(asArr(arrRef, "prev"));
        a.pos--;
        if (rt.isRef(arrRef)) arrRef.v = a;
        const e = cursorEntries(a);
        return (a.pos >= 0 && a.pos < e.length) ? rt.deref(e[a.pos][1]) : false;
    }, 1);

    // ---- Scope-aware compact / extract / get_defined_vars helpers ----
    R.compact = function (scope, names) {
        const out = makeArr();
        function add(x) {
            x = rt.deref(x);
            if (x && x.__php === 1) {
                for (const v of x.m.values()) add(v);
            } else {
                const n = rt.toStr(x);
                if (scope.has(n)) arrSetInPlace(out, n, scope.get(n).v);
            }
        }
        for (let i = 0; i < names.length; i++) add(names[i]);
        return out;
    };
    // `f($a[])` for a parameter that is not by reference.
    R.noReadIndex = function () { rt.throwError("Error", "Cannot use [] for reading"); };
    // `arr` is the variable's cell when the call has flags, for EXTR_REFS.
    R.extract = function (scope, arr, flags, prefix) {
        const mode = flags === undefined ? 0 : Number(rt.toInt(flags));
        const how = mode & 0xff, refs = (mode & 256) !== 0;
        if (how > 6) rt.throwError("ValueError", "extract(): Argument #2 ($flags) must be a valid extract type");
        if (how >= 2 && how <= 5 && prefix === undefined) rt.throwError("ValueError", "extract(): Argument #3 ($prefix) is required when using this extract type");
        const pre = prefix === undefined ? "" : rt.toStr(prefix) + "_";
        let a = asArr(arr, "extract");
        if (refs && rt.isRef(arr)) { a = cow(a); arr.v = a; }
        const valid = function (n) { return /^[a-zA-Z_\x80-\xff][a-zA-Z0-9_\x80-\xff]*$/.test(n) && n !== "this"; };
        let count = 0n;
        for (const k of Array.from(a.m.keys())) {
            let name = String(k);
            const exists = scope.has(name);
            if (typeof k !== "string") {
                if (how !== 3 && how !== 4) continue;
                name = pre + name;
            } else if (how === 3 || (how === 2 && exists) || (how === 4 && !valid(name))) {
                name = pre + name;
            } else if (how === 5) {
                if (!exists) continue;
                name = pre + name;
            } else if ((how === 1 && exists) || (how === 6 && !exists)) {
                continue;
            }
            if (!valid(name) || name === "GLOBALS") continue;
            if (refs) R.sbind(scope, name, R.idxRefPath({ __php: 5, v: a, n: 1 }, [k]));
            else R.sset(scope, name, a.m.get(k));
            count++;
        }
        return count;
    };
    R.getDefinedVars = function (scope) {
        const out = makeArr();
        for (const [k, cell] of scope) arrSetInPlace(out, k, cell.v);
        return out;
    };
})(__zipp_php);
