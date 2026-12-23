/* ZIPP Rust runtime — serde code that a program writes itself: `impl
 * Deserialize`, `impl Serialize`, visitors, and the functions that attributes
 * of fields name. Apache-2.0.
 */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const deref = rt.deref;
    const strVal = rt.strVal;
    const Some = R.Some;
    const None = R.None;
    const Ok = R.Ok;
    const Err = R.Err;
    const JsonErr = rt.JsonErr;

    // ---- Functions of the program ----
    // A function of a generic type is compiled once for each type that JSON
    // is read or written as. Those are here, by trait, name and type.
    const versions = Object.create(null);
    function versionKey(trait, name, type, args) {
        return trait + "." + name + " " + rt.tyText({ n: type, a: args });
    }
    R.regSerdeFn = function (trait, name, desc, fn) {
        const t = rt.parseTy(desc), info = rt.serdeMeta(rt.structs, t.n) || rt.serdeMeta(rt.enums, t.n);
        versions[versionKey(trait, name, info ? info.name : t.n, t.a)] = fn;
    };
    // The function `name` that the program's `impl trait` for the type has, and
    // what the parameters of a version for any type stand for: `{ fn, env }`.
    function ownFn(trait, name, type, t) {
        const fn = rt.lookupTraitMethod(trait, type, name);
        if (!fn || fn.__rs_serde === undefined) return null;
        if (!t || !t.a.length) return { fn: fn, env: null };
        const one = versions[versionKey(trait, name, type, t.a)];
        if (one) return { fn: one, env: null };
        const env = { generics: [], a: [] };
        const bind = function (p, t) {
            if (!t) return;
            if (!p.a.length && p.n !== t.n) { env.generics.push(p.n); env.a.push(t); }
            for (let i = 0; i < p.a.length; i++) bind(p.a[i], t.a[i]);
        };
        bind(rt.parseTy(fn.__rs_serde), t);
        return { fn: fn, env: env };
    }
    rt.ownSerde = function (info, trait, name, t) {
        const known = "own" + trait;
        if (info[known] === undefined) info[known] = ownFn(trait, name, info.name, null) !== null;
        return info[known] ? ownFn(trait, name, info.name, t) : null;
    };
    // The function that an attribute of a field names.
    rt.fieldFn = function (fm, what, owner, t) {
        if (!fm || typeof fm[what] !== "function") return null;
        const env = fm[what + "_env"];
        return { fn: fm[what], env: env ? { generics: env.generics, a: env.a.map(function (d) { return rt.fieldTy(d, owner, t); }) } : null };
    };
    // The type `desc` as code sees it whose type parameters `d` knows.
    function typeIn(d, desc) {
        return d.env ? rt.fieldTy(desc, d.env, d.env) : rt.parseTy(desc);
    }
    // What such a function returned: its value, or its error thrown, which is
    // at `at` unless it has a place.
    function taken(got, at) {
        got = deref(got);
        if (got.__var === "Ok") return got.__data[0];
        const e = deref(got.__data[0]);
        throw new JsonErr(e && e.plain !== undefined ? e.plain : rt.fmtDisplay(e), e && e.at || at);
    }
    function attempt(f) {
        try { return Ok(f()); } catch (e) {
            if (!(e instanceof JsonErr)) throw e;
            return Err(rt.jsonErrValue(e));
        }
    }
    rt.attempt = attempt;
    function unsupported(what) {
        R.panic("ZIPP does not support " + what + " of serde");
    }

    // ---- Reading ----
    // A deserializer holds the JSON value it reads, or with `text` a part of
    // a query string.
    function mkDeserializer(raw, box, key, env, text) {
        return { __rs: 15, kind: "deserializer", raw: raw, box: box, key: key, env: env, text: !!text };
    }
    rt.readWith = function (f, raw, box, key) {
        return taken(f.fn(mkDeserializer(raw, box, key, f.env)), [box, key, 2]);
    };
    rt.readTextWith = function (f, text) {
        try { return taken(f.fn(mkDeserializer(text, null, "", f.env, true))); } catch (e) { throw e instanceof JsonErr ? e.msg : e; }
    };
    function readText(text, t) {
        try { return rt.coerceQueryScalar(text, rt.tyText(t)); } catch (e) { throw typeof e === "string" ? new JsonErr(e) : e; }
    }
    // `T::deserialize(d)`, where `d` can also be a `Value`.
    R.deserialize = function (d, desc) {
        d = deref(d);
        if (d && d.kind === "json") d = mkDeserializer(rt.copyJson(d.v), null, "", null);
        if (!d || d.kind !== "deserializer") unsupported("this deserializer");
        return attempt(function () {
            const t = typeIn(d, desc);
            return d.text ? readText(d.raw, t) : rt.fromJsonRaw(d.raw, t, d.box, d.key);
        });
    };
    R.deserializeFn = function (desc) {
        return function (d) { return R.deserialize(d, desc); };
    };
    // `FromStr::from_str`
    R.parseStr = function (s, desc) { return R.callMethod(s, "parse", [], [desc]); };
    R.parseStrFn = function (desc) {
        return function (s) { return R.parseStr(s, desc); };
    };
    R.intoDeserializer = function (v, desc) {
        v = deref(v);
        return v && v.kind === "deserializer" ? v : mkDeserializer(rt.toJsonRaw(v, desc), null, "", null);
    };

    // What the visitor says that it expects.
    function expecting(v) {
        const f = ownFn("Visitor", "expecting", v.__rs === 1 ? v.__type : v.__enum, null);
        if (!f) return rt.fmtDisplay(v);
        const buf = rt.mkFormatter();
        f.fn(v, buf);
        return buf.s;
    }
    const KINDS = {
        str: "string", string: "string", char: "string", identifier: "string", bytes: "string", byte_buf: "string",
        bool: "boolean", seq: "array", tuple: "array", tuple_struct: "array", map: "object", unit: "null", unit_struct: "null"
    };
    function kindOf(raw) {
        return raw === null ? "null" : Array.isArray(raw) ? "array" : rt.jsonNumber(raw) !== undefined ? "number" : typeof raw;
    }
    // Where the reader is that went through the items `a` of the value of `d`.
    function placeIn(a, d) {
        const keys = a.keys, n = keys ? keys.length : a.raw.length;
        if (keys && a.i < n && a.half) return [a.raw, keys[a.i], 3];
        if (a.i > 0) return [a.raw, keys ? keys[a.i - 1] : a.i - 1, 2];
        return n ? [d.box, d.key, 0, 1] : [d.box, d.key, 1];
    }
    // A visitor has to go through all items.
    function allRead(a, d) {
        const of = a.keys || a.raw, map = of === a.keys;
        if (a.i >= of.length) return;
        if (!rt.readsText()) throw new JsonErr("invalid length " + of.length + ", expected fewer elements in " + (map ? "map" : "array"));
        if (!map) throw new JsonErr("trailing characters", [a.raw, a.i, 0, 1]);
        throw a.i ? new JsonErr("trailing comma", [a.raw, of[a.i - 1], 1, 1]) : new JsonErr("trailing characters", [d.box, d.key, 0, 2]);
    }
    // `d.deserialize_<how>(visitor)`.
    function visit(d, how, visitor, desc) {
        const v = deref(visitor), type = v.__rs === 1 ? v.__type : v.__enum, t = typeIn(d, desc);
        let raw = d.raw;
        const number = !!rt.INTS[how] || how === "f64" || how === "f32";
        if (d.text && (number || how === "bool")) raw = readText(raw, rt.parseTy(how));
        // Call the first of these methods that the visitor has. `arg` gives
        // the argument, for the types that the method knows.
        const call = function (names, arg) {
            for (let i = 0; i < names.length; i++) {
                const f = ownFn("Visitor", names[i], type, t);
                if (!f) continue;
                const given = arg && arg(f.env, names[i]), items = given && given.items;
                const got = taken(f.fn.apply(null, arg ? [v, given] : [v]), items ? placeIn(given, d) : [d.box, d.key, 1]);
                if (items) allRead(given, d);
                return got;
            }
            rt.jsonWrong(raw, expecting(v), d.box, d.key);
        };
        const again = function (env) { return mkDeserializer(d.raw, d.box, d.key, env, d.text); };
        if (how === "enum") unsupported("`deserialize_enum`");
        if (how === "option") return raw === null ? call(["visit_none"]) : call(["visit_some"], again);
        if (how === "newtype_struct") return call(["visit_newtype_struct"], again);
        if (how === "ignored_any") return call(["visit_unit"]);
        const kind = kindOf(raw), want = number ? "number" : KINDS[how];
        if (want && kind !== want || how === "struct" && kind !== "object" && kind !== "array") return call([]);
        switch (kind) {
            case "null": return call(["visit_unit"]);
            case "boolean": return call(["visit_bool"], function () { return raw; });
            case "string":
                return call(["visit_borrowed_str", "visit_str", "visit_string"], function (_, name) { return name === "visit_string" ? R.mkString(raw) : raw; });
            case "number": {
                const n = rt.jsonNumber(raw);
                return call([rt.isJsonFloat(raw) ? "visit_f64" : n < 0 ? "visit_i64" : "visit_u64"], function () { return n; });
            }
            case "array":
                return call(["visit_seq"], function (env) { return { __rs: 15, kind: "seq_access", items: true, box: d.box, key: d.key, raw: raw, i: 0, env: env }; });
            default:
                return call(["visit_map"], function (env) { return { __rs: 15, kind: "map_access", items: true, box: d.box, key: d.key, raw: raw, keys: Object.keys(raw), i: 0, half: false, env: env }; });
        }
    }

    // ---- Writing ----
    function mkSerializer(env) {
        return { __rs: 15, kind: "serializer", env: env };
    }
    function done(raw) {
        return { __rs: 15, kind: "serialized", raw: raw };
    }
    rt.writeWith = function (f, v) {
        return deref(taken(f.fn(v, mkSerializer(f.env)))).raw;
    };
    // `v.serialize(s)`
    R.serialize = function (v, s, desc) {
        s = deref(s);
        if (!s || s.kind !== "serializer") unsupported("this serializer");
        return attempt(function () { return done(rt.toJsonRaw(v, typeIn(s, desc))); });
    };
    function serialize(s, what, args, types) {
        const json = function (i) { return rt.toJsonRaw(args[i], typeIn(s, types[i])); };
        const items = function (out, wrap) {
            return { __rs: 15, kind: "ser_items", out: out, wrap: wrap === undefined ? null : strVal(wrap), env: s.env };
        };
        const named = function (name, raw) { const out = {}; out[strVal(name)] = raw; return out; };
        if (rt.INTS[what] || what === "f64" || what === "f32" || what === "bool" || what === "char") return done(rt.toJsonRaw(args[0], rt.parseTy(what)));
        switch (what) {
            case "str": return done(strVal(args[0]));
            case "bytes": return done(rt.toJsonRaw(args[0], "Vec<u8>"));
            case "none": case "unit": case "unit_struct": return done(null);
            case "some": return done(json(0));
            case "newtype_struct": return done(json(1));
            case "unit_variant": return done(strVal(args[2]));
            case "newtype_variant": return done(named(args[2], json(3)));
            case "seq": case "tuple": case "tuple_struct": return items([]);
            case "map": case "struct": return items({});
            case "tuple_variant": return items([], args[2]);
            case "struct_variant": return items({}, args[2]);
        }
        unsupported("`serialize_" + what + "`");
    }
    function collect(s, what, arg, desc) {
        if (what === "str") return done(rt.fmtDisplay(arg, typeIn(s, desc)));
        const t = typeIn(s, desc), list = rt.iterItems(R.intoIter(arg));
        if (what === "seq") return done(list.map(function (x) { return rt.toJsonRaw(x, t); }));
        const out = {};
        list.forEach(function (x) { x = deref(x); rt.setJsonKey(out, rt.jsonKey(x.__items[0]), rt.toJsonRaw(x.__items[1], t && t.a[1])); });
        return done(out);
    }
    function addItem(s, name, args, types) {
        const json = function (i) { return rt.toJsonRaw(args[i], typeIn(s, types[i])); };
        switch (name) {
            case "serialize_element": s.out.push(json(0)); return undefined;
            case "serialize_field":
                if (args.length === 1) s.out.push(json(0));
                else rt.setJsonKey(s.out, strVal(args[0]), json(1));
                return undefined;
            case "serialize_entry": rt.setJsonKey(s.out, rt.jsonKey(args[0]), json(1)); return undefined;
            case "serialize_key": s.next = rt.jsonKey(args[0]); return undefined;
            case "serialize_value": rt.setJsonKey(s.out, s.next, json(0)); return undefined;
            case "skip_field": return undefined;
            case "end": {
                if (s.wrap === null) return done(s.out);
                const out = {};
                out[s.wrap] = s.out;
                return done(out);
            }
        }
        unsupported("`" + name + "`");
    }

    // ---- Methods of these objects ----
    // `types` holds the type that a call gives, or those of its arguments.
    rt.serdeMethod = function (d, name, args, types) {
        if (name === "is_human_readable") return true;
        if (name === "size_hint") return Some((d.kind === "seq_access" ? d.raw : d.keys).length - d.i);
        return attempt(function () {
            switch (d.kind) {
                case "deserializer":
                    if (name === "end") return undefined;
                    if (name.indexOf("deserialize_") === 0) return visit(d, name.slice(12), args[args.length - 1], types[0]);
                    break;
                case "seq_access":
                    if (name === "next_element") {
                        if (d.i >= d.raw.length) return None;
                        const i = d.i++;
                        return Some(rt.fromJsonRaw(d.raw[i], typeIn(d, types[0]), d.raw, i));
                    }
                    break;
                case "map_access": {
                    const k = d.keys[d.i], more = d.i < d.keys.length;
                    if (name === "next_key") {
                        d.half = more;
                        return more ? Some(rt.jsonMapKey(k, typeIn(d, types[0]), d.raw)) : None;
                    }
                    if (name === "next_value") { d.half = false; d.i++; return rt.fromJsonRaw(d.raw[k], typeIn(d, types[0]), d.raw, k); }
                    if (name === "next_entry") {
                        if (!more) return None;
                        const t = typeIn(d, types[0]);
                        const key = rt.jsonMapKey(k, t && t.a[0], d.raw);
                        d.i++;
                        return Some(R.mkTuple([key, rt.fromJsonRaw(d.raw[k], t && t.a[1], d.raw, k)]));
                    }
                    break;
                }
                case "serializer":
                    if (name.indexOf("serialize_") === 0) return serialize(d, name.slice(10), args, types);
                    if (name.indexOf("collect_") === 0) return collect(d, name.slice(8), args[0], types[0]);
                    break;
                case "ser_items":
                    return addItem(d, name, args, types);
            }
            unsupported("`" + name + "`");
        });
    };
    // Functions of serde's own types.
    rt.serdeAssoc = function (type, name, args) {
        const of = deref(args[0]);
        switch (type) {
            case "Unexpected": return R.mkEnumTuple("Unexpected", name, args);
            case "Deserializer":
                if (name === "from_str") return rt.textDeserializer(strVal(of));
                if (name === "from_slice") return rt.textDeserializer(rt.utf8BytesToStr(of.items));
                break;
            case "SeqAccessDeserializer": case "MapAccessDeserializer": {
                // What is left of the items.
                let left = of.raw;
                if (of.i > 0) {
                    left = of.keys ? {} : of.raw.slice(of.i);
                    if (of.keys) of.keys.slice(of.i).forEach(function (k) { rt.setJsonKey(left, k, of.raw[k]); });
                    rt.standFor(left, of.raw, of.keys ? 0 : of.i);
                }
                of.i = (of.keys || of.raw).length;
                return mkDeserializer(left, of.box, of.key, of.env);
            }
        }
        unsupported("`" + type + "::" + name + "`");
    };
    rt.textDeserializer = function (text) {
        return mkDeserializer(rt.parseJson(text), null, "", null);
    };

    // ---- Errors ----
    // How an error shows a value that was not expected.
    function unexpected(u) {
        u = deref(u);
        const x = u.__data && deref(u.__data[0]);
        switch (u.__var) {
            case "Bool": return "boolean `" + x + "`";
            case "Unsigned": case "Signed": return "integer `" + x + "`";
            case "Float": return "floating point `" + rt.jsonText(rt.toJsonRaw(x, "f64")) + "`";
            case "Char": return "character `" + strVal(x) + "`";
            case "Str": return "string " + rt.fmtDebug(strVal(x));
            case "Bytes": return "byte array";
            case "Unit": return "null";
            case "Option": return "Option value";
            case "Seq": return "sequence";
            case "Other": return strVal(x);
        }
        return u.__var.replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase();
    }
    // `Error::custom` and the other constructors of `serde::de::Error`.
    R.serdeErr = function (name, args) {
        const names = function (what) {
            const list = rt.iterItems(R.intoIter(args[1])).map(strVal);
            return "unknown " + what + " `" + strVal(args[0]) + "`, " + (list.length ? "expected " + rt.oneOf(list) : "there are no " + what + "s");
        };
        const want = function () {
            const w = deref(args[1]);
            return ", expected " + (w && (w.__rs === 1 || w.__rs === 2) ? expecting(w) : rt.fmtDisplay(w));
        };
        let msg;
        switch (name) {
            case "invalid_type": msg = "invalid type: " + unexpected(args[0]) + want(); break;
            case "invalid_value": msg = "invalid value: " + unexpected(args[0]) + want(); break;
            case "invalid_length": msg = "invalid length " + args[0] + want(); break;
            case "unknown_variant": msg = names("variant"); break;
            case "unknown_field": msg = names("field"); break;
            case "missing_field": msg = "missing field `" + strVal(args[0]) + "`"; break;
            case "duplicate_field": msg = "duplicate field `" + strVal(args[0]) + "`"; break;
            default: msg = rt.fmtDisplay(args[0]);
        }
        return rt.jsonErrValue(new JsonErr(msg));
    };
    R.serdeErrFn = function (name) {
        return function () { return R.serdeErr(name, Array.from(arguments)); };
    };
})(__zipp_rs);
