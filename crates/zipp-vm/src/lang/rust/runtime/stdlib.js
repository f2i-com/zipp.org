/* ZIPP Rust runtime — standard library & backend ecosystem:
 * std::io, std::fs, std::path, std::env, std::process, std::time, std::thread,
 * std::mem, std::cmp, std::iter, std::panic, std::net (TCP), serde_json, regex,
 * crypto, kv, and built-in HTTP/1.1 Router / Request / Response / Client / Server. Apache-2.0.
 */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const deref = rt.deref;
    const strVal = rt.strVal;
    const eq = rt.eq;
    const cmpVal = rt.cmpVal;
    const cloneVal = rt.cloneVal;
    const mapKeyOf = rt.mapKeyOf;
    const Some = R.Some;
    const None = R.None;
    const Ok = R.Ok;
    const Err = R.Err;
    const ITER_DONE = R.ITER_DONE;

    // ---- io::Error ----
    function mkIoErr(kind, msg) {
        return { __rs: 15, kind: "io_error", errKind: kind || "Other", msg: String(msg) };
    }
    rt.mkIoErr = mkIoErr;

    // ---- Serde case renaming & nested JSON serialization/deserialization ----
    function applyRenameAll(name, rule) {
        if (!rule) return name;
        switch (rule) {
            case "camelCase":
                return name.replace(/_([a-zA-Z0-9])/g, function (_, c) { return c.toUpperCase(); });
            case "PascalCase": {
                const c = name.replace(/_([a-zA-Z0-9])/g, function (_, ch) { return ch.toUpperCase(); });
                return c.length > 0 ? c[0].toUpperCase() + c.slice(1) : c;
            }
            case "snake_case":
                return name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
            case "kebab-case":
                return name.replace(/_/g, "-").replace(/([a-z0-9])([A-Z])/g, "$1-$2").toLowerCase();
            case "UPPERCASE":
                return name.toUpperCase();
            case "lowercase":
                return name.toLowerCase();
            case "SCREAMING_SNAKE_CASE":
                return name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toUpperCase();
            default:
                return name;
        }
    }

    // The first alias of a field that the object `raw` has.
    rt.serdeAlias = function (fm, raw) {
        return fm && fm.alias ? fm.alias.find(function (k) { return Object.prototype.hasOwnProperty.call(raw, k); }) : undefined;
    };
    // The key of a field in the JSON that is read, or with `ser` written.
    function serdeFieldKey(fieldName, fieldMeta, containerMeta, ser) {
        const own = fieldMeta && (ser ? fieldMeta.rename_ser : fieldMeta.rename_de);
        const rule = containerMeta && (ser ? containerMeta.rename_all_ser : containerMeta.rename_all_de);
        return own || (rule ? applyRenameAll(fieldName, rule) : fieldName);
    }

    // ---- JSON values ----
    // Held as JavaScript's own. A number whose text JSON.stringify would not
    // write as serde_json does is a JsonNum: a float such as 5.0 or 1e16, and
    // an integer past 2^53.
    function JsonNum(v, text) {
        this.v = v;
        this.text = text;
    }
    let sawJsonNum = false;
    JsonNum.prototype.toJSON = function () { sawJsonNum = true; return 0; };
    function jsonInt(v) {
        return typeof v === "bigint" ? new JsonNum(v, String(v)) : v;
    }
    // `single` writes the digits of an `f32`.
    function jsonFloat(v, single) {
        if (!Number.isFinite(v)) return null;
        const a = Math.abs(v), low = single ? Math.fround(1e-6) : 1e-5, high = single ? Math.fround(1e13) : 1e16;
        if (!single && !Number.isInteger(v) && (a >= low || a < 1e-6)) return v;
        let text = rt.fmtFloat(v, single, a === 0 || a >= low && a < high ? "d" : "e");
        text = text.indexOf("e") < 0 ? text + (text.indexOf(".") < 0 ? ".0" : "") : text.replace(/e(?=\d)/, "e+");
        return new JsonNum(v, text);
    }
    function isJsonFloat(raw) {
        return typeof raw === "number" ? !Number.isInteger(raw) : raw instanceof JsonNum && typeof raw.v === "number";
    }
    function isJsonObject(raw) {
        return raw !== null && typeof raw === "object" && !Array.isArray(raw) && !(raw instanceof JsonNum);
    }
    rt.isJsonObject = isJsonObject;
    // The number as Rust code holds it, or undefined for another value.
    function jsonNumber(raw) {
        return typeof raw === "number" ? raw : raw instanceof JsonNum ? raw.v : undefined;
    }
    // Text of a JSON value, compact or with an indent of two.
    function jsonText(raw, pretty) {
        sawJsonNum = false;
        const text = JSON.stringify(raw, null, pretty ? 2 : 0);
        return sawJsonNum ? writeJson(raw, pretty ? "\n" : "") : text;
    }
    rt.jsonText = jsonText;
    function writeJson(raw, line) {
        if (raw instanceof JsonNum) return raw.text;
        if (raw === null || typeof raw !== "object") return JSON.stringify(raw);
        const inner = line && line + "  ", list = Array.isArray(raw);
        const parts = list ? raw.map(function (x) { return writeJson(x, inner); })
            : Object.keys(raw).map(function (k) { return JSON.stringify(k) + (line ? ": " : ":") + writeJson(raw[k], inner); });
        const body = parts.length ? inner + parts.join("," + inner) + line : "";
        return list ? "[" + body + "]" : "{" + body + "}";
    }
    // `Value` keeps its keys sorted.
    function sortJson(raw) {
        if (raw === null || typeof raw !== "object" || raw instanceof JsonNum) return raw;
        if (Array.isArray(raw)) {
            for (let i = 0; i < raw.length; i++) raw[i] = sortJson(raw[i]);
            return raw;
        }
        const ks = Object.keys(raw);
        let sorted = true;
        for (let i = 0; i < ks.length; i++) {
            setJsonKey(raw, ks[i], sortJson(raw[ks[i]]));
            if (i > 0 && ks[i - 1] > ks[i]) sorted = false;
        }
        if (sorted) return raw;
        const out = {};
        ks.sort();
        for (let i = 0; i < ks.length; i++) setJsonKey(out, ks[i], raw[ks[i]]);
        return out;
    }
    function setJsonKey(obj, k, v) {
        if (k === "__proto__") Object.defineProperty(obj, k, { value: v, writable: true, enumerable: true, configurable: true });
        else obj[k] = v;
    }
    // `v[k] = x` for a JSON object or array.
    rt.jsonSet = function (raw, k, v) {
        if (Array.isArray(raw)) { raw[Number(k)] = v; return; }
        k = strVal(k);
        const later = Object.prototype.hasOwnProperty.call(raw, k) ? [] : Object.keys(raw).filter(function (o) { return o > k; });
        setJsonKey(raw, k, v);
        for (let i = 0; i < later.length; i++) {
            const old = raw[later[i]];
            delete raw[later[i]];
            setJsonKey(raw, later[i], old);
        }
    };
    function copyJson(raw) {
        if (raw === null || typeof raw !== "object" || raw instanceof JsonNum) return raw;
        if (Array.isArray(raw)) return raw.map(copyJson);
        const out = {}, ks = Object.keys(raw);
        for (let i = 0; i < ks.length; i++) setJsonKey(out, ks[i], copyJson(raw[ks[i]]));
        return out;
    }
    rt.copyJson = copyJson;
    // `==` of a JSON value with another one, or with a plain Rust value.
    rt.jsonEq = function (raw, other) {
        if (typeof other === "number" || typeof other === "bigint") {
            const n = jsonNumber(raw);
            return n !== undefined && n == other;
        }
        if (typeof other === "boolean") return raw === other;
        if (typeof other === "string" || other.__rs === 4) return raw === strVal(other);
        return other.__rs === 15 && other.kind === "json" && jsonText(raw) === jsonText(other.v);
    };

    function mkJson(v) {
        return { __rs: 15, kind: "json", v: v === undefined ? null : v };
    }
    rt.mkJson = mkJson;
    R.mkJson = function (v) { return mkJson(sortJson(v)); };

    // Whether `v` is the variant `name` of `Value`, whose field goes to `__data`.
    rt.jsonIs = function (v, name) {
        const raw = v.v;
        const is = raw === null ? "Null" : Array.isArray(raw) ? "Array" : raw instanceof JsonNum ? "Number"
            : { boolean: "Bool", number: "Number", string: "String", object: "Object" }[typeof raw];
        if (is !== name) return false;
        v.__data = [name === "Bool" ? raw : name === "String" ? R.mkString(raw)
            : name === "Array" || name === "Object" ? callStdMethod(v, name === "Array" ? "as_array" : "as_object", []).__data[0] : v];
        return true;
    };
    // `{:?}` of a `Value`.
    rt.fmtJson = function (raw, pretty) {
        if (raw === null) return "Null";
        if (typeof raw === "boolean") return "Bool(" + raw + ")";
        if (typeof raw === "string") return rt.fmtGroup("String", "(", [rt.fmtDebug(raw)], ")", pretty);
        if (jsonNumber(raw) !== undefined) return "Number(" + jsonText(raw) + ")";
        const sub = function (x) { return rt.fmtJson(x, pretty); };
        if (Array.isArray(raw)) return rt.fmtGroup("Array ", "[", raw.map(sub), "]", pretty);
        return rt.fmtGroup("Object ", "{", Object.keys(raw).map(function (k) { return rt.fmtDebug(k) + ": " + sub(raw[k]); }), "}", pretty);
    };

    // ---- Parsing JSON text ----
    // `at` is where an error is: a number of characters read, or
    // `[container, key, side]` for a value inside the parsed text.
    function JsonErr(msg, at) {
        this.msg = msg;
        this.at = at;
    }
    const EXACT = /\.0+(?!\d)|\d[eE]|\d{16}|-0(?![.\d])|\\u[dD][89a-fA-F]/;
    // The value of a JSON text. JavaScript's parser loses which numbers are
    // floats and the digits of large integers, so a text with such numbers is
    // read again here, as is one with an error, for serde_json's message.
    // `spans`, if given, gets the start and end of each value by its container
    // and key, and the end of the key.
    function parseJson(text, spans) {
        if (!spans) {
            let raw;
            try { raw = JSON.parse(text); } catch (_) { raw = undefined; }
            if (raw !== undefined && !EXACT.test(text)) return raw;
        }
        let i = 0, depth = 0;
        const eof = function (what) { throw new JsonErr("EOF while parsing " + what, text.length); };
        const fail = function (msg) { throw new JsonErr(msg, i + 1); };
        const skip = function () {
            for (;;) {
                const c = text.charCodeAt(i);
                if (c !== 32 && c !== 10 && c !== 13 && c !== 9) return text[i];
                i++;
            }
        };
        const digits = function () {
            if (i >= text.length) eof("a value");
            if (!(text[i] >= "0" && text[i] <= "9")) fail("invalid number");
            while (text[i] >= "0" && text[i] <= "9") i++;
        };
        const number = function () {
            const from = i;
            if (text[i] === "-") i++;
            if (text[i] === "0") {
                i++;
                if (text[i] >= "0" && text[i] <= "9") fail("invalid number");
            } else digits();
            let float = false;
            if (text[i] === ".") { float = true; i++; digits(); }
            if (text[i] === "e" || text[i] === "E") {
                float = true;
                i++;
                if (text[i] === "+" || text[i] === "-") i++;
                digits();
            }
            const s = text.slice(from, i);
            if (!float && s !== "-0") {
                const v = Number(s);
                if (Number.isSafeInteger(v)) return v;
                const b = BigInt(s);
                if (b >= rt.INTS.i64.min && b <= rt.INTS.u64.max) return jsonInt(b);
            }
            const v = Number(s);
            if (!Number.isFinite(v)) throw new JsonErr("number out of range", i);
            return jsonFloat(v, false);
        };
        const string = function () {
            const from = i++;
            let escaped = false;
            for (;;) {
                const c = text.charCodeAt(i);
                if (i >= text.length) eof("a string");
                if (c === 34) break;
                if (c < 32) fail("control character (\\u0000-\\u001F) found while parsing a string");
                if (c === 92) {
                    escaped = true;
                    i++;
                    if (i >= text.length) eof("a string");
                    if (text[i] === "u") {
                        if (!/^[0-9a-fA-F]{4}$/.test(text.slice(i + 1, i + 5))) fail("invalid escape");
                        const hi = parseInt(text.slice(i + 1, i + 5), 16);
                        i += 4;
                        if (hi >= 0xDC00 && hi < 0xE000) throw new JsonErr("lone leading surrogate in hex escape", i + 1);
                        if (hi >= 0xD800 && hi < 0xDC00) {
                            if (!/^\\u[dD][c-fC-F][0-9a-fA-F]{2}$/.test(text.slice(i + 1, i + 7))) fail("unexpected end of hex escape");
                            i += 6;
                        }
                    } else if ('"\\/bfnrt'.indexOf(text[i]) < 0) fail("invalid escape");
                }
                i++;
            }
            i++;
            return escaped ? JSON.parse(text.slice(from, i)) : text.slice(from + 1, i - 1);
        };
        const value = function (box, key, keyEnd) {
            let c = skip();
            if (c === undefined) eof("a value");
            const from = i;
            const word = c === "n" ? "null" : c === "t" ? "true" : c === "f" ? "false" : "";
            let out;
            if (word) {
                for (let k = 0; k < word.length; k++, i++) {
                    if (i >= text.length) eof("a value");
                    if (text[i] !== word[k]) fail("expected ident");
                }
                out = word === "null" ? null : word === "true";
            } else if (c === '"') out = string();
            else if (c === "-" || c >= "0" && c <= "9") out = number();
            else if (c === "[" || c === "{") {
                const list = c === "[", end = list ? "]" : "}", what = list ? "a list" : "an object";
                if (++depth > 127) fail("recursion limit exceeded");
                out = list ? [] : {};
                i++;
                for (let first = true; ; first = false) {
                    c = skip();
                    if (c === undefined) eof(what);
                    if (c === end) break;
                    if (!first) {
                        if (c !== ",") fail("expected `,` or `" + end + "`");
                        i++;
                        c = skip();
                        if (c === end) fail("trailing comma");
                        if (c === undefined) eof("a value");
                    }
                    if (list) { out.push(value(out, out.length)); continue; }
                    if (c !== '"') fail("key must be a string");
                    const k = string(), kEnd = i;
                    c = skip();
                    if (c === undefined) eof("an object");
                    if (c !== ":") fail("expected `:`");
                    i++;
                    setJsonKey(out, k, value(out, k, kEnd));
                }
                i++;
                depth--;
            } else fail("expected value");
            if (spans) {
                if (!spans.has(box)) spans.set(box, new Map());
                spans.get(box).set(key, [from, i, 0, keyEnd]);
            }
            return out;
        };
        const out = value(null, "");
        if (skip() !== undefined) fail("trailing characters");
        return out;
    }
    rt.parseJson = parseJson;

    function mkJsonErr(msg, line, column) {
        return {
            __rs: 15, kind: "std_error", type: "serde_json::Error", line: line, column: column,
            msg: line ? msg + " at line " + line + " column " + column : msg,
            dbg: "Error(" + rt.fmtDebug(msg) + ", line: " + line + ", column: " + column + ")"
        };
    }
    // The text being read and its value, for the places of errors. `trial` is
    // set while a variant of an untagged enum is tried: its errors have none.
    let reading = null;
    // `left` holds the items of `raw` that are not read yet, from the element
    // `from` on.
    const standIns = new WeakMap();
    rt.standFor = function (left, raw, from) { standIns.set(left, { raw: raw, from: from }); };
    // Line and column of `at` in the text, if they are known.
    function placeOf(at) {
        if (!reading || reading.trial || at === undefined) return null;
        const text = reading.text;
        if (Array.isArray(at)) {
            const whole = at[0] && standIns.get(at[0]);
            if (whole) at = [whole.raw, whole.from ? at[1] + whole.from : at[1], at[2], at[3]];
            const path = at[0] === null ? [] : pathTo(reading.root, at[0]);
            if (!path || at[0] === null && at[2] === 2) return null;
            // Read once more to learn where the values are.
            const spans = new Map();
            let box = parseJson(text, spans);
            for (let i = 0; i < path.length; i++) box = box[path[i]];
            const of = spans.get(at[0] === null ? null : box), span = of && of.get(at[1]);
            if (!span) return null;
            if (at[2] === 2) {
                // After the value, and the end of the container if it is next,
                // or the comma in a list.
                const list = Array.isArray(box), next = function (i) {
                    while (i < text.length && " \n\r\t".indexOf(text[i]) >= 0) i++;
                    return i;
                };
                at = next(span[1]);
                if (text[at] === "}" || text[at] === "]") at++;
                else if (list && text[at] === ",") at = next(at + 1);
            } else at = span[at[2]] + (at[3] || 0);
        }
        const before = text.slice(0, at), line = before.lastIndexOf("\n") + 1;
        return [before.split("\n").length, rt.utf8ByteLen(before.slice(line))];
    }
    // Whether a text is read, not a `Value`.
    rt.readsText = function () { return !!reading; };
    // The keys that lead from `raw` to the container `box`.
    function pathTo(raw, box) {
        if (raw === box) return [];
        if (raw === null || typeof raw !== "object" || raw instanceof JsonNum) return null;
        const ks = Object.keys(raw);
        for (let i = 0; i < ks.length; i++) {
            const rest = pathTo(raw[ks[i]], box);
            if (rest) { rest.unshift(ks[i]); return rest; }
        }
        return null;
    }
    // The error as Rust code holds it. `plain` and `at` are for one that goes
    // on to the code that reads the rest.
    rt.jsonErrValue = function (e) {
        const p = placeOf(e.at), v = mkJsonErr(e.msg, p ? p[0] : 0, p ? p[1] : 0);
        v.plain = e.msg;
        v.at = e.at;
        return v;
    };
    // `serde_json::from_str`: the text as a value of the type `desc`.
    rt.fromJsonText = function (text, desc) {
        const outer = reading;
        reading = { text: text, root: undefined, trial: 0 };
        try {
            return rt.attempt(function () {
                reading.root = parseJson(text);
                return fromJsonRaw(reading.root, desc);
            });
        } finally { reading = outer; }
    };
    // `serde_json::from_value`.
    rt.fromJsonValue = function (raw, desc) {
        const outer = reading;
        reading = null;
        try {
            return rt.attempt(function () { return fromJsonRaw(copyJson(raw), desc); });
        } finally { reading = outer; }
    };

    // ---- serde ----
    const WRAPPERS = { Box: "box", Rc: "rc", Arc: "arc", RefCell: "refcell", Cell: "cell", Mutex: "mutex", RwLock: "rwlock" };
    const SMART = /^(Box|Rc|Arc|Cow|RefCell|Cell|Mutex|RwLock|Ref|RefMut|MutexGuard|RwLockReadGuard|RwLockWriteGuard|LazyLock|LazyCell)$/;
    const NO_TYPE = { n: "", a: [] };
    function typeArg(t, i) {
        return t && t.a[i] || NO_TYPE;
    }
    // The registered struct or enum of a type.
    function serdeMeta(table, name) {
        if (!name) return null;
        const at = name.lastIndexOf("::");
        return table[name] || (at >= 0 ? table[name.slice(at + 2)] : null) || null;
    }
    function variantMeta(en, name) {
        return en && en.serde && en.serde.variants && en.serde.variants[name] || null;
    }
    function variantKey(en, name, ser) {
        return serdeFieldKey(name, variantMeta(en, name), en && en.serde, ser);
    }
    // The settings for the fields of a variant, some of which the enum has.
    function variantFields(en, name) {
        const own = variantMeta(en, name), of = en && en.serde;
        if (!own || !of || !(of.deny_unknown_fields || of.rename_all_fields_ser || of.rename_all_fields_de)) return own;
        return own.with_enum || (own.with_enum = {
            fields: own.fields, deny_unknown_fields: of.deny_unknown_fields,
            rename_all_ser: own.rename_all_ser || of.rename_all_fields_ser, rename_all_de: own.rename_all_de || of.rename_all_fields_de
        });
    }
    function isNone(v) {
        v = deref(v);
        return !!v && v.__rs === 2 && v.__enum === "Option" && v.__var === "None";
    }
    // `skip_serializing_if` names a function of the field.
    function skipsField(fm, v) {
        const f = fm.skip_serializing_if;
        if (!f) return false;
        if (f === "Option::is_none") return isNone(v);
        if (typeof fm.skip_fn === "function") return !!deref(fm.skip_fn(v));
        return !!deref(R.callMethod(v, f.slice(f.lastIndexOf("::") + 2), []));
    }
    // Put the fields of a struct or variant into a JSON object. `types` has
    // `[name, descriptor]` pairs.
    function fieldsToJson(out, v, names, types, meta, owner, t) {
        const fMetas = meta && meta.fields;
        const by = {};
        for (let i = 0; types && i < types.length; i++) by[types[i][0]] = types[i][1];
        for (let i = 0; i < names.length; i++) {
            const k = names[i], fm = fMetas ? fMetas[k] : null;
            if (fm && (fm.skip || fm.skip_serializing || skipsField(fm, v[k]))) continue;
            const own = rt.fieldFn(fm, "ser_fn", owner, t);
            const sub = own ? rt.writeWith(own, v[k]) : toJsonRaw(v[k], by[k] ? rt.fieldTy(by[k], owner, t) : null);
            if (fm && fm.flatten) {
                if (isJsonObject(sub)) Object.assign(out, sub);
                continue;
            }
            setJsonKey(out, serdeFieldKey(k, fm, meta, true), sub);
        }
        return out;
    }
    let widenF32 = true;
    // `serde_json::to_string`, which writes the digits of an `f32` and not of
    // the `f64` that a `Value` holds.
    rt.toJsonText = function (v, desc, pretty) {
        widenF32 = false;
        try { return jsonText(toJsonRaw(v, desc), pretty); } finally { widenF32 = true; }
    };
    // The JSON value of `v`, whose static type `t` tells floats from integers.
    function toJsonRaw(v, t) {
        v = deref(v);
        if (v === undefined || v === null) return null;
        t = rt.parseTy(t);
        while (t && t.a.length && SMART.test(t.n)) t = t.a[0];
        const k = typeof v;
        if (k === "number") {
            const float = t && (t.n === "f64" || t.n === "f32");
            return float || !Number.isInteger(v) ? jsonFloat(v, !widenF32 && !!t && t.n === "f32") : v;
        }
        if (k === "bigint") return jsonInt(v);
        if (k === "boolean" || k === "string") return v;
        if (k !== "object") return null;
        const all = function (items) {
            const et = typeArg(t, 0), out = new Array(items.length);
            for (let i = 0; i < out.length; i++) out[i] = toJsonRaw(items[i], et);
            return out;
        };
        switch (v.__rs) {
            case 4: return v.s;
            case 5: return v.ch;
            case 12: return all(rt.dequeToArray(v));
            case 7:
            case 13: return all(v.items);
            case 3: return v.__items.length ? v.__items.map(function (x, i) { return toJsonRaw(x, typeArg(t, i)); }) : null;
            case 1: {
                const st = rt.structs[v.__type], names = rt.userFields(v), own = st && rt.ownSerde(st, "Serialize", "serialize", t);
                if (own) return rt.writeWith(own, v);
                if (st && st.serde && st.serde.into) return toJsonRaw(R.convertInto(cloneVal(v), st.serde.into), st.serde.into);
                if (st && st.serde && st.serde.unit) return null;
                const types = st && st.fields || [];
                if (v.__tuple || st && st.serde && st.serde.transparent) {
                    const arr = names.map(function (f, i) { return toJsonRaw(v[f], types[i] ? rt.fieldTy(types[i][1], st, t) : typeArg(t, i)); });
                    return arr.length === 1 ? arr[0] : arr;
                }
                const out = {};
                if (st && st.serde && st.serde.tag) out[st.serde.tag] = st.serde.rename_ser || rt.plainName(st.name);
                return fieldsToJson(out, v, names, types, st && st.serde, st || {}, t);
            }
            case 2: {
                if (v.__enum === "Option") return v.__var === "Some" ? toJsonRaw(v.__data[0], typeArg(t, 0)) : null;
                const en = rt.enums[v.__enum], how = en && en.serde || {}, own = en && rt.ownSerde(en, "Serialize", "serialize", t);
                if (own) return rt.writeWith(own, v);
                if (how.into) return toJsonRaw(R.convertInto(cloneVal(v), how.into), how.into);
                const key = variantKey(en, v.__var, true), vm = variantMeta(en, v.__var);
                if (vm && (vm.skip || vm.skip_serializing)) throw new JsonErr("the enum variant " + rt.plainName(en.name) + "::" + v.__var + " cannot be serialized");
                let types = en && en.types ? en.types[v.__var] : null, data = null;
                if (v.__kind === 1) {
                    if (v.__enum === "Result") types = [typeArg(t, v.__var === "Ok" ? 0 : 1)];
                    data = v.__data.map(function (x, i) { return toJsonRaw(x, types && types[i] ? rt.fieldTy(types[i], en || {}, t) : null); });
                    if (data.length === 1) data = data[0];
                } else if (v.__kind === 2) {
                    data = fieldsToJson({}, v.__data, Object.keys(v.__data), types, variantFields(en, v.__var), en || {}, t);
                }
                if (how.untagged || vm && vm.untagged) return data;
                const out = {};
                if (how.tag) {
                    out[how.tag] = key;
                    if (v.__kind === 0) return out;
                    if (how.content) out[how.content] = data;
                    else Object.assign(out, data);
                    return out;
                }
                if (v.__kind === 0) return key;
                out[key] = data;
                return out;
            }
            case 10: {
                const out = {}, entries = rt.mapEntries(v), vt = typeArg(t, 1);
                for (let i = 0; i < entries.length; i++) setJsonKey(out, jsonKey(entries[i][0]), toJsonRaw(entries[i][1], vt));
                return out;
            }
            case 11: return all(rt.setItems(v));
            case 14: return toJsonRaw(v.get ? v.get() : v.v, t);
            case 15:
                if (v.kind === "json") return v.v;
                if (v.kind === "path") return v.p;
                if (v.kind === "uuid") return v.s;
                if (v.kind === "datetime") return callStdMethod(v, "to_rfc3339", []).s;
                return null;
            default:
                return v;
        }
    }
    rt.toJsonRaw = toJsonRaw;
    function jsonKey(k) {
        k = deref(k);
        if (k && k.__rs === 2 && k.__kind === 0) return variantKey(rt.enums[k.__enum], k.__var, true);
        return strVal(k);
    }

    function parseTypeDesc(desc) {
        if (!desc) return { base: "", args: [] };
        const lt = desc.indexOf("<");
        if (lt < 0) return { base: desc.trim(), args: [] };
        const base = desc.slice(0, lt).trim();
        const inner = desc.slice(lt + 1, desc.lastIndexOf(">"));
        const args = [];
        let depth = 0, cur = "";
        for (let i = 0; i < inner.length; i++) {
            const c = inner[i];
            if (c === "<") { depth++; cur += c; }
            else if (c === ">") { depth--; cur += c; }
            else if (c === "," && depth === 0) { args.push(cur.trim()); cur = ""; }
            else cur += c;
        }
        if (cur.trim()) args.push(cur.trim());
        return { base: base, args: args };
    }

    function jsonFail(msg, box, key, side, more) {
        throw new JsonErr(msg, [box, key, side === undefined ? 1 : side, more]);
    }
    function jsonWrong(raw, want, box, key) {
        const num = jsonNumber(raw);
        const got = raw === null ? "null" : typeof raw === "boolean" ? "boolean `" + raw + "`"
            : typeof raw === "string" ? "string " + rt.fmtDebug(raw)
            : num !== undefined ? (isJsonFloat(raw) ? "floating point `" : "integer `") + jsonText(raw) + "`"
            : Array.isArray(raw) ? "sequence" : "map";
        jsonFail("invalid type: " + got + ", expected " + want, box, key, got === "sequence" || got === "map" ? 0 : 1);
    }
    // The elements of an array: `types` is the type of all, or with `count` a
    // list of one for each.
    function jsonItems(raw, want, types, count, box, key) {
        if (!Array.isArray(raw)) jsonWrong(raw, want, box, key);
        if (count >= 0 && raw.length < count) jsonFail("invalid length " + raw.length + ", expected " + want, box, key);
        if (count >= 0 && raw.length > count) {
            if (!reading) throw new JsonErr("invalid length " + raw.length + ", expected fewer elements in array");
            jsonFail("trailing characters", raw, count, 0, 1);
        }
        const out = new Array(raw.length);
        for (let i = 0; i < out.length; i++) out[i] = fromJsonRaw(raw[i], count >= 0 ? types[i] : types, raw, i);
        return out;
    }
    function oneOf(names) {
        names = names.map(function (n) { return "`" + n + "`"; });
        return names.length === 1 ? names[0] : names.length === 2 ? names.join(" or ") : "one of " + names.join(", ");
    }
    // Read the named fields of a struct or variant into `obj`. `types` has
    // `[name, descriptor]` pairs, `owner` the generics, `meta` the attributes.
    function jsonFields(obj, raw, types, meta, owner, t, want, box, key) {
        const tyOf = function (f) { return rt.fieldTy(f[1], owner, t); };
        if (Array.isArray(raw)) {
            const got = jsonItems(raw, want + " with " + types.length + " elements", types.map(tyOf), types.length, box, key);
            for (let i = 0; i < types.length; i++) obj[types[i][0]] = got[i];
            return obj;
        }
        if (!isJsonObject(raw)) jsonWrong(raw, want, box, key);
        const fMetas = meta && meta.fields, used = {}, rest = [];
        const has = function (k) { return Object.prototype.hasOwnProperty.call(raw, k); };
        const unknown = function () {
            if (!meta || !meta.deny_unknown_fields || rest.length) return;
            const known = types.map(function (f) { return serdeFieldKey(f[0], fMetas && fMetas[f[0]], meta); });
            const extra = Object.keys(raw).find(function (k) { return !used[k] && known.indexOf(k) < 0; });
            if (extra !== undefined) jsonFail("unknown field `" + extra + "`, " + (known.length ? "expected " + oneOf(known) : "there are no fields"), raw, extra, 3);
        };
        let whole;
        for (let i = 0; i < types.length; i++) {
            const name = types[i][0], ty = tyOf(types[i]), fm = fMetas ? fMetas[name] : null;
            obj[name] = undefined;
            if (fm && fm.flatten) { rest.push([name, ty]); continue; }
            const main = serdeFieldKey(name, fm, meta), k = has(main) ? main : rt.serdeAlias(fm, raw) || main;
            const skip = fm && (fm.skip || fm.skip_deserializing);
            if (!skip && has(k)) {
                used[k] = true;
                const own = rt.fieldFn(fm, "de_fn", owner, t);
                obj[name] = own ? rt.readWith(own, raw[k], raw, k) : fromJsonRaw(raw[k], ty, raw, k);
            } else if (fm && typeof fm.default_fn === "function") obj[name] = fm.default_fn();
            else if (fm && fm.default) obj[name] = rt.defaultOf(rt.tyText(ty));
            else if (meta && meta.default) {
                whole = whole || (meta.default_fn ? meta.default_fn() : rt.defaultOf(owner.name));
                obj[name] = whole[name];
            } else if (skip) obj[name] = rt.defaultOf(rt.tyText(ty));
            else if (ty && ty.n === "Option" && !(fm && fm.de_fn)) obj[name] = None;
            else { unknown(); jsonFail("missing field `" + main + "`", box, key); }
        }
        for (let i = 0; i < rest.length; i++) {
            const inner = serdeMeta(rt.structs, rest[i][1].n), left = {};
            Object.keys(raw).forEach(function (k) { if (inner || !used[k]) setJsonKey(left, k, raw[k]); });
            obj[rest[i][0]] = fromJsonRaw(left, rest[i][1], box, key);
            if (inner) {
                const m = inner.serde && inner.serde.fields || {};
                inner.fields.forEach(function (f) { used[serdeFieldKey(f[0], m[f[0]], inner.serde)] = true; });
            }
        }
        unknown();
        return obj;
    }
    // The key `k` of the object `raw` as a value of the type `kt`.
    function jsonMapKey(k, kt, raw) {
        if (!kt || kt.n === "" || kt.n === "String") return R.mkString(k);
        const whole = rt.INTS[kt.n] && /^-?\d+$/.test(k);
        try {
            return fromJsonRaw(whole ? jsonInt(rt.canon(BigInt(k))) : kt.n === "bool" ? k === "true" : k, kt, raw, k);
        } catch (e) {
            // It is the key that is wrong, not its value.
            if (e instanceof JsonErr && Array.isArray(e.at) && e.at[0] === raw && e.at[1] === k) e.at = [raw, k, 3];
            throw e;
        }
    }
    // `#[serde(from = "..")]` and `#[serde(try_from = "..")]`.
    function fromOther(info, raw, box, key) {
        const how = info.serde, v = fromJsonRaw(raw, how.from || how.try_from, box, key);
        if (how.from) return R.convertInto(v, info.name);
        const got = rt.tryConvertTryFrom(info.name, v);
        if (got === rt.CONVERT_MISS) return R.convertInto(v, info.name);
        if (got.__var === "Err") jsonFail(rt.fmtDisplay(got.__data[0]), box, key, 2);
        return got.__data[0];
    }
    // A JSON value as a value of the type `t`. `box` and `key` say where the
    // value is, for errors.
    function fromJsonRaw(raw, t, box, key) {
        t = rt.parseTy(t || "");
        const n = t ? t.n : "";
        box = box || null;
        key = key === undefined ? "" : key;
        if (rt.INTS[n]) {
            const v = jsonNumber(raw);
            if (v === undefined || isJsonFloat(raw)) jsonWrong(raw, n, box, key);
            if (v < rt.INTS[n].min || v > rt.INTS[n].max) jsonFail("invalid value: integer `" + v + "`, expected " + n, box, key);
            return v;
        }
        switch (n) {
            case "":
            case "Value":
            case "serde_json::Value":
                return mkJson(sortJson(raw));
            case "f64":
            case "f32": {
                const v = jsonNumber(raw);
                if (v === undefined) jsonWrong(raw, n, box, key);
                return n === "f32" ? Math.fround(Number(v)) : Number(v);
            }
            case "bool":
                if (typeof raw !== "boolean") jsonWrong(raw, "a boolean", box, key);
                return raw;
            case "String":
            case "str":
                if (typeof raw !== "string") jsonWrong(raw, "a string", box, key);
                return n === "str" ? raw : R.mkString(raw);
            case "char": {
                if (typeof raw !== "string") jsonWrong(raw, "a character", box, key);
                if (Array.from(raw).length !== 1) jsonFail("invalid value: string " + rt.fmtDebug(raw) + ", expected a character", box, key);
                return rt.mkChar(raw);
            }
            case "(":
                if (t.a.length) return R.mkTuple(jsonItems(raw, "a tuple of size " + t.a.length, t.a, t.a.length, box, key));
                if (raw !== null) jsonWrong(raw, "unit", box, key);
                return undefined;
            case "Option":
                return raw === null ? None : Some(fromJsonRaw(raw, typeArg(t, 0), box, key));
            case "Vec":
                return { __rs: 7, items: jsonItems(raw, "a sequence", typeArg(t, 0), -1, box, key) };
            case "VecDeque": case "LinkedList": case "HashSet": case "BTreeSet": case "BinaryHeap":
                return rt.collectInto(rt.arrayIter(jsonItems(raw, "a sequence", typeArg(t, 0), -1, box, key)), t);
            case "HashMap": case "BTreeMap": case "Map": {
                if (!isJsonObject(raw)) jsonWrong(raw, "a map", box, key);
                const m = rt.mkMap(n !== "HashMap"), kt = typeArg(t, 0), vt = typeArg(t, 1), ks = Object.keys(raw);
                for (let i = 0; i < ks.length; i++) rt.mapSetRaw(m, jsonMapKey(ks[i], kt, raw), fromJsonRaw(raw[ks[i]], vt, raw, ks[i]));
                return m;
            }
            case "Cow":
                return fromJsonRaw(raw, typeArg(t, 0), box, key);
            case "PathBuf":
                if (typeof raw !== "string") jsonWrong(raw, "path string", box, key);
                return { __rs: 15, kind: "path", p: raw };
        }
        if (WRAPPERS[n]) return rt.mkSmart(WRAPPERS[n], fromJsonRaw(raw, typeArg(t, 0), box, key));
        const st = serdeMeta(rt.structs, n);
        if (st) {
            const own = rt.ownSerde(st, "Deserialize", "deserialize", t);
            if (own) return rt.readWith(own, raw, box, key);
            if (st.serde && (st.serde.from || st.serde.try_from)) return fromOther(st, raw, box, key);
            const short = rt.plainName(st.name), types = st.fields;
            const obj = { __rs: 1, __type: st.name, __tuple: st.isTuple };
            if (st.isTuple) {
                const tys = types.map(function (f) { return rt.fieldTy(f[1], st, t); });
                const got = types.length === 1 ? [fromJsonRaw(raw, tys[0], box, key)]
                    : jsonItems(raw, "tuple struct " + short + " with " + types.length + " elements", tys, types.length, box, key);
                obj.__len = types.length;
                for (let i = 0; i < got.length; i++) obj[i] = got[i];
                return obj;
            }
            if (st.serde && st.serde.unit) {
                if (raw !== null) jsonWrong(raw, "unit struct " + short, box, key);
                return obj;
            }
            if (st.serde && st.serde.transparent) {
                obj[types[0][0]] = fromJsonRaw(raw, rt.fieldTy(types[0][1], st, t), box, key);
                return obj;
            }
            return jsonFields(obj, raw, types, st.serde, st, t, "struct " + short, box, key);
        }
        const en = n === "Result" ? { name: "Result", variants: { Ok: 0, Err: 1 }, types: { Ok: ["T"], Err: ["E"] }, generics: ["T", "E"] } : serdeMeta(rt.enums, n);
        if (en) return enumFromJson(raw, en, t, box, key);
        if (typeof raw === "string") return R.mkString(raw);
        if (Array.isArray(raw)) return { __rs: 7, items: raw.map(function (x) { return fromJsonRaw(x, ""); }) };
        if (isJsonObject(raw)) return mkJson(sortJson(raw));
        return raw === null ? undefined : jsonNumber(raw) === undefined ? raw : jsonNumber(raw);
    }
    function enumFromJson(raw, en, t, box, key) {
        const own = rt.ownSerde(en, "Deserialize", "deserialize", t);
        if (own) return rt.readWith(own, raw, box, key);
        const how = en.serde || {}, short = rt.plainName(en.name);
        if (how.from || how.try_from) return fromOther(en, raw, box, key);
        const metaOf = function (n) { return variantMeta(en, n) || {}; };
        // Those that are never read are not there at all.
        const all = Object.keys(en.variants || {}).filter(function (n) { return !metaOf(n).skip && !metaOf(n).skip_deserializing; });
        const names = all.filter(function (n) { return !how.untagged && !metaOf(n).untagged; });
        const typesOf = function (v) { return en.types && en.types[v] || []; };
        const field = how.field_identifier;
        const find = function (k, box, key, side) {
            const v = names.find(function (n) { return variantKey(en, n) === k || (metaOf(n).alias || []).indexOf(k) >= 0; });
            if (v !== undefined) return v;
            const other = names.find(function (n) { return metaOf(n).other; });
            if (other !== undefined) return other;
            const known = names.filter(function (n) { return !metaOf(n).other; }).map(function (n) { return variantKey(en, n); });
            const what = field ? "field" : "variant";
            jsonFail("unknown " + what + " `" + k + "`, " + (known.length ? "expected " + oneOf(known) : "there are no " + what + "s"), box, key, side);
        };
        if (field || how.variant_identifier) {
            if (typeof raw !== "string") jsonWrong(raw, (field ? "field" : "variant") + " identifier", box, key);
            // The last variant can take what no other does.
            const last = names[names.length - 1], rest = field && last && typesOf(last).length ? names.pop() : null;
            if (!rest || names.some(function (n) { return variantKey(en, n) === raw || (metaOf(n).alias || []).indexOf(raw) >= 0; })) {
                const v = find(raw, box, key);
                return R.mkEnumUnit(en.name, v, en.variants[v]);
            }
            return R.mkEnumTuple(en.name, rest, [fromJsonRaw(raw, rt.fieldTy(typesOf(rest)[0], en, t), box, key)]);
        }
        // Variant `v` with its content, which is undefined if there is none.
        const make = function (v, data, box, key) {
            const types = typesOf(v), of = short + "::" + v;
            if (!types.length) {
                if (data !== undefined && data !== null && !metaOf(v).other) jsonWrong(data, "unit", box, key);
                return R.mkEnumUnit(en.name, v, en.variants[v]);
            }
            if (Array.isArray(types[0])) {
                return R.mkEnumStruct(en.name, v, jsonFields({}, data === undefined ? null : data, types, variantFields(en, v), en, t, "struct variant " + of, box, key));
            }
            const tys = types.map(function (f) { return rt.fieldTy(f, en, t); });
            if (data === undefined) throw new JsonErr("invalid type: unit variant, expected " + (tys.length === 1 ? "newtype" : "tuple") + " variant");
            return R.mkEnumTuple(en.name, v, tys.length === 1 ? [fromJsonRaw(data, tys[0], box, key)]
                : jsonItems(data, "tuple variant " + of + " with " + tys.length + " elements", tys, tys.length, box, key));
        };
        // The first of these variants that fits, or undefined.
        const trial = function (names, read) {
            if (reading) reading.trial++;
            try {
                for (let i = 0; i < names.length; i++) {
                    try { return read(names[i]); } catch (e) { if (!(e instanceof JsonErr)) throw e; }
                }
            } finally { if (reading) reading.trial--; }
        };
        const tagged = function () {
            if (how.tag) {
                const has = function (k) { return Object.prototype.hasOwnProperty.call(raw, k); };
                if (!isJsonObject(raw)) jsonWrong(raw, (how.content ? "adjacently" : "internally") + " tagged enum " + short, box, key);
                if (!has(how.tag)) jsonFail("missing field `" + how.tag + "`", box, key);
                if (typeof raw[how.tag] !== "string") jsonWrong(raw[how.tag], "variant identifier", raw, how.tag);
                const v = find(raw[how.tag], raw, how.tag), unit = !typesOf(v).length;
                if (how.content) {
                    if (!has(how.content) && !unit) jsonFail("missing field `" + how.content + "`", box, key);
                    return make(v, has(how.content) ? raw[how.content] : undefined, raw, how.content);
                }
                if (unit) return make(v, undefined);
                const left = {};
                Object.keys(raw).forEach(function (k) { if (k !== how.tag) setJsonKey(left, k, raw[k]); });
                try { return make(v, left, box, key); } catch (e) { throw e instanceof JsonErr ? new JsonErr(e.msg, [box, key, 2]) : e; }
            }
            if (typeof raw === "string") return make(find(raw, box, key), undefined);
            const ks = isJsonObject(raw) ? Object.keys(raw) : [];
            if (ks.length !== 1) jsonFail("expected value", box, key);
            return make(find(ks[0], raw, ks[0], 3), raw[ks[0]], raw, ks[0]);
        };
        if (names.length === all.length && !how.untagged) return tagged();
        const got = (names.length ? trial([0], tagged) : undefined) ||
            trial(all.filter(function (n) { return names.indexOf(n) < 0; }), function (n) { return make(n, raw, box, key); });
        if (got === undefined) jsonFail("data did not match any variant of untagged enum " + short, box, key, 2);
        return got;
    }

    rt.parseTypeDesc = parseTypeDesc;
    rt.fromJsonRaw = fromJsonRaw;
    // For serde.js.
    rt.JsonErr = JsonErr;
    rt.jsonWrong = jsonWrong;
    rt.jsonNumber = jsonNumber;
    rt.isJsonFloat = isJsonFloat;
    rt.jsonMapKey = jsonMapKey;
    rt.setJsonKey = setJsonKey;
    rt.jsonKey = jsonKey;
    rt.serdeMeta = serdeMeta;
    rt.serdeFieldKey = serdeFieldKey;
    rt.oneOf = oneOf;

    // ---- Path helpers ----
    function mkPath(p) {
        return { __rs: 15, kind: "path", p: strVal(p) };
    }
    function pathJoin(a, b) {
        const sb = strVal(b);
        if (sb.startsWith("/") || /^[A-Za-z]:[\\/]/.test(sb)) return sb;
        const sa = strVal(a).replace(/[\\/]+$/, "");
        return sa === "" ? sb : sa + "/" + sb;
    }
    function pathBase(p) {
        const clean = p.replace(/[\\/]+$/, "");
        const idx = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
        return idx < 0 ? clean : clean.slice(idx + 1);
    }

    // ---- Native bridge helpers ----
    function fsCall(op, a, b, c) {
        if (typeof __zipp_rs_fs !== "function") return null;
        return __zipp_rs_fs(op, a === undefined ? "" : a, b === undefined ? "" : b, c === undefined ? "" : c);
    }
    function envCall(op, a, b) {
        if (typeof __zipp_rs_env !== "function") return null;
        return __zipp_rs_env(op, a === undefined ? "" : a, b === undefined ? "" : b);
    }
    function timeCall(op, a) {
        if (typeof __zipp_rs_time !== "function") {
            if (op === "mono" || op === "unix") return BigInt(Date.now()) * 1000000n;
            return null;
        }
        return __zipp_rs_time(op, a === undefined ? 0 : a);
    }
    function netCall(op, a, b, c) {
        if (typeof __zipp_rs_net !== "function") return null;
        return __zipp_rs_net(op, a === undefined ? "" : a, b === undefined ? "" : b, c === undefined ? "" : c);
    }
    function cryptoCall(op, a, b) {
        if (typeof __zipp_rs_crypto !== "function") return null;
        return __zipp_rs_crypto(op, a === undefined ? "" : a, b === undefined ? "" : b);
    }
    function procCall(op, a, b, c) {
        if (typeof __zipp_rs_proc !== "function") return null;
        return __zipp_rs_proc(op, a === undefined ? "" : a, b === undefined ? "" : b, c === undefined ? "" : c);
    }

    rt.fsCall = fsCall;
    rt.envCall = envCall;
    rt.timeCall = timeCall;
    rt.netCall = netCall;
    rt.cryptoCall = cryptoCall;
    rt.procCall = procCall;
    rt.mkPath = mkPath;
    rt.statusReason = statusReason;
    rt.compileRoutePattern = compileRoutePattern;
    rt.matchRoute = matchRoute;
    rt.joinRoutePrefix = joinRoutePrefix;
    rt.mimeForPath = mimeForPath;
    rt.parseQueryString = parseQueryString;
    rt.parseCookies = parseCookies;

    // ---- TCP incoming iterator ----
    function tcpIncomingIter(listener) {
        return rt.mkIter(function () {
            const res = callStdMethod(listener, "accept", []);
            if (res.__var === "Ok") return Ok(res.__data[0].__items[0]);
            return res;
        });
    }
    rt.tcpIncomingIter = tcpIncomingIter;

    function bytesToHex(bytes) {
        let out = "";
        for (let i = 0; i < bytes.length; i++) out += (bytes[i] < 16 ? "0" : "") + bytes[i].toString(16);
        return out;
    }
    function timeoutMs(v) {
        v = deref(v);
        return v.__var === "Some" ? Math.max(1, Math.round(Number(deref(v.__data[0]).ns) / 1e6)) : 0;
    }
    // Read what the socket has into `bytes`. 0 at the end, -1 for an error.
    function moreBytes(stream, bytes, max) {
        const hex = netCall("read_hex", String(stream.id), String(max));
        if (typeof hex !== "string") return -1;
        for (let i = 0; i < hex.length; i += 2) bytes.push(parseInt(hex.slice(i, i + 2), 16));
        return hex.length / 2;
    }
    // The `Read` and `BufRead` methods of a socket or of a `BufReader` on one,
    // which keeps the bytes that were read ahead.
    function readBytes(obj, name, args) {
        const src = obj.src || obj;
        const failed = Err(mkIoErr("Other", "read failed"));
        const held = obj.src ? obj.bytes : [];
        const until = function (end) {
            let from = 0;
            for (;;) {
                const at = held.indexOf(end, from);
                if (at >= 0) return held.splice(0, at + 1);
                from = held.length;
                const n = moreBytes(src, held, 8192);
                if (n < 0) return null;
                if (n === 0) return held.splice(0, held.length);
            }
        };
        switch (name) {
            case "read": {
                const buf = deref(args[0]).items;
                if (!held.length && buf.length && moreBytes(src, held, buf.length) < 0) return failed;
                const got = held.splice(0, buf.length);
                for (let i = 0; i < got.length; i++) buf[i] = got[i];
                return Ok(got.length);
            }
            case "read_exact": {
                const buf = deref(args[0]).items;
                while (held.length < buf.length) {
                    const n = moreBytes(src, held, buf.length - held.length);
                    if (n < 0) return failed;
                    if (n === 0) return Err(mkIoErr("UnexpectedEof", "failed to fill whole buffer"));
                }
                const got = held.splice(0, buf.length);
                for (let i = 0; i < got.length; i++) buf[i] = got[i];
                return Ok(undefined);
            }
            case "read_to_end":
            case "read_to_string": {
                for (;;) {
                    const n = moreBytes(src, held, 65536);
                    if (n < 0) return failed;
                    if (n === 0) break;
                }
                const got = held.splice(0, held.length), dst = deref(args[0]);
                if (name === "read_to_string") dst.s += rt.utf8BytesToStr(got);
                else for (let i = 0; i < got.length; i++) dst.items.push(got[i]);
                return Ok(got.length);
            }
        }
        if (!obj.src) return undefined;
        switch (name) {
            case "read_line":
            case "read_until": {
                const got = until(name === "read_line" ? 10 : Number(deref(args[0])));
                if (!got) return failed;
                const dst = deref(args[args.length - 1]);
                if (name === "read_line") dst.s += rt.utf8BytesToStr(got);
                else for (let i = 0; i < got.length; i++) dst.items.push(got[i]);
                return Ok(got.length);
            }
            case "lines":
                return rt.mkIter(function () {
                    const got = until(10);
                    if (!got) return failed;
                    if (!got.length) return ITER_DONE;
                    return Ok(R.mkString(rt.utf8BytesToStr(got).replace(/\r?\n$/, "")));
                });
            case "get_ref":
            case "get_mut":
            case "into_inner":
                return src;
            case "by_ref":
                return obj;
        }
        return undefined;
    }

    // ---- Built-in HTTP/1.1 Request, Response, Router & Server ----
    function parseQueryString(qs) {
        const m = rt.mkMap(false);
        if (!qs) return m;
        const parts = qs.split("&");
        for (let i = 0; i < parts.length; i++) {
            const p = parts[i];
            if (!p) continue;
            const eqi = p.indexOf("=");
            const k = decodeURIComponent((eqi >= 0 ? p.slice(0, eqi) : p).replace(/\+/g, " "));
            const v = eqi >= 0 ? decodeURIComponent(p.slice(eqi + 1).replace(/\+/g, " ")) : "";
            rt.mapSetRaw(m, R.mkString(k), R.mkString(v));
        }
        return m;
    }

    function mkRequest(method, uri, headersObj, bodyStr, paramsObj) {
        const qidx = uri.indexOf("?");
        const path = qidx >= 0 ? uri.slice(0, qidx) : uri;
        const queryStr = qidx >= 0 ? uri.slice(qidx + 1) : "";
        const headers = rt.mkMap(false);
        if (headersObj) {
            if (Array.isArray(headersObj)) {
                for (let i = 0; i < headersObj.length; i++) {
                    const pair = headersObj[i];
                    if (Array.isArray(pair) && pair.length >= 2) {
                        rt.mapSetRaw(headers, R.mkString(String(pair[0]).toLowerCase()), R.mkString(String(pair[1])));
                    }
                }
            } else {
                const ks = Object.keys(headersObj);
                for (let i = 0; i < ks.length; i++) {
                    rt.mapSetRaw(headers, R.mkString(ks[i].toLowerCase()), R.mkString(headersObj[ks[i]]));
                }
            }
        }
        const params = rt.mkMap(false);
        if (paramsObj) {
            const ks = Object.keys(paramsObj);
            for (let i = 0; i < ks.length; i++) {
                rt.mapSetRaw(params, R.mkString(ks[i]), R.mkString(paramsObj[ks[i]]));
            }
        }
        return {
            __rs: 15,
            kind: "request",
            method: String(method || "GET").toUpperCase(),
            uri: String(uri || "/"),
            path: path,
            queryStr: queryStr,
            queryMap: parseQueryString(queryStr),
            headers: headers,
            params: params,
            pathParamList: [],
            extensions: Object.create(null),
            peerAddr: null,
            body: typeof bodyStr === "string" ? bodyStr : strVal(bodyStr || ""),
            state: undefined
        };
    }
    rt.mkRequest = mkRequest;

    function mkResponse(status, body, contentType) {
        const headers = rt.mkMap(false);
        if (contentType) {
            rt.mapSetRaw(headers, R.mkString("Content-Type"), R.mkString(contentType));
        }
        return {
            __rs: 15,
            kind: "response",
            status: status | 0,
            headers: headers,
            body: typeof body === "string" ? body : strVal(body || "")
        };
    }
    rt.mkResponse = mkResponse;

    function statusReason(code) {
        switch (code) {
            case 200: return "OK";
            case 201: return "Created";
            case 204: return "No Content";
            case 301: return "Moved Permanently";
            case 302: return "Found";
            case 304: return "Not Modified";
            case 400: return "Bad Request";
            case 401: return "Unauthorized";
            case 403: return "Forbidden";
            case 404: return "Not Found";
            case 405: return "Method Not Allowed";
            case 409: return "Conflict";
            case 422: return "Unprocessable Entity";
            case 429: return "Too Many Requests";
            case 500: return "Internal Server Error";
            case 502: return "Bad Gateway";
            case 503: return "Service Unavailable";
            default: return "OK";
        }
    }

    function compileRoutePattern(pattern) {
        const clean = pattern.replace(/\/+$/, "") || "/";
        const segs = clean === "/" ? [] : clean.slice(1).split("/");
        return { raw: clean, segs: segs };
    }

    function matchRoute(route, reqPath) {
        const clean = reqPath.replace(/\/+$/, "") || "/";
        const segs = clean === "/" ? [] : clean.slice(1).split("/");
        const rsegs = route.pat.segs;
        const params = {};
        const paramList = [];
        let i = 0;
        for (; i < rsegs.length; i++) {
            const rs = rsegs[i];
            if (rs.startsWith("*")) {
                const v = segs.slice(i).join("/");
                params[rs.slice(1) || "wildcard"] = v;
                paramList.push(v);
                return { map: params, list: paramList };
            }
            if (i >= segs.length) return null;
            if (rs.startsWith(":")) {
                const v = decodeURIComponent(segs[i]);
                params[rs.slice(1)] = v;
                paramList.push(v);
            } else if (rs.startsWith("{") && rs.endsWith("}")) {
                const v = decodeURIComponent(segs[i]);
                params[rs.slice(1, -1)] = v;
                paramList.push(v);
            } else if (rs !== segs[i]) {
                return null;
            }
        }
        return i === segs.length ? { map: params, list: paramList } : null;
    }

    function coerceHandlerResult(res) {
        res = R.blockOn(res);
        return coerceHandlerValue(res);
    }
    function coerceHandlerValue(res) {
        res = deref(res);
        if (res && res.__rs === 15 && res.kind === "response") return res;
        if (res && res.__rs === 2 && res.__enum === "Result") {
            if (res.__var === "Ok") return coerceHandlerValue(res.__data[0]);
            const errVal = deref(res.__data[0]);
            if (errVal && (errVal.__rs === 1 || errVal.__rs === 2)) {
                const tag = errVal.__rs === 1 ? errVal.__type : errVal.__enum;
                const intoResp = rt.lookupUserMethod(tag, "into_response");
                if (intoResp) return coerceHandlerValue(intoResp(errVal));
            }
            return mkResponse(500, rt.fmtDisplay(errVal), "text/plain; charset=utf-8");
        }
        if (res && res.__rs === 1 && res.__type === "Json" && res.__tuple) {
            return mkResponse(200, rt.toJsonText(res[0], res.__json), "application/json; charset=utf-8");
        }
        if (res && (res.__rs === 1 || res.__rs === 2)) {
            const tag = res.__rs === 1 ? res.__type : res.__enum;
            const intoResp = rt.lookupUserMethod(tag, "into_response");
            if (intoResp) return coerceHandlerValue(intoResp(res));
        }
        if (res && res.__rs === 3 && res.__items.length >= 2 && typeof deref(res.__items[0]) === "number") {
            const code = Number(deref(res.__items[0])) | 0;
            if (res.__items.length === 2) {
                const bodyResp = coerceHandlerValue(res.__items[1]);
                bodyResp.status = code;
                return bodyResp;
            }
            if (res.__items.length === 3) {
                const hdrs = deref(res.__items[1]);
                const bodyResp = coerceHandlerValue(res.__items[2]);
                bodyResp.status = code;
                if (hdrs && hdrs.__rs === 7) {
                    for (let i = 0; i < hdrs.items.length; i++) {
                        const pair = deref(hdrs.items[i]);
                        if (pair && pair.__rs === 3) {
                            rt.mapSetRaw(bodyResp.headers, R.mkString(strVal(pair.__items[0])), R.mkString(strVal(pair.__items[1])));
                        }
                    }
                } else if (hdrs && hdrs.__rs === 15 && hdrs.kind === "header_map") {
                    const es = rt.mapEntries(hdrs.map);
                    for (let i = 0; i < es.length; i++) rt.mapSetRaw(bodyResp.headers, es[i][0], es[i][1]);
                }
                return bodyResp;
            }
        }
        if (typeof res === "number") {
            return mkResponse(res | 0, "", "text/plain; charset=utf-8");
        }
        if (typeof res === "string" || (res && res.__rs === 4)) {
            return mkResponse(200, strVal(res), "text/plain; charset=utf-8");
        }
        if (res && res.__rs === 15 && res.kind === "json") {
            return mkResponse(200, jsonText(res.v), "application/json; charset=utf-8");
        }
        if (res === undefined || res === null) {
            return mkResponse(204, "", "text/plain; charset=utf-8");
        }
        return mkResponse(200, rt.toJsonText(res), "application/json; charset=utf-8");
    }
    rt.intoResponse = coerceHandlerValue;
    rt.coerceHandlerValue = coerceHandlerValue;

    function mimeForPath(p) {
        const lower = p.toLowerCase();
        if (lower.endsWith(".html") || lower.endsWith(".htm")) return "text/html; charset=utf-8";
        if (lower.endsWith(".css")) return "text/css; charset=utf-8";
        if (lower.endsWith(".js") || lower.endsWith(".mjs")) return "application/javascript; charset=utf-8";
        if (lower.endsWith(".json")) return "application/json; charset=utf-8";
        if (lower.endsWith(".svg")) return "image/svg+xml";
        if (lower.endsWith(".png")) return "image/png";
        if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
        if (lower.endsWith(".ico")) return "image/x-icon";
        if (lower.endsWith(".wasm")) return "application/wasm";
        return "text/plain; charset=utf-8";
    }

    function parseCookies(cookieHdr) {
        const m = rt.mkMap(false);
        if (!cookieHdr) return m;
        const parts = cookieHdr.split(";");
        for (let i = 0; i < parts.length; i++) {
            const p = parts[i].trim();
            const eqi = p.indexOf("=");
            if (eqi > 0) {
                rt.mapSetRaw(m, R.mkString(p.slice(0, eqi).trim()), R.mkString(p.slice(eqi + 1).trim()));
            }
        }
        return m;
    }

    function joinRoutePrefix(prefix, pat) {
        const p = prefix.replace(/\/+$/, "");
        const s = pat.startsWith("/") ? pat : "/" + pat;
        if (!p || p === "/") return s;
        if (s === "/") return p;
        return p + s;
    }

    function routerDispatch(router, req) {
        return R.blockOn(routerDispatchAsync(router, req));
    }
    async function routerDispatchAsync(router, req) {
        req.state = router.state;
        const routes = router.routes;
        let pathMatched = false;
        let matchedRoute = null;
        let matchedParams = null;
        for (let i = 0; i < routes.length; i++) {
            const route = routes[i];
            const m = matchRoute(route, req.path);
            if (m !== null) {
                pathMatched = true;
                if (route.method === "ANY" || route.method === req.method) {
                    matchedRoute = route;
                    matchedParams = m;
                    break;
                }
            }
        }
        if (matchedParams) {
            const ks = Object.keys(matchedParams.map);
            for (let i = 0; i < ks.length; i++) {
                rt.mapSetRaw(req.params, R.mkString(ks[i]), R.mkString(matchedParams.map[ks[i]]));
            }
            req.pathParamList = matchedParams.list;
        }
        let exec = async function (r) {
            if (matchedRoute) {
                const st = matchedRoute.hasOwnState ? matchedRoute.state : router.state;
                const useState = matchedRoute.hasOwnState || router.hasState;
                r.state = st;
                const handler = matchedRoute.handler;
                if (handler && handler.__rs_params && rt.invokeAxumHandler) {
                    const out = await rt.invokeAxumHandler(handler, r, st, null);
                    return coerceHandlerValue(out);
                }
                const out = await (useState ? handler(r, st) : handler(r));
                return coerceHandlerValue(out);
            }
            // Check static file mounts (`serve_dir`)
            if (router.staticDirs && (r.method === "GET" || r.method === "HEAD")) {
                for (let i = 0; i < router.staticDirs.length; i++) {
                    const sd = router.staticDirs[i];
                    if (r.path === sd.prefix || r.path.startsWith(sd.prefix === "/" ? "/" : sd.prefix + "/")) {
                        let rel = sd.prefix === "/" ? r.path.slice(1) : r.path.slice(sd.prefix.length).replace(/^\/+/, "");
                        if (rel === "" || rel.endsWith("/")) rel += "index.html";
                        if (rel.indexOf("..") >= 0 || rel.indexOf("\\") >= 0) {
                            return mkResponse(403, "Forbidden", "text/plain; charset=utf-8");
                        }
                        const full = pathJoin(sd.dir, rel);
                        const txt = fsCall("read", full);
                        if (typeof txt === "string") {
                            return mkResponse(200, txt, mimeForPath(full));
                        }
                    }
                }
            }
            if (router.fallback) {
                const out = await (router.hasState ? router.fallback(r, router.state) : router.fallback(r));
                return coerceHandlerValue(out);
            }
            if (pathMatched) return mkResponse(405, "Method Not Allowed", "text/plain; charset=utf-8");
            return mkResponse(404, "Not Found", "text/plain; charset=utf-8");
        };
        // Wrap route-specific layers (innermost first; `route.layers` stores outermost at index 0)
        const wrapLayer = function (layer, innerExec) {
            const mw = deref(layer);
            if (!mw) return innerExec;
            if (typeof mw === "function") {
                return async function (r) {
                    const out = await mw(r, function (r2) { return R.blockOn(innerExec(r2)); });
                    return coerceHandlerValue(out);
                };
            }
            if (mw.__rs === 15 && mw.kind === "axum_mw") {
                return async function (r) {
                    const nextObj = { __rs: 15, kind: "axum_next", runFn: innerExec };
                    const st = mw.hasState ? mw.state : router.state;
                    if (mw.fn && mw.fn.__rs_params && rt.invokeAxumHandler) {
                        const out = await rt.invokeAxumHandler(mw.fn, r, st, nextObj);
                        return coerceHandlerValue(out);
                    }
                    const out = await mw.fn(R.mkTupleStruct("State", [st]), r, nextObj);
                    return coerceHandlerValue(out);
                };
            }
            if (mw.__rs === 15 && mw.kind === "cors_layer") {
                return async function (r) {
                    const originHdr = rt.mapGetRaw(r.headers, R.mkString("origin"));
                    const originStr = originHdr ? strVal(originHdr) : null;
                    let allowed = false;
                    if (originStr) {
                        if (mw.allowAny) allowed = true;
                        else if (mw.predicate) {
                            allowed = !!deref(mw.predicate({ __rs: 15, kind: "header_value", v: originStr }, r));
                        } else if (mw.origins && mw.origins.indexOf(originStr) >= 0) {
                            allowed = true;
                        }
                    }
                    if (r.method === "OPTIONS" && originStr) {
                        const pre = mkResponse(204, "", null);
                        if (allowed) {
                            rt.mapSetRaw(pre.headers, R.mkString("access-control-allow-origin"), R.mkString(originStr));
                            if (mw.methods && mw.methods.length) {
                                rt.mapSetRaw(pre.headers, R.mkString("access-control-allow-methods"), R.mkString(mw.methods.join(", ")));
                            }
                            if (mw.headers && mw.headers.length) {
                                rt.mapSetRaw(pre.headers, R.mkString("access-control-allow-headers"), R.mkString(mw.headers.join(", ")));
                            }
                            rt.mapSetRaw(pre.headers, R.mkString("vary"), R.mkString("origin"));
                        }
                        return pre;
                    }
                    const resp = await innerExec(r);
                    if (allowed && originStr) {
                        rt.mapSetRaw(resp.headers, R.mkString("access-control-allow-origin"), R.mkString(originStr));
                        rt.mapSetRaw(resp.headers, R.mkString("vary"), R.mkString("origin"));
                    }
                    return resp;
                };
            }
            // TraceLayer, CompressionLayer, or unknown pass-through layer
            return innerExec;
        };
        if (matchedRoute && matchedRoute.layers && matchedRoute.layers.length > 0) {
            for (let i = matchedRoute.layers.length - 1; i >= 0; i--) {
                exec = wrapLayer(matchedRoute.layers[i], exec);
            }
        }
        // Wrap router-wide layers/middlewares (outermost first)
        for (let i = router.middlewares.length - 1; i >= 0; i--) {
            exec = wrapLayer(router.middlewares[i], exec);
        }
        return await exec(req);
    }
    rt.routerDispatch = routerDispatch;
    rt.routerDispatchAsync = routerDispatchAsync;

    function responseToJson(resp) {
        const hdrs = [];
        const entries = rt.mapEntries(resp.headers);
        for (let i = 0; i < entries.length; i++) {
            hdrs.push([strVal(entries[i][0]), strVal(entries[i][1])]);
        }
        return JSON.stringify({
            status: resp.status,
            headers: hdrs,
            body: resp.body
        });
    }
    rt.responseToJson = responseToJson;

    function serveRouterOverTcp(router, addrStr) {
        const lid = netCall("bind", addrStr);
        if (typeof lid !== "number" || lid < 0) {
            return Err(mkIoErr("AddrInUse", "failed to bind " + addrStr));
        }
        for (;;) {
            const acc = netCall("accept", String(lid));
            if (!acc || typeof acc !== "string") continue;
            const sep = acc.indexOf("|");
            const sid = Number(sep >= 0 ? acc.slice(0, sep) : acc);
            if (!(sid >= 0)) continue;
            try {
                const rawReq = netCall("read_http", String(sid));
                if (typeof rawReq === "string" && rawReq.length > 0) {
                    const parsed = JSON.parse(rawReq);
                    const req = mkRequest(parsed.method, parsed.uri, parsed.headers, parsed.body, null);
                    const resp = routerDispatch(router, req);
                    const bodyBytes = rt.strToUtf8Bytes(resp.body);
                    let wire = "HTTP/1.1 " + resp.status + " " + statusReason(resp.status) + "\r\n";
                    let hasCt = false, hasCl = false;
                    const entries = rt.mapEntries(resp.headers);
                    for (let i = 0; i < entries.length; i++) {
                        const hk = strVal(entries[i][0]);
                        const hv = strVal(entries[i][1]);
                        if (hk.toLowerCase() === "content-type") hasCt = true;
                        if (hk.toLowerCase() === "content-length") hasCl = true;
                        wire += hk + ": " + hv + "\r\n";
                    }
                    if (!hasCt) wire += "Content-Type: text/plain; charset=utf-8\r\n";
                    if (!hasCl) wire += "Content-Length: " + bodyBytes.length + "\r\n";
                    wire += "Connection: close\r\n\r\n" + resp.body;
                    netCall("write_str", String(sid), wire);
                }
            } catch (e) {
                const msg = e && e.isRsPanic ? e.message : String(e);
                const errWire = "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: " +
                    rt.utf8ByteLen(msg) + "\r\nConnection: close\r\n\r\n" + msg;
                netCall("write_str", String(sid), errWire);
            } finally {
                netCall("close_stream", String(sid));
            }
        }
    }

    function httpClientRequest(method, urlStr, headersMap, bodyStr) {
        const m = /^http:\/\/([^\/:]+)(?::(\d+))?(\/.*)?$/i.exec(urlStr);
        if (!m) return Err(mkIoErr("InvalidInput", "http::Client supports http://host[:port][/path] URLs: " + urlStr));
        const host = m[1];
        const port = m[2] ? Number(m[2]) : 80;
        const path = m[3] || "/";
        const sid = netCall("connect", host + ":" + port);
        if (typeof sid !== "number" || sid < 0) {
            return Err(mkIoErr("ConnectionRefused", "failed to connect to " + host + ":" + port));
        }
        try {
            const body = bodyStr || "";
            let wire = method.toUpperCase() + " " + path + " HTTP/1.1\r\nHost: " + host + (port === 80 ? "" : ":" + port) + "\r\nConnection: close\r\n";
            if (headersMap) {
                const entries = rt.mapEntries(headersMap);
                for (let i = 0; i < entries.length; i++) {
                    wire += strVal(entries[i][0]) + ": " + strVal(entries[i][1]) + "\r\n";
                }
            }
            if (body.length > 0) {
                wire += "Content-Length: " + rt.utf8ByteLen(body) + "\r\n";
            }
            wire += "\r\n" + body;
            netCall("write_str", String(sid), wire);
            const raw = netCall("read_all_str", String(sid));
            if (typeof raw !== "string") return Err(mkIoErr("UnexpectedEof", "empty HTTP response"));
            const split = raw.indexOf("\r\n\r\n");
            const head = split >= 0 ? raw.slice(0, split) : raw;
            const respBody = split >= 0 ? raw.slice(split + 4) : "";
            const lines = head.split("\r\n");
            const statusLine = lines[0] || "HTTP/1.1 200 OK";
            const status = parseInt((statusLine.split(" ")[1]) || "200", 10) || 200;
            const resp = mkResponse(status, respBody, null);
            for (let i = 1; i < lines.length; i++) {
                const c = lines[i].indexOf(":");
                if (c > 0) {
                    rt.mapSetRaw(resp.headers, R.mkString(lines[i].slice(0, c).trim().toLowerCase()), R.mkString(lines[i].slice(c + 1).trim()));
                }
            }
            return Ok(resp);
        } finally {
            netCall("close_stream", String(sid));
        }
    }

    // ---- Stdlib object method dispatch (`__rs === 15`) ----
    function callStdMethod(obj, name, args, typeArgs) {
        switch (obj.kind) {
            case "deserializer": case "seq_access": case "map_access": case "serializer": case "ser_items":
                return rt.serdeMethod(obj, name, args, typeArgs || []);
            case "entry": {
                const m = obj.map, k = obj.key, mk = obj.mk;
                if (name === "or_insert") return R.or_insert(obj, args[0]);
                if (name === "or_insert_with") {
                    if (!m.map.has(mk)) m.map.set(mk, [k, args[0]()]);
                    return rt.mapRef(m, mk);
                }
                if (name === "or_insert_with_key") {
                    if (!m.map.has(mk)) m.map.set(mk, [k, args[0](k)]);
                    return rt.mapRef(m, mk);
                }
                if (name === "or_default") {
                    if (!m.map.has(mk)) {
                        const type = typeArgs && typeArgs[0] || m.valType;
                        const defVal = type ? rt.defaultOf(type) : 0;
                        m.map.set(mk, [k, defVal === undefined ? 0 : defVal]);
                    }
                    return rt.mapRef(m, mk);
                }
                if (name === "and_modify") {
                    if (m.map.has(mk)) args[0](rt.mapRef(m, mk));
                    return obj;
                }
                const pair = m.map.get(mk);
                switch (name) {
                    case "key": case "into_key": return k;
                    case "get": return pair[1];
                    case "get_mut": case "into_mut": return rt.mapRef(m, mk);
                    case "insert": {
                        if (pair) {
                            const old = pair[1];
                            pair[1] = args[0];
                            return old;
                        }
                        m.map.set(mk, [k, args[0]]);
                        return rt.mapRef(m, mk);
                    }
                    case "remove": m.map.delete(mk); return pair[1];
                    case "remove_entry": m.map.delete(mk); return R.mkTuple([pair[0], pair[1]]);
                }
                break;
            }
            case "path": {
                const p = obj.p;
                switch (name) {
                    case "join": return mkPath(pathJoin(p, args[0]));
                    case "push": obj.p = pathJoin(p, args[0]); return undefined;
                    case "parent": {
                        const clean = p.replace(/[\\/]+$/, "");
                        const idx = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
                        return idx < 0 ? None : Some(mkPath(idx === 0 ? "/" : clean.slice(0, idx)));
                    }
                    case "file_name": {
                        const b = pathBase(p);
                        return b === "" ? None : Some(R.mkString(b));
                    }
                    case "file_stem": {
                        const b = pathBase(p);
                        if (!b) return None;
                        const d = b.lastIndexOf(".");
                        return Some(R.mkString(d > 0 ? b.slice(0, d) : b));
                    }
                    case "extension": {
                        const b = pathBase(p);
                        const d = b.lastIndexOf(".");
                        return (d > 0 && d + 1 < b.length) ? Some(R.mkString(b.slice(d + 1))) : None;
                    }
                    case "with_extension": {
                        const ext = strVal(args[0]);
                        const b = pathBase(p);
                        const d = b.lastIndexOf(".");
                        const basePrefix = p.slice(0, p.length - b.length);
                        const stem = d > 0 ? b.slice(0, d) : b;
                        return mkPath(basePrefix + stem + (ext ? "." + ext : ""));
                    }
                    case "set_file_name": {
                        const fnm = strVal(args[0]);
                        const b = pathBase(p);
                        const basePrefix = p.slice(0, p.length - b.length);
                        obj.p = basePrefix + fnm;
                        return undefined;
                    }
                    case "as_os_str": return R.mkString(p);
                    case "as_path": return obj;
                    case "exists": return fsCall("exists", p) === true;
                    case "is_file": return fsCall("is_file", p) === true;
                    case "is_dir": return fsCall("is_dir", p) === true;
                    case "to_str": return Some(p);
                    case "to_string_lossy": case "to_string": return R.mkString(p);
                    case "display": return R.mkString(p);
                    case "to_path_buf": case "clone": return mkPath(p);
                    case "starts_with": return p.startsWith(strVal(args[0]));
                    case "ends_with": return p.endsWith(strVal(args[0]));
                    case "is_absolute": return p.startsWith("/") || /^[A-Za-z]:[\\/]/.test(p);
                }
                break;
            }
            case "metadata": {
                if (name === "len") return obj.len;
                if (name === "is_file") return obj.is_file;
                if (name === "is_dir") return obj.is_dir;
                break;
            }
            case "dir_entry": {
                if (name === "path") return mkPath(obj.path);
                if (name === "file_name") return R.mkString(obj.name);
                break;
            }
            case "file": {
                if (name === "read_to_string") {
                    const txt = fsCall("read", obj.path);
                    if (typeof txt !== "string") return Err(mkIoErr("NotFound", "cannot read " + obj.path));
                    const dst = deref(args[0]);
                    if (dst && dst.__rs === 4) dst.s += txt;
                    return Ok(rt.utf8ByteLen(txt));
                }
                if (name === "write_all" || name === "write") {
                    const data = deref(args[0]);
                    if (data && data.__rs === 7) {
                        let hx = "";
                        for (let i = 0; i < data.items.length; i++) hx += (Number(data.items[i]) & 0xFF).toString(16).padStart(2, "0");
                        const opHex = obj.append ? "append_bytes_hex" : "write_bytes_hex";
                        const okHex = fsCall(opHex, obj.path, hx);
                        if (okHex === true) {
                            obj.append = true;
                            return name === "write" ? Ok(data.items.length) : Ok(undefined);
                        }
                        if (okHex === false) return Err(mkIoErr("PermissionDenied", "failed to write " + obj.path));
                    }
                    const s = (data && data.__rs === 7) ? rt.utf8BytesToStr(data.items) : strVal(data);
                    const op = obj.append ? "append" : "write";
                    const ok = fsCall(op, obj.path, s);
                    if (!ok) return Err(mkIoErr("PermissionDenied", "failed to write " + obj.path));
                    obj.append = true; // subsequent writes append
                    return name === "write" ? Ok(rt.utf8ByteLen(s)) : Ok(undefined);
                }
                if (name === "flush") return Ok(undefined);
                break;
            }
            case "open_options": {
                if (name === "read" || name === "write" || name === "append" || name === "create" || name === "create_new" || name === "truncate") {
                    obj[name] = !!deref(args[0]);
                    return obj;
                }
                if (name === "mode" || name === "custom_flags") {
                    obj[name] = deref(args[0]);
                    return obj;
                }
                if (name === "open") {
                    const p = strVal(args[0]);
                    if (obj.create && !fsCall("exists", p)) fsCall("write", p, "");
                    if (obj.truncate) fsCall("write", p, "");
                    return Ok({ __rs: 15, kind: "file", path: p, append: !!obj.append });
                }
                break;
            }
            case "stdout":
                if (name === "write_all" || name === "write") {
                    const d = deref(args[0]);
                    const s = (d && d.__rs === 7) ? rt.utf8BytesToStr(d.items) : strVal(d);
                    rt.writeStdout(s);
                    return name === "write" ? Ok(rt.utf8ByteLen(s)) : Ok(undefined);
                }
                if (name === "flush") return Ok(undefined);
                if (name === "lock" || name === "by_ref") return obj;
                break;
            case "stderr":
                if (name === "write_all" || name === "write") {
                    const d = deref(args[0]);
                    const s = (d && d.__rs === 7) ? rt.utf8BytesToStr(d.items) : strVal(d);
                    rt.writeStderr(s);
                    return name === "write" ? Ok(rt.utf8ByteLen(s)) : Ok(undefined);
                }
                if (name === "flush") return Ok(undefined);
                if (name === "lock" || name === "by_ref") return obj;
                break;
            case "stdin": {
                // Ends with the line break, so only the end of the input is "".
                const next = function () {
                    const line = typeof __zipp_rs_io === "function" ? __zipp_rs_io("stdin_line", "") : "";
                    return typeof line === "string" ? line : "";
                };
                if (name === "lock" || name === "by_ref") return obj;
                if (name === "lines") {
                    return rt.mkIter(function () {
                        const line = next();
                        return line === "" ? ITER_DONE : Ok(R.mkString(line.replace(/\r?\n$/, "")));
                    });
                }
                if (name === "read_to_string") {
                    const dst = deref(args[0]);
                    let text = "";
                    for (let line = next(); line !== ""; line = next()) text += line;
                    dst.s += text;
                    return Ok(rt.utf8ByteLen(text));
                }
                if (name === "read_line") {
                    const line = next(), dst = deref(args[0]);
                    if (dst && dst.__rs === 4) dst.s += line;
                    return Ok(rt.utf8ByteLen(line));
                }
                break;
            }
            case "instant": {
                if (name === "elapsed") {
                    const now = timeCall("mono");
                    return { __rs: 15, kind: "duration", ns: now - obj.ns };
                }
                if (name === "duration_since") {
                    const earlier = deref(args[0]);
                    return { __rs: 15, kind: "duration", ns: obj.ns - earlier.ns };
                }
                break;
            }
            case "system_time": {
                if (name === "duration_since") {
                    const earlier = deref(args[0]);
                    const diff = obj.ns - earlier.ns;
                    if (diff < 0n) return Err(mkIoErr("Other", "second time provided was later than self"));
                    return Ok({ __rs: 15, kind: "duration", ns: diff });
                }
                break;
            }
            case "duration": {
                const ns = obj.ns;
                if (name === "as_secs") return Number(ns / 1000000000n);
                if (name === "as_millis") return Number(ns / 1000000n);
                if (name === "as_micros") return Number(ns / 1000n);
                if (name === "as_nanos") return ns > 9007199254740991n ? ns : Number(ns);
                if (name === "as_secs_f64" || name === "as_secs_f32") return Number(ns) / 1e9;
                if (name === "subsec_nanos") return Number(ns % 1000000000n);
                if (name === "subsec_millis") return Number((ns % 1000000000n) / 1000000n);
                if (name === "is_zero") return ns === 0n;
                if (name === "clone") return { __rs: 15, kind: "duration", ns: ns };
                const mk = function (n) { return { __rs: 15, kind: "duration", ns: n }; };
                if (name === "subsec_micros") return Number((ns % 1000000000n) / 1000n);
                if (name === "mul_f64" || name === "mul_f32") return mk(BigInt(Math.round(Number(ns) * Number(deref(args[0])))));
                if (name === "div_f64" || name === "div_f32") return mk(BigInt(Math.round(Number(ns) / Number(deref(args[0])))));
                if (name === "checked_add") return Some(mk(ns + deref(args[0]).ns));
                if (name === "saturating_sub" || name === "checked_sub") {
                    const d = ns - deref(args[0]).ns;
                    return name === "checked_sub" ? (d < 0n ? None : Some(mk(d))) : mk(d < 0n ? 0n : d);
                }
                if (name === "cmp") return rt.mkOrdering(cmpVal(obj, args[0]));
                if (name === "partial_cmp") return Some(rt.mkOrdering(cmpVal(obj, args[0])));
                break;
            }
            case "std_error":
                if (name === "to_string") return R.mkString(obj.msg);
                if (name === "clone") return obj;
                if (name === "kind") return R.mkEnumUnit("ErrorKind", /kind: (\w+)/.exec(obj.dbg)[1]);
                if (name === "valid_up_to") return obj.validUpTo;
                if (name === "source") return None;
                if (name === "line" || name === "column") return obj[name];
                if (name === "is_eof") return obj.msg.startsWith("EOF");
                if (name === "eq") return deref(args[0]).dbg === obj.dbg;
                break;
            // `debug_struct` and its relatives, which honour `{:#?}`.
            case "debug_builder": {
                const out = obj.out, pretty = !!(out.fmt && out.fmt.alt);
                const show = function (v, i) { return rt.fmtDebug(v, pretty, typeArgs && typeArgs[i], out.fmt); };
                switch (name) {
                    case "field":
                        obj.parts.push(args.length > 1 ? strVal(args[0]) + ": " + show(args[1], 1) : show(args[0], 0));
                        return obj;
                    case "entry":
                        obj.parts.push(args.length > 1 ? show(args[0], 0) + ": " + show(args[1], 1) : show(args[0], 0));
                        return obj;
                    case "key": obj.key = show(args[0], 0); return obj;
                    case "value": obj.parts.push(obj.key + ": " + show(args[0], 0)); return obj;
                    case "entries":
                        for (let it = R.intoIter(args[0]), x = it.next(); x !== ITER_DONE; x = it.next()) {
                            const e = obj.form === "debug_map" ? deref(x) : null;
                            obj.parts.push(e ? show(e.__items[0], 1) + ": " + show(e.__items[1], 2) : show(x, 1));
                        }
                        return obj;
                    case "finish": case "finish_non_exhaustive": {
                        const more = name !== "finish";
                        let text;
                        if (obj.form === "debug_struct") {
                            if (more) {
                                text = !obj.parts.length ? obj.name + " { .. }"
                                    : pretty ? rt.fmtGroup(obj.name, " { ", obj.parts, " }", true).slice(0, -1) + "    ..\n}"
                                    : obj.name + " { " + obj.parts.join(", ") + ", .. }";
                            } else text = obj.parts.length ? rt.fmtGroup(obj.name, " { ", obj.parts, " }", pretty) : obj.name;
                        } else if (obj.form === "debug_tuple") {
                            text = obj.parts.length ? rt.fmtGroup(obj.name, "(", obj.parts, ")", pretty) : obj.name;
                        } else {
                            const open = obj.form === "debug_list" ? "[" : "{";
                            text = rt.fmtGroup("", open, obj.parts, open === "[" ? "]" : "}", pretty);
                        }
                        out.s += text;
                        return Ok(undefined);
                    }
                }
                break;
            }
            case "tcp_listener": {
                if (name === "local_addr") {
                    if (obj.virtual) {
                        const s = obj.addr || "127.0.0.1:0";
                        return typeof rt.mkSocketAddr === "function"
                            ? Ok(rt.mkSocketAddr(s.split(":")[0] || "127.0.0.1", Number(s.split(":")[1] || 0)))
                            : Ok(R.mkString(s));
                    }
                    const addr = netCall("local_addr", String(obj.id));
                    return typeof addr === "string" ? Ok(R.mkString(addr)) : Err(mkIoErr("Other", "closed listener"));
                }
                if (name === "accept") {
                    const acc = netCall("accept", String(obj.id));
                    if (typeof acc !== "string") return Err(mkIoErr("Other", "accept failed"));
                    const sep = acc.indexOf("|");
                    const sid = Number(sep >= 0 ? acc.slice(0, sep) : acc);
                    const peer = sep >= 0 ? acc.slice(sep + 1) : "";
                    return Ok(R.mkTuple([{ __rs: 15, kind: "tcp_stream", id: sid }, R.mkString(peer)]));
                }
                if (name === "incoming") return tcpIncomingIter(obj);
                if (name === "close") { netCall("close_listener", String(obj.id)); return undefined; }
                break;
            }
            case "tcp_stream": {
                if (name === "peer_addr") {
                    const a = netCall("peer_addr", String(obj.id));
                    return typeof a === "string" ? Ok(R.mkString(a)) : Err(mkIoErr("Other", "peer_addr failed"));
                }
                if (name === "write" || name === "write_all") {
                    const d = deref(args[0]);
                    const isText = !(d && d.__rs === 7);
                    const s = isText ? strVal(d) : bytesToHex(d.items);
                    const n = netCall(isText ? "write_str" : "write_hex", String(obj.id), s);
                    if (n === false || n === null || n < 0) return Err(mkIoErr("BrokenPipe", "write failed"));
                    return Ok(name === "write" ? isText ? rt.utf8ByteLen(s) : d.items.length : undefined);
                }
                if (name === "flush") return Ok(undefined);
                if (name === "try_clone") {
                    const id = netCall("clone_stream", String(obj.id));
                    return id >= 0 ? Ok({ __rs: 15, kind: "tcp_stream", id: id }) : Err(mkIoErr("Other", "try_clone failed"));
                }
                if (name === "close") {
                    netCall("close_stream", String(obj.id));
                    return Ok(undefined);
                }
                const option = name === "shutdown" ? deref(args[0]).__var.toLowerCase()
                    : name === "set_nodelay" ? "nodelay " + (deref(args[0]) ? 1 : 0)
                    : name === "set_read_timeout" || name === "set_write_timeout" ? name.slice(4) + " " + timeoutMs(args[0]) : "";
                if (option) return netCall("set_stream", String(obj.id), option) ? Ok(undefined) : Err(mkIoErr("NotConnected", name + " failed"));
                const got = readBytes(obj, name, args);
                if (got) return got;
                break;
            }
            case "regex": {
                const re = obj.re;
                const s = args.length > 0 ? strVal(args[0]) : "";
                if (name === "is_match") return new RegExp(re.source, re.flags.replace("g", "")).test(s);
                if (name === "find") {
                    const m = new RegExp(re.source, re.flags.replace("g", "")).exec(s);
                    if (!m) return None;
                    return Some({ __rs: 15, kind: "regex_match", text: m[0], start: m.index, end: m.index + m[0].length });
                }
                if (name === "captures") {
                    const m = new RegExp(re.source, re.flags.replace("g", "")).exec(s);
                    if (!m) return None;
                    return Some({ __rs: 15, kind: "regex_caps", groups: Array.from(m) });
                }
                if (name === "replace") {
                    const rep = strVal(args[1]);
                    return R.mkString(s.replace(new RegExp(re.source, re.flags.replace("g", "")), rep));
                }
                if (name === "replace_all") {
                    const rep = strVal(args[1]);
                    const flags = re.flags.indexOf("g") >= 0 ? re.flags : re.flags + "g";
                    return R.mkString(s.replace(new RegExp(re.source, flags), rep));
                }
                break;
            }
            case "regex_match":
                if (name === "as_str") return obj.text;
                if (name === "start") return obj.start;
                if (name === "end") return obj.end;
                break;
            case "regex_caps":
                if (name === "get") {
                    const i = Number(deref(args[0]));
                    const g = obj.groups[i];
                    return g === undefined ? None : Some({ __rs: 15, kind: "regex_match", text: g, start: 0, end: g.length });
                }
                break;
            case "json": {
                const raw = obj.v, num = jsonNumber(raw), float = isJsonFloat(raw);
                if (name === "is_null") return raw === null;
                if (name === "is_boolean") return typeof raw === "boolean";
                if (name === "is_number") return num !== undefined;
                if (name === "is_string") return typeof raw === "string";
                if (name === "is_array") return Array.isArray(raw);
                if (name === "is_object") return isJsonObject(raw);
                if (name === "as_null") return raw === null ? Some(undefined) : None;
                if (name === "as_bool") return typeof raw === "boolean" ? Some(raw) : None;
                if (name === "is_f64") return float;
                if (name === "is_i64" || name === "is_u64" || name === "as_i64" || name === "as_u64") {
                    const it = rt.INTS[name.slice(3)], fits = num !== undefined && !float && num >= it.min && num <= it.max;
                    return name[0] === "i" ? fits : fits ? Some(num) : None;
                }
                if (name === "as_f64") return num !== undefined ? Some(Number(num)) : None;
                if (name === "as_number") return num !== undefined ? Some(obj) : None;
                if (name === "as_str") return typeof raw === "string" ? Some(raw) : None;
                if (name === "as_array") return Array.isArray(raw) ? Some({ __rs: 7, items: raw.map(mkJson) }) : None;
                if (name === "as_object") {
                    if (!isJsonObject(raw)) return None;
                    const m = rt.mkMap(true);
                    const ks = Object.keys(raw);
                    for (let i = 0; i < ks.length; i++) rt.mapSetRaw(m, R.mkString(ks[i]), mkJson(raw[ks[i]]));
                    return Some(m);
                }
                if (name === "get") {
                    const k = deref(args[0]);
                    if (Array.isArray(raw)) {
                        const i = Number(k);
                        return (i >= 0 && i < raw.length) ? Some(mkJson(raw[i])) : None;
                    }
                    if (isJsonObject(raw)) {
                        const sk = strVal(k);
                        return Object.prototype.hasOwnProperty.call(raw, sk) ? Some(mkJson(raw[sk])) : None;
                    }
                    return None;
                }
                if (name === "to_string") return R.mkString(jsonText(raw));
                if (name === "clone") return mkJson(copyJson(raw));
                break;
            }
            case "router": {
                const addRoute = function (method, pat, handler, ownState, hasOwnState, layers) {
                    obj.routes.push({
                        method: method,
                        pat: compileRoutePattern(strVal(pat)),
                        handler: handler,
                        state: ownState,
                        hasOwnState: !!hasOwnState,
                        layers: layers ? layers.slice() : []
                    });
                    rt.setRouter(obj);
                    return obj;
                };
                if (name === "get") return addRoute("GET", args[0], args[1]);
                if (name === "post") return addRoute("POST", args[0], args[1]);
                if (name === "put") return addRoute("PUT", args[0], args[1]);
                if (name === "delete") return addRoute("DELETE", args[0], args[1]);
                if (name === "patch") return addRoute("PATCH", args[0], args[1]);
                if (name === "any") return addRoute("ANY", args[0], args[1]);
                if (name === "route") {
                    const pat = strVal(args[0]);
                    const spec = deref(args[1]);
                    if (spec && spec.__rs === 15 && spec.kind === "method_router") {
                        for (let i = 0; i < spec.entries.length; i++) {
                            addRoute(spec.entries[i][0], pat, spec.entries[i][1]);
                        }
                    } else if (typeof spec === "function") {
                        addRoute("ANY", pat, spec);
                    }
                    return obj;
                }
                if (name === "nest") {
                    const prefix = strVal(args[0]);
                    const sub = deref(args[1]);
                    if (sub && sub.__rs === 15 && sub.kind === "router") {
                        for (let i = 0; i < sub.routes.length; i++) {
                            const r = sub.routes[i];
                            const fullPat = joinRoutePrefix(prefix, r.pat.raw);
                            const hasSt = r.hasOwnState || sub.hasState;
                            const st = r.hasOwnState ? r.state : sub.state;
                            const layers = sub.middlewares.concat(r.layers || []);
                            addRoute(r.method, fullPat, r.handler, st, hasSt, layers);
                        }
                    }
                    return obj;
                }
                if (name === "merge") {
                    const sub = deref(args[0]);
                    if (sub && sub.__rs === 15 && sub.kind === "router") {
                        for (let i = 0; i < sub.routes.length; i++) {
                            const r = sub.routes[i];
                            const hasSt = r.hasOwnState || sub.hasState;
                            const st = r.hasOwnState ? r.state : sub.state;
                            const layers = sub.middlewares.concat(r.layers || []);
                            addRoute(r.method, r.pat.raw, r.handler, st, hasSt, layers);
                        }
                    }
                    return obj;
                }
                if (name === "route_layer") {
                    // Axum `.route_layer(L)`: wraps only routes currently in this router, outermost first!
                    const layer = args[0];
                    for (let i = 0; i < obj.routes.length; i++) {
                        if (!obj.routes[i].layers) obj.routes[i].layers = [];
                        obj.routes[i].layers.unshift(layer);
                    }
                    return obj;
                }
                if (name === "into_make_service" || name === "into_make_service_with_connect_info") {
                    return obj;
                }
                if (name === "serve_dir") {
                    if (!obj.staticDirs) obj.staticDirs = [];
                    obj.staticDirs.push({
                        prefix: strVal(args[0]).replace(/\/+$/, "") || "/",
                        dir: strVal(args[1])
                    });
                    rt.setRouter(obj);
                    return obj;
                }
                if (name === "serve_file") {
                    const routePat = strVal(args[0]);
                    const filePath = strVal(args[1]);
                    return addRoute("GET", routePat, function () {
                        const txt = fsCall("read", filePath);
                        if (typeof txt !== "string") return mkResponse(404, "Not Found", "text/plain; charset=utf-8");
                        return mkResponse(200, txt, mimeForPath(filePath));
                    });
                }
                if (name === "with_state") {
                    obj.state = args[0];
                    obj.hasState = true;
                    rt.setRouter(obj);
                    return obj;
                }
                if (name === "layer") {
                    obj.middlewares.unshift(args[0]);
                    return obj;
                }
                if (name === "middleware") {
                    obj.middlewares.push(args[0]);
                    return obj;
                }
                if (name === "fallback") {
                    obj.fallback = args[0];
                    return obj;
                }
                if (name === "handle") {
                    return routerDispatch(obj, deref(args[0]));
                }
                if (name === "register") {
                    rt.setRouter(obj);
                    return obj;
                }
                if (name === "serve") {
                    rt.setRouter(obj);
                    return serveRouterOverTcp(obj, strVal(args[0]));
                }
                break;
            }
            case "method_router": {
                if (name === "get" || name === "post" || name === "put" || name === "delete" || name === "patch") {
                    obj.entries.push([name.toUpperCase(), args[0]]);
                    return obj;
                }
                break;
            }
            case "request": {
                if (name === "method") return R.mkEnumUnit("Method", obj.method, null);
                if (name === "uri") return { __rs: 15, kind: "uri", raw: obj.uri, path: obj.path, query: obj.queryStr };
                if (name === "path") return obj.path;
                if (name === "body") return obj.body;
                if (name === "bytes") return { __rs: 7, items: rt.strToUtf8Bytes(obj.body) };
                if (name === "query") return rt.mapGetOpt(obj.queryMap, R.mkString(strVal(args[0])));
                if (name === "query_params") return obj.queryMap;
                if (name === "param") return rt.mapGetOpt(obj.params, R.mkString(strVal(args[0])));
                if (name === "params") return obj.params;
                if (name === "header") return rt.mapGetOpt(obj.headers, R.mkString(strVal(args[0]).toLowerCase()));
                if (name === "headers") return { __rs: 15, kind: "header_map", map: obj.headers };
                if (name === "extensions" || name === "extensions_mut") {
                    if (!obj.extensions) obj.extensions = Object.create(null);
                    return { __rs: 15, kind: "extensions", store: obj.extensions };
                }
                if (name === "into_parts") {
                    const parts = { __rs: 15, kind: "req_parts", req: obj };
                    const body = { __rs: 15, kind: "body", data: obj.body };
                    return R.mkTuple([parts, body]);
                }
                if (name === "bearer_token") {
                    const auth = rt.mapGetRaw(obj.headers, R.mkString("authorization"));
                    if (!auth) return None;
                    const s = strVal(auth).trim();
                    if (s.toLowerCase().startsWith("bearer ")) return Some(R.mkString(s.slice(7).trim()));
                    return None;
                }
                if (name === "cookies") {
                    const ch = rt.mapGetRaw(obj.headers, R.mkString("cookie"));
                    return parseCookies(ch ? strVal(ch) : "");
                }
                if (name === "cookie") {
                    const ch = rt.mapGetRaw(obj.headers, R.mkString("cookie"));
                    return rt.mapGetOpt(parseCookies(ch ? strVal(ch) : ""), R.mkString(strVal(args[0])));
                }
                if (name === "form") return parseQueryString(obj.body);
                if (name === "state") return obj.state;
                if (name === "json") {
                    const got = rt.fromJsonText(obj.body || "null", typeArgs && typeArgs[0]);
                    return got.__var === "Ok" ? got : Err(R.mkString("invalid JSON body: " + got.__data[0].msg));
                }
                break;
            }
            case "response": {
                if (name === "status") return obj.status;
                if (name === "body") return obj.body;
                if (name === "header") return rt.mapGetOpt(obj.headers, R.mkString(strVal(args[0])));
                if (name === "headers" || name === "headers_mut") return { __rs: 15, kind: "header_map", map: obj.headers };
                if (name === "into_parts") {
                    const parts = { __rs: 15, kind: "resp_parts", resp: obj };
                    const body = { __rs: 15, kind: "body", data: obj.body };
                    return R.mkTuple([parts, body]);
                }
                if (name === "into_response") return obj;
                if (name === "with_status") { obj.status = Number(deref(args[0])) | 0; return obj; }
                if (name === "with_header") {
                    rt.mapSetRaw(obj.headers, R.mkString(strVal(args[0])), R.mkString(strVal(args[1])));
                    return obj;
                }
                if (name === "with_cookie") {
                    const c = strVal(args[0]) + "=" + strVal(args[1]) + (args[2] ? "; " + strVal(args[2]) : "; Path=/; HttpOnly");
                    rt.mapSetRaw(obj.headers, R.mkString("Set-Cookie"), R.mkString(c));
                    return obj;
                }
                if (name === "json") {
                    const got = rt.fromJsonText(obj.body || "null", typeArgs && typeArgs[0]);
                    return got.__var === "Ok" ? got : Err(R.mkString("invalid JSON: " + got.__data[0].msg));
                }
                break;
            }
            case "datetime": {
                if (name === "timestamp") return Number(obj.ns / 1000000000n);
                if (name === "timestamp_millis") return Number(obj.ns / 1000000n);
                if (name === "to_rfc3339" || name === "to_string") {
                    const secs = Number(obj.ns / 1000000000n);
                    const s = timeCall("rfc3339", secs);
                    return R.mkString(typeof s === "string" ? s : new Date(secs * 1000).toISOString());
                }
                break;
            }
            case "buf_reader":
            case "cursor": {
                if (obj.src) {
                    const got = readBytes(obj, name, args);
                    if (got) return got;
                    break;
                }
                if (name === "read_exact" || name === "read") {
                    const buf = deref(args[0]), all = rt.strToUtf8Bytes(obj.text.slice(obj.pos));
                    const n = Math.min(all.length, buf.items.length);
                    if (name === "read_exact" && n < buf.items.length) return Err(mkIoErr("UnexpectedEof", "failed to fill whole buffer"));
                    for (let i = 0; i < n; i++) buf.items[i] = all[i];
                    obj.text = rt.utf8BytesToStr(all.slice(n));
                    obj.pos = 0;
                    return Ok(name === "read" ? n : undefined);
                }
                if (name === "read_line") {
                    if (obj.pos >= obj.text.length) return Ok(0);
                    const nl = obj.text.indexOf("\n", obj.pos);
                    const end = nl < 0 ? obj.text.length : nl + 1;
                    const line = obj.text.slice(obj.pos, end);
                    obj.pos = end;
                    const dst = deref(args[0]);
                    if (dst && dst.__rs === 4) dst.s += line;
                    return Ok(rt.utf8ByteLen(line));
                }
                if (name === "lines") {
                    const rest = obj.text.slice(obj.pos);
                    obj.pos = obj.text.length;
                    const arr = rest.length === 0 ? [] : rest.replace(/\r?\n$/, "").split(/\r?\n/);
                    let i = 0;
                    return rt.mkIter(function () {
                        return i >= arr.length ? ITER_DONE : Ok(R.mkString(arr[i++]));
                    });
                }
                if (name === "read_to_string") {
                    const rest = obj.text.slice(obj.pos);
                    obj.pos = obj.text.length;
                    const dst = deref(args[0]);
                    if (dst && dst.__rs === 4) dst.s += rest;
                    return Ok(rt.utf8ByteLen(rest));
                }
                break;
            }
            case "runtime": {
                if (name === "block_on") return R.blockOn(args[0]);
                break;
            }
            case "http_client": {
                if (name === "get" || name === "post" || name === "put" || name === "delete" || name === "patch") {
                    return {
                        __rs: 15,
                        kind: "http_req_builder",
                        method: name.toUpperCase(),
                        url: strVal(args[0]),
                        headers: rt.mkMap(false),
                        body: ""
                    };
                }
                break;
            }
            case "http_req_builder": {
                if (name === "header") {
                    rt.mapSetRaw(obj.headers, R.mkString(strVal(args[0])), R.mkString(strVal(args[1])));
                    return obj;
                }
                if (name === "body") { obj.body = strVal(args[0]); return obj; }
                if (name === "json") {
                    rt.mapSetRaw(obj.headers, R.mkString("Content-Type"), R.mkString("application/json"));
                    obj.body = rt.toJsonText(args[0], typeArgs && typeArgs[0]);
                    return obj;
                }
                if (name === "send") return httpClientRequest(obj.method, obj.url, obj.headers, obj.body);
                break;
            }
            case "command": {
                if (name === "arg") { obj.args.push(strVal(args[0])); return obj; }
                if (name === "args") {
                    const it = R.intoIter(args[0]);
                    for (;;) { const x = it.next(); if (x === ITER_DONE) break; obj.args.push(strVal(x)); }
                    return obj;
                }
                if (name === "current_dir") { obj.cwd = strVal(args[0]); return obj; }
                if (name === "env") { obj.env[strVal(args[0])] = strVal(args[1]); return obj; }
                if (name === "output" || name === "status") {
                    const raw = procCall("run", JSON.stringify({
                        program: obj.program,
                        args: obj.args,
                        cwd: obj.cwd,
                        env: Object.keys(obj.env).reduce(function (list, k) { return list.concat(k, obj.env[k]); }, [])
                    }));
                    if (typeof raw !== "string") return Err(mkIoErr("PermissionDenied", "Command execution not permitted"));
                    const parsed = JSON.parse(raw);
                    if (parsed.error) return Err(mkIoErr("NotFound", parsed.error));
                    const statusObj = { __rs: 15, kind: "exit_status", code: parsed.code };
                    if (name === "status") return Ok(statusObj);
                    return Ok({
                        __rs: 1,
                        __type: "Output",
                        __tuple: false,
                        status: statusObj,
                        stdout: { __rs: 7, items: rt.strToUtf8Bytes(parsed.stdout || "") },
                        stderr: { __rs: 7, items: rt.strToUtf8Bytes(parsed.stderr || "") }
                    });
                }
                break;
            }
            case "exit_status":
                if (name === "success") return obj.code === 0;
                if (name === "code") return Some(obj.code);
                break;
            case "hasher":
                // The key of a map keeps what is hashed.
                if (obj.log && name.indexOf("write") === 0) {
                    obj.log.push(rt.mapKeyText(args[0]));
                    return undefined;
                }
                if (name === "write") {
                    const d = deref(args[0]);
                    const bytes = (d && d.__rs === 7) ? d.items : rt.strToUtf8Bytes(strVal(d));
                    let h = obj.h;
                    for (let i = 0; i < bytes.length; i++) {
                        h = (h ^ BigInt(bytes[i] & 0xFF)) * 0x100000001b3n;
                        h = BigInt.asUintN(64, h);
                    }
                    obj.h = h;
                    return undefined;
                }
                if (name === "write_value") return callStdMethod(obj, "write", [String(mapKeyOf(args[0]))]);
                if (name.indexOf("write_") === 0) return callStdMethod(obj, "write", [name + ":" + strVal(args[0])]);
                if (name === "finish") return rt.canon(obj.h);
                break;
            case "kv": {
                if (name === "get") {
                    const k = strVal(args[0]);
                    return Object.prototype.hasOwnProperty.call(obj.data, k) ? Some(R.mkString(obj.data[k])) : None;
                }
                if (name === "set") {
                    obj.data[strVal(args[0])] = strVal(args[1]);
                    if (obj.path) fsCall("write", obj.path, JSON.stringify(obj.data));
                    return Ok(undefined);
                }
                if (name === "delete") {
                    const k = strVal(args[0]);
                    const had = Object.prototype.hasOwnProperty.call(obj.data, k);
                    delete obj.data[k];
                    if (obj.path) fsCall("write", obj.path, JSON.stringify(obj.data));
                    return had;
                }
                if (name === "keys") {
                    return { __rs: 7, items: Object.keys(obj.data).map(R.mkString) };
                }
                if (name === "len") return Object.keys(obj.data).length;
                break;
            }
            case "io_error":
                if (name === "to_string") return R.mkString(obj.msg);
                if (name === "kind") return R.mkEnumUnit("ErrorKind", obj.errKind);
                break;
        }
        if (rt.callEcoMethod) {
            const ecoRes = rt.callEcoMethod(obj, name, args, typeArgs);
            if (ecoRes !== rt.ECO_MISS) return ecoRes;
        }
        R.panic("unknown stdlib method `" + name + "` on `" + obj.kind + "`");
    }
    rt.callStdMethod = callStdMethod;

    // ---- Associated functions & stdlib module path calls ----
    R.mkEmpty = function (type) {
        switch (type) {
            case "HashMap": return rt.mkMap(false);
            case "BTreeMap": return rt.mkMap(true);
            case "HashSet": return rt.mkSet(false);
            case "BTreeSet": return rt.mkSet(true);
            case "VecDeque": return rt.mkDeque(null);
            case "BinaryHeap": return { __rs: 13, items: [] };
        }
    };

    R.callAssoc = function (pathParts, args, typeArgs) {
        args = args || [];
        typeArgs = typeArgs || [];
        const full = pathParts.join("::");
        const last = pathParts[pathParts.length - 1];
        const prefix = pathParts.slice(0, -1).join("::");
        const own = rt.structs[prefix] || rt.enums[prefix];
        const parent = own ? own.name : pathParts.length >= 2 ? pathParts[pathParts.length - 2] : "";

        // 1. User-defined `From::from` / `TryFrom::try_from` multi-impl dispatch
        if (last === "from" && parent && args.length === 1) {
            const c = rt.tryConvertFrom(parent, args[0]);
            if (c !== rt.CONVERT_MISS) return c;
        }
        if (last === "try_from" && parent && args.length === 1) {
            const c = rt.tryConvertTryFrom(parent, args[0]);
            if (c !== rt.CONVERT_MISS) return c;
        }
        // 2. User-defined struct/enum inherent or trait associated functions
        const userFn = rt.lookupUserMethod(parent, last);
        if (userFn) return userFn.apply(null, args);
        if (last === "default" && args.length === 0 && (rt.structs[parent] || rt.enums[parent])) {
            return rt.defaultOf(typeArgs[0] || parent);
        }

        // 2. Ecosystem crates (sqlx, axum, tower_http, tokio, tracing, argon2, jsonwebtoken, time, uuid, sha2, hmac, base64, hex, rand, reqwest, fs2, std::net, windows_sys)
        if (rt.callEcoAssoc) {
            const ecoRes = rt.callEcoAssoc(pathParts, args, typeArgs);
            if (ecoRes !== rt.ECO_MISS) return ecoRes;
        }

        // 3. Built-in prelude / std / ecosystem types & functions
        if (last === "default" && typeArgs.length === 1) {
            const made = rt.defaultOf(typeArgs[0]);
            if (made !== undefined) return made;
        }
        switch (parent) {
            case "String":
                if (last === "new" || last === "with_capacity" || last === "default") return R.mkString("");
                if (last === "from") return R.mkString(args.length > 0 ? strVal(args[0]) : "");
                if (last === "from_utf8") {
                    const d = deref(args[0]);
                    const r = rt.utf8Check(d.items);
                    if (r.__var === "Ok") return Ok(R.mkString(r.__data[0]));
                    const e = r.__data[0];
                    return Err({
                        __rs: 15, kind: "std_error", type: "FromUtf8Error", msg: e.msg, validUpTo: e.validUpTo,
                        dbg: "FromUtf8Error { bytes: " + rt.fmtDebug(d) + ", error: " + e.dbg + " }"
                    });
                }
                if (last === "from_utf8_lossy") return R.mkString(rt.utf8Lossy(deref(args[0]).items));
                if (last === "from_utf16") {
                    return Ok(R.mkString(deref(args[0]).items.map(function (u) { return String.fromCharCode(u); }).join("")));
                }
                if (last === "from_iter") return R.callMethod(R.intoIter(args[0]), "collect", [], ["String"]);
                break;
            case "str":
                if (last === "from_utf8") return rt.utf8Check(deref(args[0]).items);
                break;
            case "Vec":
                if (last === "new" || last === "with_capacity" || last === "default") return { __rs: 7, items: [] };
                if (last === "from") {
                    const a = deref(args[0]);
                    if (a && a.__rs === 7) return cloneVal(a);
                    if (typeof a === "string" || (a && a.__rs === 4)) return { __rs: 7, items: rt.strToUtf8Bytes(strVal(a)) };
                    return R.callMethod(R.intoIter(a), "collect", [], ["Vec"]);
                }
                if (last === "from_iter") return R.callMethod(R.intoIter(args[0]), "collect", [], ["Vec"]);
                break;
            case "HashMap":
            case "BTreeMap": {
                const ordered = parent === "BTreeMap";
                if (last === "new" || last === "with_capacity" || last === "default") return rt.mkMap(ordered);
                if (last === "from" || last === "from_iter") {
                    const m = rt.mkMap(ordered);
                    const it = R.intoIter(args[0]);
                    for (;;) {
                        const x = it.next();
                        if (x === ITER_DONE) break;
                        const t = deref(x);
                        if (t && t.__rs === 3) rt.mapSetRaw(m, t.__items[0], t.__items[1]);
                    }
                    return m;
                }
                break;
            }
            case "HashSet":
            case "BTreeSet": {
                const ordered = parent === "BTreeSet";
                if (last === "new" || last === "with_capacity" || last === "default") return rt.mkSet(ordered);
                if (last === "from" || last === "from_iter") return R.callMethod(R.intoIter(args[0]), "collect", [], [parent]);
                break;
            }
            case "VecDeque":
                if (last === "new" || last === "with_capacity" || last === "default") return rt.mkDeque(null);
                if (last === "from" || last === "from_iter") return R.callMethod(R.intoIter(args[0]), "collect", [], ["VecDeque"]);
                break;
            case "BinaryHeap":
                if (last === "new" || last === "with_capacity" || last === "default") return { __rs: 13, items: [] };
                if (last === "from" || last === "from_iter") {
                    const h = { __rs: 13, items: [] };
                    const it = R.intoIter(args[0]);
                    for (;;) { const x = it.next(); if (x === ITER_DONE) break; R.callMethod(h, "push", [x]); }
                    return h;
                }
                break;
            case "Option":
                if (last === "Some") return Some(args[0]);
                if (last === "None") return None;
                break;
            case "Result":
                if (last === "Ok") return Ok(args[0]);
                if (last === "Err") return Err(args[0]);
                break;
            case "Box":
                if (last === "new") return { __rs: 14, kind: "box", v: args[0] };
                break;
            case "Cow":
                // Held as the text or value itself.
                if (last === "Owned" || last === "Borrowed" || last === "from") return args[0];
                break;
            case "Rc":
            case "Arc": {
                if (last === "new" || last === "from") return rt.mkSmart(parent.toLowerCase(), args[0]);
                let p = args[0];
                while (p && p.__rs === 6) p = rt.derefOne(p);
                switch (last) {
                    case "clone": return rt.shareRc(p);
                    case "strong_count": return p.strong;
                    case "weak_count": return p.weak;
                    case "ptr_eq": {
                        let q = args[1];
                        while (q && q.__rs === 6) q = rt.derefOne(q);
                        return p === q;
                    }
                    case "downgrade": p.weak++; return { __rs: 14, kind: "weak", p: p };
                    case "get_mut": return p.strong === 1 && p.weak === 0 ? Some(rt.itemRef(p, "v")) : None;
                    case "make_mut":
                        if (p.strong > 1) {
                            p.strong--;
                            R.rset(args[0], rt.mkSmart(p.kind, cloneVal(p.v)));
                            p = rt.derefOne(args[0]);
                        }
                        return rt.itemRef(p, "v");
                    case "try_unwrap": case "into_inner":
                        if (p.strong !== 1) return last === "into_inner" ? None : Err(p);
                        p.strong = 0;
                        return last === "into_inner" ? Some(p.v) : Ok(p.v);
                    case "unwrap_or_clone": return p.strong === 1 ? p.v : cloneVal(p.v);
                    case "new_cyclic": {
                        const made = rt.mkSmart(parent.toLowerCase(), undefined);
                        made.strong = 0;
                        made.weak = 1;
                        made.v = args[0]({ __rs: 14, kind: "weak", p: made });
                        made.strong = 1;
                        return made;
                    }
                }
                break;
            }
            case "Weak":
                if (last === "new") return { __rs: 14, kind: "weak", p: null };
                if (last === "clone") return rt.shareRc(args[0]);
                break;
            case "Ref": case "RefMut": case "MutexGuard":
                if (last === "map") return args[1](deref(args[0]));
                break;
            case "Cell":
                if (last === "new" || last === "from") return { __rs: 14, kind: "cell", v: args[0] };
                break;
            case "RefCell":
                if (last === "new" || last === "from") return { __rs: 14, kind: "refcell", v: args[0] };
                break;
            case "Mutex":
                if (last === "new") return { __rs: 14, kind: "mutex", v: args[0] };
                break;
            case "RwLock":
                if (last === "new") return { __rs: 14, kind: "rwlock", v: args[0] };
                break;
            case "OnceLock":
                if (last === "new") return { __rs: 14, kind: "oncelock", has: false, v: undefined };
                break;
            case "LazyLock":
                if (last === "new") return { __rs: 14, kind: "lazylock", has: false, v: undefined, init: args[0] };
                break;
            case "AtomicBool": case "AtomicIsize": case "AtomicUsize":
            case "AtomicI32": case "AtomicU32": case "AtomicI64": case "AtomicU64":
            case "AtomicI8": case "AtomicU8": case "AtomicI16": case "AtomicU16":
                if (last === "new" || last === "default" || last === "from") {
                    return { __rs: 14, kind: "atomic", v: args.length ? args[0] : parent === "AtomicBool" ? false : 0, ty: parent.slice(6).toLowerCase() };
                }
                break;
            case "Default":
                if (last === "default") return rt.defaultOf(typeArgs[0] || "");
                break;
            case "mem":
                if (last === "swap") {
                    // The contents change places; `detach` keeps what was there.
                    const x = rt.detach(R.rget(args[0]));
                    R.rset(args[0], rt.detach(R.rget(args[1])));
                    R.rset(args[1], x);
                    return undefined;
                }
                if (last === "replace") {
                    const old = rt.detach(R.rget(args[0]));
                    R.rset(args[0], args[1]);
                    return old;
                }
                if (last === "take") {
                    const old = rt.detach(R.rget(args[0]));
                    let fresh = rt.defaultOf(typeArgs[0] || rt.typeTagOf(old));
                    if (fresh === undefined && old && old.__enum === "Option") fresh = None;
                    R.rset(args[0], fresh);
                    return old;
                }
                if (last === "drop" || last === "forget") return undefined;
                if (last === "size_of") {
                    const sizes = { bool: 1, char: 4, f32: 4, f64: 8, "()": 0, String: 24, Vec: 24 };
                    const t = typeArgs[0] || "", int = rt.INTS[t];
                    if (int) return int.bits / 8;
                    if (Object.prototype.hasOwnProperty.call(sizes, t.split("<")[0])) return sizes[t.split("<")[0]];
                    R.panic("`size_of::<" + t + ">()` is not supported: ZIPP values have no memory layout");
                }
                break;
            case "cmp": case "Ord": case "PartialOrd":
                if (last === "min") return args[1] !== args[1] || cmpVal(args[0], args[1]) <= 0 ? args[0] : args[1];
                if (last === "max") return cmpVal(args[0], args[1]) > 0 ? args[0] : args[1];
                break;
            case "iter":
                if (last === "empty") return rt.mkIter(function () { return ITER_DONE; });
                if (last === "once") {
                    let done = false;
                    const val = args[0];
                    return rt.mkIter(function () { if (done) return ITER_DONE; done = true; return val; });
                }
                if (last === "repeat") {
                    const val = args[0];
                    return rt.mkIter(function () { return cloneVal(val); });
                }
                if (last === "repeat_with") return rt.mkIter(function () { return args[0](); });
                if (last === "repeat_n") {
                    let left = Number(deref(args[1]));
                    return rt.mkIter(function () { return left-- > 0 ? cloneVal(args[0]) : ITER_DONE; });
                }
                if (last === "once_with") {
                    let done = false;
                    return rt.mkIter(function () { if (done) return ITER_DONE; done = true; return args[0](); });
                }
                if (last === "zip") return R.callMethod(R.intoIter(args[0]), "zip", [args[1]]);
                if (last === "from_fn") {
                    const f = args[0];
                    return rt.mkIter(function () {
                        const r = deref(f());
                        return (r && r.__rs === 2 && r.__var === "Some") ? r.__data[0] : ITER_DONE;
                    });
                }
                if (last === "successors") {
                    let cur = deref(args[0]);
                    const f = args[1];
                    return rt.mkIter(function () {
                        if (!cur || cur.__rs !== 2 || cur.__var === "None") return ITER_DONE;
                        const out = cur.__data[0];
                        cur = deref(f(out));
                        return out;
                    });
                }
                break;
            case "hint":
                if (last === "black_box") return args[0];
                if (last === "spin_loop") return undefined;
                break;
            case "panic":
                if (last === "AssertUnwindSafe") return args[0];
                if (last === "catch_unwind") {
                    try {
                        return Ok(args[0]());
                    } catch (e) {
                        const text = R.mkString(strVal(e && e.isRsPanic ? e.message : String(e)));
                        text.payload = (e && e.payload) || "any";
                        return Err(text);
                    }
                }
                break;
            case "char":
                if (last === "from_u32") {
                    const n = Number(deref(args[0]));
                    if (n < 0 || n > 0x10FFFF || (n >= 0xD800 && n <= 0xDFFF)) return None;
                    return Some(R.mkChar(n));
                }
                if (last === "from_digit") {
                    const n = Number(deref(args[0]));
                    if (deref(args[1]) > 36) R.panic("from_digit: radix is too high (maximum 36)");
                    return n < Number(deref(args[1])) ? Some(R.mkChar(n.toString(36))) : None;
                }
                if (last === "from") {
                    const v = deref(args[0]);
                    return typeof v === "number" ? R.mkChar(v) : v;
                }
                if (last === "default") return R.mkChar(0);
                break;
            case "bool":
                if (last === "default") return false;
                break;
            case "f32": case "f64":
                if (last === "from") return Number(deref(args[0]));
                if (last === "from_bits") {
                    const b = BigInt(deref(args[0]));
                    return parent === "f64" ? new Float64Array(new BigUint64Array([b]).buffer)[0] : new Float32Array(new Uint32Array([Number(b)]).buffer)[0];
                }
                if (last === "default") return 0;
                break;
            case "i8": case "i16": case "i32": case "i64": case "isize": case "i128":
            case "u8": case "u16": case "u32": case "u64": case "usize": case "u128": {
                const t = rt.INTS[parent];
                if (last === "from_str_radix") return rt.parseInteger(strVal(args[0]), Number(deref(args[1])), t);
                if (last === "from_le_bytes" || last === "from_ne_bytes" || last === "from_be_bytes") {
                    return rt.intFromBytes(deref(args[0]).items, last === "from_be_bytes", parent);
                }
                if (last === "from") return R.cast(args[0], parent, "i");
                if (last === "try_from") {
                    const v = deref(args[0]);
                    return rt.convertNumber(v && v.__rs === 5 ? v.cp : v, "try_into", parent);
                }
                if (last === "default") return 0;
                break;
            }
            case "convert":
                if (last === "identity") return args[0];
                break;
            case "io":
                if (last === "stdout") return { __rs: 15, kind: "stdout" };
                if (last === "stderr") return { __rs: 15, kind: "stderr" };
                if (last === "stdin") return { __rs: 15, kind: "stdin" };
                break;
            case "Error":
                if (last === "new") return mkIoErr(rt.fmtDebug(args[0]), strVal(args[1]));
                if (last === "other") return mkIoErr("Other", strVal(args[0]));
                break;
            case "fs":
                if (last === "read_to_string") {
                    const txt = fsCall("read", strVal(args[0]));
                    return typeof txt === "string" ? Ok(R.mkString(txt)) : Err(mkIoErr("NotFound", "cannot read " + strVal(args[0])));
                }
                if (last === "read") {
                    const hex = fsCall("read_bytes_hex", strVal(args[0]));
                    if (typeof hex === "string") {
                        const out = [];
                        for (let i = 0; i + 1 < hex.length; i += 2) out.push(parseInt(hex.slice(i, i + 2), 16));
                        return Ok({ __rs: 7, items: out });
                    }
                    const txt = fsCall("read", strVal(args[0]));
                    return typeof txt === "string" ? Ok({ __rs: 7, items: rt.strToUtf8Bytes(txt) }) : Err(mkIoErr("NotFound", "cannot read " + strVal(args[0])));
                }
                if (last === "write") {
                    const d = deref(args[1]);
                    if (d && d.__rs === 7) {
                        let hx = "";
                        for (let i = 0; i < d.items.length; i++) hx += (Number(d.items[i]) & 0xFF).toString(16).padStart(2, "0");
                        const okHex = fsCall("write_bytes_hex", strVal(args[0]), hx);
                        if (okHex === true) return Ok(undefined);
                        if (okHex === false) return Err(mkIoErr("PermissionDenied", "failed to write " + strVal(args[0])));
                    }
                    const s = (d && d.__rs === 7) ? rt.utf8BytesToStr(d.items) : strVal(d);
                    return fsCall("write", strVal(args[0]), s) ? Ok(undefined) : Err(mkIoErr("PermissionDenied", "failed to write " + strVal(args[0])));
                }
                if (last === "exists") return Ok(fsCall("exists", strVal(args[0])) === true);
                if (last === "create_dir") return fsCall("mkdir", strVal(args[0])) ? Ok(undefined) : Err(mkIoErr("Other", "mkdir failed"));
                if (last === "create_dir_all") return fsCall("mkdir_all", strVal(args[0])) ? Ok(undefined) : Err(mkIoErr("Other", "mkdir_all failed"));
                if (last === "remove_file") {
                    const p = strVal(args[0]);
                    const fsOk = fsCall("remove_file", p) === true;
                    let sqlOk = false;
                    if (typeof __zipp_rs_sqlite === "function" && /\.(?:db|sqlite3?|db-wal|db-shm)$/i.test(p)) {
                        try {
                            const raw = __zipp_rs_sqlite("remove", p, "", "");
                            const parsed = typeof raw === "string" ? JSON.parse(raw) : null;
                            if (parsed && !parsed.error && parsed.removed) sqlOk = true;
                        } catch (_) {}
                    }
                    return (fsOk || sqlOk) ? Ok(undefined) : Err(mkIoErr("NotFound", "remove_file failed"));
                }
                if (last === "remove_dir") return fsCall("remove_dir", strVal(args[0])) ? Ok(undefined) : Err(mkIoErr("Other", "remove_dir failed"));
                if (last === "remove_dir_all") return fsCall("remove_dir_all", strVal(args[0])) ? Ok(undefined) : Err(mkIoErr("Other", "remove_dir_all failed"));
                if (last === "rename") return fsCall("rename", strVal(args[0]), strVal(args[1])) ? Ok(undefined) : Err(mkIoErr("Other", "rename failed"));
                if (last === "copy") {
                    const from = strVal(args[0]);
                    const to = strVal(args[1]);
                    const n = fsCall("copy", from, to);
                    if (typeof n === "number") return Ok(n);
                    if (typeof __zipp_rs_sqlite === "function" && (/\.(?:db|sqlite3?)$/i.test(from) || /\.(?:db|sqlite3?)$/i.test(to))) {
                        try {
                            const raw = __zipp_rs_sqlite("copy", from, to, "");
                            const parsed = typeof raw === "string" ? JSON.parse(raw) : null;
                            if (parsed && !parsed.error && typeof parsed.bytes === "number") {
                                return Ok(parsed.bytes);
                            }
                        } catch (_) {}
                    }
                    return Err(mkIoErr("Other", "copy failed"));
                }
                if (last === "canonicalize") {
                    const c = fsCall("canonicalize", strVal(args[0]));
                    return typeof c === "string" ? Ok(mkPath(c)) : Err(mkIoErr("NotFound", "canonicalize failed"));
                }
                if (last === "metadata") {
                    const raw = fsCall("metadata", strVal(args[0]));
                    if (typeof raw !== "string") return Err(mkIoErr("NotFound", "metadata failed"));
                    const m = JSON.parse(raw);
                    return Ok({ __rs: 15, kind: "metadata", len: m.len, is_file: m.is_file, is_dir: m.is_dir });
                }
                if (last === "read_dir") {
                    const raw = fsCall("read_dir", strVal(args[0]));
                    if (typeof raw !== "string") return Err(mkIoErr("NotFound", "read_dir failed"));
                    const list = JSON.parse(raw);
                    let i = 0;
                    return Ok(rt.mkIter(function () {
                        if (i >= list.length) return ITER_DONE;
                        const e = list[i++];
                        return Ok({ __rs: 15, kind: "dir_entry", name: e.name, path: e.path });
                    }));
                }
                break;
            case "File":
                if (last === "open") {
                    const p = strVal(args[0]);
                    if (fsCall("is_file", p) !== true) return Err(mkIoErr("NotFound", "No such file: " + p));
                    return Ok({ __rs: 15, kind: "file", path: p, append: false });
                }
                if (last === "create") {
                    const p = strVal(args[0]);
                    if (!fsCall("write", p, "")) return Err(mkIoErr("PermissionDenied", "Cannot create file: " + p));
                    return Ok({ __rs: 15, kind: "file", path: p, append: false });
                }
                break;
            case "OpenOptions":
                if (last === "new") return { __rs: 15, kind: "open_options", read: false, write: false, append: false, create: false, truncate: false };
                break;
            case "Path":
            case "PathBuf":
                if (last === "new") return mkPath(args.length > 0 ? args[0] : "");
                if (last === "from") return mkPath(args[0]);
                break;
            case "env":
                if (last === "args") {
                    const raw = envCall("args");
                    const list = typeof raw === "string" ? JSON.parse(raw) : [];
                    let i = 0;
                    return rt.mkIter(function () { return i >= list.length ? ITER_DONE : R.mkString(list[i++]); });
                }
                if (last === "var" || last === "var_os") {
                    const val = envCall("var", strVal(args[0]));
                    if (last === "var_os") return typeof val === "string" ? Some(R.mkString(val)) : None;
                    return typeof val === "string" ? Ok(R.mkString(val)) : Err(R.mkEnumUnit("VarError", "NotPresent"));
                }
                if (last === "vars") {
                    const raw = envCall("vars");
                    const pairs = typeof raw === "string" ? JSON.parse(raw) : [];
                    let i = 0;
                    return rt.mkIter(function () {
                        if (i >= pairs.length) return ITER_DONE;
                        const p = pairs[i++];
                        return R.mkTuple([R.mkString(p[0]), R.mkString(p[1])]);
                    });
                }
                if (last === "set_var") { envCall("set_var", strVal(args[0]), strVal(args[1])); return undefined; }
                if (last === "remove_var") { envCall("remove_var", strVal(args[0])); return undefined; }
                if (last === "current_dir") {
                    const d = envCall("current_dir");
                    return typeof d === "string" ? Ok(mkPath(d)) : Err(mkIoErr("Other", "current_dir unavailable"));
                }
                if (last === "temp_dir") {
                    const d = envCall("temp_dir");
                    return mkPath(typeof d === "string" ? d : "/tmp");
                }
                break;
            case "process":
                if (last === "exit") R.exit(args[0]);
                if (last === "id") return Number(envCall("pid") || 0);
                break;
            case "Command":
                if (last === "new") return { __rs: 15, kind: "command", program: strVal(args[0]), args: [], cwd: "", env: {} };
                break;
            case "Instant":
                if (last === "now") return { __rs: 15, kind: "instant", ns: timeCall("mono") };
                break;
            case "SystemTime":
                if (last === "now") return { __rs: 15, kind: "system_time", ns: timeCall("unix") };
                break;
            case "Duration":
                if (last === "from_secs") return { __rs: 15, kind: "duration", ns: BigInt(Math.trunc(Number(deref(args[0])))) * 1000000000n };
                if (last === "from_millis") return { __rs: 15, kind: "duration", ns: BigInt(Math.trunc(Number(deref(args[0])))) * 1000000n };
                if (last === "from_micros") return { __rs: 15, kind: "duration", ns: BigInt(Math.trunc(Number(deref(args[0])))) * 1000n };
                if (last === "from_nanos") return { __rs: 15, kind: "duration", ns: BigInt(Math.trunc(Number(deref(args[0])))) };
                if (last === "from_secs_f64" || last === "from_secs_f32") {
                    return { __rs: 15, kind: "duration", ns: BigInt(Math.round(Number(deref(args[0])) * 1e9)) };
                }
                break;
            case "thread":
                if (last === "sleep") {
                    const dur = deref(args[0]);
                    const ms = dur && dur.kind === "duration" ? Number(dur.ns / 1000000n) : Number(dur);
                    if (ms > 0) timeCall("sleep_ms", ms);
                    return undefined;
                }
                break;
            case "time":
                // `tokio::time::sleep(dur)` -> resolved Promise after sleep
                if (last === "sleep") {
                    const dur = deref(args[0]);
                    const ms = dur && dur.kind === "duration" ? Number(dur.ns / 1000000n) : Number(dur);
                    if (ms > 0) timeCall("sleep_ms", ms);
                    return Promise.resolve(undefined);
                }
                break;
            case "TcpListener":
                if (last === "bind") {
                    const id = netCall("bind", strVal(args[0]));
                    return (typeof id === "number" && id >= 0)
                        ? Ok({ __rs: 15, kind: "tcp_listener", id: id })
                        : Err(mkIoErr("AddrInUse", "failed to bind " + strVal(args[0])));
                }
                break;
            case "TcpStream":
                if (last === "connect") {
                    const id = netCall("connect", strVal(args[0]));
                    return (typeof id === "number" && id >= 0)
                        ? Ok({ __rs: 15, kind: "tcp_stream", id: id })
                        : Err(mkIoErr("ConnectionRefused", "failed to connect " + strVal(args[0])));
                }
                break;
            case "DefaultHasher":
                if (last === "new") return { __rs: 15, kind: "hasher", h: 0xcbf29ce484222325n };
                break;
            case "Unexpected": case "Deserializer": case "SeqAccessDeserializer": case "MapAccessDeserializer":
                return rt.serdeAssoc(parent, last, args);
            case "serde_json":
                switch (last) {
                    case "to_string": case "to_string_pretty":
                        return rt.attempt(function () { return R.mkString(rt.toJsonText(args[0], typeArgs && typeArgs[0], last === "to_string_pretty")); });
                    case "to_vec": case "to_vec_pretty":
                        return rt.attempt(function () {
                            return { __rs: 7, items: rt.strToUtf8Bytes(rt.toJsonText(args[0], typeArgs && typeArgs[0], last === "to_vec_pretty")) };
                        });
                    case "to_writer": case "to_writer_pretty": {
                        const text = rt.attempt(function () { return rt.toJsonText(args[1], typeArgs && typeArgs[0], last === "to_writer_pretty"); });
                        return text.__var === "Err" ? text : R.callMethod(args[0], "write_all", [{ __rs: 7, items: rt.strToUtf8Bytes(text.__data[0]) }]);
                    }
                    case "to_value": return rt.attempt(function () { return R.mkJson(toJsonRaw(args[0], typeArgs && typeArgs[0])); });
                    case "from_str": return rt.fromJsonText(strVal(args[0]), typeArgs && typeArgs[0]);
                    case "from_slice": return rt.fromJsonText(rt.utf8BytesToStr(deref(args[0]).items), typeArgs && typeArgs[0]);
                    case "from_reader": {
                        const buf = R.mkString("");
                        const got = R.callMethod(args[0], "read_to_string", [buf]);
                        return got.__var === "Err" ? got : rt.fromJsonText(buf.s, typeArgs && typeArgs[0]);
                    }
                    case "from_value": {
                        const v = deref(args[0]);
                        return rt.fromJsonValue(v && v.__rs === 15 && v.kind === "json" ? v.v : toJsonRaw(v), typeArgs && typeArgs[0]);
                    }
                }
                break;
            case "Regex":
                if (last === "new") {
                    try {
                        return Ok({ __rs: 15, kind: "regex", re: new RegExp(strVal(args[0])) });
                    } catch (e) {
                        return Err(R.mkString(String(e)));
                    }
                }
                break;
            case "crypto":
                if (last === "sha256" || last === "sha512" || last === "md5"
                    || last === "hex_encode" || last === "hex_decode"
                    || last === "base64_encode" || last === "base64_decode"
                    || last === "base64url_encode" || last === "base64url_decode"
                    || last === "hash_password") {
                    const res = cryptoCall(last, strVal(args[0]));
                    return typeof res === "string" ? R.mkString(res) : R.mkString("");
                }
                if (last === "verify_password") {
                    return cryptoCall("verify_password", strVal(args[0]), strVal(args[1])) === true;
                }
                if (last === "hmac_sha256") {
                    const res = cryptoCall("hmac_sha256", strVal(args[0]), strVal(args[1]));
                    return typeof res === "string" ? R.mkString(res) : R.mkString("");
                }
                if (last === "jwt_sign") {
                    const payload = typeof args[0] === "string" || (args[0] && args[0].__rs === 4)
                        ? strVal(args[0])
                        : rt.toJsonText(args[0], typeArgs && typeArgs[0]);
                    const tok = cryptoCall("jwt_sign", payload, strVal(args[1]));
                    return typeof tok === "string" && tok.length > 0
                        ? Ok(R.mkString(tok))
                        : Err(R.mkString("failed to sign JWT"));
                }
                if (last === "jwt_verify") {
                    const raw = cryptoCall("jwt_verify", strVal(args[0]), strVal(args[1]));
                    if (typeof raw !== "string") return Err(R.mkString("invalid JWT signature"));
                    try {
                        const parsed = JSON.parse(raw);
                        if (parsed && typeof parsed.exp === "number") {
                            const nowSec = Number(timeCall("unix") / 1000000000n);
                            if (nowSec > parsed.exp) return Err(R.mkString("JWT expired"));
                        }
                        return Ok(fromJsonRaw(parseJson(raw), typeArgs && typeArgs[0]));
                    } catch (e) {
                        return Err(R.mkString("invalid JWT payload"));
                    }
                }
                if (last === "random_bytes") {
                    const hex = cryptoCall("random_bytes", String(Number(deref(args[0]))));
                    const out = [];
                    if (typeof hex === "string") {
                        for (let i = 0; i + 1 < hex.length; i += 2) out.push(parseInt(hex.slice(i, i + 2), 16));
                    }
                    return { __rs: 7, items: out };
                }
                if (last === "uuid_v4") {
                    const u = cryptoCall("uuid_v4", "");
                    return R.mkString(typeof u === "string" ? u : "00000000-0000-4000-8000-000000000000");
                }
                break;
            case "Utc":
                if (last === "now") return { __rs: 15, kind: "datetime", ns: timeCall("unix") };
                break;
            case "html":
                if (last === "escape") {
                    const s = strVal(args[0])
                        .replace(/&/g, "&amp;")
                        .replace(/</g, "&lt;")
                        .replace(/>/g, "&gt;")
                        .replace(/"/g, "&quot;")
                        .replace(/'/g, "&#39;");
                    return R.mkString(s);
                }
                break;
            // Nothing is buffered on the way out.
            case "BufWriter":
            case "LineWriter":
                if (last === "new") return args[0];
                if (last === "with_capacity") return args[1];
                break;
            case "BufReader":
            case "Cursor":
                if (last === "new") {
                    const src = deref(args[0]);
                    let txt = "";
                    if (src && src.__rs === 15 && src.kind === "file") {
                        const r = fsCall("read", src.path);
                        txt = typeof r === "string" ? r : "";
                    } else if (src && src.__rs === 15 && src.kind === "tcp_stream") {
                        return { __rs: 15, kind: "buf_reader", src: src, bytes: [], text: "", pos: 0 };
                    } else if (src && src.__rs === 15 && (src.kind === "cursor" || src.kind === "buf_reader")) {
                        txt = src.text;
                    } else if (src && src.__rs === 7) {
                        txt = rt.utf8BytesToStr(src.items);
                    } else {
                        txt = strVal(src);
                    }
                    return { __rs: 15, kind: parent === "Cursor" ? "cursor" : "buf_reader", text: txt, pos: 0 };
                }
                break;
            case "Runtime":
                if (last === "new") return Ok({ __rs: 15, kind: "runtime" });
                break;
            case "executor":
                if (last === "block_on") return R.blockOn(args[0]);
                break;
            case "Router":
                if (last === "new") {
                    const r = { __rs: 15, kind: "router", routes: [], middlewares: [], staticDirs: [], fallback: null, state: undefined, hasState: false };
                    rt.setRouter(r);
                    return r;
                }
                break;
            case "Request":
                if (last === "new") return mkRequest(strVal(args[0]), strVal(args[1]), null, args[2] ? strVal(args[2]) : "", null);
                if (last === "get") return mkRequest("GET", strVal(args[0]), null, "", null);
                if (last === "post") return mkRequest("POST", strVal(args[0]), { "content-type": "application/json" }, args[1] ? strVal(args[1]) : "", null);
                break;
            case "Response": {
                const mkAuto = function (code, arg, fallback) {
                    if (arg === undefined) return mkResponse(code, fallback, "text/plain; charset=utf-8");
                    const v = deref(arg);
                    if (typeof v === "string" || (v && v.__rs === 4)) {
                        return mkResponse(code, strVal(v), "text/plain; charset=utf-8");
                    }
                    return mkResponse(code, rt.toJsonText(v, typeArgs && typeArgs[0]), "application/json; charset=utf-8");
                };
                if (last === "ok") return mkAuto(200, args[0], "");
                if (last === "text") return mkResponse(200, strVal(args[0]), "text/plain; charset=utf-8");
                if (last === "created") return mkAuto(201, args[0], "");
                if (last === "no_content") return mkResponse(204, "", "text/plain; charset=utf-8");
                if (last === "html") return mkResponse(200, strVal(args[0]), "text/html; charset=utf-8");
                if (last === "json") return mkResponse(200, rt.toJsonText(args[0], typeArgs && typeArgs[0]), "application/json; charset=utf-8");
                if (last === "status") return mkAuto(Number(deref(args[0])), args[1], "");
                if (last === "bad_request") return mkAuto(400, args[0], "Bad Request");
                if (last === "unauthorized") return mkAuto(401, args[0], "Unauthorized");
                if (last === "forbidden") return mkAuto(403, args[0], "Forbidden");
                if (last === "not_found") return mkAuto(404, args[0], "Not Found");
                if (last === "conflict") return mkAuto(409, args[0], "Conflict");
                if (last === "internal_error") return mkAuto(500, args[0], "Internal Server Error");
                if (last === "redirect") {
                    const resp = mkResponse(302, "", "text/plain; charset=utf-8");
                    rt.mapSetRaw(resp.headers, R.mkString("Location"), R.mkString(strVal(args[0])));
                    return resp;
                }
                break;
            }
            case "Client":
                if (last === "new") return { __rs: 15, kind: "http_client" };
                break;
            case "http":
                if (last === "get") {
                    if (typeof args[0] === "function") return { __rs: 15, kind: "method_router", entries: [["GET", args[0]]] };
                    return httpClientRequest("GET", strVal(args[0]), null, "");
                }
                if (last === "post") {
                    if (typeof args[0] === "function") return { __rs: 15, kind: "method_router", entries: [["POST", args[0]]] };
                    return httpClientRequest("POST", strVal(args[0]), null, args[1] ? strVal(args[1]) : "");
                }
                if (last === "put") return { __rs: 15, kind: "method_router", entries: [["PUT", args[0]]] };
                if (last === "delete") return { __rs: 15, kind: "method_router", entries: [["DELETE", args[0]]] };
                if (last === "patch") return { __rs: 15, kind: "method_router", entries: [["PATCH", args[0]]] };
                break;
            case "Store":
                if (last === "new") return { __rs: 15, kind: "kv", path: null, data: Object.create(null) };
                if (last === "open") {
                    const p = strVal(args[0]);
                    let data = Object.create(null);
                    const raw = fsCall("read", p);
                    if (typeof raw === "string" && raw.trim().length > 0) {
                        try { data = Object.assign(Object.create(null), JSON.parse(raw)); } catch (_) {}
                    }
                    return Ok({ __rs: 15, kind: "kv", path: p, data: data });
                }
                break;
            case "tokio":
                if (last === "spawn") return Promise.resolve(args[0]);
                break;
        }

        // Enum tuple constructor fallback (e.g. `MyEnum::Variant(a, b)`)
        if (rt.enums[parent]) {
            return R.mkEnumTuple(parent, last, args);
        }

        // Single-segment free stdlib helpers (e.g. `use http::{get, post}` or `use std::mem::swap`)
        if (pathParts.length === 1) {
            if (last === "Some") return Some(args[0]);
            if (last === "Ok") return Ok(args[0]);
            if (last === "Err") return Err(args[0]);
            if (last === "drop") return undefined;
            if (last === "get") return typeof args[0] === "function" ? { __rs: 15, kind: "method_router", entries: [["GET", args[0]]] } : httpClientRequest("GET", strVal(args[0]), null, "");
            if (last === "post") return typeof args[0] === "function" ? { __rs: 15, kind: "method_router", entries: [["POST", args[0]]] } : httpClientRequest("POST", strVal(args[0]), null, args[1] ? strVal(args[1]) : "");
            if (last === "put") return { __rs: 15, kind: "method_router", entries: [["PUT", args[0]]] };
            if (last === "delete") return { __rs: 15, kind: "method_router", entries: [["DELETE", args[0]]] };
            if (last === "patch") return { __rs: 15, kind: "method_router", entries: [["PATCH", args[0]]] };
        }

        // `Type::method(receiver, ...)`
        const module = /^[a-z]/.test(parent) && !rt.INTS[parent] && !/^(f32|f64|str|char|bool|slice)$/.test(parent);
        // A capital starts the name of a variant, here of an unknown enum.
        if (args.length > 0 && parent && !module && !/^[A-Z]/.test(last)) {
            const recvTy = rt.INTS[parent] || parent === "f64" || parent === "f32" ? parent : undefined;
            return R.callMethod(args[0], last, args.slice(1), typeArgs, recvTy);
        }
        R.panic("unresolved associated function `" + full + "`");
    };

    // ---- Path constant / unit-variant lookup ----
    R.resolveConstPath = function (pathParts) {
        const full = pathParts.join("::");
        if (Object.prototype.hasOwnProperty.call(rt.consts || {}, full)) return R.getConst(full);
        const last = pathParts[pathParts.length - 1];
        const parent = pathParts.length >= 2 ? pathParts[pathParts.length - 2] : "";
        if (parent === "Option" && last === "None") return None;
        if (parent === "Ordering") {
            if (last === "Less") return rt.mkOrdering(-1);
            if (last === "Equal") return rt.mkOrdering(0);
            if (last === "Greater") return rt.mkOrdering(1);
            // `std::sync::atomic::Ordering::SeqCst` etc.
            return R.mkEnumUnit("Ordering", last, 0);
        }
        if (last === "UNIX_EPOCH") return { __rs: 15, kind: "system_time", ns: 0n };
        if (parent === "Duration" && last === "ZERO") return { __rs: 15, kind: "duration", ns: 0n };
        if (parent === "ErrorKind") return R.mkEnumUnit("ErrorKind", last, 0);
        if (parent === "Shutdown") return R.mkEnumUnit("Shutdown", last, 0);
        if (parent === "StatusCode") {
            const codes = {
                OK: 200, CREATED: 201, ACCEPTED: 202, NO_CONTENT: 204,
                MOVED_PERMANENTLY: 301, FOUND: 302, NOT_MODIFIED: 304,
                BAD_REQUEST: 400, UNAUTHORIZED: 401, FORBIDDEN: 403, NOT_FOUND: 404,
                METHOD_NOT_ALLOWED: 405, CONFLICT: 409, GONE: 410,
                PAYLOAD_TOO_LARGE: 413, UNSUPPORTED_MEDIA_TYPE: 415,
                UNPROCESSABLE_ENTITY: 422, TOO_MANY_REQUESTS: 429,
                INTERNAL_SERVER_ERROR: 500, NOT_IMPLEMENTED: 501,
                BAD_GATEWAY: 502, SERVICE_UNAVAILABLE: 503, GATEWAY_TIMEOUT: 504
            };
            if (Object.prototype.hasOwnProperty.call(codes, last)) return codes[last];
        }
        if (parent === "Value" && last === "Null") return mkJson(null);
        if (parent === "consts") {
            const known = {
                PI: Math.PI, TAU: Math.PI * 2, E: Math.E, SQRT_2: Math.SQRT2, LN_2: Math.LN2, LN_10: Math.LN10,
                LOG2_E: Math.LOG2E, LOG10_E: Math.LOG10E, LOG2_10: Math.log2(10), LOG10_2: Math.log10(2),
                FRAC_PI_2: Math.PI / 2, FRAC_PI_3: Math.PI / 3, FRAC_PI_4: Math.PI / 4, FRAC_PI_6: Math.PI / 6,
                FRAC_PI_8: Math.PI / 8, FRAC_1_PI: 1 / Math.PI, FRAC_2_PI: 2 / Math.PI,
                FRAC_2_SQRT_PI: 2 / Math.sqrt(Math.PI), FRAC_1_SQRT_2: Math.SQRT1_2
            };
            if (Object.prototype.hasOwnProperty.call(known, last)) return pathParts.indexOf("f32") >= 0 ? Math.fround(known[last]) : known[last];
        }
        if (rt.INTS[parent] || (last !== "RADIX" && (parent === "f64" || parent === "f32"))) {
            const t = rt.INTS[parent], single = parent === "f32";
            if (t) {
                if (last === "MIN") return rt.canon(t.min);
                if (last === "MAX") return rt.canon(t.max);
                if (last === "BITS") return t.bits;
            } else {
                if (last === "INFINITY") return Infinity;
                if (last === "NEG_INFINITY") return -Infinity;
                if (last === "NAN") return NaN;
                if (last === "EPSILON") return single ? Math.pow(2, -23) : Number.EPSILON;
                if (last === "MAX") return single ? 3.4028234663852886e38 : Number.MAX_VALUE;
                if (last === "MIN") return single ? -3.4028234663852886e38 : -Number.MAX_VALUE;
                if (last === "MIN_POSITIVE") return Math.pow(2, single ? -126 : -1022);
            }
            // A method used as a function value, such as `.map(f64::sqrt)`.
            return function () { return R.callAssoc(pathParts, Array.from(arguments)); };
        }
        if (parent === "char" && last === "MAX") return R.mkChar(0x10FFFF);
        if (parent === "char" && last === "REPLACEMENT_CHARACTER") return R.mkChar(0xFFFD);
        if (parent === "str") {
            if (last === "to_owned" || last === "to_string") return function (x) { return R.mkString(strVal(x)); };
            if (last === "trim") return function (x) { return strVal(x).trim(); };
            if (last === "to_lowercase") return function (x) { return R.mkString(strVal(x).toLowerCase()); };
            if (last === "to_uppercase") return function (x) { return R.mkString(strVal(x).toUpperCase()); };
            if (last === "len") return function (x) { return rt.utf8ByteLen(strVal(x)); };
            if (last === "is_empty") return function (x) { return strVal(x).length === 0; };
            if (last === "as_bytes") return function (x) { return { __rs: 7, items: rt.strToUtf8Bytes(strVal(x)) }; };
        }
        if ((parent === "ToOwned" && last === "to_owned") || (parent === "ToString" && last === "to_string")) {
            return function (x) { return R.callMethod(x, last, []); };
        }
        if (parent === "String" && last === "from") return function (x) { return R.mkString(strVal(x)); };
        if (parent === "Clone" && last === "clone") return function (x) { return rt.cloneVal(x); };
        if (parent === "Option" && last === "Some") return Some;
        if (parent === "Result" && last === "Ok") return Ok;
        if (parent === "Result" && last === "Err") return Err;

        if (rt.resolveEcoConst) {
            const ecoC = rt.resolveEcoConst(pathParts);
            if (ecoC !== rt.ECO_MISS) return ecoC;
        }
        if (rt.enums[parent]) {
            const info = rt.enums[parent];
            const disc = info.variants && Object.prototype.hasOwnProperty.call(info.variants, last) ? info.variants[last] : null;
            return R.mkEnumUnit(parent, last, disc);
        }
        const c = R.getConst(full);
        if (c !== undefined) return c;
        const c2 = R.getConst(last);
        if (c2 !== undefined) return c2;
        const m = rt.lookupUserMethod(parent, last);
        if (m) return m;
        // A lower-case name is a function used as a value.
        if (parent && /^[a-z]/.test(last)) return function () { return R.callAssoc(pathParts, Array.from(arguments)); };
        return R.mkEnumUnit(parent || last, last, null);
    };
})(__zipp_rs);
