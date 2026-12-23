/* ZIPP Rust runtime — core value model, formatting, equality, ordering, cloning,
 * arithmetic, references, pattern helpers, and type/trait dispatch. Apache-2.0.
 */
var __zipp_rs = (function () {
    "use strict";
    const R = {};
    const rt = {};
    R.__rt = rt;

    const ITER_DONE = { __rs_done: true };
    R.ITER_DONE = ITER_DONE;

    // ---- Panic & Exit sentinels ----
    function RsPanic(msg) {
        this.isRsPanic = true;
        this.message = strVal(msg);
    }
    function RsExit(code) {
        this.isRsExit = true;
        this.code = code | 0;
    }
    rt.RsPanic = RsPanic;
    rt.RsExit = RsExit;

    function rsPanic(msg) {
        throw new RsPanic(msg);
    }
    R.panic = function (msg, prefix) {
        const e = new RsPanic(prefix === undefined ? msg : prefix + strVal(msg));
        // The payload is a `&str` for a plain literal, else a `String`.
        e.payload = typeof msg === "string" ? "str" : "String";
        throw e;
    };
    R.exit = function (code) {
        throw new RsExit(code === undefined ? 0 : (Number(deref(code)) | 0));
    };

    // ---- String / UTF-8 byte helpers ----
    function strVal(v) {
        v = deref(v);
        if (typeof v === "string") return v;
        if (v && typeof v === "object") {
            if (v.__rs === 4) return v.s;
            if (v.__rs === 5) return v.ch;
            if (v.__rs === 2 && v.__enum === "Method") return v.__var;
            if (v.__rs === 15) {
                if (v.kind === "path") return v.p;
                if (v.kind === "uri") return v.raw;
                if (v.kind === "header_value") return v.v;
                if (v.kind === "header_name") return v.n;
                if (v.kind === "uuid" || v.kind === "argon2_hash") return v.s;
                if (v.kind === "ip_addr") return v.ip;
                if (v.kind === "socket_addr") return v.ip.indexOf(":") >= 0 ? ("[" + v.ip + "]:" + v.port) : (v.ip + ":" + v.port);
                if (v.kind === "digest_bytes") return v.hex;
                if (v.kind === "anyhow_error" || v.kind === "io_error" || v.kind === "sqlx_db_error") return v.msg;
            }
        }
        return String(v);
    }
    rt.strVal = strVal;

    function mkString(s) {
        return { __rs: 4, s: typeof s === "string" ? s : strVal(s) };
    }
    R.mkString = mkString;

    // A `char` never changes, so the common ones are made once.
    const ASCII = [];
    for (let i = 0; i < 128; i++) ASCII.push({ __rs: 5, ch: String.fromCharCode(i), cp: i });
    // The character that starts at `i`, and the one that ends before it.
    function charAt(s, i) {
        const c = s.charCodeAt(i);
        return c < 128 ? ASCII[c] : mkChar(s.codePointAt(i));
    }
    R.charAt = charAt;
    R.charBefore = function (s, i) {
        const c = s.charCodeAt(i - 1);
        if (c < 128) return ASCII[c];
        return mkChar(s.codePointAt(c >= 0xDC00 && c <= 0xDFFF && i > 1 ? i - 2 : i - 1));
    };
    R.charSize = function (c) { return c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4; };

    function mkChar(c) {
        if (typeof c === "number") {
            if (c < 128 && c >= 0) return ASCII[c];
            const ch = String.fromCodePoint(c);
            return { __rs: 5, ch: ch, cp: c };
        }
        const s = String(c);
        return { __rs: 5, ch: s, cp: s.codePointAt(0) || 0 };
    }
    R.mkChar = mkChar;

    function mkDeque(init) {
        const n = init ? init.length : 0;
        let cap = 8;
        while (cap < n) cap <<= 1;
        const buf = new Array(cap);
        for (let i = 0; i < n; i++) buf[i] = init[i];
        return { __rs: 12, buf: buf, head: 0, len: n };
    }
    function dequeToArray(d) {
        const n = d.len, b = d.buf, m = b.length - 1, h = d.head;
        const out = new Array(n);
        for (let i = 0; i < n; i++) out[i] = b[(h + i) & m];
        return out;
    }
    rt.mkDeque = mkDeque;
    rt.dequeToArray = dequeToArray;

    function utf8ByteLen(s) {
        const n = s.length;
        let len = n;
        for (let i = 0; i < n; i++) {
            const c = s.charCodeAt(i);
            if (c >= 0x80) {
                if (c < 0x800) len += 1;
                else if (c >= 0xD800 && c <= 0xDBFF) { len += 2; i++; }
                else len += 2;
            }
        }
        return len;
    }
    rt.utf8ByteLen = utf8ByteLen;
    R.strLen = utf8ByteLen;

    function strToUtf8Bytes(s) {
        const out = [];
        for (let i = 0; i < s.length; i++) {
            let cp = s.codePointAt(i);
            if (cp > 0xFFFF) i++;
            if (cp < 0x80) out.push(cp);
            else if (cp < 0x800) {
                out.push(0xC0 | (cp >> 6), 0x80 | (cp & 0x3F));
            } else if (cp < 0x10000) {
                out.push(0xE0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3F), 0x80 | (cp & 0x3F));
            } else {
                out.push(
                    0xF0 | (cp >> 18),
                    0x80 | ((cp >> 12) & 0x3F),
                    0x80 | ((cp >> 6) & 0x3F),
                    0x80 | (cp & 0x3F)
                );
            }
        }
        return out;
    }
    rt.strToUtf8Bytes = strToUtf8Bytes;
    // `s.as_bytes()[i]` in a loop converts the text only once. Nothing can
    // write to the bytes of a `&str`.
    let bytesText = "", textBytes = [];
    R.strBytes = function (s) {
        if (s !== bytesText) {
            textBytes = strToUtf8Bytes(s);
            bytesText = s;
        }
        return { __rs: 7, items: textBytes };
    };

    function utf8BytesToStr(bytes) {
        let out = "";
        let i = 0;
        const n = bytes.length;
        while (i < n) {
            const b0 = bytes[i++] & 0xFF;
            if (b0 < 0x80) {
                out += String.fromCharCode(b0);
            } else if ((b0 & 0xE0) === 0xC0 && i < n) {
                const b1 = bytes[i++] & 0x3F;
                out += String.fromCharCode(((b0 & 0x1F) << 6) | b1);
            } else if ((b0 & 0xF0) === 0xE0 && i + 1 < n) {
                const b1 = bytes[i++] & 0x3F;
                const b2 = bytes[i++] & 0x3F;
                out += String.fromCharCode(((b0 & 0x0F) << 12) | (b1 << 6) | b2);
            } else if ((b0 & 0xF8) === 0xF0 && i + 2 < n) {
                const b1 = bytes[i++] & 0x3F;
                const b2 = bytes[i++] & 0x3F;
                const b3 = bytes[i++] & 0x3F;
                const cp = ((b0 & 0x07) << 18) | (b1 << 12) | (b2 << 6) | b3;
                out += (cp <= 0x10FFFF && (cp < 0xD800 || cp > 0xDFFF)) ? String.fromCodePoint(cp) : "\uFFFD";
            } else {
                out += "\uFFFD";
            }
        }
        return out;
    }
    rt.utf8BytesToStr = utf8BytesToStr;

    // ---- References & Smart-Pointer Auto-Deref ----
    function isRef(v) {
        return v !== null && typeof v === "object" && v.__rs === 6;
    }

    function derefOne(v) {
        if (v !== null && typeof v === "object") {
            if (v.__rs === 6) return v.get ? v.get() : v.v;
            if (v.__rs === 14 && (v.kind === "box" || v.kind === "rc" || v.kind === "arc" || v.kind === "guard")) {
                return v.get ? v.get() : v.v;
            }
        }
        return v;
    }

    function deref(v) {
        let guard = 0;
        while (v !== null && typeof v === "object" && guard++ < 16) {
            if (v.__rs === 6) {
                v = v.get ? v.get() : v.v;
            } else if (v.__rs === 14 && (v.kind === "box" || v.kind === "rc" || v.kind === "arc" || v.kind === "guard")) {
                v = v.get ? v.get() : v.v;
            } else {
                break;
            }
        }
        return v;
    }
    rt.deref = deref;
    rt.derefOne = derefOne;
    R.deref = deref;
    R.derefOne = derefOne;

    R.mkRef = function (v) {
        return { __rs: 6, v: v };
    };
    // Structs, tuples and collections are references by themselves: a `&mut` to
    // one is the object, and assigning through it overwrites its contents.
    // Everything else needs a cell that knows its place.
    function isPlace(v) {
        if (v === null || typeof v !== "object") return false;
        const t = v.__rs;
        return t === 1 || t === 3 || t === 7 || (t >= 10 && t <= 13);
    }
    rt.isPlace = isPlace;
    function overwrite(dst, src) {
        if (dst !== src) for (const k in src) dst[k] = src[k];
    }
    // A shallow copy that keeps the old contents when a place is overwritten.
    function detach(v) {
        if (!isPlace(v)) return v;
        const out = {};
        for (const k in v) out[k] = v[k];
        return out;
    }
    rt.detach = detach;
    R.refOf = function (v) {
        return isPlace(v) ? v : { __rs: 6, v: v };
    };
    R.mkPropRef = function (obj, prop) {
        const target = deref(obj);
        const cur = target[prop];
        if (isPlace(cur)) return cur;
        return {
            __rs: 6,
            get: function () { return target[prop]; },
            set: function (val) { target[prop] = val; }
        };
    };
    R.mkTupleIdxRef = function (tup, idx) {
        const target = deref(tup);
        const cur = target.__items ? target.__items[idx] : target[idx];
        if (isPlace(cur)) return cur;
        return {
            __rs: 6,
            get: function () { return target.__items ? target.__items[idx] : target[idx]; },
            set: function (val) {
                if (target.__items) target.__items[idx] = val;
                else target[idx] = val;
            }
        };
    };
    // The element `i` of an array, as a reference.
    function itemRef(arr, i) {
        const cur = arr[i];
        if (isPlace(cur)) return cur;
        return {
            __rs: 6,
            get: function () { return arr[i]; },
            set: function (val) { arr[i] = val; }
        };
    }
    rt.itemRef = itemRef;
    R.mkIdxRef = function (coll, idx) {
        const target = deref(coll);
        const k = deref(idx);
        if (k !== null && typeof k === "object" && k.__rs === 9) return sliceView(target, k);
        if (target && target.__rs === 7) {
            const i = Number(k);
            if (!(i >= 0 && i < target.items.length)) boundsPanic(target.items.length, k);
            return itemRef(target.items, i);
        }
        if (target && target.__rs === 12) {
            const i = Number(k);
            if (!(i >= 0 && i < target.len)) rsPanic("Out of bounds access");
            return itemRef(target.buf, (target.head + i) & (target.buf.length - 1));
        }
        if (target && target.__rs === 10) {
            const cur = rt.mapGetRaw(target, k);
            if (isPlace(cur)) return cur;
            return {
                __rs: 6,
                get: function () { return rt.mapGetRaw(target, k); },
                set: function (val) { rt.mapSetRaw(target, k, val); }
            };
        }
        if (target && target.__rs === 1) {
            const m = lookupTraitMethod("IndexMut", target.__type, "index_mut");
            if (m) return m(target, idx);
        }
        return itemRef(target, k);
    };
    function boundsPanic(len, i) {
        rsPanic("index out of bounds: the len is " + len + " but the index is " + deref(i));
    }
    R.boundsPanic = boundsPanic;
    // A byte range of a string. Both ends have to be on character boundaries.
    function sliceStr(s, range) {
        const plain = !/[^\x00-\x7f]/.test(s);
        const len = plain ? s.length : utf8ByteLen(s);
        const st = range.start === null ? 0 : Number(range.start);
        const en = range.end === null ? len : (range.inclusive ? Number(range.end) + 1 : Number(range.end));
        const from = en < st || en > len ? -1 : plain ? st : charOffset(s, st);
        const to = from < 0 ? -1 : plain ? en : charOffset(s, en);
        if (from >= 0 && to >= 0) return s.slice(from, to);
        rsPanic(sliceError(s, st, en, len));
    }
    rt.sliceStr = sliceStr;
    // UTF-16 offset of a byte offset, or -1 inside a character.
    function charOffset(s, byte) {
        let at = 0, i = 0;
        for (; i < s.length && at < byte; i++) {
            const c = s.charCodeAt(i);
            if (c < 0x80) at += 1;
            else if (c < 0x800) at += 2;
            else if (c >= 0xD800 && c < 0xDC00) { at += 4; i++; }
            else at += 3;
        }
        return at === byte ? i : -1;
    }
    rt.charOffset = charOffset;
    function sliceError(s, st, en, len) {
        if (st > len || en > len) return "byte index " + (st > len ? st : en) + " is out of bounds of `" + s + "`";
        if (st > en) return "begin <= end (" + st + " <= " + en + ") when slicing `" + s + "`";
        const bad = charOffset(s, st) < 0 ? st : en;
        let at = 0;
        for (const c of s) {
            const n = utf8ByteLen(c);
            if (bad > at && bad < at + n) {
                return "byte index " + bad + " is not a char boundary; it is inside " + escapeRust(c, "'") + " (bytes " + at + ".." + (at + n) + ") of `" + s + "`";
            }
            at += n;
        }
        return "byte index " + bad + " is not a char boundary";
    }

    // ---- Slices ----
    // `&mut v[a..b]` is a view: a Vec whose `items` reads and writes the range
    // of the base array. A shared slice may copy, since nothing can change it.
    function rangeBounds(r, len) {
        const s = r.start === null ? 0 : Number(r.start);
        const e = r.end === null ? len : (r.inclusive ? Number(r.end) + 1 : Number(r.end));
        if (s > e) rsPanic("slice index starts at " + s + " but ends at " + e);
        if (e > len) {
            rsPanic(r.end === null
                ? "range start index " + s + " out of range for slice of length " + len
                : "range end index " + e + " out of range for slice of length " + len);
        }
        return [s, e];
    }
    rt.rangeBounds = rangeBounds;
    function sliceView(target, range) {
        target = deref(target);
        if (target && target.__rs === 12) target = rt.contiguous(target);
        if (!target || target.__rs !== 7) return R.index(target, range);
        const b = rangeBounds(range, target.items.length);
        return subView(target, b[0], b[1]);
    }
    rt.sliceView = sliceView;
    function subView(target, s, e) {
        const items = target.items;
        if (s === 0 && e === items.length) return target;
        return { __rs: 7, items: viewItems(items.__base || items, (items.__off || 0) + s, e - s) };
    }
    rt.subView = subView;
    const viewHandler = {
        get: function (t, k) {
            const i = typeof k === "string" ? +k : NaN;
            return i >= 0 && i < t.length ? t.__base[t.__off + i] : t[k];
        },
        set: function (t, k, v) {
            const i = typeof k === "string" ? +k : NaN;
            if (i >= 0 && i < t.length) t.__base[t.__off + i] = v;
            else t[k] = v;
            return true;
        }
    };
    function viewItems(base, off, len) {
        const t = base.slice(off, off + len);
        Object.defineProperty(t, "__base", { value: base });
        Object.defineProperty(t, "__off", { value: off });
        return new Proxy(t, viewHandler);
    }
    R.rget = function (ref) {
        if (ref && typeof ref === "object" && ref.__rs === 6) {
            return ref.get ? ref.get() : ref.v;
        }
        if (ref && typeof ref === "object" && ref.__rs === 14) {
            return ref.get ? ref.get() : ref.v;
        }
        return ref;
    };
    R.rset = function (ref, val) {
        if (ref && typeof ref === "object") {
            if (ref.__rs === 6 || ref.__rs === 14) {
                if (ref.set) ref.set(val);
                else {
                    const cur = ref.v;
                    if (ref.__rs === 6 && cur && typeof cur === "object" && (cur.__rs === 6 || cur.kind === "guard")) R.rset(cur, val);
                    else ref.v = val;
                }
                return undefined;
            }
            if (isPlace(ref)) {
                val = deref(val);
                if (isPlace(val) && val.__rs === ref.__rs) { overwrite(ref, val); return undefined; }
            }
        }
        rsPanic("cannot assign through non-reference");
    };

    // ---- Core constructors: Struct, Enum, Tuple, Vec, Range, Option, Result ----
    R.mkStruct = function (typeName, fieldsObj, restObj) {
        const out = { __rs: 1, __type: typeName, __tuple: false };
        const meta = structs[typeName];
        const base = restObj === undefined || restObj === null ? null : deref(restObj);
        // Fields go in declaration order, so that every value of a type has
        // the same shape and derived traits see the fields in order.
        if (meta && meta.fields && (base || Object.keys(fieldsObj || {}).length === meta.fields.length)) {
            for (let i = 0; i < meta.fields.length; i++) {
                const k = meta.fields[i][0];
                const v = fieldsObj && Object.prototype.hasOwnProperty.call(fieldsObj, k) ? fieldsObj[k] : base ? base[k] : undefined;
                out[k] = v;
                if (v !== null && typeof v === "object" && meta.fields[i][1].indexOf("Map<") >= 0) noteMapType(v, meta.fields[i][1]);
            }
            return out;
        }
        if (base) for (const k in base) if (!META[k]) out[k] = base[k];
        if (fieldsObj) for (const k in fieldsObj) out[k] = fieldsObj[k];
        return out;
    };
    const META = { __rs: true, __type: true, __tuple: true, __len: true, __json: true };
    // Remember the value type of a map field, for `or_default`.
    function noteMapType(v, ft) {
        let guard = 0;
        while (v && typeof v === "object" && (v.__rs === 14 || v.__rs === 6) && guard++ < 8) v = v.get ? v.get() : v.v;
        if (!v || v.__rs !== 10 || v.valType) return;
        const t = findMapType(parseTy(ft));
        if (t && t.a.length > 1) v.valType = tyText(t.a[1]);
    }
    function findMapType(t) {
        if (t.n === "HashMap" || t.n === "BTreeMap") return t;
        for (let i = 0; i < t.a.length; i++) {
            const r = findMapType(t.a[i]);
            if (r) return r;
        }
        return null;
    }

    // ---- Type descriptors ----
    // `Vec<Option<f64>>` as `{ n: "Vec", a: [{ n: "Option", a: [...] }] }`.
    const parsedTypes = Object.create(null);
    function parseTy(text) {
        if (text === null || typeof text !== "string") return text || null;
        let t = parsedTypes[text];
        if (t === undefined) {
            let i = 0;
            const read = function () {
                let byRef = false;
                while (text[i] === " " || text[i] === "&") { if (text[i] === "&") byRef = true; i++; }
                if (byRef) {
                    const inner = read();
                    return { n: inner.n, a: inner.a, r: true };
                }
                if (text[i] === "(" || text[i] === "[") {
                    const node = { n: text[i] === "(" ? "(" : "Vec", a: [] };
                    i++;
                    while (i < text.length && text[i] !== ")" && text[i] !== "]") {
                        if (text[i] === "," || text[i] === " ") { i++; continue; }
                        if (text[i] === ";") { while (i < text.length && text[i] !== "]") i++; break; }
                        node.a.push(read());
                    }
                    i++;
                    return node;
                }
                const from = i;
                while (i < text.length && "<>,()[]; ".indexOf(text[i]) < 0) i++;
                const node = { n: text.slice(from, i), a: [] };
                if (i === from && text[i] !== "<") i++;
                if (text[i] === "<") {
                    i++;
                    while (i < text.length && text[i] !== ">") {
                        if (text[i] === "," || text[i] === " ") { i++; continue; }
                        node.a.push(read());
                    }
                    i++;
                }
                return node;
            };
            t = parsedTypes[text] = read();
        }
        return t;
    }
    rt.parseTy = parseTy;
    function tyText(t) {
        const inner = t.a.map(tyText).join(", ");
        if (t.n === "(") return "(" + inner + ")";
        return t.a.length ? t.n + "<" + inner + ">" : t.n;
    }
    // Type of a field declared as `text` in a generic type used as `owner`.
    function fieldTy(text, meta, owner) {
        const t = parseTy(text);
        if (!t || !meta.generics || !meta.generics.length || !owner || !owner.a.length) return t;
        const swap = function (t) {
            const g = t.a.length ? -1 : meta.generics.indexOf(t.n);
            return g >= 0 ? (owner.a[g] || t) : t.a.length ? { n: t.n, a: t.a.map(swap), r: t.r } : t;
        };
        return swap(t);
    }

    R.mkTupleStruct = function (typeName, items) {
        const out = { __rs: 1, __type: typeName, __tuple: true, __len: items.length };
        for (let i = 0; i < items.length; i++) out[i] = items[i];
        return out;
    };

    R.mkEnumUnit = function (enumName, varName, disc) {
        return { __rs: 2, __enum: enumName, __var: varName, __kind: 0, __disc: disc === undefined ? null : disc };
    };
    R.mkEnumTuple = function (enumName, varName, items) {
        return { __rs: 2, __enum: enumName, __var: varName, __kind: 1, __data: items };
    };
    R.mkEnumStruct = function (enumName, varName, fieldsObj) {
        return { __rs: 2, __enum: enumName, __var: varName, __kind: 2, __data: fieldsObj };
    };

    R.Some = function (v) {
        return { __rs: 2, __enum: "Option", __var: "Some", __kind: 1, __data: [v] };
    };
    const NONE = { __rs: 2, __enum: "Option", __var: "None", __kind: 0, __disc: null };
    R.None = NONE;
    R.Ok = function (v) {
        return { __rs: 2, __enum: "Result", __var: "Ok", __kind: 1, __data: [v] };
    };
    R.Err = function (e) {
        return { __rs: 2, __enum: "Result", __var: "Err", __kind: 1, __data: [e] };
    };
    rt.Some = R.Some;
    rt.None = NONE;
    rt.Ok = R.Ok;
    rt.Err = R.Err;

    R.mkTuple = function (items) {
        return { __rs: 3, __items: items };
    };
    R.mkVec = function (items) {
        return { __rs: 7, items: items };
    };
    R.mkRepeat = function (elem, count) {
        const n = Number(deref(count)) | 0;
        if (n < 0) rsPanic("negative array repeat length");
        const arr = new Array(n);
        // Primitive copies have no identity or per-element Clone behaviour.
        // Objects, including references, still go through cloneVal individually.
        if (elem === null || typeof elem !== "object") arr.fill(elem);
        else for (let i = 0; i < n; i++) arr[i] = i + 1 < n ? cloneVal(elem) : elem;
        return { __rs: 7, items: arr };
    };
    R.listCopy = function (v) {
        return cloneVal(deref(v));
    };
    // A slice (0) or Vec (1) as an array of n elements, or a view of one (2).
    R.toArray = function (v, n, how) {
        v = deref(v);
        if (v.items.length !== n) {
            return R.Err(how === 1 ? v
                : { __rs: 15, kind: "std_error", type: "TryFromSliceError", msg: "could not convert slice to array", dbg: "TryFromSliceError(())" });
        }
        return R.Ok(how === 0 ? cloneVal(v) : v);
    };
    R.arrayFrom = function (f, n) {
        const items = new Array(n);
        f = deref(f);
        for (let i = 0; i < n; i++) items[i] = f(i);
        return { __rs: 7, items: items };
    };
    R.arrayDefault = function (ty, lens) {
        return defaultOf(ty, lens);
    };
    // Tuple structs and variants used as functions.
    R.tupleCtor = function (typeName) {
        return function () { return R.mkTupleStruct(typeName, Array.from(arguments)); };
    };
    R.variantCtor = function (enumName, varName) {
        return function () { return R.mkEnumTuple(enumName, varName, Array.from(arguments)); };
    };

    // ---- Slow paths of typed code, where a value sits behind a reference ----
    R.mkSmart = mkSmart;
    R.rcClone = function (p) {
        while (p && p.__rs === 6) p = rt.derefOne(p);
        return rt.shareRc(p);
    };
    R.popItem = function (items) {
        return items.pop();
    };
    R.unwrapNone = function (text) {
        R.panic(text === undefined ? "called `Option::unwrap()` on a `None` value" : text);
    };
    R.vecPop = function (v) {
        return v.items.length === 0 ? NONE : R.Some(v.items.pop());
    };
    R.vecLast = function (v) {
        const items = v.items, n = items.length;
        return n === 0 ? NONE : R.Some(items[n - 1]);
    };
    R.vecFirst = function (v) {
        return v.items.length === 0 ? NONE : R.Some(v.items[0]);
    };
    // Of numbers and booleans.
    R.vecCopy = function (v) {
        return { __rs: 7, items: v.items.slice() };
    };
    R.vecHas = function (v, x) {
        return v.items.indexOf(x) >= 0;
    };
    R.strPush = function (s, text) {
        deref(s).s += strVal(text);
        return undefined;
    };
    R.itemsAt = function (v, i) {
        v = deref(v);
        const n = v.items.length;
        if (!(i >= 0 && i < n)) boundsPanic(n, i);
        return v.items;
    };
    // The elements of a slice of another array, to read one by one.
    R.plainItems = function (items) {
        const off = items.__off;
        return items.__base.slice(off, off + items.length);
    };
    R.stepZero = function () { rsPanic("assertion failed: step != 0"); };
    R.tupleItems = function (v) { return deref(v).__items; };
    R.enumOf = function (v) {
        const e = deref(v);
        if (!e || e.__rs !== 2) rsPanic("ZIPP: expected an enum value");
        return e;
    };
    R.codePoint = function (v) { return deref(v).cp; };
    R.strVal = function (v) { return strVal(v); };
    // `&mut` to the place inside a pointer or guard.
    R.innerRef = function (v) {
        while (v !== null && typeof v === "object") {
            if (v.__rs === 6) {
                const cur = v.get ? v.get() : v.v;
                if (cur === null || typeof cur !== "object" || cur.__rs !== 14 || cur.kind === "cell" || cur.kind === "refcell") return v;
                v = cur;
            } else if (v.__rs === 14) {
                if (v.get) return isPlace(v.get()) ? v.get() : v;
                const cur = v.v;
                if (cur === null || typeof cur !== "object" || cur.__rs !== 14) return itemRef(v, "v");
                v = cur;
            } else break;
        }
        return R.refOf(v);
    };
    R.cellRef = function (cell) { return isPlace(cell.v) ? cell.v : cell; };
    R.wideLiteral = function (hi, lo) { return (BigInt(hi) << 64n) | BigInt(lo); };
    // A copy of a `Copy` value.
    R.copyVal = function (v) {
        if (v === null || typeof v !== "object") return v;
        switch (v.__rs) {
            case 1: {
                const out = {};
                for (const k in v) out[k] = R.copyVal(v[k]);
                return out;
            }
            case 2: {
                if (v.__kind === 0) return v;
                let d;
                if (v.__kind === 1) d = v.__data.map(R.copyVal);
                else {
                    d = {};
                    for (const k in v.__data) d[k] = R.copyVal(v.__data[k]);
                }
                return { __rs: 2, __enum: v.__enum, __var: v.__var, __kind: v.__kind, __data: d };
            }
            case 3: return { __rs: 3, __items: v.__items.map(R.copyVal) };
            case 7: return { __rs: 7, items: v.items.map(R.copyVal) };
        }
        return v;
    };
    R.mkRange = function (start, end, inclusive) {
        return {
            __rs: 9,
            start: start === undefined ? null : deref(start),
            end: end === undefined ? null : deref(end),
            inclusive: !!inclusive
        };
    };

    // ---- Async bridge (`block_on`) via VM microtask checkpoint ----
    R.blockOn = function (val) {
        if (!val || typeof val.then !== "function") return val;
        let done = false;
        let out = undefined;
        let hasErr = false;
        let err = undefined;
        val.then(
            function (v) { done = true; out = v; },
            function (e) { done = true; hasErr = true; err = e; }
        );
        if (typeof __zipp_rs_io === "function") {
            let spins = 0;
            while (!done && spins++ < 4096) {
                if (rt.__inWorkerBoot && rt.__workerBootReady) break;
                if (typeof rt.pollTimers === "function") rt.pollTimers();
                __zipp_rs_io("drain_microtasks", "");
                if (done || (rt.__inWorkerBoot && rt.__workerBootReady)) break;
                if (typeof rt.nextTimerMs === "function") {
                    const wait = rt.nextTimerMs();
                    if (wait !== null && wait <= 5000 && typeof __zipp_rs_time === "function") {
                        if (wait > 0) __zipp_rs_time("sleep_ms", Math.min(wait, 50));
                        rt.pollTimers();
                        __zipp_rs_io("drain_microtasks", "");
                    }
                }
            }
        }
        if (hasErr) throw err;
        return out;
    };

    R.selectRace = function (branches) {
        if (!branches || branches.length === 0) return Promise.resolve(undefined);
        const isCallbackForm = Array.isArray(branches[0]) && branches[0].length === 2 && typeof branches[0][1] === "function";
        const futs = branches.map(function (b) {
            return deref(isCallbackForm ? b[0] : b);
        });
        return new Promise(function (resolve, reject) {
            let settled = false;
            function cancelOthers(winIdx) {
                for (let i = 0; i < futs.length; i++) {
                    if (i === winIdx) continue;
                    const f = futs[i];
                    if (f && typeof f.__cancel === "function") {
                        try { f.__cancel(); } catch (_) {}
                    }
                }
            }
            for (let idx = 0; idx < futs.length; idx++) {
                (function (i, f) {
                    Promise.resolve(f).then(
                        function (val) {
                            if (settled) return;
                            settled = true;
                            cancelOthers(i);
                            if (isCallbackForm) {
                                try { resolve(branches[i][1](val)); } catch (e) { reject(e); }
                            } else {
                                resolve([i, val]);
                            }
                        },
                        function (err) {
                            if (settled) return;
                            settled = true;
                            cancelOthers(i);
                            reject(err);
                        }
                    );
                })(idx, futs[idx]);
            }
        });
    };

    // ---- Dynamic callable invocation (auto-derefs Box<dyn Fn> / Arc<dyn Fn> / refs) ----
    R.callFn = function (callee, args) {
        const fn = deref(callee);
        if (typeof fn !== "function") {
            rsPanic("attempted to call non-function value: " + fmtDebug(fn));
        }
        return fn.apply(null, args || []);
    };

    // ---- Closure binding ----
    R.mkClosure = function (fn, env) {
        return function () {
            switch (arguments.length) {
                case 0: return fn.call(env);
                case 1: return fn.call(env, arguments[0]);
                case 2: return fn.call(env, arguments[0], arguments[1]);
                case 3: return fn.call(env, arguments[0], arguments[1], arguments[2]);
                case 4: return fn.call(env, arguments[0], arguments[1], arguments[2], arguments[3]);
                default: return fn.apply(env, arguments);
            }
        };
    };

    // ---- `?` Try operator helpers (with automatic `From` error conversion!) ----
    R.tryOk = function (v) {
        v = deref(v);
        if (v && v.__rs === 2) {
            if (v.__var === "Ok" || v.__var === "Some") return true;
            if (v.__var === "Err" || v.__var === "None") return false;
        }
        rsPanic("`?` operator applied to non-Result/Option value: " + fmtDebug(v));
    };
    // `from` names the type of the error, where it is known.
    R.tryErr = function (v, targetErrType, from) {
        v = deref(v);
        if (targetErrType && v && v.__rs === 2 && v.__var === "Err") {
            const inner = v.__data[0];
            const srcTag = typeTagOf(deref(inner));
            if (srcTag !== targetErrType) {
                const conv = tryConvertFrom(targetErrType, inner, from);
                if (conv !== CONVERT_MISS) return R.Err(conv);
            }
        }
        return v;
    };
    R.tryUnwrap = function (v) {
        v = deref(v);
        return v.__data ? v.__data[0] : undefined;
    };

    // ---- Field, Tuple Index, and Indexing helpers ----
    R.getField = function (obj, field) {
        const v = deref(obj);
        if (v === null || v === undefined) rsPanic("field access `" + field + "` on unit/null");
        if (v.__rs === 1) return v[field];
        if (v.__rs === 15) {
            if (field in v) return v[field];
            if (v.kind === "json" && rt.isJsonObject(v.v)) {
                return rt.mkJson(v.v[field]);
            }
        }
        return v[field];
    };
    R.setField = function (obj, field, val) {
        const v = deref(obj);
        if (v === null || v === undefined) rsPanic("field write `" + field + "` on unit/null");
        v[field] = val;
        return undefined;
    };
    R.getTupleIdx = function (obj, idx) {
        const v = deref(obj);
        if (v && v.__rs === 3) return v.__items[idx];
        if (v && v.__rs === 1 && v.__tuple) return v[idx];
        if (v && v.__rs === 2 && v.__kind === 1) return v.__data[idx];
        if (Array.isArray(v)) return v[idx];
        return v[idx];
    };
    R.setTupleIdx = function (obj, idx, val) {
        const v = deref(obj);
        if (v && v.__rs === 3) { v.__items[idx] = val; return undefined; }
        if (v && v.__rs === 1 && v.__tuple) { v[idx] = val; return undefined; }
        v[idx] = val;
        return undefined;
    };
    R.index = function (recv, idx) {
        // A direct Vec and numeric index need neither auto-deref nor conversion.
        // Leave ranges, references and invalid indices to the checked path.
        if (typeof idx === "number" && recv && recv.__rs === 7 && idx >= 0 && idx < recv.items.length) {
            return recv.items[idx];
        }
        if (typeof idx === "number" && (idx | 0) === idx && recv && recv.__rs === 10) {
            const pair = recv.map.get(idx);
            if (!pair) rsPanic("no entry found for key: " + fmtDebug(idx));
            return pair[1];
        }
        const v = deref(recv);
        const k = deref(idx);
        if (k && typeof k === "object" && k.__rs === 9) {
            // Slicing with a Range!
            if (v && v.__rs === 7) {
                const b = rangeBounds(k, v.items.length);
                return { __rs: 7, items: v.items.slice(b[0], b[1]) };
            }
            if (v && v.__rs === 12) return R.index({ __rs: 7, items: dequeToArray(v) }, k);
            if (typeof v === "string" || (v && v.__rs === 4)) {
                return sliceStr(typeof v === "string" ? v : v.s, k);
            }
        }
        if (v && v.__rs === 7) {
            const i = Number(k);
            if (!(i >= 0 && i < v.items.length)) boundsPanic(v.items.length, k);
            return v.items[i];
        }
        if (v && v.__rs === 12) {
            const i = Number(k);
            if (!(i >= 0 && i < v.len)) rsPanic("Out of bounds access");
            return v.buf[(v.head + i) & (v.buf.length - 1)];
        }
        if (v && v.__rs === 10) {
            // Test the pair, since the stored value itself may be unit.
            const entry = v.map.get(mapKeyOf(k, v.map));
            if (!entry) rsPanic("no entry found for key: " + fmtDebug(k));
            return entry[1];
        }
        if (v && v.__rs === 15 && v.kind === "json") {
            const raw = v.v;
            if (Array.isArray(raw)) {
                const i = Number(k);
                return rt.mkJson(i >= 0 && i < raw.length ? raw[i] : null);
            }
            if (rt.isJsonObject(raw)) {
                const sk = strVal(k);
                return rt.mkJson(Object.prototype.hasOwnProperty.call(raw, sk) ? raw[sk] : null);
            }
            return rt.mkJson(null);
        }
        if (v && v.__rs === 1) {
            const m = operatorFn("Index", "index", v, k);
            if (m) return m(v, k);
        }
        if (Array.isArray(v)) return v[Number(k)];
        return v[k];
    };
    R.setIndex = function (recv, idx, val) {
        if (typeof idx === "number" && recv && recv.__rs === 7 && idx >= 0 && idx < recv.items.length) {
            recv.items[idx] = val;
            return undefined;
        }
        const v = deref(recv);
        const k = deref(idx);
        if (v && v.__rs === 7) {
            const i = Number(k);
            if (!(i >= 0 && i < v.items.length)) boundsPanic(v.items.length, k);
            v.items[i] = val;
            return undefined;
        }
        if (v && v.__rs === 12) {
            const i = Number(k);
            if (!(i >= 0 && i < v.len)) rsPanic("Out of bounds access");
            v.buf[(v.head + i) & (v.buf.length - 1)] = val;
            return undefined;
        }
        if (v && v.__rs === 10) {
            rt.mapSetRaw(v, k, val);
            return undefined;
        }
        if (v && v.__rs === 15 && v.kind === "json") {
            if (v.v === null) v.v = {};
            if (!Array.isArray(v.v) && !rt.isJsonObject(v.v)) rsPanic("cannot access key " + fmtDebug(k) + " in JSON " + typeof v.v);
            rt.jsonSet(v.v, k, rt.toJsonRaw(val));
            return undefined;
        }
        if (v && v.__rs === 1) {
            const m = operatorFn("IndexMut", "index_mut", v, k) ;
            if (m) return R.rset(m(v, k), val);
        }
        v[k] = val;
        return undefined;
    };

    // ---- Type, Trait, Method, and Module registries ----
    const structs = Object.create(null);
    const enums = Object.create(null);
    const methods = Object.create(null);       // typeName -> { methodName -> fn }
    const traitImpls = Object.create(null);    // traitName -> { typeName -> { methodName -> fn } }
    const traitDefaults = Object.create(null); // traitName -> { methodName -> fn }
    const typeTraits = Object.create(null);    // typeName -> [traitName, ...]
    const fromImpls = Object.create(null);     // dstType -> [{ src, fn }, ...]
    const tryFromImpls = Object.create(null);  // dstType -> [{ src, fn }, ...]
    const consts = Object.create(null);        // qualifiedName -> val
    const localStatics = Object.create(null);  // uniqueKey -> val
    const tests = [];                          // [{ name, fn, shouldPanic, ignore }]
    let activeRouter = null;
    const CONVERT_MISS = { __rs_conv_miss: true };

    rt.structs = structs;
    rt.enums = enums;
    rt.methods = methods;
    rt.traitImpls = traitImpls;
    rt.traitDefaults = traitDefaults;
    rt.consts = consts;
    rt.tests = tests;
    rt.getRouter = function () { return activeRouter; };
    rt.setRouter = function (r) { activeRouter = r; };

    R.hasStatic = function (k) { return Object.prototype.hasOwnProperty.call(localStatics, k); };
    R.getStatic = function (k) { return localStatics[k]; };
    R.setStatic = function (k, v) { localStatics[k] = v; };

    // Index of the element `n` from the end of a tuple.
    R.fromEnd = function (items, n) { return items.length - n; };
    R.isErr = function (v) {
        v = deref(v);
        return !!(v && v.__rs === 2 && v.__enum === "Result" && v.__var === "Err");
    };
    R.unwrapOk = function (v) {
        v = deref(v);
        return (v && v.__rs === 2 && v.__enum === "Result" && v.__var === "Ok") ? v.__data[0] : v;
    };
    // `name` is the tag of its values, `path` the path in the crate.
    function plainName(name) {
        return name.indexOf("::") >= 0 ? name.slice(name.lastIndexOf("::") + 2) : name;
    }
    R.regStruct = function (name, fields, isTuple, derives, serdeMeta, generics, path) {
        const shortName = plainName(name);
        const info = {
            name: name,
            shortName: shortName,
            fields: fields,
            isTuple: !!isTuple,
            derives: derives || [],
            serde: serdeMeta || null,
            generics: generics || null
        };
        structs[name] = info;
        structs[path] = info;
        if (!structs[shortName]) structs[shortName] = info;
    };
    // A function that an attribute of a type or field names. `names` are its
    // type parameters, which stand for `types` in the type.
    R.setSerdeFn = function (type, variant, field, what, fn, names, types) {
        let meta = (structs[type] || enums[type]).serde;
        if (variant !== null) meta = meta.variants[variant];
        if (field !== null) meta = meta.fields[field];
        meta[what] = fn;
        if (names.length) meta[what + "_env"] = { generics: names, a: types };
    };
    // `types` holds the payload types by variant: an array for tuple variants,
    // `[name, type]` pairs for struct variants.
    R.regEnum = function (name, variants, derives, serdeMeta, types, generics, dflt, path) {
        const info = {
            name: name,
            variants: variants,
            derives: derives || [],
            serde: serdeMeta || null,
            types: types || null,
            generics: generics || null,
            dflt: dflt || null
        };
        enums[name] = info;
        enums[path] = info;
        if (!enums[plainName(name)]) enums[plainName(name)] = info;
    };
    const variantIndex = {
        Option: { None: 0, Some: 1 },
        Result: { Ok: 0, Err: 1 },
        Ordering: { Less: 0, Equal: 1, Greater: 2 }
    };
    // Variants are ordered by their discriminants.
    function variantAt(v) {
        const t = variantIndex[v.__enum] || (enums[v.__enum] && enums[v.__enum].variants);
        return t && t[v.__var] !== undefined ? t[v.__var] : -1;
    }
    // The conversion that `#[from]` makes on a field of an error type. A
    // struct has no variant, and a tuple field no name.
    R.regErrorFrom = function (typeName, varName, field, srcPath) {
        R.regFrom(typeName, srcPath, function (v) {
            const named = {};
            if (field !== null) named[field] = v;
            if (varName === null) return field === null ? R.mkTupleStruct(typeName, [v]) : R.mkStruct(typeName, named);
            return field === null ? R.mkEnumTuple(typeName, varName, [v]) : R.mkEnumStruct(typeName, varName, named);
        });
    };
    // `how` tells what a method takes as `self`: "mut" for `&mut self`, or the
    // kind of pointer.
    function markSelf(fn, how) {
        if (how === "mut") fn.__rs_mut_self = true;
        else if (how) fn.__rs_ptr_self = how;
    }
    R.regMethod = function (typeName, methodName, fn, how) {
        markSelf(fn, how);
        if (!methods[typeName]) methods[typeName] = Object.create(null);
        methods[typeName][methodName] = fn;
    };
    R.regTraitDefault = function (traitName, methodName, fn, how) {
        markSelf(fn, how);
        if (!traitDefaults[traitName]) traitDefaults[traitName] = Object.create(null);
        traitDefaults[traitName][methodName] = fn;
    };
    // An operator can have several impls on one type, told apart by the type
    // of the right operand. Later ones are chained to the first.
    R.regTraitImpl = function (traitName, typeName, methodName, fn, how, rhs) {
        markSelf(fn, how);
        if (!traitImpls[traitName]) traitImpls[traitName] = Object.create(null);
        const byType = traitImpls[traitName];
        if (!byType[typeName]) byType[typeName] = Object.create(null);
        const old = byType[typeName][methodName];
        if (rhs) fn.__rs_rhs = rhs;
        if (old && rhs && old.__rs_rhs) {
            let last = old;
            while (last.__rs_next) last = last.__rs_next;
            last.__rs_next = fn;
        } else {
            byType[typeName][methodName] = fn;
        }
        if (!typeTraits[typeName]) typeTraits[typeName] = [];
        if (typeTraits[typeName].indexOf(traitName) < 0) typeTraits[typeName].push(traitName);
    };
    function operatorFn(trait, name, a, b) {
        if (a === null || typeof a !== "object") {
            if (b === null || typeof b !== "object" || (b.__rs !== 1 && b.__rs !== 2)) return null;
            const by = traitImpls[trait];
            if (!by) return null;
            for (const k in by) {
                if (/^([iu](8|16|32|64|128|size)|f32|f64)$/.test(k)) {
                    const m = pickRhs(by[k][name], b);
                    if (m) return m;
                }
            }
            return null;
        }
        if (a.__rs !== 1 && a.__rs !== 2) return null;
        const m = lookupTraitMethod(trait, a.__rs === 1 ? a.__type : a.__enum, name);
        return m && b !== undefined ? pickRhs(m, b) || m : m;
    }
    function pickRhs(fn, b) {
        for (let m = fn; m; m = m.__rs_next) if (!m.__rs_rhs || matchesSrcType(b, m.__rs_rhs)) return m;
        return null;
    }
    // The program's own comparison of `a` with `b`. A type can have one for
    // some operands and derive the one with itself.
    function ownCompare(trait, name, a, b) {
        const by = traitImpls[trait];
        if (!by) return null;
        if (typeof a === "number" || typeof a === "bigint") {
            return b && (b.__rs === 1 || b.__rs === 2) ? operatorFn(trait, name, a, b) : null;
        }
        const impl = by[a.__rs === 1 ? a.__type : a.__rs === 2 ? a.__enum : typeTagOf(a)];
        return impl && impl[name] ? pickRhs(impl[name], b) : null;
    }
    rt.ownCompare = function (name, a, b, m) {
        const trait = name === "eq" ? "PartialEq" : "PartialOrd";
        const impl = traitImpls[trait] && traitImpls[trait][a.__rs === 1 ? a.__type : a.__enum];
        return impl && impl[name] === m ? pickRhs(m, b) : m;
    };
    // One of the impls of a trait for several types.
    rt.pickMethod = function (m, args) {
        return m.__rs_next && args.length ? pickRhs(m, args[0]) || m : m;
    };
    R.regFrom = function (dstType, srcType, fn) {
        if (!fromImpls[dstType]) fromImpls[dstType] = [];
        fromImpls[dstType].push({ src: srcType, fn: fn });
    };
    R.regTryFrom = function (dstType, srcType, fn) {
        if (!tryFromImpls[dstType]) tryFromImpls[dstType] = [];
        tryFromImpls[dstType].push({ src: srcType, fn: fn });
    };

    function matchesSrcType(val, srcName) {
        const v = deref(val);
        const tag = typeTagOf(v);
        if (tag === srcName) return true;
        if (v && v.kind === "std_error" && v.__rs === 15) {
            const own = srcName.slice(srcName.lastIndexOf("::") + 2);
            if (srcName === v.type || (own.length < srcName.length ? own : srcName) === v.type) return true;
            if (srcName === "Error" && v.type === "serde_json::Error") return true;
        }
        if ((srcName === "str" || srcName === "&str" || srcName === "String") && (tag === "str" || tag === "String")) return true;
        if ((srcName === "sqlx::Error") && (v && v.__sqlx)) return true;
        if ((srcName === "anyhow::Error") && tag === "std:anyhow_error") return true;
        if ((srcName === "Error" || srcName === "io::Error" || srcName === "std::io::Error") && tag === "std:io_error") return true;
        if (srcName === "Error" && (v && v.__sqlx)) return true;
        if (srcName === "Error" && tag === "std:anyhow_error") return true;
        if (/^[iu](8|16|32|64|128|size)$|^f(32|64)$/.test(srcName) && (tag === "number" || tag === "bigint")) return true;
        if (srcName === "Value" && tag === "std:json") return true;
        return false;
    }

    // An `anyhow::Error`. `inner` is the error it was made from, or the one
    // that its context describes.
    function mkAnyhow(msg, inner, context) {
        return { __rs: 15, kind: "anyhow_error", msg: msg, inner: inner === undefined ? null : inner, context: !!context };
    }
    rt.mkAnyhow = mkAnyhow;
    R.anyhow = function (v) {
        return typeof deref(v) === "string" || deref(v).__rs === 4 ? mkAnyhow(strVal(v), null) : tryConvertFrom("anyhow::Error", v);
    };
    rt.withContext = function (err, context) { return mkAnyhow(fmtDisplay(context), deref(err), true); };
    // The error behind `e`, or null.
    rt.errSource = function (e) {
        const v = deref(e);
        if (v.kind === "anyhow_error" && v.__rs === 15) return v.context || v.inner === null ? v.inner : rt.errSource(v.inner);
        const own = v.__type && lookupUserMethod(v.__type, "source") || v.__enum && lookupUserMethod(v.__enum, "source");
        const got = own ? deref(own(v)) : null;
        return got && got.__var === "Some" ? deref(got.__data[0]) : null;
    };
    rt.errChain = function (e) {
        const out = [];
        for (let v = deref(e); v !== null; v = rt.errSource(v)) out.push(v);
        return out;
    };
    function debugAnyhow(v, pretty) {
        if (pretty) return v.inner === null ? escapeRustStr(v.msg) : fmtDebug(v.context ? v.msg : v.inner, true);
        const causes = rt.errChain(v).slice(1), many = causes.length > 1;
        return fmtDisplay(v) + (causes.length ? "\n\nCaused by:" : "") + causes.map(function (e, i) {
            return "\n" + (many ? String(i).padStart(5) + ": " : "    ") + fmtDisplay(e).replace(/\n/g, many ? "\n       " : "\n    ");
        }).join("");
    }

    function tryConvertFrom(dstType, val, from) {
        const shortDst = dstType && dstType.indexOf("::") >= 0 ? dstType.slice(dstType.lastIndexOf("::") + 2) : dstType;
        const list = fromImpls[dstType] || (shortDst !== dstType ? fromImpls[shortDst] : null);
        if (list) {
            if (from && list.length > 1) {
                for (let i = 0; i < list.length; i++) if (list[i].src === from) return list[i].fn(val);
            }
            for (let i = 0; i < list.length; i++) {
                if (matchesSrcType(val, list[i].src)) return list[i].fn(val);
            }
            // If converting an error to a thiserror enum with `anyhow::Error` fallback variant, convert via anyhow!
            for (let i = 0; i < list.length; i++) {
                if (list[i].src === "anyhow::Error") {
                    const ah = mkAnyhow(fmtDisplay(val), val);
                    return list[i].fn(ah);
                }
            }
            if (list.length === 1) return list[0].fn(val);
        }
        if (dstType === "anyhow::Error") {
            const dv = deref(val);
            if (dv && dv.__rs === 15 && dv.kind === "anyhow_error") return dv;
            return mkAnyhow(fmtDisplay(dv), dv);
        }
        if (shortDst === "String") return mkString(fmtDisplay(val));
        if (shortDst === "PathBuf") return { __rs: 15, kind: "path", p: strVal(val) };
        if (shortDst === "HeaderValue") return { __rs: 15, kind: "header_value", v: strVal(val) };
        if (shortDst === "Body") {
            const dv = deref(val);
            const s = (dv && dv.__rs === 7) ? utf8BytesToStr(dv.items) : strVal(dv);
            return { __rs: 15, kind: "body", data: s };
        }
        const to = parseTy(dstType), dv = deref(val);
        switch (to && to.n) {
            case "Vec":
                if (dv && dv.__rs === 7) return { __rs: 7, items: dv.items.slice() };
                if (typeof dv === "string" || (dv && dv.__rs === 4)) return { __rs: 7, items: strToUtf8Bytes(strVal(dv)) };
                if (dv && (dv.__rs === 12 || dv.__rs === 13)) return { __rs: 7, items: dv.__rs === 12 ? rt.dequeToArray(dv) : dv.items.slice() };
                break;
            case "VecDeque": case "BinaryHeap": case "BTreeSet": case "HashSet": case "BTreeMap": case "HashMap":
                if (dv && dv.__rs >= 7 && dv.__rs <= 13) return R.callMethod(R.intoIter(dv), "collect", [], [dstType]);
                break;
            case "Option": return dv && dv.__enum === "Option" ? dv : R.Some(val);
            case "Box": case "Rc": case "Arc": {
                const same = val && val.__rs === 14 && val.kind === to.n.toLowerCase();
                return same || !to.a.length ? val : mkSmart(to.n.toLowerCase(), val);
            }
            case "char": return typeof dv === "number" ? mkChar(dv) : dv;
            default:
                if (INTS[to && to.n] || (to && (to.n === "f64" || to.n === "f32"))) {
                    return dv === true ? 1 : dv === false ? 0 : dv && dv.__rs === 5 ? dv.cp : dv;
                }
        }
        return CONVERT_MISS;
    }
    rt.tryConvertFrom = tryConvertFrom;
    rt.CONVERT_MISS = CONVERT_MISS;
    R.convertInto = function (val, dstType) {
        if (dstType) {
            const c = tryConvertFrom(dstType, val);
            if (c !== CONVERT_MISS) return c;
        }
        return deref(val);
    };
    rt.tryConvertTryFrom = function (dstType, val) {
        const shortDst = dstType && dstType.indexOf("::") >= 0 ? dstType.slice(dstType.lastIndexOf("::") + 2) : dstType;
        const list = tryFromImpls[dstType] || (shortDst !== dstType ? tryFromImpls[shortDst] : null);
        if (list) {
            for (let i = 0; i < list.length; i++) {
                if (matchesSrcType(val, list[i].src)) return list[i].fn(val);
            }
            if (list.length === 1) return list[0].fn(val);
        }
        return CONVERT_MISS;
    };
    R.regTraitImplEmpty = function (traitName, typeName) {
        if (!traitImpls[traitName]) traitImpls[traitName] = Object.create(null);
        if (!traitImpls[traitName][typeName]) traitImpls[traitName][typeName] = Object.create(null);
        if (!typeTraits[typeName]) typeTraits[typeName] = [];
        if (typeTraits[typeName].indexOf(traitName) < 0) typeTraits[typeName].push(traitName);
    };
    R.regConst = function (name, val) {
        consts[name] = val;
    };
    R.getConst = function (name) {
        return consts[name];
    };
    R.regTest = function (name, fn, shouldPanic, ignore) {
        tests.push({ name: name, fn: fn, shouldPanic: !!shouldPanic, ignore: !!ignore });
    };

    function typeTagOf(v) {
        if (v === undefined || v === null) return "()";
        const t = typeof v;
        if (t === "number") return "number";
        if (t === "bigint") return "bigint";
        if (t === "boolean") return "bool";
        if (t === "string") return "str";
        if (t === "function") return "fn";
        if (v.__rs === 1) return v.__type;
        if (v.__rs === 2) return v.__enum;
        if (v.__rs === 3) return "tuple";
        if (v.__rs === 4) return "String";
        if (v.__rs === 5) return "char";
        if (v.__rs === 7) return "Vec";
        if (v.__rs === 8) return "Iter";
        if (v.__rs === 9) return "Range";
        if (v.__rs === 10) return v.ordered ? "BTreeMap" : "HashMap";
        if (v.__rs === 11) return v.ordered ? "BTreeSet" : "HashSet";
        if (v.__rs === 12) return "VecDeque";
        if (v.__rs === 13) return "BinaryHeap";
        if (v.__rs === 14) return "smart:" + v.kind;
        if (v.__rs === 15) return "std:" + v.kind;
        return "object";
    }
    rt.typeTagOf = typeTagOf;

    function lookupUserMethod(typeName, methodName) {
        const m = methods[typeName];
        if (m && m[methodName]) return m[methodName];
        const ts = typeTraits[typeName];
        if (ts) {
            for (let i = 0; i < ts.length; i++) {
                const tr = ts[i];
                const impl = traitImpls[tr] && traitImpls[tr][typeName];
                if (impl && impl[methodName]) return impl[methodName];
                const def = traitDefaults[tr];
                if (def && def[methodName]) return def[methodName];
            }
        }
        return null;
    }
    rt.lookupUserMethod = lookupUserMethod;

    function lookupTraitMethod(traitName, typeName, methodName) {
        const impl = traitImpls[traitName] && traitImpls[traitName][typeName];
        if (impl && impl[methodName]) return impl[methodName];
        const def = traitDefaults[traitName];
        if (def && def[methodName]) return def[methodName];
        return null;
    }
    rt.lookupTraitMethod = lookupTraitMethod;

    // ---- Equality, Ordering, Hashing, Cloning, Default ----
    function eq(a, b) {
        a = deref(a);
        b = deref(b);
        if (a === b) return true;
        if (a === null || b === null || a === undefined || b === undefined) return a === b;
        const ta = typeof a, tb = typeof b;
        if ((ta === "number" && tb === "bigint") || (ta === "bigint" && tb === "number")) {
            // JS compares Number and BigInt exactly here. Coercing both to
            // Number would merge adjacent integers beyond 2^53.
            return a == b;
        }
        if ((ta === "string" || (a && (a.__rs === 4 || (a.__rs === 2 && a.__enum === "Method") || (a.__rs === 15 && (a.kind === "uri" || a.kind === "header_value" || a.kind === "header_name" || a.kind === "uuid")))))
            && (tb === "string" || (b && (b.__rs === 4 || (b.__rs === 2 && b.__enum === "Method") || (b.__rs === 15 && (b.kind === "uri" || b.kind === "header_value" || b.kind === "header_name" || b.kind === "uuid")))))) {
            return strVal(a) === strVal(b);
        }
        if (a.__rs !== b.__rs || ta !== tb) {
            const peq = ownCompare("PartialEq", "eq", a, b);
            if (peq) return !!peq(a, b);
            if (a.__rs === 15 && a.kind === "json") return rt.jsonEq(a.v, b);
            if (b.__rs === 15 && b.kind === "json") return rt.jsonEq(b.v, a);
        }
        if (ta !== "object" || tb !== "object") return false;
        if (a.__rs !== b.__rs) {
            // A Vec or slice equals a VecDeque with the same elements.
            if (a.__rs === 12 && b.__rs === 7) a = { __rs: 7, items: dequeToArray(a) };
            else if (a.__rs === 7 && b.__rs === 12) b = { __rs: 7, items: dequeToArray(b) };
            else return false;
        }
        switch (a.__rs) {
            case 1: {
                const peq = ownCompare("PartialEq", "eq", a, b);
                if (peq) return !!peq(a, b);
                if (a.__type !== b.__type) return false;
                if (a.__tuple) {
                    if (a.__len !== b.__len) return false;
                    for (let i = 0; i < a.__len; i++) if (!eq(a[i], b[i])) return false;
                    return true;
                }
                const ka = Object.keys(a), kb = Object.keys(b);
                if (ka.length !== kb.length) return false;
                for (let i = 0; i < ka.length; i++) {
                    const k = ka[i];
                    if (k === "__rs" || k === "__type" || k === "__tuple" || k === "__len") continue;
                    if (!eq(a[k], b[k])) return false;
                }
                return true;
            }
            case 2: {
                const peq = ownCompare("PartialEq", "eq", a, b);
                if (peq) return !!peq(a, b);
                if (a.__enum !== b.__enum) return false;
                if (a.__var !== b.__var || a.__kind !== b.__kind) return false;
                if (a.__kind === 0) return true;
                if (a.__kind === 1) {
                    if (a.__data.length !== b.__data.length) return false;
                    for (let i = 0; i < a.__data.length; i++) if (!eq(a.__data[i], b.__data[i])) return false;
                    return true;
                }
                const ka = Object.keys(a.__data), kb = Object.keys(b.__data);
                if (ka.length !== kb.length) return false;
                for (let i = 0; i < ka.length; i++) {
                    if (!eq(a.__data[ka[i]], b.__data[ka[i]])) return false;
                }
                return true;
            }
            case 3: {
                if (a.__items.length !== b.__items.length) return false;
                for (let i = 0; i < a.__items.length; i++) if (!eq(a.__items[i], b.__items[i])) return false;
                return true;
            }
            case 5: return a.cp === b.cp;
            case 7: {
                if (a.items.length !== b.items.length) return false;
                for (let i = 0; i < a.items.length; i++) if (!eq(a.items[i], b.items[i])) return false;
                return true;
            }
            case 12: {
                if (a.len !== b.len) return false;
                const ab = a.buf, am = ab.length - 1, ah = a.head;
                const bb = b.buf, bm = bb.length - 1, bh = b.head;
                for (let i = 0; i < a.len; i++) if (!eq(ab[(ah + i) & am], bb[(bh + i) & bm])) return false;
                return true;
            }
            case 9: return eq(a.start, b.start) && eq(a.end, b.end) && a.inclusive === b.inclusive;
            case 10: {
                if (a.map.size !== b.map.size) return false;
                for (const [mk, entry] of a.map) {
                    const other = b.map.get(mapKeyIn(mk, entry[0], b.map));
                    if (!other || !eq(entry[1], other[1])) return false;
                }
                return true;
            }
            case 11: {
                if (a.set.size !== b.set.size) return false;
                for (const [, val] of a.set) {
                    if (!rt.setHasRaw(b, val)) return false;
                }
                return true;
            }
            case 15: {
                if (a.kind !== b.kind) return false;
                if (a.kind === "path") return a.p === b.p;
                if (a.kind === "duration" || a.kind === "instant" || a.kind === "offset_datetime" || a.kind === "datetime") return a.ns === b.ns;
                if (a.kind === "socket_addr") return a.ip === b.ip && a.port === b.port;
                if (a.kind === "ip_addr") return a.ip === b.ip;
                if (a.kind === "uuid") return a.s === b.s;
                if (a.kind === "json") return rt.jsonEq(a.v, b);
                return a === b;
            }
            default:
                return a === b;
        }
    }
    R.eq = eq;
    R.ne = function (a, b) { return !eq(a, b); };
    rt.eq = eq;

    function cmpVal(a, b) {
        a = deref(a);
        b = deref(b);
        if (a === b) return 0;
        const ta = typeof a, tb = typeof b;
        if ((ta === "number" || ta === "bigint") && (tb === "number" || tb === "bigint")) {
            return a < b ? -1 : a > b ? 1 : 0;
        }
        if (ta === "boolean" && tb === "boolean") return a === b ? 0 : (a ? 1 : -1);
        if ((ta === "string" || (a && a.__rs === 4)) && (tb === "string" || (b && b.__rs === 4))) {
            return cmpStr(strVal(a), strVal(b));
        }
        if (a && b && a.__rs === 5 && b.__rs === 5) return a.cp < b.cp ? -1 : a.cp > b.cp ? 1 : 0;
        if (a && b && a.__rs === 3 && b.__rs === 3) {
            const n = Math.min(a.__items.length, b.__items.length);
            for (let i = 0; i < n; i++) {
                const c = cmpVal(a.__items[i], b.__items[i]);
                if (c !== 0) return c;
            }
            return a.__items.length - b.__items.length;
        }
        if (a && b && a.__rs === 7 && b.__rs === 7) {
            const n = Math.min(a.items.length, b.items.length);
            for (let i = 0; i < n; i++) {
                const c = cmpVal(a.items[i], b.items[i]);
                if (c !== 0) return c;
            }
            return a.items.length - b.items.length;
        }
        if (a && b && a.__rs === 15 && b.__rs === 15 && a.kind === b.kind &&
            (a.kind === "duration" || a.kind === "instant" || a.kind === "offset_datetime" || a.kind === "datetime")) {
            return a.ns < b.ns ? -1 : a.ns > b.ns ? 1 : 0;
        }
        if (a && b && a.__rs === 1 && b.__rs === 1 && a.__type === "Reverse" && b.__type === "Reverse") {
            return cmpVal(b[0], a[0]);
        }
        const uo = userOrder(a, b);
        if (uo !== null) return uo;
        if (a && b && a.__rs === 1 && b.__rs === 1 && a.__type === b.__type) {
            const ks = Object.keys(a);
            for (let i = 0; i < ks.length; i++) {
                const k = ks[i];
                if (k === "__rs" || k === "__type" || k === "__tuple" || k === "__len") continue;
                const c = cmpVal(a[k], b[k]);
                if (c !== 0) return c;
            }
            return 0;
        }
        if (a && b && a.__rs === 2 && b.__rs === 2 && a.__enum === b.__enum) {
            if (a.__var !== b.__var) return variantAt(a) < variantAt(b) ? -1 : 1;
            if (a.__kind === 2) {
                for (const k in a.__data) {
                    const c = cmpVal(a.__data[k], b.__data[k]);
                    if (c !== 0) return c;
                }
            }
            if (a.__kind === 1) {
                for (let i = 0; i < a.__data.length; i++) {
                    const c = cmpVal(a.__data[i], b.__data[i]);
                    if (c !== 0) return c;
                }
            }
            return 0;
        }
        return 0;
    }
    // Strings order by character. UTF-16 order differs only where a surrogate
    // pair meets a character above it in the basic plane.
    function cmpStr(a, b) {
        const c = a < b ? -1 : a > b ? 1 : 0;
        if (c === 0 || !/[\uD800-\uDFFF]/.test(a + b)) return c;
        const xs = Array.from(a), ys = Array.from(b);
        for (let i = 0; i < xs.length && i < ys.length; i++) {
            const d = xs[i].codePointAt(0) - ys[i].codePointAt(0);
            if (d !== 0) return d < 0 ? -1 : 1;
        }
        return xs.length - ys.length;
    }
    // Order of two user values from their own `Ord` or `PartialOrd`.
    function userOrder(a, b) {
        if (!a || !b || a.__rs !== b.__rs || (a.__rs !== 1 && a.__rs !== 2)) return null;
        const tag = a.__rs === 1 ? a.__type : a.__enum;
        const ord = lookupTraitMethod("Ord", tag, "cmp");
        if (ord) return orderNum(ord(a, b));
        const part = ownCompare("PartialOrd", "partial_cmp", a, b);
        if (part) {
            const r = part(a, b);
            return r.__var === "None" ? 0 : orderNum(r.__data[0]);
        }
        return null;
    }
    rt.cmpVal = cmpVal;
    // `PartialOrd`: `null` when the values are not ordered, as with NaN.
    function partialCmp(a, b) {
        a = deref(a);
        b = deref(b);
        const ta = typeof a, tb = typeof b;
        if ((ta === "number" || ta === "bigint") && (tb === "number" || tb === "bigint")) {
            return a < b ? -1 : a > b ? 1 : a == b ? 0 : null;
        }
        if (ta !== "object" || tb !== "object" || a === null || b === null || a.__rs !== b.__rs) {
            const own = ta !== tb && a !== null && a !== undefined ? ownCompare("PartialOrd", "partial_cmp", a, b) : null;
            if (!own) return cmpVal(a, b);
            const r = own(a, b);
            return r.__var === "None" ? null : orderNum(r.__data[0]);
        }
        let xs = null, ys = null;
        switch (a.__rs) {
            case 1: case 2: {
                const tag = a.__rs === 1 ? a.__type : a.__enum;
                const user = ownCompare("PartialOrd", "partial_cmp", a, b);
                if (user) {
                    const r = user(a, b);
                    return r.__var === "None" ? null : orderNum(r.__data[0]);
                }
                if (tag === "Reverse") return partialCmp(b[0], a[0]);
                if (a.__rs === 2) {
                    if (a.__var !== b.__var) return variantAt(a) < variantAt(b) ? -1 : 1;
                    xs = Object.values(a.__data || []); ys = Object.values(b.__data || []);
                } else {
                    xs = userFields(a).map(function (k) { return a[k]; });
                    ys = userFields(b).map(function (k) { return b[k]; });
                }
                break;
            }
            case 3: xs = a.__items; ys = b.__items; break;
            case 7: xs = a.items; ys = b.items; break;
            default: return cmpVal(a, b);
        }
        for (let i = 0; i < xs.length && i < ys.length; i++) {
            const c = partialCmp(xs[i], ys[i]);
            if (c !== 0) return c;
        }
        return xs.length === ys.length ? 0 : xs.length < ys.length ? -1 : 1;
    }
    rt.partialCmp = partialCmp;
    function orderNum(o) {
        o = deref(o);
        return o.__var === "Less" ? -1 : o.__var === "Greater" ? 1 : 0;
    }
    rt.orderNum = orderNum;
    function userFields(v) {
        const out = [];
        for (const k in v) if (!META[k]) out.push(k);
        return out;
    }
    R.lt = function (a, b) { const c = partialCmp(a, b); return c !== null && c < 0; };
    R.le = function (a, b) { const c = partialCmp(a, b); return c !== null && c <= 0; };
    R.gt = function (a, b) { const c = partialCmp(a, b); return c !== null && c > 0; };
    R.ge = function (a, b) { const c = partialCmp(a, b); return c !== null && c >= 0; };

    const LESS = { __rs: 2, __enum: "Ordering", __var: "Less", __kind: 0, __disc: -1 };
    const EQUAL = { __rs: 2, __enum: "Ordering", __var: "Equal", __kind: 0, __disc: 0 };
    const GREATER = { __rs: 2, __enum: "Ordering", __var: "Greater", __kind: 0, __disc: 1 };
    function mkOrdering(c) {
        return c < 0 ? LESS : c > 0 ? GREATER : EQUAL;
    }
    rt.mkOrdering = mkOrdering;

    // Primitive keys dominate map updates. Use their existing value as a
    // Map key, leaving serialization of compound keys out of the hot path.
    // Encoded keys start with NUL; double it on input strings to escape it.
    // `map` is the native map that the key is for.
    function mapKeyOf(v, map) {
        if (v !== null && typeof v === "object") {
            v = deref(v);
            if (v && v.__rs === 4) v = v.s;
        }
        if (typeof v === "number" && Number.isSafeInteger(v)) return v;
        if (typeof v === "string") return v.charCodeAt(0) === 0 ? "\0" + v : v;
        if (typeof v === "bigint") {
            const n = Number(v);
            if (Number.isSafeInteger(n)) return n;
        }
        const outer = ownKeys;
        ownKeys = false;
        const text = "\0" + encodeMapKey(v), own = ownKeys;
        ownKeys = outer || own;
        return own && map ? ownKeyIn(text, v, map) : text;
    }

    // Types with their own `Hash` and `PartialEq` decide which keys are equal.
    // Their text is what they hash, followed by a number for each of the
    // unequal keys in a map that hash the same.
    let ownKeys = false;
    const sameHash = new Map();
    function ownKeyIn(text, v, map) {
        const n = sameHash.get(text) || 1;
        let free = -1;
        for (let i = 0; i < n; i++) {
            const e = map.get(text + "#" + i);
            if (e === undefined) {
                if (free < 0) free = i;
            } else if (eq(Array.isArray(e) ? e[0] : e, v)) return text + "#" + i;
        }
        if (free >= 0) return text + "#" + free;
        sameHash.set(text, n + 1);
        return text + "#" + n;
    }
    // The key of `v` in `map`, given its key in another map.
    function mapKeyIn(mk, v, map) {
        return typeof mk === "string" && mk.charCodeAt(0) === 0 ? mapKeyOf(v, map) : mk;
    }
    rt.mapKeyIn = mapKeyIn;
    function ownKeyText(tag, v) {
        if (!ownCompare("PartialEq", "eq", v, v)) return null;
        const hash = lookupTraitMethod("Hash", tag, "hash");
        if (!hash) return null;
        const h = { __rs: 15, kind: "hasher", h: 0n, log: [] };
        hash(v, h);
        ownKeys = true;
        return "H:" + tag + "{" + h.log.join(",") + "}";
    }

    // Prefix each nested component with its length. Strings can contain
    // delimiters and even type markers, e.g. ("a,s:b", "c") vs ("a", "b,s:c").
    function mapKeyText(v) {
        const key = encodeMapKey(deref(v));
        return key.length + ":" + key;
    }
    function encodeMapKey(v) {
        if (v === null || v === undefined) return "u:";
        const t = typeof v;
        // Number's shortest decimal can round even an exact power of two.
        // Match the full integer text used by an equal BigInt.
        if (t === "number" && !Number.isSafeInteger(v) && Number.isInteger(v)) return "n:" + BigInt(v);
        if (t === "number" || t === "bigint") return "n:" + v;
        if (t === "boolean") return "b:" + (v ? "1" : "0");
        if (t === "string") return "s:" + v;
        if (v.__rs === 4) return "s:" + v.s;
        if (v.__rs === 5) return "c:" + v.cp;
        if (v.__rs === 3) return "t:[" + v.__items.map(mapKeyText).join(",") + "]";
        if (v.__rs === 1 || v.__rs === 2) {
            const own = ownKeyText(v.__rs === 1 ? v.__type : v.__enum, v);
            if (own !== null) return own;
        }
        if (v.__rs === 2) {
            if (v.__kind === 0) return "e:" + v.__enum + "::" + v.__var;
            if (v.__kind === 1) return "e:" + v.__enum + "::" + v.__var + "(" + v.__data.map(mapKeyText).join(",") + ")";
            return "e:" + v.__enum + "::" + v.__var + "{" + Object.keys(v.__data).sort().map(function (k) { return k + ":" + mapKeyText(v.__data[k]); }).join(",") + "}";
        }
        if (v.__rs === 1) {
            const ks = Object.keys(v).filter(function (k) {
                return k !== "__rs" && k !== "__type" && k !== "__tuple" && k !== "__len";
            }).sort();
            return "S:" + v.__type + "{" + ks.map(function (k) { return k + ":" + mapKeyText(v[k]); }).join(",") + "}";
        }
        if (v.__rs === 7) return "v:[" + v.items.map(mapKeyText).join(",") + "]";
        if (v.__rs === 12) return "d:[" + dequeToArray(v).map(mapKeyText).join(",") + "]";
        if (v.__rs === 15) {
            // Debug output rounds durations and omits address and UUID values.
            if (v.ns !== undefined) return v.kind + ":" + v.ns;
            if (v.kind === "path" || v.kind === "ip_addr" || v.kind === "socket_addr"
                || v.kind === "uuid" || v.kind === "uri" || v.kind === "header_name"
                || v.kind === "header_value") return v.kind + ":" + strVal(v);
        }
        return "o:" + fmtDebug(v);
    }
    rt.mapKeyOf = mapKeyOf;
    rt.mapKeyText = mapKeyText;

    function cloneVal(v) {
        while (v !== null && typeof v === "object" && (v.__rs === 6 || v.kind === "guard")) v = derefOne(v);
        if (v === null || v === undefined || typeof v !== "object") return v;
        switch (v.__rs) {
            case 1: {
                const custom = lookupTraitMethod("Clone", v.__type, "clone");
                if (custom) return custom(v);
                const out = { __rs: 1, __type: v.__type, __tuple: v.__tuple };
                if (v.__tuple) {
                    out.__len = v.__len;
                    for (let i = 0; i < v.__len; i++) out[i] = cloneVal(v[i]);
                } else {
                    const ks = Object.keys(v);
                    for (let i = 0; i < ks.length; i++) {
                        const k = ks[i];
                        if (k !== "__rs" && k !== "__type" && k !== "__tuple" && k !== "__len") {
                            out[k] = cloneVal(v[k]);
                        }
                    }
                }
                return out;
            }
            case 2: {
                const custom = lookupTraitMethod("Clone", v.__enum, "clone");
                if (custom) return custom(v);
                if (v.__kind === 0) return v;
                if (v.__kind === 1) return { __rs: 2, __enum: v.__enum, __var: v.__var, __kind: 1, __data: v.__data.map(cloneVal) };
                const d = {};
                const ks = Object.keys(v.__data);
                for (let i = 0; i < ks.length; i++) d[ks[i]] = cloneVal(v.__data[ks[i]]);
                return { __rs: 2, __enum: v.__enum, __var: v.__var, __kind: 2, __data: d };
            }
            case 3: return { __rs: 3, __items: v.__items.map(cloneVal) };
            case 4: return { __rs: 4, s: v.s };
            case 5: return { __rs: 5, ch: v.ch, cp: v.cp };
            case 7: return { __rs: 7, items: v.items.map(cloneVal) };
            case 8: return rt.cloneIter(v);
            case 9: return { __rs: 9, start: v.start, end: v.end, inclusive: v.inclusive };
            case 10: {
                const m = new Map();
                for (const [mk, entry] of v.map) m.set(mk, [cloneVal(entry[0]), cloneVal(entry[1])]);
                const out = { __rs: 10, ordered: v.ordered, map: m };
                if (v.valType) out.valType = v.valType;
                return out;
            }
            case 11: {
                const s = new Map();
                for (const [mk, val] of v.set) s.set(mk, cloneVal(val));
                return { __rs: 11, ordered: v.ordered, set: s };
            }
            case 12: return mkDeque(dequeToArray(v).map(cloneVal));
            case 13: return { __rs: 13, items: v.items.map(cloneVal) };
            case 14: {
                // Arc and Rc share the same reference on clone!
                if (v.kind === "box") return { __rs: 14, kind: "box", v: cloneVal(v.v) };
                if (v.kind === "cell" || v.kind === "refcell") return { __rs: 14, kind: v.kind, v: cloneVal(v.v) };
                return shareRc(v);
            }
            case 15: {
                if (v.kind === "path") return { __rs: 15, kind: "path", p: v.p };
                if (v.kind === "duration") return { __rs: 15, kind: "duration", ns: v.ns };
                if (v.kind === "json") return rt.mkJson(rt.copyJson(v.v));
                return v;
            }
            default:
                return v;
        }
    }
    R.clone = cloneVal;

    // ---- Shared pointers and `Drop` ----
    function mkSmart(kind, v) {
        const p = { __rs: 14, kind: kind, v: v };
        if (kind === "rc" || kind === "arc") { p.strong = 1; p.weak = 0; }
        return p;
    }
    rt.mkSmart = mkSmart;
    rt.mkChar = mkChar;
    rt.plainName = plainName;
    rt.fieldTy = fieldTy;
    rt.tyText = tyText;
    rt.userFields = userFields;
    function shareRc(p) {
        if (p.kind === "rc" || p.kind === "arc") p.strong++;
        else if (p.kind === "weak" && p.p) p.p.weak++;
        return p;
    }
    rt.shareRc = shareRc;
    // Run the destructors of a value that goes out of scope: its own `Drop`,
    // then its parts in order. `t` is its type; references are left alone.
    function dropVal(v, t) {
        if (typeof v === "function" && v.__rs_env) {
            const env = v.__rs_env, owned = v.__rs_owned;
            v.__rs_env = null;
            for (let i = 0; i < owned.length; i += 2) {
                const x = env[owned[i]];
                dropVal(x && x.__rs === 6 && "v" in x ? x.v : x, owned[i + 1]);
            }
            return;
        }
        if (v === null || typeof v !== "object") return;
        t = parseTy(t);
        if (t && t.r) return;
        const all = function (items, st) { for (let i = 0; i < items.length; i++) dropVal(items[i], st); };
        const arg = function (i) { return t && t.a[i] || null; };
        switch (v.__rs) {
            case 1: {
                const m = traitImpls.Drop && traitImpls.Drop[v.__type];
                if (m) m.drop(v);
                const meta = structs[v.__type];
                const ks = userFields(v);
                for (let i = 0; i < ks.length; i++) dropVal(v[ks[i]], meta && meta.fields[i] ? fieldTy(meta.fields[i][1], meta, t) : null);
                return;
            }
            case 2: {
                const m = traitImpls.Drop && traitImpls.Drop[v.__enum];
                if (m) m.drop(v);
                if (!v.__data) return;
                const meta = enums[v.__enum], tys = meta && meta.types ? meta.types[v.__var] : null;
                const ks = Object.keys(v.__data);
                for (let i = 0; i < ks.length; i++) {
                    const ft = tys ? (Array.isArray(tys[i]) ? tys[i][1] : tys[i]) : null;
                    dropVal(v.__data[ks[i]], ft ? fieldTy(ft, meta, t) : arg(v.__var === "Err" ? 1 : 0));
                }
                return;
            }
            case 3: for (let i = 0; i < v.__items.length; i++) dropVal(v.__items[i], arg(i)); return;
            case 7: if (!v.items.__base) all(v.items, arg(0)); return;
            case 8: if (v.items) all(v.items.slice(v.cursor), arg(0)); return;
            case 10: for (const e of v.map.values()) { dropVal(e[0], arg(0)); dropVal(e[1], arg(1)); } return;
            case 11: for (const x of v.set.values()) dropVal(x, arg(0)); return;
            case 12: all(dequeToArray(v), arg(0)); return;
            case 13: all(v.items, arg(0)); return;
            case 15:
                if (v.kind === "tcp_stream") rt.netCall("close_stream", String(v.id));
                else if (v.kind === "tcp_listener") rt.netCall("close_listener", String(v.id));
                else if (v.kind === "buf_reader" && v.src) dropVal(v.src, arg(0));
                return;
            case 14:
                if (v.kind === "rc" || v.kind === "arc") {
                    if (v.strong > 0 && --v.strong === 0) dropVal(v.v, arg(0));
                } else if (v.kind === "weak") {
                    if (v.p) v.p.weak--;
                } else if (v.kind !== "guard") dropVal(v.v, arg(0));
                else if (v.cell) {
                    v.cell.used += v.mut ? 1 : -1;
                    v.cell = null;
                }
        }
    }
    rt.dropVal = dropVal;
    R.ownCaptures = function (f, env, owned) {
        f.__rs_env = env;
        f.__rs_owned = owned;
    };
    R.dropVal = function (v, t) { dropVal(v, t); return undefined; };
    // `clear`, `truncate` and `retain`, whose elements go away.
    R.dropGone = function (v, name, args, t) {
        if (name.slice(0, 6) === "retain") {
            const el = parseTy(t).a, keeps = args[0];
            return R.callMethod(v, name, [function () {
                const keep = deref(keeps.apply(undefined, arguments));
                for (let i = 0; !keep && i < arguments.length; i++) dropVal(arguments[i], el[i]);
                return keep;
            }]);
        }
        const c = deref(v), keep = name === "clear" ? 0 : Number(args[0]);
        if (c.__rs === 7) dropVal({ __rs: 7, items: c.items.slice(keep) }, t);
        else if (!keep) dropVal(c, t);
        return R.callMethod(v, name, args);
    };
    // Set when the program asks whether a `RefCell` or a lock is in use.
    R.trackGuards = function () { rt.guards = true; };
    rt.cloneVal = cloneVal;

    function defaultOf(typeName, len) {
        const raw = typeName ? String(typeName).trim() : "";
        if (len !== undefined && len.length > 0) {
            const items = new Array(len[0]), el = tyText(argTy(parseTy(raw), 0)), inner = len.slice(1);
            for (let i = 0; i < items.length; i++) items[i] = defaultOf(el, inner);
            return { __rs: 7, items: items };
        }
        if (raw[0] === "(" && raw !== "()") {
            return { __rs: 3, __items: parseTy(raw).a.map(function (t) { return defaultOf(tyText(t)); }) };
        }
        const base = raw.split("<")[0].trim();
        const shortBase = base.indexOf("::") >= 0 ? base.slice(base.lastIndexOf("::") + 2) : base;
        if (INTS[shortBase]) return 0;
        switch (shortBase) {
            case "f32": case "f64": return 0;
            case "bool": return false;
            case "char": return mkChar("\0");
            case "String": return mkString("");
            case "str": case "&str": return "";
            case "Option": return NONE;
            case "Vec": return { __rs: 7, items: [] };
            case "HashMap":
            case "BTreeMap": {
                const m = rt.mkMap(shortBase === "BTreeMap");
                const lt = raw.indexOf("<");
                if (lt >= 0) {
                    let depth = 0, comma = -1, end = raw.length;
                    for (let j = lt + 1; j < raw.length; j++) {
                        const ch = raw[j];
                        if (ch === "<" || ch === "(" || ch === "[") depth++;
                        else if (ch === ">" || ch === ")" || ch === "]") {
                            if (ch === ">" && depth === 0) { end = j; break; }
                            if (depth > 0) depth--;
                        } else if (ch === "," && depth === 0 && comma < 0) comma = j;
                    }
                    if (comma >= 0) {
                        const vt = raw.slice(comma + 1, end).trim();
                        if (vt) m.valType = vt;
                    }
                }
                return m;
            }
            case "HashSet": return rt.mkSet(false);
            case "BTreeSet": return rt.mkSet(true);
            case "VecDeque": return mkDeque(null);
            case "BinaryHeap": return { __rs: 13, items: [] };
            case "Duration": return { __rs: 15, kind: "duration", ns: 0n };
            case "()": return undefined;
        }
        const inner = argTy(parseTy(raw), 0);
        const smart = { Box: "box", Rc: "rc", Arc: "arc", RefCell: "refcell", Cell: "cell", Mutex: "mutex", RwLock: "rwlock" }[shortBase];
        if (smart) return rt.mkSmart(smart, defaultOf(tyText(inner)));
        const st = structs[base] || structs[shortBase], en = enums[base] || enums[shortBase];
        const tag = st ? st.name : en ? en.name : shortBase;
        const custom = lookupTraitMethod("Default", tag, "default") || lookupUserMethod(tag, "default");
        if (custom) return custom();
        if (st) {
            const owner = parseTy(raw);
            const value = function (f) { return defaultOf(tyText(fieldTy(f[1], st, owner)), f[2]); };
            if (st.isTuple) return R.mkTupleStruct(tag, st.fields.map(value));
            const obj = {};
            for (let i = 0; i < st.fields.length; i++) obj[st.fields[i][0]] = value(st.fields[i]);
            return R.mkStruct(tag, obj);
        }
        if (en && en.dflt) return R.mkEnumUnit(tag, en.dflt, en.variants[en.dflt]);
        return undefined;
    }
    R.defaultOf = defaultOf;
    rt.defaultOf = defaultOf;

    // ---- Arithmetic & Casts ----
    // An integer is a Number while it is at most 2^53 - 1 in magnitude, and a
    // BigInt above. Every operation returns that form, so equal integers are
    // always the same kind of value.
    const SAFE = 9007199254740991n;
    function canon(b) {
        return b <= SAFE && b >= -SAFE ? Number(b) : b;
    }
    rt.canon = canon;
    const INTS = Object.create(null);
    ["8", "16", "32", "64", "128"].forEach(function (w) {
        const bits = Number(w), n = BigInt(w);
        INTS["i" + w] = { bits: bits, signed: true, min: -(1n << (n - 1n)), max: (1n << (n - 1n)) - 1n, name: "i" + w };
        INTS["u" + w] = { bits: bits, signed: false, min: 0n, max: (1n << n) - 1n, name: "u" + w };
    });
    INTS.isize = INTS.i64;
    INTS.usize = INTS.u64;
    rt.INTS = INTS;
    function wrapInt(b, t) {
        if (b >= t.min && b <= t.max) return canon(b);
        return canon(t.signed ? BigInt.asIntN(t.bits, b) : BigInt.asUintN(t.bits, b));
    }
    rt.wrapInt = wrapInt;
    const VERBS = { add: "add", sub: "subtract", mul: "multiply", neg: "negate", shl: "shift left", shr: "shift right" };
    function overflow(op) {
        rsPanic("attempt to " + VERBS[op] + " with overflow");
    }
    // The exact result as a BigInt, before the range check. `null` stands for
    // an operand the operation is not defined for.
    function exact(op, a, b, t) {
        switch (op) {
            case "add": return a + b;
            case "sub": return a - b;
            case "mul": return a * b;
            case "div": return b === 0n ? null : a / b;
            case "rem": return b === 0n ? null : a % b;
            case "neg": return -a;
            case "abs": return a < 0n ? -a : a;
            case "and": return a & b;
            case "or": return a | b;
            case "xor": return a ^ b;
            case "shl": return b < 0n || b >= t.bits ? null : a << b;
            case "shr": return b < 0n || b >= t.bits ? null : a >> b;
            case "div_euclid": {
                if (b === 0n) return null;
                const q = a / b;
                return a % b < 0n ? (b > 0n ? q - 1n : q + 1n) : q;
            }
            case "rem_euclid": {
                if (b === 0n) return null;
                const r = a % b;
                return r < 0n ? (b < 0n ? r - b : r + b) : r;
            }
            case "pow": {
                let r = 1n, x = a, e = b;
                while (e > 0n) {
                    if (e & 1n) r *= x;
                    e >>= 1n;
                    if (e > 0n) x *= x;
                    // Far outside the type already: only the low bits matter.
                    if (r > EXACT_LIMIT || r < -EXACT_LIMIT || x > EXACT_LIMIT) return powMod(a, b, t);
                }
                return r;
            }
        }
        return null;
    }
    const EXACT_LIMIT = 1n << 520n;
    // A value outside the type with the right low bits.
    function powMod(a, b, t) {
        const m = 1n << BigInt(t.bits);
        let r = 1n, x = ((a % m) + m) % m, e = b;
        while (e > 0n) {
            if (e & 1n) r = (r * x) % m;
            x = (x * x) % m;
            e >>= 1n;
        }
        return a < 0n && (b & 1n) ? r - (m << 8n) : r + (m << 8n);
    }
    function big(v) {
        v = deref(v);
        return typeof v === "bigint" ? v : BigInt(v);
    }
    // Integer arithmetic on type `ty`, for operands or results that the
    // compiled code does not handle in place. Overflow panics.
    R.iop = function (op, a, b, ty) {
        const t = INTS[ty];
        const r = exact(op, big(a), b === undefined ? 0n : big(b), t);
        if (r === null) {
            if (op === "div" || op === "div_euclid") rsPanic("attempt to divide by zero");
            if (op === "rem" || op === "rem_euclid") rsPanic("attempt to calculate the remainder with a divisor of zero");
            overflow(op);
        }
        if (op === "shl") return wrapInt(r, t);
        if (r > t.max || r < t.min) {
            if (op === "div" || op === "div_euclid") rsPanic("attempt to divide with overflow");
            overflow(op === "pow" ? "mul" : op === "abs" ? "neg" : op);
        }
        if ((op === "rem" || op === "rem_euclid") && t.signed && big(a) === t.min && big(b) === -1n) {
            rsPanic("attempt to calculate the remainder with overflow");
        }
        return canon(r);
    };
    R.inot = function (a, ty) {
        return wrapInt(~big(a), INTS[ty]);
    };
    // `wrapping_add` and the like on 64 bits and more, past what compiled code
    // does in place.
    R.wrap = function (op, a, b, ty) {
        const t = INTS[ty];
        a = big(a);
        b = big(b);
        return wrapInt(op === "add" ? a + b : op === "sub" ? a - b : a * b, t);
    };
    // `wrapping_*`, `checked_*`, `saturating_*` and `overflowing_*`.
    rt.intMode = function (mode, op, a, b, ty) {
        const t = INTS[ty];
        a = big(a);
        b = b === undefined ? 0n : big(b);
        const shift = op === "shl" || op === "shr";
        let over = false;
        if (shift && (b < 0n || b >= BigInt(t.bits))) {
            over = true;
            b = b & BigInt(t.bits - 1);
        }
        const r = exact(op, a, b, t);
        if (r === null) {
            if (mode === "checked") return NONE;
            rsPanic(op.indexOf("rem") === 0 ? "attempt to calculate the remainder with a divisor of zero" : "attempt to divide by zero");
        }
        if (op !== "shl" && (r > t.max || r < t.min)) over = true;
        if (op.indexOf("rem") === 0 && t.signed && a === t.min && b === -1n) over = true;
        switch (mode) {
            case "checked": return over ? NONE : R.Some(wrapInt(r, t));
            case "saturating": return over ? canon(r > t.max ? t.max : t.min) : canon(r);
            case "overflowing": return { __rs: 3, __items: [wrapInt(r, t), over] };
        }
        return wrapInt(r, t);
    };

    // Operators on operands whose type is only known here. An integer and a
    // float with the same value look alike, so an operation whose result
    // depends on the difference is refused instead of guessed.
    function untyped(what) {
        rsPanic("ZIPP could not determine the number type of this " + what + " at compile time; add a type annotation");
    }
    function sameSafe(a, b, r) {
        if ((r > 9007199254740991 || r < -9007199254740991) && Number.isSafeInteger(a) && Number.isSafeInteger(b)) {
            untyped("operation, and its result is not exact as a float");
        }
        return r;
    }
    function userOp(trait, name, a, b) {
        const m = operatorFn(trait, name, a, b);
        return m ? { v: m(a, b) } : null;
    }
    R.add = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "number" && typeof b === "number") return sameSafe(a, b, a + b);
        if (typeof a === "bigint" || typeof b === "bigint") return canon(BigInt(a) + BigInt(b));
        if ((a && a.__rs === 4) || typeof a === "string") return mkString(strVal(a) + strVal(b));
        if (a && a.__rs === 15 && a.kind === "duration" && b && b.__rs === 15 && b.kind === "duration") {
            return { __rs: 15, kind: "duration", ns: a.ns + b.ns };
        }
        if (a && a.__rs === 15 && a.kind === "instant" && b && b.__rs === 15 && b.kind === "duration") {
            return { __rs: 15, kind: "instant", ns: a.ns + b.ns };
        }
        if (a && a.__rs === 15 && a.kind === "offset_datetime" && b && b.__rs === 15 && b.kind === "duration") {
            return { __rs: 15, kind: "offset_datetime", ns: a.ns + b.ns };
        }
        const u = userOp("Add", "add", a, b);
        return u ? u.v : a + b;
    };
    R.sub = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "number" && typeof b === "number") return sameSafe(a, b, a - b);
        if (typeof a === "bigint" || typeof b === "bigint") return canon(BigInt(a) - BigInt(b));
        if (a && a.__rs === 15 && a.kind === "duration" && b && b.__rs === 15 && b.kind === "duration") {
            if (b.ns > a.ns) rsPanic("overflow when subtracting durations");
            return { __rs: 15, kind: "duration", ns: a.ns - b.ns };
        }
        if (a && a.__rs === 15 && a.kind === "instant" && b && b.__rs === 15 && b.kind === "instant") {
            return { __rs: 15, kind: "duration", ns: a.ns >= b.ns ? (a.ns - b.ns) : 0n };
        }
        if (a && a.__rs === 15 && a.kind === "instant" && b && b.__rs === 15 && b.kind === "duration") {
            return { __rs: 15, kind: "instant", ns: a.ns - b.ns };
        }
        if (a && a.__rs === 15 && a.kind === "offset_datetime" && b && b.__rs === 15 && b.kind === "duration") {
            return { __rs: 15, kind: "offset_datetime", ns: a.ns - b.ns };
        }
        if (a && a.__rs === 15 && a.kind === "offset_datetime" && b && b.__rs === 15 && b.kind === "offset_datetime") {
            return { __rs: 15, kind: "duration", ns: a.ns - b.ns };
        }
        if (a && b && a.__rs === 11 && b.__rs === 11) return setOp("difference", a, b);
        const u = userOp("Sub", "sub", a, b);
        return u ? u.v : a - b;
    };
    function setOp(name, a, b) {
        const out = rt.mkSet(a.ordered);
        const it = rt.iterItems(R.callMethod(a, name, [b]));
        for (let i = 0; i < it.length; i++) rt.setAddRaw(out, cloneVal(it[i]));
        return out;
    }
    function isDuration(v) {
        return v && v.__rs === 15 && v.kind === "duration";
    }
    R.mul = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "number" && typeof b === "number") return sameSafe(a, b, a * b);
        if (isDuration(a)) return { __rs: 15, kind: "duration", ns: a.ns * BigInt(b) };
        if (isDuration(b)) return { __rs: 15, kind: "duration", ns: b.ns * BigInt(a) };
        if (typeof a === "bigint" || typeof b === "bigint") return canon(BigInt(a) * BigInt(b));
        const u = userOp("Mul", "mul", a, b);
        return u ? u.v : a * b;
    };
    R.div = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "number" && typeof b === "number") {
            const q = a / b;
            // Exact quotients are the same for integers and floats.
            if (!Number.isSafeInteger(q) && Number.isSafeInteger(a) && Number.isSafeInteger(b)) untyped("division");
            return q;
        }
        if (isDuration(a)) return { __rs: 15, kind: "duration", ns: a.ns / BigInt(b) };
        if (typeof a === "bigint" || typeof b === "bigint") {
            const bb = BigInt(b);
            if (bb === 0n) rsPanic("attempt to divide by zero");
            return canon(BigInt(a) / bb);
        }
        const u = userOp("Div", "div", a, b);
        return u ? u.v : a / b;
    };
    R.rem = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "bigint" || typeof b === "bigint") {
            const bb = BigInt(b);
            if (bb === 0n) rsPanic("attempt to calculate the remainder with a divisor of zero");
            return canon(BigInt(a) % bb);
        }
        const u = userOp("Rem", "rem", a, b);
        if (u) return u.v;
        if (b === 0 && Number.isSafeInteger(a)) untyped("remainder");
        return a % b;
    };
    R.neg = function (a) {
        a = deref(a);
        const m = operatorFn("Neg", "neg", a);
        if (m) return m(a);
        return typeof a === "bigint" ? canon(-a) : -a;
    };
    R.not = function (a) {
        a = deref(a);
        if (typeof a === "boolean") return !a;
        const m = operatorFn("Not", "not", a);
        if (m) return m(a);
        untyped("`!`");
    };
    function bitOp(trait, name, a, b, op, set) {
        a = deref(a); b = deref(b);
        if (typeof a === "boolean" && typeof b === "boolean") {
            return op === "and" ? a && b : op === "or" ? a || b : a !== b;
        }
        if (a && b && a.__rs === 11 && b.__rs === 11) return setOp(set, a, b);
        const u = userOp(trait, name, a, b);
        if (u) return u.v;
        const x = BigInt(a), y = BigInt(b);
        // Without a width the sign bit of a negative operand has no place.
        if ((x < 0n) !== (y < 0n) && op !== "and") untyped("bit operation");
        return canon(op === "and" ? x & y : op === "or" ? x | y : x ^ y);
    }
    R.bitAnd = function (a, b) { return bitOp("BitAnd", "bitand", a, b, "and", "intersection"); };
    R.bitOr = function (a, b) { return bitOp("BitOr", "bitor", a, b, "or", "union"); };
    R.bitXor = function (a, b) { return bitOp("BitXor", "bitxor", a, b, "xor", "symmetric_difference"); };
    R.shl = function (a, b) {
        const u = userOp("Shl", "shl", deref(a), deref(b));
        if (u) return u.v;
        const r = big(a) << big(b);
        if (r > 0x7FFFFFFFn || r < -0x80000000n) untyped("shift");
        return canon(r);
    };
    R.shr = function (a, b) {
        const u = userOp("Shr", "shr", deref(a), deref(b));
        return u ? u.v : canon(big(a) >> big(b));
    };

    // `from` is the source type when it is known: "f" for floats, "i" for
    // integers. Integers wrap and floats saturate.
    R.cast = function (v, ty, from) {
        v = deref(v);
        let n;
        if (typeof v === "number") n = v;
        else if (typeof v === "boolean") { n = v ? 1 : 0; from = "i"; }
        else if (typeof v === "bigint") { n = v; from = "i"; }
        else if (v && v.__rs === 5) { n = v.cp; from = "i"; }
        else if (v && v.__rs === 2) {
            n = enums[v.__enum] ? enums[v.__enum].variants[v.__var] : v.__disc;
            from = "i";
        } else n = Number(v);

        const t = INTS[ty];
        if (!t) {
            switch (ty) {
                case "f32": {
                    if (typeof n !== "bigint") return Math.fround(n);
                    // Rounding twice could go the wrong way: drop low bits but
                    // keep a trace of them.
                    const k = BigInt(Math.max(0, (n < 0n ? -n : n).toString(2).length - 40));
                    const top = n >> k;
                    return Math.fround(Number(top << k === n ? top : top | 1n) * Number(1n << k));
                }
                case "f64": return Number(n);
                case "char": return mkChar(Number(n) & 0x1FFFFF);
                case "bool": return !!n;
                default: return v;
            }
        }
        if (typeof n === "number") {
            if (from !== "f" && Number.isSafeInteger(n)) {
                if (n >= t.min && n <= t.max) return n + 0;
                if (from !== "i") untyped("cast");
                return wrapInt(BigInt(n), t);
            }
            if (n !== n) return 0;
            n = Math.trunc(n);
            if (n <= t.min) return canon(t.min);
            if (n >= t.max) return canon(t.max);
            return Number.isSafeInteger(n) ? n + 0 : canon(BigInt(n));
        }
        return wrapInt(n, t);
    };

    // ---- Formatting (`Display` / `Debug` / Rust `std::fmt` specifiers) ----
    // The digits of a finite positive number and its decimal exponent, the
    // shortest that read back as the same `f64`, or `f32` when `single`.
    function shortest(v, single) {
        let s = v.toExponential();
        if (single) {
            // Numbers just below a power of two are closer together than above.
            const edge = Number.isInteger(Math.log2(v));
            for (let p = 0; p < 9; p++) {
                let c = v.toExponential(p);
                if (Math.fround(Number(c)) === v) { s = c; break; }
                if (!edge) continue;
                const e = c.indexOf("e");
                c = (Number(c.slice(0, e)) + Math.pow(10, -p)).toFixed(p) + c.slice(e);
                if (Math.fround(Number(c)) === v) { s = c; break; }
            }
        }
        const e = s.indexOf("e");
        const exp = Number(s.slice(e + 1));
        let digits = s.slice(0, e).replace(".", "").replace(/0+$/, "") || "0";
        // Rust rounds up when two texts of this length are equally close.
        const more = digits.length - exp;
        if (!single && digits.length > 15 && (more < 0 || Number.isInteger(v * Math.pow(2, more)))) {
            const long = v.toExponential(digits.length + 20).replace(".", "").split("e")[0];
            if (/^50*$/.test(long.slice(digits.length))) {
                const up = String(BigInt(long.slice(0, digits.length)) + 1n);
                if (up.length === digits.length && Number(up + "e" + (exp + 1 - up.length)) === v) digits = up;
            }
        }
        return { digits: digits, exp: exp };
    }
    function plainDigits(d, exp) {
        if (exp < 0) return "0." + "0".repeat(-exp - 1) + d;
        if (d.length <= exp + 1) return d + "0".repeat(exp + 1 - d.length);
        return d.slice(0, exp + 1) + "." + d.slice(exp + 1);
    }
    function isNegative(v) {
        return v < 0 || Object.is(v, -0);
    }
    // `kind`: "d" for Display, "?" for Debug, "e" for exponents.
    function fmtFloat(v, single, kind) {
        if (v !== v) return "NaN";
        const sign = isNegative(v) ? "-" : "";
        v = Math.abs(v);
        if (v === Infinity) return sign + "inf";
        const s = v === 0 ? { digits: "0", exp: 0 } : shortest(v, single);
        const far = kind === "?" && v !== 0 && (v >= 1e16 || v < 1e-4);
        if (kind === "e" || far) {
            return sign + s.digits[0] + (s.digits.length > 1 ? "." + s.digits.slice(1) : "") + "e" + s.exp;
        }
        const out = plainDigits(s.digits, s.exp);
        return sign + out + (kind === "?" && out.indexOf(".") < 0 ? ".0" : "");
    }
    rt.fmtFloat = fmtFloat;
    // Fixed decimals, rounding an exact tie to the even digit as Rust does.
    function fmtFixed(v, prec) {
        if (v !== v) return "NaN";
        const sign = isNegative(v) ? "-" : "";
        v = Math.abs(v);
        if (v === Infinity) return sign + "inf";
        const more = prec > 100 ? "0".repeat(prec - 100) : "";
        prec = Math.min(prec, 100);
        if (v >= 1e21) return sign + BigInt(v) + (prec ? "." + "0".repeat(prec) : "") + more;
        let out = v.toFixed(prec);
        if (prec < 100) {
            const long = v.toFixed(Math.min(100, prec + 30));
            const cut = long.indexOf(".") + 1 + prec;
            if (long[cut] === "5" && /^50*$/.test(long.slice(cut))) {
                const low = prec ? long.slice(0, cut) : long.slice(0, cut - 1);
                if ("02468".indexOf(low[low.length - 1]) >= 0) out = low;
            }
        }
        return sign + out + more;
    }
    function fmtExp(v, single, prec) {
        if (typeof v === "bigint") v = Number(v);
        if (prec < 0 || !Number.isFinite(v)) return fmtFloat(v, single, "e");
        let out = Math.abs(v).toExponential(Math.min(prec, 100));
        const long = Math.abs(v).toExponential(Math.min(100, prec + 30));
        const cut = prec ? prec + 2 : 2;
        if (/^50*$/.test(long.slice(cut, long.indexOf("e"))) && "02468".indexOf(long[prec ? cut - 1 : 0]) >= 0) {
            out = long.slice(0, prec ? cut : 1) + long.slice(long.indexOf("e"));
        }
        return (isNegative(v) ? "-" : "") + out.replace("e+", "e");
    }

    // A formatter is a String that also knows the specification it serves.
    function mkFormatter(spec) {
        return { __rs: 4, s: "", fmt: spec || NO_SPEC };
    }
    const NO_SPEC = { fill: " ", align: "", plus: false, alt: false, zero: false, width: -1, prec: -1, ty: "" };
    rt.mkFormatter = mkFormatter;
    function userFmt(v, trait, spec) {
        const m = lookupTraitMethod(trait, v.__rs === 1 ? v.__type : v.__enum, "fmt");
        if (!m) return null;
        const buf = mkFormatter(spec);
        const res = m(v, buf);
        if (res && (typeof res === "string" || res.__rs === 4)) return strVal(res);
        return buf.s;
    }

    function fmtDisplay(v, t, spec) {
        v = deref(v);
        if (v === undefined || v === null) return "";
        const k = typeof v;
        if (k === "string") return v;
        if (k === "number") {
            // Larger numbers print other digits as an `f32`.
            const plain = Number.isInteger(v) && (v < 1e7 && v > -1e7 || v < 1e21 && v > -1e21 && !isF32(t));
            return plain && !Object.is(v, -0) ? String(v) : fmtFloat(v, isF32(t), "d");
        }
        if (k === "bigint") return v.toString();
        if (k === "boolean") return v ? "true" : "false";
        if (v.__rs === 4) return v.s;
        if (v.__rs === 5) return v.ch;
        if (v.__rs === 1) {
            const s = userFmt(v, "Display", spec);
            if (s !== null) return s;
            const own = lookupUserMethod(v.__type, "to_string");
            if (own) return strVal(own(v));
            return fmtDebug(v, false, t);
        }
        if (v.__rs === 2) {
            if (v.__enum === "Method") return v.__var;
            if (v.__sqlx && v.msg) return v.msg;
            const s = userFmt(v, "Display", spec);
            return s !== null ? s : fmtDebug(v, false, t);
        }
        if (v.__rs === 8 && typeof rt.iterItems === "function") {
            // `c.to_uppercase()` prints its characters.
            return rt.iterItems(cloneIter(v)).map(strVal).join("");
        }
        if (v.__rs === 15) {
            if (v.kind === "path") return v.p;
            if (v.kind === "anyhow_error" && spec && spec.alt) {
                return rt.errChain(v).map(function (e) { return fmtDisplay(e); }).join(": ");
            }
            if (v.kind === "io_error" || v.kind === "anyhow_error" || v.kind === "sqlx_db_error" || v.kind === "std_error") return v.msg;
            if (v.kind === "json") return rt.jsonText(v.v, !!spec && spec.alt);
            if (v.kind === "socket_addr") return v.ip.indexOf(":") >= 0 ? ("[" + v.ip + "]:" + v.port) : (v.ip + ":" + v.port);
            if (v.kind === "ip_addr") return v.ip;
            if (v.kind === "uri") return v.raw;
            if (v.kind === "header_value") return v.v;
            if (v.kind === "header_name") return v.n;
            if (v.kind === "uuid" || v.kind === "argon2_hash") return v.s;
            if (v.kind === "digest_bytes") return v.hex;
            if (v.kind === "offset_datetime" || v.kind === "datetime") {
                return rt.callStdMethod ? strVal(rt.callStdMethod(v, "to_rfc3339", [])) : String(v.ns);
            }
        }
        return fmtDebug(v, false, t);
    }
    rt.fmtDisplay = fmtDisplay;
    R.fmtDisplay = function (v) { return fmtDisplay(v); };
    function cloneIter(v) {
        return v.items ? { __rs: 8, items: v.items, cursor: v.cursor, next: v.next } : v;
    }

    function isF32(t) {
        t = pointee(t);
        return !!t && t.n === "f32";
    }

    const PLAIN = /^[ !#-&(-[\]-~]*$/;
    const UNPRINTABLE = /[\p{C}\p{Z}\p{Grapheme_Extend}]/u;
    function escapeRust(s, quote) {
        return quote + escapeChars(s, quote, true) + quote;
    }
    // Escape what `Debug` escapes, or with `printable` false everything that
    // is not ASCII. `quotes` are the quote characters to escape.
    function escapeChars(s, quotes, printable) {
        if (PLAIN.test(s)) return s;
        let out = "";
        for (const c of s) {
            const cp = c.codePointAt(0);
            if (c === "\\" || quotes.indexOf(c) >= 0) out += "\\" + c;
            else if (c === "\n") out += "\\n";
            else if (c === "\r") out += "\\r";
            else if (c === "\t") out += "\\t";
            else if (cp >= 32 && cp < 127) out += c;
            else if (!printable) out += "\\u{" + cp.toString(16) + "}";
            else if (cp === 0) out += "\\0";
            else out += UNPRINTABLE.test(c) ? "\\u{" + cp.toString(16) + "}" : c;
        }
        return out;
    }
    function escapeRustStr(s) {
        return escapeRust(s, '"');
    }
    // The methods `escape_debug`, `escape_default` and `escape_unicode`.
    rt.escapeText = function (s, how) {
        if (how === "escape_unicode") return Array.from(s, function (c) { return "\\u{" + c.codePointAt(0).toString(16) + "}"; }).join("");
        if (how === "escape_default") return escapeChars(s, "\"'", false);
        const first = String.fromCodePoint(s.codePointAt(0) || 0);
        // Combining marks are only escaped at the start of a text.
        const rest = s.slice(first.length).split(/(\p{Grapheme_Extend}+)/u);
        return (s ? escapeChars(first, "\"'", true) : "") + rest.map(function (p, i) { return i % 2 ? p : escapeChars(p, "\"'", true); }).join("");
    };

    // `name(a, b)`, `name { a: 1 }`, `[a, b]` and so on, over lines if pretty.
    function fmtGroup(name, open, parts, close, pretty) {
        if (!parts.length) return name + open.trim() + close.trim();
        if (!pretty) return name + open + parts.join(", ") + close;
        const body = parts.map(function (p) { return "    " + p.replace(/\n/g, "\n    ") + ",\n"; }).join("");
        return name + open.trimEnd() + "\n" + body + close.trim();
    }
    rt.fmtGroup = fmtGroup;
    const T_NONE = { n: "", a: [] };
    function argTy(t, i) {
        return t && t.a[i] || T_NONE;
    }

    // The type of the value behind pointers and guards, which print as it does.
    function pointee(t) {
        t = parseTy(t);
        while (t && t.a.length === 1 && /^(Box|Rc|Arc|Ref|RefMut|Cow|MutexGuard|RwLockReadGuard|RwLockWriteGuard)$/.test(t.n)) t = t.a[0];
        return t;
    }

    // `t` describes the static type, which tells floats from integers.
    // `spec` carries a width and precision down to the leaves.
    function fmtDebug(v, pretty, t, spec) {
        v = deref(v);
        pretty = !!pretty;
        t = pointee(t);
        if (v === undefined || v === null) return "()";
        const k = typeof v;
        const sub = function (x, st) { return fmtDebug(x, pretty, st, spec); };
        const list = function (items, st) { return items.map(function (x) { return sub(x, st); }); };
        if (k === "number" || k === "bigint") {
            if (spec && (spec.width >= 0 || spec.prec >= 0 || spec.plus || spec.hex)) return fmtNumber(v, spec, t, "?");
            return fmtLeaf(v, t);
        }
        if (k === "string") return escapeRustStr(v);
        if (k === "boolean") return v ? "true" : "false";
        if (k === "function") return "<fn>";
        switch (v.__rs) {
            case 4: return escapeRustStr(v.s);
            case 5: return escapeRust(v.ch, "'");
            case 1: {
                const user = userFmt(v, "Debug", Object.assign({}, spec || NO_SPEC, { alt: pretty, ty: "?" }));
                if (user !== null) return user;
                const meta = structs[v.__type] || { fields: [] };
                const ks = userFields(v);
                const tys = meta.fields.map(function (f) { return fieldTy(f[1], meta, t); });
                if (v.__type === "Reverse") tys[0] = argTy(t, 0);
                const name = plainName(v.__type);
                if (!ks.length) return name;
                if (v.__tuple) return fmtGroup(name, "(", ks.map(function (f, i) { return sub(v[f], tys[i]); }), ")", pretty);
                return fmtGroup(name, " { ", ks.map(function (f, i) { return f + ": " + sub(v[f], tys[i]); }), " }", pretty);
            }
            case 2: {
                const user = userFmt(v, "Debug", Object.assign({}, spec || NO_SPEC, { alt: pretty, ty: "?" }));
                if (user !== null) return user;
                if (v.__kind === 0) return v.__var;
                const meta = enums[v.__enum];
                let tys = meta && meta.types ? meta.types[v.__var] : null;
                if (v.__kind === 1) {
                    if (!tys) tys = v.__enum === "Result" ? [argTy(t, v.__var === "Ok" ? 0 : 1)] : [argTy(t, 0)];
                    else tys = tys.map(function (f) { return fieldTy(f, meta, t); });
                    return fmtGroup(v.__var, "(", v.__data.map(function (x, i) { return sub(x, tys[i]); }), ")", pretty);
                }
                const by = {};
                if (tys) tys.forEach(function (f) { by[f[0]] = fieldTy(f[1], meta, t); });
                return fmtGroup(v.__var, " { ", Object.keys(v.__data).map(function (f) { return f + ": " + sub(v.__data[f], by[f]); }), " }", pretty);
            }
            case 3: {
                const parts = v.__items.map(function (x, i) { return sub(x, argTy(t, i)); });
                if (parts.length === 1 && !pretty) return "(" + parts[0] + ",)";
                return fmtGroup("", "(", parts, ")", pretty);
            }
            case 12: return fmtGroup("", "[", list(dequeToArray(v), argTy(t, 0)), "]", pretty);
            case 7:
            case 13: return fmtGroup("", "[", list(v.items, argTy(t, 0)), "]", pretty);
            case 9: {
                const s = v.start === null ? "" : fmtDebug(v.start, false, argTy(t, 0));
                const e = v.end === null ? "" : fmtDebug(v.end, false, argTy(t, 0));
                return s + (v.inclusive ? "..=" : "..") + e;
            }
            case 10:
                return fmtGroup("", "{", rt.mapEntries(v).map(function (e) {
                    return sub(e[0], argTy(t, 0)) + ": " + sub(e[1], argTy(t, 1));
                }), "}", pretty);
            case 11: return fmtGroup("", "{", list(rt.setItems(v), argTy(t, 0)), "}", pretty);
            case 14: {
                const inner = v.get ? v.get() : v.v;
                const name = { refcell: "RefCell", cell: "Cell", mutex: "Mutex", rwlock: "RwLock" }[v.kind];
                if (!name) return sub(inner, t);
                const parts = [(name === "RefCell" || name === "Cell" ? "value: " : "data: ") + sub(inner, argTy(t, 0))];
                if (name === "Mutex" || name === "RwLock") {
                    parts.push("poisoned: false");
                    return pretty ? fmtGroup(name, " { ", parts.concat([".."]), " }", true).replace(/\.\.,\n\}$/, "..\n}")
                        : name + " { " + parts.join(", ") + ", .. }";
                }
                return fmtGroup(name, " { ", parts, " }", pretty);
            }
            case 15: {
                if (v.kind === "path") return escapeRustStr(v.p);
                if (v.kind === "duration") return fmtDuration(v.ns, spec);
                if (v.kind === "io_error") return 'Error { kind: ' + v.errKind + ', message: ' + escapeRustStr(v.msg) + ' }';
                if (v.kind === "std_error") return v.dbg;
                if (v.kind === "anyhow_error") return debugAnyhow(v, pretty);
                if (v.kind === "json") return rt.fmtJson(v.v, pretty);
                return "<" + v.kind + ">";
            }
            default:
                return String(v);
        }
    }
    rt.fmtDebug = fmtDebug;
    R.fmtDebug = function (v, pretty) { return fmtDebug(v, pretty); };

    function fmtLeaf(v, t) {
        if (typeof v === "bigint") return v.toString();
        if (t && (t.n === "f64" || t.n === "f32")) return fmtFloat(v, t.n === "f32", "?");
        return Number.isInteger(v) && !Object.is(v, -0) ? String(v) : fmtFloat(v, false, "?");
    }

    // `1.5s`, `20ms`, `3.25µs`, `7ns`, as `Duration` prints itself.
    function fmtDuration(ns, spec) {
        ns = BigInt(ns);
        const units = [[1000000000n, "s"], [1000000n, "ms"], [1000n, "µs"], [1n, "ns"]];
        let u = units[3];
        for (let i = 0; i < 4; i++) if (ns >= units[i][0]) { u = units[i]; break; }
        const digits = u[0].toString().length - 1;
        let whole = ns / u[0], frac = (ns % u[0]).toString().padStart(digits, "0");
        if (spec && spec.prec >= 0) {
            if (digits > spec.prec) {
                const scale = 10n ** BigInt(digits - spec.prec);
                let q = ns / scale;
                const r = ns % scale;
                if (r * 2n > scale || (r * 2n === scale && q % 2n === 1n)) q += 1n;
                const s = q.toString().padStart(spec.prec + 1, "0");
                whole = s.slice(0, s.length - spec.prec);
                frac = s.slice(s.length - spec.prec);
            } else {
                frac = (digits ? frac : "") + "0".repeat(spec.prec - digits);
            }
            return whole + (spec.prec ? "." + frac : "") + u[1];
        }
        frac = digits ? frac.replace(/0+$/, "") : "";
        return whole + (frac ? "." + frac : "") + u[1];
    }

    const parsedSpecs = Object.create(null);
    // [[fill]align][sign]['#']['0'][width]['.' precision][type]
    function parseSpec(text) {
        let sp = parsedSpecs[text];
        if (sp) return sp;
        const cs = Array.from(text);
        const isAlign = function (c) { return c === "<" || c === ">" || c === "^"; };
        sp = { fill: " ", align: "", plus: false, alt: false, zero: false, width: -1, prec: -1, widthArg: null, precArg: null, ty: "" };
        let i = 0;
        if (isAlign(cs[1])) { sp.fill = cs[0]; sp.align = cs[1]; i = 2; }
        else if (isAlign(cs[0])) { sp.align = cs[0]; i = 1; }
        if (cs[i] === "+") { sp.plus = true; i++; }
        else if (cs[i] === "-") i++;
        if (cs[i] === "#") { sp.alt = true; i++; }
        const rest = cs.slice(i).join("");
        const m = /^(0(?!\$))?(?:([A-Za-z_][A-Za-z0-9_]*|\d+)\$|(\d+))?(?:\.(?:(\*)|([A-Za-z_][A-Za-z0-9_]*|\d+)\$|(\d+)))?(.*)$/.exec(rest);
        sp.zero = !!m[1];
        if (m[2]) sp.widthArg = m[2];
        else if (m[3]) sp.width = parseInt(m[3], 10);
        if (m[4]) sp.precArg = "*";
        else if (m[5]) sp.precArg = m[5];
        else if (m[6]) sp.prec = parseInt(m[6], 10);
        sp.ty = m[7].trim();
        if (sp.ty === "x?" || sp.ty === "X?") {
            sp.hex = sp.ty[0];
            sp.ty = "?";
        }
        return (parsedSpecs[text] = sp);
    }

    function padTo(out, spec, right) {
        const len = /[\uD800-\uDBFF]/.test(out) ? Array.from(out).length : out.length;
        const diff = spec.width - len;
        if (diff <= 0) return out;
        const align = spec.align || (right ? ">" : "<");
        const left = align === "<" ? 0 : align === ">" ? diff : Math.floor(diff / 2);
        return spec.fill.repeat(left) + out + spec.fill.repeat(diff - left);
    }
    rt.padStr = function (s, spec) {
        if (spec.prec >= 0) s = Array.from(s).slice(0, spec.prec).join("");
        return padTo(s, spec, false);
    };

    function fmtNumber(v, spec, t, ty) {
        const width = t && INTS[t.n];
        let out, prefix = "";
        if (ty === "?" && spec.hex && (width || typeof v === "bigint")) ty = spec.hex;
        if (ty === "x" || ty === "X" || ty === "b" || ty === "o") {
            const radix = ty === "b" ? 2 : ty === "o" ? 8 : 16;
            let n = BigInt(v);
            // A negative number prints as its two's complement in its width.
            if (n < 0n) {
                if (!width) untyped("negative value formatted as `" + ty + "`");
                n = BigInt.asUintN(width.bits, n);
            }
            out = n.toString(radix);
            if (ty === "X") out = out.toUpperCase();
            if (spec.alt) prefix = "0" + ty.toLowerCase();
        } else if (ty === "e" || ty === "E") {
            out = fmtExp(v, isF32(t), spec.prec);
            if (ty === "E") out = out.toUpperCase();
        } else if (spec.prec >= 0 && typeof v === "number" && !width) {
            out = fmtFixed(v, spec.prec);
        } else {
            out = ty === "?" ? fmtLeaf(v, t) : fmtDisplay(v, t);
        }
        if (out[0] === "-") { out = out.slice(1); prefix = "-" + prefix; }
        else if (spec.plus && v === v) prefix = "+" + prefix;
        if (spec.zero && Number.isFinite(Number(v))) {
            return prefix + "0".repeat(Math.max(0, spec.width - prefix.length - out.length)) + out;
        }
        return padTo(prefix + out, spec, true);
    }
    rt.fmtNumber = fmtNumber;

    function formatOne(val, spec, t) {
        const v = deref(val), ty = spec.ty;
        // Values have no address.
        if (ty === "p") return padTo("0x" + (16).toString(16).padStart(12, "0"), spec, true);
        if (typeof v === "number" || typeof v === "bigint") return fmtNumber(v, spec, pointee(t), ty);
        if (ty === "?" || ty === "#?") {
            const alt = spec.alt || ty === "#?";
            // Containers pass the specification to their elements.
            const leaf = v === null || typeof v !== "object" || v.__rs === 4 || v.__rs === 5 || (v.__rs === 2 && v.__kind === 0) || isDuration(v);
            const out = fmtDebug(v, alt, t, spec);
            return leaf ? padTo(out, spec, false) : out;
        }
        if (ty !== "") {
            const trait = { x: "LowerHex", X: "UpperHex", b: "Binary", o: "Octal", e: "LowerExp", E: "UpperExp" }[ty];
            if (v && (v.__rs === 1 || v.__rs === 2) && trait) {
                const s = userFmt(v, trait, spec);
                if (s !== null) return s;
            }
            if (v && v.__rs === 15 && v.kind === "digest_bytes") {
                return padTo(ty === "X" ? v.hex.toUpperCase() : v.hex.toLowerCase(), spec, false);
            }
            rsPanic("unsupported format type `" + ty + "`");
        }
        const s = fmtDisplay(v, t, spec);
        // A type with its own `Display` decides itself what to do with a width.
        if (v && typeof v === "object" && (v.__rs === 1 || v.__rs === 2)) return s;
        return rt.padStr(s, spec);
    }
    rt.formatOne = formatOne;

    const parsedTemplates = Object.create(null);
    // Literal text and `{ key, spec }` holes of a format string.
    function parseTemplate(s) {
        const parts = [];
        let text = "", i = 0, next = 0;
        while (i < s.length) {
            const c = s[i];
            if ((c === "{" || c === "}") && s[i + 1] === c) { text += c; i += 2; continue; }
            if (c === "}") rsPanic("invalid format string: unmatched `}`");
            if (c !== "{") { text += c; i++; continue; }
            const close = s.indexOf("}", i + 1);
            if (close < 0) rsPanic("invalid format string: unmatched `{`");
            const inside = s.slice(i + 1, close), colon = inside.indexOf(":");
            const key = (colon >= 0 ? inside.slice(0, colon) : inside).trim();
            const spec = parseSpec(colon >= 0 ? inside.slice(colon + 1) : "");
            if (text) parts.push(text);
            text = "";
            // `.*` takes the precision from an argument before the value.
            const prec = spec.precArg === "*" ? next++ : spec.precArg;
            parts.push({
                key: key === "" ? next++ : /^\d+$/.test(key) ? Number(key) : key,
                spec: spec,
                width: spec.widthArg === null ? null : spec.widthArg,
                prec: prec,
                plain: colon < 0
            });
            i = close + 1;
        }
        if (text) parts.push(text);
        return parts;
    }

    // `types` holds the static types of the arguments that need one, by
    // position or name.
    function fmtTemplate(tmpl, posArgs, namedArgs, types) {
        const s = strVal(tmpl);
        const parts = parsedTemplates[s] || (parsedTemplates[s] = parseTemplate(s));
        const arg = function (key) {
            if (typeof key === "number" || /^\d+$/.test(key)) {
                if (key < posArgs.length) return posArgs[key];
            } else if (namedArgs && Object.prototype.hasOwnProperty.call(namedArgs, key)) return namedArgs[key];
            rsPanic("format argument `" + key + "` not provided");
        };
        let out = "";
        for (let i = 0; i < parts.length; i++) {
            const p = parts[i];
            if (typeof p === "string") { out += p; continue; }
            const v = arg(p.key);
            if (typeof v === "string" && p.plain) { out += v; continue; }
            let spec = p.spec;
            if (p.width !== null || p.prec !== null) {
                spec = Object.assign({}, spec);
                if (p.width !== null) spec.width = Number(deref(arg(p.width)));
                if (p.prec !== null) spec.prec = Number(deref(arg(p.prec)));
            }
            out += formatOne(v, spec, types ? types[p.key] : undefined);
        }
        return out;
    }
    rt.fmtTemplate = fmtTemplate;

    // `types` has the static type of an argument by its position or name, for
    // those whose text depends on it.
    R.format = function (tmpl, posArgs, namedArgs, types) {
        return mkString(fmtTemplate(tmpl, posArgs || [], namedArgs || null, types));
    };

    function writeStdout(text) {
        if (typeof __zipp_rs_io === "function") {
            __zipp_rs_io("stdout", text);
        } else {
            console.log(text);
        }
    }
    function writeStderr(text) {
        if (typeof __zipp_rs_io === "function") {
            __zipp_rs_io("stderr", text);
        } else {
            console.error(text);
        }
    }
    rt.writeStdout = writeStdout;
    rt.writeStderr = writeStderr;

    R.print = function (tmpl, posArgs, namedArgs, types) {
        writeStdout(fmtTemplate(tmpl, posArgs || [], namedArgs || null, types));
        return undefined;
    };
    R.println = function (tmpl, posArgs, namedArgs, types) {
        if (tmpl === undefined) { writeStdout("\n"); return undefined; }
        writeStdout(fmtTemplate(tmpl, posArgs || [], namedArgs || null, types) + "\n");
        return undefined;
    };
    R.eprint = function (tmpl, posArgs, namedArgs, types) {
        writeStderr(fmtTemplate(tmpl, posArgs || [], namedArgs || null, types));
        return undefined;
    };
    R.eprintln = function (tmpl, posArgs, namedArgs, types) {
        if (tmpl === undefined) { writeStderr("\n"); return undefined; }
        writeStderr(fmtTemplate(tmpl, posArgs || [], namedArgs || null, types) + "\n");
        return undefined;
    };
    R.outText = function (text) {
        writeStdout(text);
        return undefined;
    };
    R.errText = function (text) {
        writeStderr(text);
        return undefined;
    };
    const EMPTY_SPEC = parseSpec("");
    // What `{}` makes of a value.
    R.show = function (v, type) {
        return formatOne(v, EMPTY_SPEC, type);
    };
    R.fmtFixed = function (v, prec) { return fmtFixed(v, prec); };
    R.writeFmt = function (dst, tmpl, posArgs, namedArgs, newline, types) {
        return R.writeText(dst, fmtTemplate(tmpl, posArgs || [], namedArgs || null, types) + (newline ? "\n" : ""));
    };
    R.writeText = function (dst, text) {
        const target = deref(dst);
        if (target && target.__rs === 4) {
            target.s += text;
            return R.Ok(undefined);
        }
        if (target && target.__rs === 7) {
            const bytes = strToUtf8Bytes(text);
            for (let i = 0; i < bytes.length; i++) target.items.push(bytes[i]);
            return R.Ok(undefined);
        }
        if (target && target.__rs === 15) {
            return rt.callStdMethod(target, "write_all", [{ __rs: 7, items: strToUtf8Bytes(text) }]);
        }
        if (target && (target.__rs === 1 || target.__rs === 2)) {
            const own = lookupUserMethod(target.__rs === 1 ? target.__type : target.__enum, "write_str");
            if (own) return own(target, text);
            const m = lookupUserMethod(target.__rs === 1 ? target.__type : target.__enum, "write_all")
                || lookupUserMethod(target.__rs === 1 ? target.__type : target.__enum, "write");
            if (m) {
                const r = m(target, { __rs: 7, items: strToUtf8Bytes(text) });
                return r && r.__var === "Err" ? r : R.Ok(undefined);
            }
        }
        rsPanic("write! target does not implement Write");
    };
    R.dbg = function (exprText, val, type) {
        writeStderr("[dbg] " + exprText + " = " + fmtDebug(val, true, type) + "\n");
        return val;
    };
    R.logMsg = function (level, tmpl, posArgs, namedArgs) {
        const ts = typeof __zipp_rs_time === "function"
            ? __zipp_rs_time("rfc3339", Number(__zipp_rs_time("unix", 0) / 1000000000n))
            : "";
        const msg = fmtTemplate(tmpl, posArgs || [], namedArgs || null);
        writeStderr((ts ? ts + " " : "") + "[" + level + "] " + msg + "\n");
        return undefined;
    };

    // ---- Assertions ----
    R.assert = function (cond, msg) {
        if (!deref(cond)) {
            rsPanic(msg !== undefined ? strVal(msg) : "assertion failed");
        }
        return undefined;
    };
    function assertFailed(op, left, right, msg, lt, rt2) {
        rsPanic("assertion `left " + op + " right` failed" + (msg !== undefined ? ": " + strVal(msg) : "") +
            "\n  left: " + fmtDebug(left, false, lt) + "\n right: " + fmtDebug(right, false, rt2));
    }
    R.assertEq = function (left, right, msg, lt, rt2) {
        if (!eq(left, right)) assertFailed("==", left, right, msg, lt, rt2);
        return undefined;
    };
    R.assertNe = function (left, right, msg, lt, rt2) {
        if (eq(left, right)) assertFailed("!=", left, right, msg, lt, rt2);
        return undefined;
    };

    // ---- Pattern matching helpers ----
    R.patEnumMatch = function (val, enumName, varName) {
        const v = deref(val);
        if (v && v.__rs === 2) return v.__var === varName && (!enumName || v.__enum === enumName);
        // `Entry` and `Value` are held as other objects, which get the payload here.
        if (v && v.__rs === 15 && v.kind === "entry" && enumName === "Entry") {
            v.__data = [v];
            return v.map.map.has(v.mk) === (varName === "Occupied");
        }
        if (v && v.__rs === 15 && v.kind === "json" && enumName === "Value") return rt.jsonIs(v, varName);
        rsPanic("ZIPP cannot match this value with the pattern `" + enumName + "::" + varName + "`");
    };
    R.patStructMatch = function (val, typeName) {
        const v = deref(val);
        if (!v) return false;
        if (v.__rs === 1) return !typeName || v.__type === typeName;
        if (v.__rs === 2) return v.__var === typeName;
        return false;
    };
    // What holds the fields of a tuple struct or variant by index.
    R.patFields = function (val) {
        const v = deref(val);
        return v && v.__rs === 2 ? v.__data : v;
    };
    R.patSliceSub = function (val, start, end) {
        const v = deref(val);
        if (v && v.__rs === 7) return { __rs: 7, items: v.items.slice(start, end) };
        return { __rs: 7, items: [] };
    };
    R.patRangeMatch = function (val, start, end, inclusive) {
        const v = deref(val);
        if (start !== undefined && cmpVal(v, start) < 0) return false;
        if (end !== undefined) {
            const c = cmpVal(v, end);
            if (inclusive ? c > 0 : c >= 0) return false;
        }
        return true;
    };

    return R;
})();
