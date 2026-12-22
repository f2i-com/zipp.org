/* ZIPP PHP runtime — core standard library (strings, math, var, JSON, PCRE, DateTime,
 * crypto, filesystem/streams, output buffering, filter_var). Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const reg = rt.regFn;

    // ---- Standard PHP constants ----
    function defC(k, v) { rt.consts.set(k, v); }
    defC("PHP_EOL", "\n");
    defC("PHP_INT_MAX", rt.I64_MAX);
    defC("PHP_INT_MIN", rt.I64_MIN);
    defC("PHP_INT_SIZE", 8n);
    defC("PHP_FLOAT_MAX", Number.MAX_VALUE);
    defC("PHP_FLOAT_MIN", 2.2250738585072014e-308);
    defC("PHP_FLOAT_EPSILON", Number.EPSILON);
    defC("PHP_VERSION", "8.4.15-zipp");
    defC("PHP_MAJOR_VERSION", 8n);
    defC("PHP_MINOR_VERSION", 4n);
    defC("PHP_RELEASE_VERSION", 15n);
    defC("PHP_VERSION_ID", 80415n);
    defC("PHP_SAPI", "cli");
    defC("DIRECTORY_SEPARATOR", "/");
    defC("PATH_SEPARATOR", ":");
    defC("INF", Infinity);
    defC("NAN", NaN);
    defC("M_PI", Math.PI);
    defC("M_E", Math.E);
    defC("M_LN2", Math.LN2);
    defC("M_LN10", Math.LN10);
    defC("M_SQRT2", Math.SQRT2);
    defC("STR_PAD_RIGHT", 1n);
    defC("STR_PAD_LEFT", 0n);
    defC("STR_PAD_BOTH", 2n);
    defC("ENT_COMPAT", 2n);
    defC("ENT_QUOTES", 3n);
    defC("ENT_NOQUOTES", 0n);
    defC("ENT_SUBSTITUTE", 8n);
    defC("ENT_HTML401", 0n);
    defC("ENT_HTML5", 48n);
    defC("JSON_HEX_TAG", 1n);
    defC("JSON_HEX_AMP", 2n);
    defC("JSON_HEX_APOS", 4n);
    defC("JSON_HEX_QUOT", 8n);
    defC("JSON_FORCE_OBJECT", 16n);
    defC("JSON_NUMERIC_CHECK", 32n);
    defC("JSON_UNESCAPED_SLASHES", 64n);
    defC("JSON_PRETTY_PRINT", 128n);
    defC("JSON_UNESCAPED_UNICODE", 256n);
    defC("JSON_THROW_ON_ERROR", 4194304n);
    defC("JSON_ERROR_NONE", 0n);
    defC("JSON_ERROR_DEPTH", 1n);
    defC("JSON_ERROR_STATE_MISMATCH", 2n);
    defC("JSON_ERROR_CTRL_CHAR", 3n);
    defC("JSON_ERROR_SYNTAX", 4n);
    defC("JSON_ERROR_UTF8", 5n);
    defC("JSON_ERROR_RECURSION", 6n);
    defC("JSON_ERROR_INF_OR_NAN", 7n);
    defC("JSON_ERROR_UNSUPPORTED_TYPE", 8n);
    defC("JSON_ERROR_INVALID_PROPERTY_NAME", 9n);
    defC("JSON_ERROR_UTF16", 10n);
    defC("PREG_BAD_UTF8_OFFSET_ERROR", 5n);
    defC("PREG_JIT_STACKLIMIT_ERROR", 6n);
    defC("PREG_PATTERN_ORDER", 1n);
    defC("PREG_SET_ORDER", 2n);
    defC("PREG_OFFSET_CAPTURE", 256n);
    defC("PREG_UNMATCHED_AS_NULL", 512n);
    defC("PREG_SPLIT_NO_EMPTY", 1n);
    defC("PREG_SPLIT_DELIM_CAPTURE", 2n);
    defC("PREG_SPLIT_OFFSET_CAPTURE", 4n);
    defC("ARRAY_FILTER_USE_BOTH", 1n);
    defC("ARRAY_FILTER_USE_KEY", 2n);
    defC("CASE_LOWER", 0n);
    defC("CASE_UPPER", 1n);
    defC("SORT_REGULAR", 0n);
    defC("SORT_NUMERIC", 1n);
    defC("SORT_STRING", 2n);
    defC("SORT_ASC", 4n);
    defC("SORT_DESC", 3n);
    defC("PHP_ROUND_HALF_UP", 1n);
    defC("PHP_ROUND_HALF_DOWN", 2n);
    defC("PHP_ROUND_HALF_EVEN", 3n);
    defC("PHP_ROUND_HALF_ODD", 4n);
    defC("PHP_FLOAT_DIG", 15n);
    defC("M_LOG2E", Math.LOG2E);
    defC("M_LOG10E", Math.LOG10E);
    defC("M_PI_2", Math.PI / 2);
    defC("M_PI_4", Math.PI / 4);
    defC("M_1_PI", 1 / Math.PI);
    defC("M_2_PI", 2 / Math.PI);
    defC("M_SQRT1_2", Math.SQRT1_2);
    defC("LOCK_SH", 1n);
    defC("LOCK_UN", 3n);
    defC("E_ERROR", 1n);
    defC("E_WARNING", 2n);
    defC("E_PARSE", 4n);
    defC("E_NOTICE", 8n);
    defC("E_USER_ERROR", 256n);
    defC("E_USER_WARNING", 512n);
    defC("E_USER_NOTICE", 1024n);
    defC("E_DEPRECATED", 8192n);
    defC("E_ALL", 32767n);
    defC("FILE_USE_INCLUDE_PATH", 1n);
    defC("FILE_IGNORE_NEW_LINES", 2n);
    defC("FILE_SKIP_EMPTY_LINES", 4n);
    defC("FILE_APPEND", 8n);
    defC("LOCK_EX", 2n);
    defC("SEEK_SET", 0n);
    defC("SEEK_CUR", 1n);
    defC("SEEK_END", 2n);
    defC("PATHINFO_DIRNAME", 1n);
    defC("PATHINFO_BASENAME", 2n);
    defC("PATHINFO_EXTENSION", 4n);
    defC("PATHINFO_FILENAME", 8n);
    defC("PHP_URL_SCHEME", 0n);
    defC("PHP_URL_HOST", 1n);
    defC("PHP_URL_PORT", 2n);
    defC("PHP_URL_USER", 3n);
    defC("PHP_URL_PASS", 4n);
    defC("PHP_URL_PATH", 5n);
    defC("PHP_URL_QUERY", 6n);
    defC("PHP_URL_FRAGMENT", 7n);
    defC("PASSWORD_DEFAULT", "2y");
    defC("PASSWORD_BCRYPT", "2y");
    defC("FILTER_VALIDATE_INT", 257n);
    defC("FILTER_VALIDATE_BOOLEAN", 258n);
    defC("FILTER_VALIDATE_BOOL", 258n);
    defC("FILTER_VALIDATE_FLOAT", 259n);
    defC("FILTER_VALIDATE_URL", 273n);
    defC("FILTER_VALIDATE_EMAIL", 274n);
    defC("FILTER_VALIDATE_IP", 275n);
    defC("PHP_SESSION_DISABLED", 0n);
    defC("PHP_SESSION_NONE", 1n);
    defC("PHP_SESSION_ACTIVE", 2n);

    // ---- Types, constants, inspection ----
    function getTypeStr(v) {
        v = rt.deref(v);
        if (v === null || v === undefined) return "NULL";
        if (typeof v === "boolean") return "boolean";
        if (typeof v === "bigint") return "integer";
        if (typeof v === "number") return "double";
        if (typeof v === "string") return "string";
        if (v.__php === 1) return "array";
        if (v.__php === 2 || v.__php === 3) return "object";
        if (v.__php === 4) return v.closed ? "resource (closed)" : "resource";
        return "unknown type";
    }
    function getDebugType(v) {
        v = rt.deref(v);
        if (v === null || v === undefined) return "null";
        if (typeof v === "boolean") return "bool";
        if (typeof v === "bigint") return "int";
        if (typeof v === "number") return "float";
        if (typeof v === "string") return "string";
        if (v.__php === 1) return "array";
        if (v.__php === 2) return rt.shownClass(v.cls.name);
        if (v.__php === 3) return "Closure";
        if (v.__php === 4) return v.closed ? "resource (closed)" : "resource (" + v.kind + ")";
        return "unknown";
    }
    rt.getDebugType = getDebugType;

    reg("gettype", getTypeStr);
    reg("get_debug_type", getDebugType);
    reg("is_int", function (v) { return typeof rt.deref(v) === "bigint"; });
    reg("is_integer", function (v) { return typeof rt.deref(v) === "bigint"; });
    reg("is_long", function (v) { return typeof rt.deref(v) === "bigint"; });
    reg("is_float", function (v) { return typeof rt.deref(v) === "number"; });
    reg("is_double", function (v) { return typeof rt.deref(v) === "number"; });
    reg("is_real", function (v) { return typeof rt.deref(v) === "number"; });
    reg("is_string", function (v) { return typeof rt.deref(v) === "string"; });
    reg("is_bool", function (v) { return typeof rt.deref(v) === "boolean"; });
    reg("is_null", function (v) { v = rt.deref(v); return v === null || v === undefined; });
    R.isArr = function (v) {
        if (v !== null && typeof v === "object") {
            if (v.__php === 5) v = v.v;
            return v !== null && typeof v === "object" && v.__php === 1;
        }
        return false;
    };
    R.strlen = function (s) {
        if (typeof s === "string") return BigInt(s.length);
        return BigInt(rt.toStr(s).length);
    };
    R.count = function (v) {
        if (v !== null && typeof v === "object") {
            if (v.__php === 1) return BigInt(v.m.size);
            if (v.__php === 5 && v.v && v.v.__php === 1) return BigInt(v.v.m.size);
        }
        return rt.funcs.get("count").builtin(v);
    };
    R.sizeof = function (v) { return rt.funcs.get("sizeof").builtin(v); };
    reg("is_object", function (v) { v = rt.deref(v); return !!(v && (v.__php === 2 || v.__php === 3)); });
    reg("is_resource", function (v) { v = rt.deref(v); return !!(v && v.__php === 4 && !v.closed); });
    reg("is_callable", function (v) { return rt.isCallable(v); });
    reg("is_scalar", function (v) {
        v = rt.deref(v);
        return typeof v === "bigint" || typeof v === "number" || typeof v === "string" || typeof v === "boolean";
    });
    reg("is_numeric", function (v) {
        v = rt.deref(v);
        if (typeof v === "bigint" || typeof v === "number") return true;
        if (typeof v === "string") return rt.parseNumericString(v) !== null;
        return false;
    });
    reg("is_iterable", function (v) {
        v = rt.deref(v);
        return !!(v && (v.__php === 1 || (v.__php === 2 && rt.isSubtype(v.cls, rt.classes.get("traversable")))));
    });
    // The integer at the start of `s` in the given base; 0 takes the base from its prefix.
    function intInBase(s, base) {
        const m = /^[ \t\n\r\v\f]*([+-]?)(0[xXbBoO]?)?([0-9a-zA-Z]*)/.exec(s);
        const prefix = (m[2] || "").toLowerCase();
        const own = prefix === "0x" ? 16 : prefix === "0b" ? 2 : prefix === "0o" ? 8 : prefix === "0" ? 8 : 10;
        let digits = m[3];
        if (base === 0) base = own;
        else if (prefix.length === 2 && base !== own) digits = m[2].slice(1) + digits;
        let n = 0n;
        for (const c of digits) {
            const d = parseInt(c, 36);
            if (d >= base) break;
            n = n * BigInt(base) + BigInt(d);
        }
        if (m[1] === "-") return n > -rt.I64_MIN ? rt.I64_MIN : -n;
        return n > rt.I64_MAX ? rt.I64_MAX : n;
    }
    reg("intval", function (v, base) {
        v = rt.deref(v);
        if (base !== undefined && typeof v === "string") {
            return intInBase(v, Number(rt.toInt(base)));
        }
        return rt.toInt(v);
    });
    reg("floatval", function (v) { return rt.toFloat(v); });
    reg("doubleval", function (v) { return rt.toFloat(v); });
    reg("strval", function (v) { return rt.toStr(v); });
    reg("boolval", function (v) { return rt.truthy(v); });
    reg("define", function (name, val) {
        const n = rt.toStr(name).replace(/^\\/, "");
        if (rt.consts.has(n)) return false;
        rt.consts.set(n, rt.share(rt.deref(val)));
        return true;
    });
    reg("defined", function (name) {
        const n = rt.toStr(name).replace(/^\\/, "");
        if (n.includes("::")) {
            const [c, k] = n.split("::");
            const cls = rt.resolveClass(c, null, null, true);
            return !!(cls && cls.consts.has(k));
        }
        return rt.consts.has(n);
    });
    reg("assert", function (assertion, description) {
        if (rt.truthy(assertion)) return true;
        if (description && description.__php === 2) throw description;
        rt.throwError("AssertionError", description !== undefined && description !== null ? rt.toStr(description) : "assert() failed");
    });
    reg("constant", function (name) {
        const n = rt.toStr(name).replace(/^\\/, "");
        if (n.includes("::")) {
            const [c, k] = n.split("::");
            return R.staticConst(c, k, rt.curScopeCls, rt.curScopeCls);
        }
        return R.getConst(n, null);
    });

    // ---- var_dump / print_r / var_export / serialize / unserialize ----
    // Arrays and objects that are being printed, to stop at a cycle.
    const dumpStack = [];
    // Visibility (0 public, 1 protected, 2 private), name and owner class of a property key.
    function propInfo(obj, k) {
        if (k.charCodeAt(0) === 0) {
            const e = k.lastIndexOf("\0");
            return { vis: 2, name: k.slice(e + 1), cls: rt.shownClass(k.slice(1, e)) };
        }
        const pm = obj.cls.props.get(k);
        return { vis: pm !== undefined ? pm.vis : 0, name: k, cls: "" };
    }
    function formatVarDump(v, indent) {
        const pad = " ".repeat(indent);
        const lead = indent > 0 && rt.isRef(v) && v.n > 1 ? pad + "&" : pad;
        v = rt.deref(v);
        if (v === null || v === undefined) return lead + "NULL\n";
        if (typeof v === "boolean") return lead + "bool(" + (v ? "true" : "false") + ")\n";
        if (typeof v === "bigint") return lead + "int(" + v.toString() + ")\n";
        if (typeof v === "number") return lead + "float(" + rt.formatFloatRepr(v) + ")\n";
        if (typeof v === "string") return lead + "string(" + v.length + ') "' + v + '"\n';
        if (v.__php === 1) {
            if (dumpStack.includes(v)) return pad + "*RECURSION*\n";
            dumpStack.push(v);
            let out = lead + "array(" + v.m.size + ") {\n";
            for (const [k, val] of v.m) {
                const ks = typeof k === "bigint" ? k.toString() : ('"' + k + '"');
                out += pad + "  [" + ks + "]=>\n" + formatVarDump(val, indent + 2);
            }
            dumpStack.pop();
            return out + pad + "}\n";
        }
        if (v.__php === 2) {
            if (v.enumCase !== undefined) {
                return lead + "enum(" + rt.shownClass(v.cls.name) + "::" + v.enumCase + ")\n";
            }
            if (dumpStack.includes(v)) return pad + "*RECURSION*\n";
            dumpStack.push(v);
            const props = rt.shown(v, true);
            const pkeys = props === v.props ? rt.propKeys(v, true) : Object.keys(props);
            let n = 0, body = "";
            for (let i = 0; i < pkeys.length; i++) {
                const k = pkeys[i], val = props[k], pi = propInfo(v, k);
                body += pad + '  ["' + pi.name + '"' + (pi.vis === 2 ? ':"' + pi.cls + '":private' : pi.vis === 1 ? ":protected" : "") + "]=>\n";
                if (val === undefined) {
                    body += pad + "  uninitialized(" + v.cls.props.get(k).ty + ")\n";
                } else {
                    n++;
                    body += formatVarDump(val, indent + 2);
                }
            }
            dumpStack.pop();
            return lead + "object(" + rt.shownClass(v.cls.name) + ")#" + v.id + " (" + n + ") {\n" + body + pad + "}\n";
        }
        if (v.__php === 4) return lead + "resource(" + (v.id || 1) + ") of type (" + (v.closed ? "Unknown" : v.type || "stream") + ")\n";
        return lead + "object(Closure)#1 (0) {\n" + pad + "}\n";
    }
    reg("var_dump", function () {
        for (let i = 0; i < arguments.length; i++) rt.echoStr(formatVarDump(arguments[i], 0));
        return null;
    });

    function formatPrintR(v, indent) {
        v = rt.deref(v);
        if (v === null || v === undefined || v === false) return "";
        if (v === true) return "1";
        if (typeof v === "bigint") return v.toString();
        if (typeof v === "number") return rt.formatFloat(v);
        if (typeof v === "string") return v;
        const pad = " ".repeat(indent);
        if (v.__php === 1) {
            if (dumpStack.includes(v)) return "Array\n *RECURSION*";
            dumpStack.push(v);
            let out = "Array\n" + pad + "(\n";
            for (const [k, val] of v.m) {
                out += pad + "    [" + String(k) + "] => " + formatPrintR(val, indent + 8) + "\n";
            }
            dumpStack.pop();
            return out + pad + ")\n";
        }
        if (v.__php === 2) {
            const head = rt.shownClass(v.cls.name) + (v.enumCase === undefined ? " Object\n" : v.cls.backingType ? " Enum:" + v.cls.backingType + "\n" : " Enum\n");
            if (dumpStack.includes(v)) return head + " *RECURSION*";
            dumpStack.push(v);
            let out = head + pad + "(\n";
            const props = rt.shown(v, true);
            const pkeys = props === v.props ? rt.propKeys(v) : Object.keys(props);
            for (let i = 0; i < pkeys.length; i++) {
                const pi = propInfo(v, pkeys[i]);
                const label = pi.name + (pi.vis === 2 ? ":" + pi.cls + ":private" : pi.vis === 1 ? ":protected" : "");
                out += pad + "    [" + label + "] => " + formatPrintR(props[pkeys[i]], indent + 8) + "\n";
            }
            dumpStack.pop();
            return out + pad + ")\n";
        }
        if (v.__php === 4) return rt.toStr(v);
        return "Closure Object\n" + pad + "(\n" + pad + ")\n";
    }
    reg("print_r", function (v, ret) {
        const s = formatPrintR(v, 0);
        if (ret !== undefined && rt.truthy(ret)) return s;
        rt.echoStr(s);
        return true;
    });

    function formatVarExport(v, indent) {
        v = rt.deref(v);
        if (v === null || v === undefined) return "NULL";
        if (typeof v === "boolean") return v ? "true" : "false";
        // -9223372036854775808 is not a valid int literal.
        if (typeof v === "bigint") return v === rt.I64_MIN ? "-9223372036854775807-1" : v.toString();
        if (typeof v === "number") {
            const s = rt.formatFloatRepr(v);
            return /[.EN]/.test(s) ? s : s + ".0";
        }
        if (typeof v === "string") {
            const s = "'" + v.replace(/\\/g, "\\\\").replace(/'/g, "\\'") + "'";
            return s.includes("\0") ? s.replace(/\0/g, "' . \"\\0\" . '") : s;
        }
        const pad = " ".repeat(indent);
        // Arrays and objects inside another value start on their own line.
        const lead = dumpStack.length > 0 ? "\n" + pad : "";
        if (dumpStack.includes(v)) return "NULL";
        if (v.__php === 1) {
            dumpStack.push(v);
            let out = lead + "array (\n";
            for (const [k, val] of v.m) {
                const ks = typeof k === "bigint" ? k.toString() : formatVarExport(k, 0);
                out += pad + "  " + ks + " => " + formatVarExport(val, indent + 2) + ",\n";
            }
            dumpStack.pop();
            return out + pad + ")";
        }
        if (v.__php === 2) {
            if (v.enumCase !== undefined) return lead + "\\" + v.cls.name + "::" + v.enumCase;
            dumpStack.push(v);
            const std = v.cls.canon === "stdclass";
            let out = lead + (std ? "(object) array(\n" : "\\" + v.cls.name + "::__set_state(array(\n");
            const props = rt.shown(v, false);
            if (props !== v.props && props.__php === 1) {
                for (const [k, val] of props.m) out += pad + "   " + formatVarExport(k, 0) + " => " + formatVarExport(val, indent + 2) + ",\n";
            } else {
                const pkeys = props === v.props ? rt.propKeys(v) : Object.keys(props);
                for (let i = 0; i < pkeys.length; i++) {
                    out += pad + "   " + formatVarExport(propInfo(v, pkeys[i]).name, 0) + " => " + formatVarExport(props[pkeys[i]], indent + 2) + ",\n";
                }
            }
            dumpStack.pop();
            return out + pad + (std ? ")" : "))");
        }
        return v.__php === 3 ? lead + "\\Closure::__set_state(array(\n" + pad + "))" : "NULL";
    }
    reg("var_export", function (v, ret) {
        const s = formatVarExport(v, 0);
        if (ret !== undefined && rt.truthy(ret)) return s;
        rt.echoStr(s);
        return null;
    });

    function phpSerialize(root) {
        // Every value has a number; a repeated object or reference is written as the number of
        // its first occurrence. Array keys and property names do not count.
        const seen = new Map();
        let count = 0;
        function str(s) { return "s:" + s.length + ':"' + s + '";'; }
        function entries(m) {
            let out = "";
            for (const [k, val] of m) out += (typeof k === "bigint" ? "i:" + k + ";" : str(k)) + ser(val);
            return out;
        }
        function ser(v) {
            count++;
            if (v !== null && typeof v === "object" && v.__php === 5) {
                const cell = v;
                v = v.v;
                if (v === null || typeof v !== "object" || v.__php !== 2) {
                    const at = seen.get(cell);
                    if (at !== undefined) { count--; return "R:" + at + ";"; }
                    seen.set(cell, count);
                }
            }
            if (v === null || v === undefined) return "N;";
            if (typeof v === "boolean") return "b:" + (v ? "1" : "0") + ";";
            if (typeof v === "bigint") return "i:" + v.toString() + ";";
            if (typeof v === "number") return "d:" + rt.formatFloatRepr(v) + ";";
            if (typeof v === "string") return str(v);
            if (v.__php === 1) return "a:" + v.m.size + ":{" + entries(v.m) + "}";
            if (v.__php === 2) {
                const at = seen.get(v);
                if (at !== undefined) return "r:" + at + ";";
                seen.set(v, count);
                const cn = v.cls.name;
                if (v.enumCase !== undefined) return "E:" + (cn.length + 1 + v.enumCase.length) + ':"' + cn + ":" + v.enumCase + '";';
                const head = "O:" + cn.length + ':"' + cn + '":';
                const sm = rt.findMethod(v.cls, "__serialize");
                if (sm) {
                    const data = rt.deref(rt.invokeMethod(v, sm, [], null, v.cls, v.cls, false));
                    if (!data || data.__php !== 1) rt.throwError("TypeError", cn + "::__serialize() must return an array");
                    return head + data.m.size + ":{" + entries(data.m) + "}";
                }
                if (v.cls.canon === "generator" || v.cls.canon.includes("@anonymous")) {
                    rt.throwError("Exception", "Serialization of '" + cn.split("\0")[0] + "' is not allowed");
                }
                const props = rt.shown(v, false);
                let pkeys = props === v.props ? rt.propKeys(v) : Object.keys(props);
                const slm = rt.findMethod(v.cls, "__sleep");
                if (slm) {
                    const names = rt.deref(rt.invokeMethod(v, slm, [], null, v.cls, v.cls, false));
                    pkeys = [];
                    if (names && names.__php === 1) {
                        for (const nv of names.m.values()) {
                            const n = rt.toStr(nv), priv = "\0" + cn + "\0" + n;
                            const k = props[priv] !== undefined ? priv : n;
                            if (props[k] !== undefined) pkeys.push(k);
                        }
                    }
                }
                let out = head + pkeys.length + ":{";
                for (let i = 0; i < pkeys.length; i++) {
                    const k = pkeys[i];
                    out += str(propInfo(v, k).vis === 1 ? "\0*\0" + k : k) + ser(props[k]);
                }
                return out + "}";
            }
            if (v.__php === 3) rt.throwError("Exception", "Serialization of 'Closure' is not allowed");
            return "i:0;";
        }
        return ser(root);
    }
    const BAD_SERIAL = {}; // thrown inside phpUnserialize for malformed input
    function phpUnserialize(s) {
        let p = 0;
        const slots = [null]; // value number -> function that returns a reference to the value
        const wakeups = [];
        function expect(t) {
            if (!s.startsWith(t, p)) throw BAD_SERIAL;
            p += t.length;
        }
        function readUntil(ch, re) {
            const i = s.indexOf(ch, p);
            if (i < 0) throw BAD_SERIAL;
            const r = s.slice(p, i);
            if (!re.test(r)) throw BAD_SERIAL;
            p = i + 1;
            return r;
        }
        function size(ch) { return Number(readUntil(ch, /^\d+$/)); }
        function quoted(len) {
            expect('"');
            const r = s.slice(p, p + len);
            p += len;
            expect('"');
            return r;
        }
        function key() {
            const k = s[p] === "i" || s[p] === "s" ? value(null) : undefined;
            if (k === undefined) throw BAD_SERIAL;
            return k;
        }
        // `slot` makes the place of the value a reference; null for keys, which have no number.
        function value(slot) {
            const t = s[p++];
            if (slot !== null && t !== "R") slots.push(slot);
            if (t === "N") { expect(";"); return null; }
            expect(":");
            if (t === "b") return readUntil(";", /^[01]$/) === "1";
            if (t === "i") return BigInt(readUntil(";", /^[+-]?\d+$/));
            if (t === "d") {
                const d = readUntil(";", /^([+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?|-?INF|NAN)$/);
                return d === "INF" ? Infinity : d === "-INF" ? -Infinity : d === "NAN" ? NaN : Number(d);
            }
            if (t === "s") {
                const r = quoted(size(":"));
                expect(";");
                return r;
            }
            if (t === "a") {
                const n = size(":");
                expect("{");
                const arr = rt.makeArr();
                items(n, arr);
                expect("}");
                return arr;
            }
            if (t === "E") {
                const id = quoted(size(":")).split(":");
                expect(";");
                const ec = rt.resolveClass(id[0], null, null, true);
                const item = ec ? ec.consts.get(id[1]) : undefined;
                if (item === undefined || !item.isEnumCase) throw BAD_SERIAL;
                return rt.constVal(item, id[1]);
            }
            if (t === "r" || t === "R") {
                const at = slots[size(";")];
                if (at === undefined || at === null) throw BAD_SERIAL;
                const cell = at();
                return t === "R" ? cell : cell.v;
            }
            if (t === "O") {
                const cname = quoted(size(":"));
                expect(":");
                const n = size(":");
                expect("{");
                const cls = rt.resolveClass(cname, null, null, true);
                const obj = rt.allocInstance(cls || rt.classes.get("stdclass"));
                if (!cls) obj.props["__PHP_Incomplete_Class_Name"] = cname;
                if (slot !== null) slots[slots.length - 1] = function () { return { v: obj }; };
                const um = cls ? rt.findMethod(cls, "__unserialize") : null;
                if (um) {
                    const data = rt.makeArr();
                    items(n, data);
                    wakeups.push([obj, um, [data]]);
                } else {
                    for (let i = 0; i < n; i++) {
                        const k = propKey(obj, rt.toStr(key()));
                        obj.props[k] = null;
                        const v = value(function () { return refSlot(obj.props, k, obj); });
                        obj.props[k] = v;
                        if (rt.isRef(v)) { rt.hold(v); rt.dropViews(obj); }
                        if (obj.readonlyInit) obj.readonlyInit.add(k);
                    }
                    const wm = cls ? rt.findMethod(cls, "__wakeup") : null;
                    if (wm) wakeups.push([obj, wm, []]);
                }
                expect("}");
                return obj;
            }
            throw BAD_SERIAL;
        }
        function items(n, arr) {
            for (let i = 0; i < n; i++) {
                const k = rt.arrKey(key());
                const v = value(function () {
                    let cell = arr.m.get(k);
                    if (!rt.isRef(cell)) {
                        cell = rt.mkRef(cell);
                        arr.m.set(k, cell);
                        arr.hasRefs = true; arr._e = null;
                    }
                    return cell;
                });
                if (rt.isRef(v)) {
                    rt.arrSetInPlace(arr, k, null);
                    arr.m.set(k, rt.hold(v));
                    arr.hasRefs = true; arr._e = null;
                } else {
                    rt.arrSetInPlace(arr, k, v);
                }
            }
        }
        function refSlot(props, k, obj) {
            let cell = props[k];
            if (!rt.isRef(cell)) {
                cell = rt.mkRef(cell);
                props[k] = cell;
                rt.dropViews(obj);
            }
            return cell;
        }
        // "\0*\0name" is protected and "\0Class\0name" private; find the slot in this class.
        function propKey(obj, k) {
            const n = rt.propName(k);
            if (obj.cls.props.has(k)) return k;
            if (obj.cls.props.has(n)) return n;
            const priv = "\0" + obj.cls.name + "\0" + n;
            return obj.cls.props.has(priv) ? priv : n;
        }
        let res;
        try {
            res = value(function () { return { v: res }; });
        } catch (e) {
            if (e === BAD_SERIAL) return false;
            throw e;
        }
        for (let i = 0; i < wakeups.length; i++) {
            const w = wakeups[i];
            rt.invokeMethod(w[0], w[1], w[2], null, w[0].cls, w[0].cls, false);
        }
        return rt.deref(res);
    }
    reg("serialize", phpSerialize);
    reg("unserialize", function (s) { return phpUnserialize(rt.toStr(s)); });

    // ---- Strings (60+ core PHP functions) ----
    reg("strlen", function (s) { return BigInt(rt.toStr(s).length); });
    reg("substr", function (s, offset, length) {
        s = rt.toStr(s);
        const n = s.length;
        let start = Number(rt.toInt(offset));
        if (start < 0) start = Math.max(0, n + start);
        if (start >= n) return "";
        if (length === undefined || rt.deref(length) === null) return s.slice(start);
        const len = Number(rt.toInt(length));
        if (len < 0) {
            const end = n + len;
            return end <= start ? "" : s.slice(start, end);
        }
        return s.slice(start, start + len);
    });
    reg("strpos", function (hay, needle, offset) {
        hay = rt.toStr(hay); needle = rt.toStr(needle);
        let off = offset !== undefined ? Number(rt.toInt(offset)) : 0;
        if (off < 0) off = Math.max(0, hay.length + off);
        const i = hay.indexOf(needle, off);
        return i < 0 ? false : BigInt(i);
    });
    reg("stripos", function (hay, needle, offset) {
        hay = rt.asciiLower(rt.toStr(hay)); needle = rt.asciiLower(rt.toStr(needle));
        let off = offset !== undefined ? Number(rt.toInt(offset)) : 0;
        if (off < 0) off = Math.max(0, hay.length + off);
        const i = hay.indexOf(needle, off);
        return i < 0 ? false : BigInt(i);
    });
    reg("strrpos", function (hay, needle, offset) {
        hay = rt.toStr(hay); needle = rt.toStr(needle);
        let off = offset !== undefined ? Number(rt.toInt(offset)) : 0;
        let i;
        if (off < 0) {
            const limit = hay.length + off;
            i = limit < 0 ? -1 : hay.lastIndexOf(needle, limit);
        } else {
            i = hay.lastIndexOf(needle);
            if (i < off) i = -1;
        }
        return i < 0 ? false : BigInt(i);
    });
    reg("str_contains", function (h, n) { return rt.toStr(h).includes(rt.toStr(n)); });
    reg("str_starts_with", function (h, n) { return rt.toStr(h).startsWith(rt.toStr(n)); });
    reg("str_ends_with", function (h, n) { return rt.toStr(h).endsWith(rt.toStr(n)); });

    // `rep` is text: a `$` in it is not one of replaceAll's patterns. The
    // result is measured before it is built, which split and join cannot do.
    function strReplaceOneFast(out, needle, rep) {
        if (needle.length === 0) return out;
        if (out.indexOf(needle) < 0) return out;
        return out.replaceAll(needle, rep.indexOf("$") < 0 ? rep : rep.replaceAll("$", "$$$$"));
    }
    function countText(text, needle) {
        let n = 0;
        for (let i = text.indexOf(needle); i >= 0; i = text.indexOf(needle, i + needle.length)) n++;
        return n;
    }
    function strReplaceImpl(search, replace, subject, ci, countRef) {
        search = rt.deref(search); replace = rt.deref(replace); subject = rt.deref(subject);
        // Fast path: case-sensitive without &$count on string subject (99% of calls!)
        if (!ci && !countRef && typeof subject === "string") {
            if (typeof search === "string" && typeof replace === "string") {
                return strReplaceOneFast(subject, search, replace);
            }
            if (search && search.__php === 1 && replace && replace.__php === 1) {
                let out = subject;
                const rIter = replace.m.values();
                for (const sv of search.m.values()) {
                    const needle = typeof sv === "string" ? sv : rt.toStr(sv);
                    const rvStep = rIter.next();
                    const rv = rvStep.done ? "" : rvStep.value;
                    const rep = typeof rv === "string" ? rv : rt.toStr(rv);
                    out = strReplaceOneFast(out, needle, rep);
                }
                return out;
            }
            if (search && search.__php === 1 && typeof replace === "string") {
                let out = subject;
                for (const sv of search.m.values()) {
                    const needle = typeof sv === "string" ? sv : rt.toStr(sv);
                    out = strReplaceOneFast(out, needle, replace);
                }
                return out;
            }
        }
        let total = 0;
        const sArr = search && search.__php === 1 ? Array.from(search.m.values()) : [search];
        const rIsArr = replace && replace.__php === 1;
        const rArr = rIsArr ? Array.from(replace.m.values()) : sArr.map(() => replace);
        function repOne(subj) {
            let out = typeof subj === "string" ? subj : rt.toStr(subj);
            for (let i = 0; i < sArr.length; i++) {
                const needle = rt.toStr(sArr[i]);
                if (needle.length === 0) continue;
                const rep = i < rArr.length ? rt.toStr(rArr[i]) : (rArr.length === 1 && !rIsArr ? rt.toStr(rArr[0]) : "");
                if (!ci) {
                    if (countRef) total += countText(out, needle);
                    out = strReplaceOneFast(out, needle, rep);
                } else {
                    const low = rt.asciiLower(out), nlow = rt.asciiLower(needle);
                    let res = "", pos = 0;
                    for (;;) {
                        const idx = low.indexOf(nlow, pos);
                        if (idx < 0) { res += out.slice(pos); break; }
                        res += out.slice(pos, idx) + rep;
                        pos = idx + needle.length;
                        total++;
                    }
                    out = res;
                }
            }
            return out;
        }
        let result;
        if (subject && subject.__php === 1) {
            result = rt.makeArr();
            for (const [k, sv] of subject.m) {
                const v = rt.deref(sv);
                rt.arrSetInPlace(result, k, v !== null && typeof v === "object" ? v : repOne(v));
            }
        } else {
            result = repOne(subject);
        }
        if (countRef && rt.isRef(countRef)) countRef.v = BigInt(total);
        return result;
    }
    reg("str_replace", function (s, r, subj, cnt) {
        const fast = R.__nStrRep(s, r, subj, cnt);
        if (fast !== undefined) return fast;
        return strReplaceImpl(s, r, subj, false, cnt);
    }, 8);
    reg("str_ireplace", function (s, r, subj, cnt) { return strReplaceImpl(s, r, subj, true, cnt); }, 8);

    // An immediately consumed, by-value foreach only needs the packed values.
    function splitValues(sep, str) {
        if (sep.length === 0) rt.throwError("ValueError", "explode(): Argument #1 ($separator) must not be empty");
        return str.split(sep);
    }
    R.explodeValues = function (sep, str) {
        return splitValues(rt.toStr(sep), rt.toStr(str));
    };
    reg("explode", function (sep, str, limit) {
        sep = rt.toStr(sep); str = rt.toStr(str);
        const parts = splitValues(sep, str);
        const out = rt.makeArr();
        if (limit === undefined) {
            for (const p of parts) rt.arrPushInPlace(out, p);
            return out;
        }
        const lim = Number(rt.toInt(limit));
        if (lim > 0) {
            if (parts.length <= lim) { for (const p of parts) rt.arrPushInPlace(out, p); }
            else {
                for (let i = 0; i < lim - 1; i++) rt.arrPushInPlace(out, parts[i]);
                rt.arrPushInPlace(out, parts.slice(lim - 1).join(sep));
            }
        } else if (lim < 0) {
            const take = Math.max(0, parts.length + lim);
            for (let i = 0; i < take; i++) rt.arrPushInPlace(out, parts[i]);
        } else {
            rt.arrPushInPlace(out, str);
        }
        return out;
    });
    for (const fname of ["implode", "join"]) reg(fname, function (a, b) {
        let sep = "", arr = b === undefined ? null : rt.deref(b);
        a = rt.deref(a);
        if (arr !== null) {
            if (arr.__php !== 1) rt.badArg(fname, 2, "?array", arr);
            if (a !== null && a.__php === 1) rt.badArg(fname, 1, "string", a);
            sep = rt.toStr(a);
        } else if (a !== null && a.__php === 1) {
            arr = a;
        } else {
            rt.throwError("TypeError", fname + "(): If argument #1 ($separator) is of type string, argument #2 ($array) must be of type array, null given");
        }
        const parts = [];
        for (const v of arr.m.values()) parts.push(rt.toStr(v));
        return parts.join(sep);
    });

    function expandTrimChars(chars) {
        const set = new Set();
        for (let i = 0; i < chars.length; i++) {
            if (i + 3 < chars.length && chars[i + 1] === "." && chars[i + 2] === ".") {
                const a = chars.charCodeAt(i), b = chars.charCodeAt(i + 3);
                for (let c = a; c <= b; c++) set.add(c);
                i += 3;
            } else {
                set.add(chars.charCodeAt(i));
            }
        }
        return set;
    }
    const DEFAULT_TRIM = expandTrimChars(" \t\n\r\0\x0B");
    let lastMask, lastTrim;
    function doTrim(s, chars, left, right) {
        s = rt.toStr(s);
        let set = DEFAULT_TRIM;
        if (chars !== undefined) {
            const mask = rt.toStr(chars);
            if (mask.length > 256) set = expandTrimChars(mask);
            else {
                if (mask !== lastMask) {
                    lastTrim = expandTrimChars(mask);
                    lastMask = mask;
                }
                set = lastTrim;
            }
        }
        let i = 0, j = s.length;
        if (left) while (i < j && set.has(s.charCodeAt(i))) i++;
        if (right) while (j > i && set.has(s.charCodeAt(j - 1))) j--;
        return i === 0 && j === s.length ? s : s.slice(i, j);
    }
    R.trim = function (s, c) { return doTrim(s, c, true, true); };
    reg("trim", R.trim);
    reg("ltrim", function (s, c) { return doTrim(s, c, true, false); });
    reg("rtrim", function (s, c) { return doTrim(s, c, false, true); });
    reg("chop", function (s, c) { return doTrim(s, c, false, true); });

    reg("strtolower", function (s) {
        s = rt.toStr(s);
        // PHP folds ASCII bytes only. Keep the byte-wise path for other inputs.
        if (!/[^\x00-\x7f]/.test(s)) return s.toLowerCase();
        let out = "";
        for (let i = 0; i < s.length; i++) {
            const c = s.charCodeAt(i);
            out += (c >= 65 && c <= 90) ? String.fromCharCode(c + 32) : s[i];
        }
        return out;
    });
    reg("strtoupper", function (s) {
        s = rt.toStr(s);
        // PHP folds ASCII bytes only. Keep the byte-wise path for other inputs.
        if (!/[^\x00-\x7f]/.test(s)) return s.toUpperCase();
        let out = "";
        for (let i = 0; i < s.length; i++) {
            const c = s.charCodeAt(i);
            out += (c >= 97 && c <= 122) ? String.fromCharCode(c - 32) : s[i];
        }
        return out;
    });
    reg("ucfirst", function (s) {
        s = rt.toStr(s);
        if (!s.length) return "";
        const c = s.charCodeAt(0);
        return (c >= 97 && c <= 122 ? String.fromCharCode(c - 32) : s[0]) + s.slice(1);
    });
    reg("lcfirst", function (s) {
        s = rt.toStr(s);
        if (!s.length) return "";
        const c = s.charCodeAt(0);
        return (c >= 65 && c <= 90 ? String.fromCharCode(c + 32) : s[0]) + s.slice(1);
    });
    reg("ucwords", function (s, seps) {
        s = rt.toStr(s);
        const delims = new Set((seps === undefined ? " \t\r\n\f\v" : rt.toStr(seps)).split(""));
        let out = "", cap = true;
        for (let i = 0; i < s.length; i++) {
            const ch = s[i];
            if (delims.has(ch)) { out += ch; cap = true; }
            else if (cap) {
                const c = ch.charCodeAt(0);
                out += (c >= 97 && c <= 122) ? String.fromCharCode(c - 32) : ch;
                cap = false;
            } else out += ch;
        }
        return out;
    });
    reg("str_repeat", function (s, n) {
        const t = Number(rt.toInt(n));
        if (t < 0) rt.throwError("ValueError", "str_repeat(): Argument #2 ($times) must be greater than or equal to 0");
        return rt.toStr(s).repeat(t);
    });
    reg("str_pad", function (s, len, pad, type) {
        s = rt.toStr(s);
        const target = Number(rt.toInt(len));
        if (target <= s.length) return s;
        const p = pad === undefined ? " " : rt.toStr(pad);
        if (p.length === 0) rt.throwError("ValueError", "str_pad(): Argument #3 ($pad_string) must not be empty");
        const mode = type === undefined ? 1 : Number(rt.toInt(type));
        const need = target - s.length;
        const fill = function (n) { return p.repeat(Math.ceil(n / p.length)).slice(0, n); };
        if (mode === 0) return fill(need) + s;
        if (mode === 2) { const l = Math.floor(need / 2); return fill(l) + s + fill(need - l); }
        return s + fill(need);
    });
    reg("str_split", function (s, len) {
        s = rt.toStr(s);
        const n = len === undefined ? 1 : Number(rt.toInt(len));
        if (n < 1) rt.throwError("ValueError", "str_split(): Argument #2 ($length) must be greater than 0");
        const out = rt.makeArr();
        for (let i = 0; i < s.length; i += n) rt.arrPushInPlace(out, s.slice(i, i + n));
        return out;
    });
    reg("strrev", function (s) { return rt.toStr(s).split("").reverse().join(""); });
    reg("substr_count", function (h, n, off, len) {
        h = rt.toStr(h); n = rt.toStr(n);
        if (n.length === 0) rt.throwError("ValueError", "substr_count(): Argument #2 ($needle) must not be empty");
        const sub = off !== undefined ? rt.funcs.get("substr").builtin(h, off, len) : h;
        let c = 0n, pos = 0;
        for (;;) { const i = sub.indexOf(n, pos); if (i < 0) break; c++; pos = i + n.length; }
        return c;
    });
    reg("strcmp", function (a, b) { a = rt.toStr(a); b = rt.toStr(b); return a < b ? -1n : a > b ? 1n : 0n; });
    reg("strcasecmp", function (a, b) { a = rt.asciiLower(rt.toStr(a)); b = rt.asciiLower(rt.toStr(b)); return a < b ? -1n : a > b ? 1n : 0n; });
    reg("strncmp", function (a, b, n) { const k = Number(rt.toInt(n)); a = rt.toStr(a).slice(0, k); b = rt.toStr(b).slice(0, k); return a < b ? -1n : a > b ? 1n : 0n; });
    reg("strstr", function (h, n, before) {
        h = rt.toStr(h); n = rt.toStr(n);
        const i = h.indexOf(n);
        if (i < 0) return false;
        return (before && rt.truthy(before)) ? h.slice(0, i) : h.slice(i);
    });
    reg("strrchr", function (h, n) {
        h = rt.toStr(h); n = rt.toStr(n);
        if (!n.length) return false;
        const i = h.lastIndexOf(n[0]);
        return i < 0 ? false : h.slice(i);
    });
    reg("ord", function (s) { s = rt.toStr(s); return s.length ? BigInt(s.charCodeAt(0) & 0xFF) : 0n; });
    reg("chr", function (c) { return String.fromCharCode(Number(rt.toInt(c) & 0xFFn)); });
    reg("bin2hex", function (s) {
        s = rt.toStr(s);
        let out = "";
        for (let i = 0; i < s.length; i++) out += (s.charCodeAt(i) & 0xFF).toString(16).padStart(2, "0");
        return out;
    });
    reg("hex2bin", function (s) {
        s = rt.toStr(s);
        if (s.length % 2 !== 0) return false;
        let out = "";
        for (let i = 0; i < s.length; i += 2) {
            const v = parseInt(s.slice(i, i + 2), 16);
            if (Number.isNaN(v)) return false;
            out += String.fromCharCode(v);
        }
        return out;
    });

    // Base64 (binary-safe over byte-strings)
    const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    reg("base64_encode", function (s) {
        s = rt.toStr(s);
        let out = "";
        for (let i = 0; i < s.length; i += 3) {
            const a = s.charCodeAt(i) & 0xFF;
            const b = i + 1 < s.length ? s.charCodeAt(i + 1) & 0xFF : 0;
            const c = i + 2 < s.length ? s.charCodeAt(i + 2) & 0xFF : 0;
            out += B64[a >> 2] + B64[((a & 3) << 4) | (b >> 4)]
                + (i + 1 < s.length ? B64[((b & 15) << 2) | (c >> 6)] : "=")
                + (i + 2 < s.length ? B64[c & 63] : "=");
        }
        return out;
    });
    reg("base64_decode", function (s, strict) {
        s = rt.toStr(s).replace(/[\r\n\t ]+/g, "");
        const st = strict !== undefined && rt.truthy(strict);
        let out = "", buf = 0, bits = 0;
        for (let i = 0; i < s.length; i++) {
            const ch = s[i];
            if (ch === "=") break;
            const v = B64.indexOf(ch);
            if (v < 0) { if (st) return false; continue; }
            buf = (buf << 6) | v;
            bits += 6;
            if (bits >= 8) {
                bits -= 8;
                out += String.fromCharCode((buf >> bits) & 0xFF);
            }
        }
        return out;
    });

    // URL encoding & query strings
    reg("nl2br", function (s, xhtml) {
        const br = (xhtml === undefined || rt.truthy(xhtml)) ? "<br />" : "<br>";
        return rt.toStr(s).replace(/\r\n|\n\r|\r|\n/g, m => br + m);
    });

    function rawUrlEncode(s) {
        s = rt.toStr(s);
        let out = "";
        for (let i = 0; i < s.length; i++) {
            const c = s.charCodeAt(i) & 0xFF;
            if ((c >= 65 && c <= 90) || (c >= 97 && c <= 122) || (c >= 48 && c <= 57) || c === 45 || c === 95 || c === 46 || c === 126) {
                out += String.fromCharCode(c);
            } else {
                out += "%" + c.toString(16).toUpperCase().padStart(2, "0");
            }
        }
        return out;
    }
    function rawUrlDecode(s) {
        return rt.toStr(s).replace(/%([0-9A-Fa-f]{2})/g, (_, hex) => String.fromCharCode(parseInt(hex, 16)));
    }
    reg("rawurlencode", rawUrlEncode);
    reg("rawurldecode", rawUrlDecode);
    reg("urlencode", function (s) { return rawUrlEncode(s).replace(/%20/g, "+"); });
    reg("urldecode", function (s) { return rawUrlDecode(rt.toStr(s).replace(/\+/g, " ")); });
    rt.urlDecode = function (s) { return rawUrlDecode(String(s).replace(/\+/g, " ")); };

    function buildQueryPairs(val, prefix, out) {
        val = rt.deref(val);
        if (val && val.__php === 1) {
            for (const [k, v] of val.m) {
                const key = prefix ? (prefix + "[" + String(k) + "]") : String(k);
                buildQueryPairs(v, key, out);
            }
        } else if (val !== null && val !== undefined) {
            const sv = typeof val === "boolean" ? (val ? "1" : "0") : rt.toStr(val);
            out.push(rawUrlEncode(prefix).replace(/%20/g, "+") + "=" + rawUrlEncode(sv).replace(/%20/g, "+"));
        }
    }
    reg("http_build_query", function (data, numPfx, argSep) {
        const out = [];
        const sep = argSep === undefined ? "&" : rt.toStr(argSep);
        const a = rt.toArray(data);
        for (const [k, v] of a.m) {
            const pfx = (typeof k === "bigint" && numPfx !== undefined) ? (rt.toStr(numPfx) + k.toString()) : String(k);
            buildQueryPairs(v, pfx, out);
        }
        return out.join(sep);
    });

    function parseQueryString(qs) {
        const out = rt.makeArr();
        if (!qs) return out;
        const parts = qs.split("&");
        for (let i = 0; i < parts.length; i++) {
            if (!parts[i]) continue;
            const eq = parts[i].indexOf("=");
            const rawK = eq >= 0 ? parts[i].slice(0, eq) : parts[i];
            const rawV = eq >= 0 ? parts[i].slice(eq + 1) : "";
            const k = rt.urlDecode(rawK);
            const v = rt.urlDecode(rawV);
            const br = k.indexOf("[");
            if (br > 0 && k.endsWith("]")) {
                const base = k.slice(0, br);
                const inner = k.slice(br + 1, -1);
                const keys = [base, inner === "" ? undefined : inner];
                const updated = R.idxSetPath(out, keys, v);
                out.m = updated.m; out.next = updated.next;
            } else {
                rt.arrSetInPlace(out, k, v);
            }
        }
        return out;
    }
    rt.parseQueryString = parseQueryString;
    reg("parse_str", function (qs, resRef) {
        const parsed = parseQueryString(rt.toStr(qs));
        if (resRef && rt.isRef(resRef)) resRef.v = parsed;
        return null;
    }, 2);

    reg("parse_url", function (url, comp) {
        url = rt.toStr(url);
        const res = rt.makeArr();
        const m = /^(?:([a-zA-Z][a-zA-Z0-9+.-]*):)?(?:\/\/(?:([^:@/?#]*)(?::([^@/?#]*))?@)?([^:/?#]*)(?::(\d+))?)?([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/.exec(url);
        if (!m) return false;
        const fields = [
            ["scheme", m[1]], ["host", m[4]], ["port", m[5] !== undefined ? BigInt(m[5]) : undefined],
            ["user", m[2]], ["pass", m[3]], ["path", m[6] || undefined],
            ["query", m[7]], ["fragment", m[8]]
        ];
        if (comp !== undefined && comp !== null) {
            const idx = Number(rt.toInt(comp));
            if (idx >= 0 && idx < fields.length) return fields[idx][1] === undefined ? null : fields[idx][1];
            return null;
        }
        for (const [k, v] of fields) if (v !== undefined) rt.arrSetInPlace(res, k, v);
        return res;
    });

    // sprintf / printf / vsprintf / number_format
    // %e, %f and %g of a float, without padding. The sign of -0.0 only shows with %g.
    function formatFloatSpec(f, spec, prec) {
        if (f !== f) return "NaN";
        if (!Number.isFinite(f)) return f < 0 ? "-INF" : "INF";
        if (spec === "f" || spec === "F") return rt.fixedHalfEven(f === 0 ? 0 : f, prec < 0 ? 6 : prec);
        if (spec === "e" || spec === "E") {
            const s = rt.expHalfEven(Math.abs(f), (prec < 0 ? 6 : prec) + 1);
            return (f < 0 ? "-" : "") + (spec === "E" ? s.toUpperCase() : s);
        }
        return rt.formatFloatG(f, prec < 0 ? 6 : prec === 0 ? 1 : prec, spec === "G" || spec === "H" ? "E" : "e");
    }
    function doVsprintf(fmt, args, isArray) {
        fmt = rt.toStr(fmt);
        const n = fmt.length;
        const fail = function (msg) { rt.throwError("ValueError", msg); };
        let out = "", at = 0, idx = 0, missing = 0;
        const take = function (k) {
            if (k < args.length) return args[k];
            if (k >= missing) missing = k + 1;
            return null;
        };
        const digits = function () {
            const from = at;
            while (at < n && fmt.charCodeAt(at) >= 48 && fmt.charCodeAt(at) <= 57) at++;
            return Number(fmt.slice(from, at));
        };
        for (;;) {
            const p = fmt.indexOf("%", at);
            if (p < 0) { out += at === 0 ? fmt : fmt.slice(at); break; }
            if (p > at) out += fmt.slice(at, p);
            at = p + 1;
            let c = fmt[at];
            if (c === "%") { out += "%"; at++; continue; }
            let pos = -1, left = false, plus = false, pad = " ", width = 0, prec = -1;
            if (c >= "0" && c <= "9") {
                const from = at, k = digits();
                if (fmt[at] === "$") {
                    if (k < 1 || k > 2147483646) fail("Argument number specifier must be greater than zero and less than 2147483647");
                    pos = k - 1;
                    at++;
                } else at = from;
            }
            for (;; at++) {
                c = fmt[at];
                if (c === "0" || c === " ") pad = c;
                else if (c === "-") left = true;
                else if (c === "+") plus = true;
                else if (c === "'") {
                    if (at + 1 >= n) fail("Missing padding character");
                    pad = fmt[++at];
                } else break;
            }
            if (c === "*") { at++; width = Number(rt.toInt(take(idx++))); }
            else width = digits();
            if (fmt[at] === ".") {
                at++;
                if (fmt[at] === "*") { at++; prec = Number(rt.toInt(take(idx++))); }
                else prec = digits();
            }
            if (fmt[at] === "l") at++;
            if (at >= n) fail("Missing format specifier at end of string");
            const spec = fmt[at++];
            if (spec === "%") { out += "%"; continue; }
            if ("sducoxXbeEfFgGhH".indexOf(spec) < 0) fail('Unknown format specifier "' + spec + '"');
            const arg = take(pos >= 0 ? pos : idx++);
            let s, num = false;
            switch (spec) {
                case "s": s = rt.toStr(arg); if (prec >= 0) s = s.slice(0, prec); break;
                case "d": {
                    const v = rt.toInt(arg);
                    num = true;
                    if (left && pad === "0") pad = " ";
                    s = v < 0n ? v.toString() : (plus ? "+" : "") + v.toString();
                    break;
                }
                case "u": if (left && pad === "0") pad = " "; s = BigInt.asUintN(64, rt.toInt(arg)).toString(); break;
                case "x": s = BigInt.asUintN(64, rt.toInt(arg)).toString(16); break;
                case "X": s = BigInt.asUintN(64, rt.toInt(arg)).toString(16).toUpperCase(); break;
                case "o": s = BigInt.asUintN(64, rt.toInt(arg)).toString(8); break;
                case "b": s = BigInt.asUintN(64, rt.toInt(arg)).toString(2); break;
                case "c": out += String.fromCharCode(Number(rt.toInt(arg) & 0xFFn)); continue;
                default: {
                    const f = rt.toFloat(arg);
                    s = formatFloatSpec(f, spec, prec > 53 && "gGhH".indexOf(spec) >= 0 ? 53 : prec);
                    // INF and NaN take neither a sign nor padding.
                    if (!Number.isFinite(f)) { out += s; continue; }
                    num = true;
                    if (plus && s[0] !== "-") s = "+" + s;
                }
            }
            if (s.length < width) {
                const fill = pad.repeat(width - s.length);
                if (left) s += fill;
                else if (num && pad === "0" && (s[0] === "-" || s[0] === "+")) s = s[0] + fill + s.slice(1);
                else s = fill + s;
            }
            out += s;
        }
        if (missing > 0) {
            if (isArray) fail("The arguments array must contain " + missing + " items, " + args.length + " given");
            rt.throwError("ArgumentCountError", (missing + 1) + " arguments are required, " + (args.length + 1) + " given");
        }
        return out;
    }
    function restArgs(a) {
        const r = [];
        for (let i = 1; i < a.length; i++) r.push(a[i]);
        return r;
    }
    reg("sprintf", function (fmt) { return doVsprintf(fmt, restArgs(arguments), false); });
    reg("vsprintf", function (fmt, arr) { return doVsprintf(fmt, Array.from(rt.toArray(arr).m.values()), true); });
    reg("printf", function (fmt) { const s = doVsprintf(fmt, restArgs(arguments), false); rt.echoStr(s); return BigInt(s.length); });
    reg("vprintf", function (fmt, arr) { const s = doVsprintf(fmt, Array.from(rt.toArray(arr).m.values()), true); rt.echoStr(s); return BigInt(s.length); });
    reg("number_format", function (num, dec, decSep, thouSep) {
        num = numArg(num, "number_format", "num");
        let d = dec === undefined ? 0 : Number(rt.toInt(dec));
        const ds = decSep === undefined || rt.deref(decSep) === null ? "." : rt.toStr(decSep);
        const ts = thouSep === undefined || rt.deref(thouSep) === null ? "," : rt.toStr(thouSep);
        let s;
        if (typeof num === "bigint") {
            if (d < 0) {
                // Round half away from zero on the exact integer.
                const m = 10n ** BigInt(Math.min(-d, 30)), abs = num < 0n ? -num : num;
                const r = (abs + m / 2n) / m * m;
                num = num < 0n ? -r : r;
            }
            s = num.toString();
            if (d > 0) s += "." + "0".repeat(d);
        } else {
            num = rt.roundFloat(num, d, 1);
            if (!Number.isFinite(num)) return num !== num ? "nan" : num < 0 ? "-inf" : "inf";
            s = rt.fixedHalfEven(num === 0 ? 0 : num, Math.max(0, d));
        }
        if (d < 0) d = 0;
        let sign = "";
        if (s[0] === "-") { sign = "-"; s = s.slice(1); }
        const dot = s.indexOf(".");
        let int = dot < 0 ? s : s.slice(0, dot), grouped = "";
        while (int.length > 3) { grouped = ts + int.slice(-3) + grouped; int = int.slice(0, -3); }
        return sign + int + grouped + (dot < 0 ? "" : ds + s.slice(dot + 1));
    });

    // mbstring basics (UTF-8 aware over byte-strings!)
    reg("mb_strlen", function (s) { return BigInt(Array.from(rt.bytesToUtf8(rt.toStr(s))).length); });
    reg("mb_substr", function (s, start, len) {
        const cps = Array.from(rt.bytesToUtf8(rt.toStr(s)));
        let st = Number(rt.toInt(start));
        if (st < 0) st = Math.max(0, cps.length + st);
        if (len === undefined || rt.deref(len) === null) return rt.utf8ToBytes(cps.slice(st).join(""));
        const l = Number(rt.toInt(len));
        const end = l < 0 ? Math.max(st, cps.length + l) : st + l;
        return rt.utf8ToBytes(cps.slice(st, end).join(""));
    });
    reg("mb_strtolower", function (s) { return rt.utf8ToBytes(rt.bytesToUtf8(rt.toStr(s)).toLowerCase()); });
    reg("mb_strtoupper", function (s) { return rt.utf8ToBytes(rt.bytesToUtf8(rt.toStr(s)).toUpperCase()); });
    reg("mb_strpos", function (h, n, off) {
        const hu = Array.from(rt.bytesToUtf8(rt.toStr(h))), nu = Array.from(rt.bytesToUtf8(rt.toStr(n)));
        let o = off !== undefined ? Number(rt.toInt(off)) : 0;
        if (o < 0) o = Math.max(0, hu.length + o);
        const hs = hu.slice(o).join(""), ns = nu.join("");
        const idx = hs.indexOf(ns);
        if (idx < 0) return false;
        return BigInt(o + Array.from(hs.slice(0, idx)).length);
    });

    // ---- Math ----
    // The int or float value of an argument declared as int|float.
    function numArg(v, fn, name) {
        v = rt.deref(v);
        const n = rt.numOperand(v);
        if (n === undefined) rt.throwError("TypeError", fn + "(): Argument #1 ($" + name + ") must be of type int|float, " + rt.valueName(v) + " given");
        return n;
    }
    // The int value of an argument declared as int.
    function intArg(v, fn, n, name) {
        v = rt.deref(v);
        if (typeof v === "bigint") return v;
        if (v !== null && typeof v === "object" || (typeof v === "string" && rt.parseNumericString(v) === null && !/^\s*[+-]?\d/.test(v))) {
            rt.throwError("TypeError", fn + "(): Argument #" + n + " ($" + name + ") must be of type int, " + rt.valueName(v) + " given");
        }
        if (typeof v === "number" && !(v >= -9223372036854775808 && v < 9223372036854775808)) {
            rt.throwError("TypeError", fn + "(): Argument #" + n + " ($" + name + ") must be of type int, float given");
        }
        return rt.toInt(v);
    }
    reg("abs", function (v) {
        v = numArg(v, "abs", "num");
        if (typeof v === "bigint") return v < 0n ? rt.clampInt64OrFloat(-v) : v;
        return Math.abs(v);
    });
    reg("floor", function (v) { return Math.floor(typeof v === "number" ? v : Number(numArg(v, "floor", "num"))); });
    reg("ceil", function (v) { return Math.ceil(typeof v === "number" ? v : Number(numArg(v, "ceil", "num"))); });

    const POW10 = [];
    for (let i = 0; i <= 22; i++) POW10.push(Number("1e" + i));
    // Rounds as PHP 8.4 does: the value itself is compared with the decimal half-way point, so
    // 1.005 at two places is a tie although the double is below it. Modes: 1 half up, 2 half
    // down, 3 half even, 4 half odd, 5 ceiling, 6 floor, 7 toward zero, 8 away from zero.
    rt.roundFloat = function (value, places, mode) {
        if (!Number.isFinite(value) || value === 0) return value;
        const ap = Math.abs(places), ex = ap <= 22 ? POW10[ap] : Number("1e" + ap);
        const abs = Math.abs(value), scaled = places >= 0 ? abs * ex : abs / ex;
        if (!(scaled < 1e16)) return value;
        const back = function (x) { return places >= 0 ? x / ex : x * ex; };
        let r = Math.floor(scaled);
        // The product can be just off a whole number: 0.29 * 100 is below 29.
        if (back(r + 1) <= abs) r++;
        else if (back(r) > abs) r--;
        let up = false;
        if (mode <= 4) {
            const edge = back(r + 0.5);
            if (abs > edge) up = true;
            else if (abs === edge) up = mode === 1 || (mode === 3 && r % 2 === 1) || (mode === 4 && r % 2 === 0);
        } else if (abs > back(r)) {
            up = mode === 8 || (mode === 5 && value > 0) || (mode === 6 && value < 0);
        }
        if (up) r++;
        let x;
        if (ap <= 22) x = back(r);
        else {
            x = Number(r + "e" + (-places));
            if (!Number.isFinite(x)) return value;
        }
        return value < 0 ? -x : x;
    };
    const ROUND_MODES = {
        HalfAwayFromZero: 1, HalfTowardsZero: 2, HalfEven: 3, HalfOdd: 4,
        PositiveInfinity: 5, NegativeInfinity: 6, TowardsZero: 7, AwayFromZero: 8
    };
    reg("round", function (v, prec, mode) {
        v = numArg(v, "round", "num");
        const p = prec === undefined ? 0 : Number(rt.toInt(prec));
        let m = 1;
        if (mode !== undefined) {
            mode = rt.deref(mode);
            m = mode !== null && typeof mode === "object" ? ROUND_MODES[mode.enumCase] : Number(rt.toInt(mode));
            if (!(m >= 1 && m <= 8)) rt.throwError("ValueError", "round(): Argument #3 ($mode) must be a valid rounding mode (RoundingMode::*)");
        }
        if (typeof v === "bigint" && p >= 0) return Number(v);
        return rt.roundFloat(Number(v), p, m);
    });
    reg("pow", function (a, b) { return R.pow(a, b); });
    reg("fpow", function (a, b) { return R.pow(rt.toFloat(a), rt.toFloat(b)); });
    reg("fdiv", function (a, b) { return rt.toFloat(a) / rt.toFloat(b); });
    reg("sqrt", function (v) { return Math.sqrt(rt.toFloat(v)); });
    reg("intdiv", function (a, b) {
        const ia = intArg(a, "intdiv", 1, "num1"), ib = intArg(b, "intdiv", 2, "num2");
        if (ib === 0n) rt.throwError("DivisionByZeroError", "Division by zero");
        if (ia === rt.I64_MIN && ib === -1n) rt.throwError("ArithmeticError", "Division of PHP_INT_MIN by -1 is not an integer");
        return ia / ib;
    });
    reg("fmod", function (a, b) { return rt.toFloat(a) % rt.toFloat(b); });
    // The values of the only argument of min() or max(), which must be a non-empty array.
    function listArg(fn, args) {
        if (args.length === 0) rt.throwError("ArgumentCountError", fn + "() expects at least 1 argument, 0 given");
        const a = rt.deref(args[0]);
        if (a === null || typeof a !== "object" || a.__php !== 1) rt.throwError("TypeError", fn + "(): Argument #1 ($value) must be of type array, " + rt.valueName(a) + " given");
        if (a.m.size === 0) rt.throwError("ValueError", fn + "(): Argument #1 ($value) must contain at least one element");
        return Array.from(a.m.values());
    }
    // An int beyond 2^53 does not take part in min() and max() as a float.
    function isNum(v) { return typeof v === "number" || (typeof v === "bigint" && v <= 9007199254740992n && v >= -9007199254740992n); }
    reg("min", function (a, b) {
        if (arguments.length === 2) { a = rt.deref(a); b = rt.deref(b); return R.lt(a, b) ? a : b; }
        const list = arguments.length < 2 ? listArg("min", arguments) : arguments;
        let best = rt.deref(list[0]);
        for (let i = 1; i < list.length; i++) { const v = rt.deref(list[i]); if (R.lt(v, best)) best = v; }
        return best;
    });
    reg("max", function (a, b) {
        if (arguments.length === 2) {
            a = rt.deref(a); b = rt.deref(b);
            // Two numbers: a NAN never wins the test, so the second one is taken. Anything else
            // keeps the first value unless the second is greater.
            return isNum(a) && isNum(b) ? (R.gte(a, b) ? a : b) : R.lt(a, b) ? b : a;
        }
        const list = arguments.length < 2 ? listArg("max", arguments) : arguments;
        let best = rt.deref(list[0]);
        for (let i = 1; i < list.length; i++) { const v = rt.deref(list[i]); if (R.lt(best, v)) best = v; }
        return best;
    });
    reg("pi", function () { return Math.PI; });
    reg("sin", function (v) { return Math.sin(rt.toFloat(v)); });
    reg("cos", function (v) { return Math.cos(rt.toFloat(v)); });
    reg("tan", function (v) { return Math.tan(rt.toFloat(v)); });
    reg("asin", function (v) { return Math.asin(rt.toFloat(v)); });
    reg("acos", function (v) { return Math.acos(rt.toFloat(v)); });
    reg("atan", function (v) { return Math.atan(rt.toFloat(v)); });
    reg("atan2", function (y, x) { return Math.atan2(rt.toFloat(y), rt.toFloat(x)); });
    reg("sinh", function (v) { return Math.sinh(rt.toFloat(v)); });
    reg("cosh", function (v) { return Math.cosh(rt.toFloat(v)); });
    reg("tanh", function (v) { return Math.tanh(rt.toFloat(v)); });
    reg("hypot", function (x, y) { return Math.hypot(rt.toFloat(x), rt.toFloat(y)); });
    reg("deg2rad", function (v) { return rt.toFloat(v) * (Math.PI / 180); });
    reg("rad2deg", function (v) { return rt.toFloat(v) * (180 / Math.PI); });
    reg("is_finite", function (v) { return Number.isFinite(rt.toFloat(v)); });
    reg("is_infinite", function (v) { const f = rt.toFloat(v); return !Number.isFinite(f) && !Number.isNaN(f); });
    reg("is_nan", function (v) { return Number.isNaN(rt.toFloat(v)); });
    reg("log", function (v, base) {
        const x = rt.toFloat(v);
        if (base === undefined) return Math.log(x);
        const b = rt.toFloat(base);
        if (b === 2) return Math.log2(x);
        if (b === 10) return Math.log10(x);
        if (b === 1) return NaN;
        if (b <= 0) rt.throwError("ValueError", "log(): Argument #2 ($base) must be greater than 0");
        return Math.log(x) / Math.log(b);
    });
    reg("log1p", function (v) { return Math.log1p(rt.toFloat(v)); });
    reg("expm1", function (v) { return Math.expm1(rt.toFloat(v)); });
    reg("asinh", function (v) { return Math.asinh(rt.toFloat(v)); });
    reg("acosh", function (v) { return Math.acosh(rt.toFloat(v)); });
    reg("atanh", function (v) { return Math.atanh(rt.toFloat(v)); });

    // `strtok` (stateful 2-arg / 1-arg string tokenizer)
    let strtokStr = "";
    let strtokPos = 0;
    rt._resetStrtok = function () { strtokStr = ""; strtokPos = 0; };
    reg("strtok", function (a, b) {
        let delims;
        if (arguments.length >= 2) {
            strtokStr = rt.toStr(a);
            strtokPos = 0;
            delims = rt.toStr(b);
        } else {
            delims = rt.toStr(a);
        }
        const len = strtokStr.length;
        while (strtokPos < len && delims.indexOf(strtokStr[strtokPos]) >= 0) strtokPos++;
        if (strtokPos >= len) return false;
        const start = strtokPos;
        while (strtokPos < len && delims.indexOf(strtokStr[strtokPos]) < 0) strtokPos++;
        const tok = strtokStr.slice(start, strtokPos);
        if (strtokPos < len) strtokPos++;
        return tok;
    });
    reg("log10", function (v) { return Math.log10(rt.toFloat(v)); });
    reg("log2", function (v) { return Math.log2(rt.toFloat(v)); });
    reg("exp", function (v) { return Math.exp(rt.toFloat(v)); });
    reg("dechex", function (v) { return BigInt.asUintN(64, rt.toInt(v)).toString(16); });
    // A value beyond 64 bits becomes a float.
    reg("hexdec", function (s) { return rt.clampInt64OrFloat(BigInt("0x" + (rt.toStr(s).replace(/[^0-9a-fA-F]/g, "") || "0"))); });
    reg("decbin", function (v) { return BigInt.asUintN(64, rt.toInt(v)).toString(2); });
    reg("bindec", function (s) { return rt.clampInt64OrFloat(BigInt("0b" + (rt.toStr(s).replace(/[^01]/g, "") || "0"))); });
    reg("decoct", function (v) { return BigInt.asUintN(64, rt.toInt(v)).toString(8); });
    reg("octdec", function (s) { return rt.clampInt64OrFloat(BigInt("0o" + (rt.toStr(s).replace(/[^0-7]/g, "") || "0"))); });
    reg("base_convert", function (s, from, to) {
        const f = Number(rt.toInt(from)), t = Number(rt.toInt(to));
        if (f < 2 || f > 36) rt.throwError("ValueError", "base_convert(): Argument #2 ($from_base) must be between 2 and 36 (inclusive)");
        if (t < 2 || t > 36) rt.throwError("ValueError", "base_convert(): Argument #3 ($to_base) must be between 2 and 36 (inclusive)");
        s = rt.asciiLower(rt.toStr(s));
        let n = 0n;
        for (let i = 0; i < s.length; i++) {
            const d = parseInt(s[i], 36);
            if (d < f) n = n * BigInt(f) + BigInt(d);
        }
        return n.toString(t);
    });
    reg("uniqid", function (pfx, more) {
        const now = Date.now();
        const hex = Math.floor(now / 1000).toString(16).padStart(8, "0") + ((now % 1000) * 1000 + Math.floor(Math.random() * 1000)).toString(16).padStart(5, "0");
        return (pfx !== undefined ? rt.toStr(pfx) : "") + hex + (more && rt.truthy(more) ? ("." + Math.floor(Math.random() * 1e8).toString().padStart(8, "0")) : "");
    });

    // ---- JSON (json_encode / json_decode) ----
    let lastJsonErr = 0;
    const JSON_MSG = [
        "No error", "Maximum stack depth exceeded", "State mismatch (invalid or malformed JSON)",
        "Control character error, possibly incorrectly encoded", "Syntax error",
        "Malformed UTF-8 characters, possibly incorrectly encoded", "Recursion detected",
        "Inf and NaN cannot be JSON encoded", "Type is not supported",
        "The decoded property name is invalid", "Single unpaired UTF-16 surrogate in unicode escape",
        "Non-backed enums have no default serialization"
    ];
    const _hasFastInit = typeof __zipp_php_fast_init === "function";
    function setJsonErr(code) {
        lastJsonErr = code;
        if (_hasFastInit) __zipp_php_fast_init(1, code);
    }
    // Thrown to leave the encoder or the decoder with jErr set.
    const JSON_STOP = { jsonStop: true };

    // ---- Encoder. Its state for the current json_encode() call: ----
    let jFlags = 0, jErr = 0, jDepth = 0, jMax = 512;
    let jStack = [];
    // Notes an error. Without JSON_PARTIAL_OUTPUT_ON_ERROR it ends the encoding.
    function jsonFail(code, partial) {
        if (jErr === 0 || (jFlags & 512) !== 0) jErr = code;
        if ((jFlags & 512) === 0) throw JSON_STOP;
        return partial;
    }
    const JSON_SPECIAL = /[^ !#-.0-\[\]-\x7f]/;
    const JSON_HEX = { "<": "\\u003C", ">": "\\u003E", "&": "\\u0026", "'": "\\u0027" };
    function jsonU(ch) { return "\\u" + ch.charCodeAt(0).toString(16).padStart(4, "0"); }
    function jsonEncStr(s) {
        // Strings without a quote, slash, backslash, control or non-ASCII character are copied.
        if ((jFlags & 47) === 0 && !JSON_SPECIAL.test(s)) return '"' + s + '"';
        if ((jFlags & 32) !== 0) {
            const p = rt.parseNumericString(s);
            if (p !== null) return p.isInt ? p.iv.toString() : jsonEncFloat(p.fv);
        }
        let ascii = rt.isAscii(s);
        if (!ascii) {
            const valid = rt.isUtf8(s);
            if (!valid && (jFlags & 0x300000) === 0) return jsonFail(5, "null");
            s = rt.bytesToUtf8(s);
            if (!valid && (jFlags & 0x100000) !== 0) s = s.replaceAll("\ufffd", "");
        }
        let out = JSON.stringify(s);
        if ((jFlags & 64) === 0 && out.indexOf("/") >= 0) out = out.split("/").join("\\/");
        if ((jFlags & 7) !== 0) {
            out = out.replace(/[<>&']/g, function (c) {
                return (jFlags & (c === "&" ? 2 : c === "'" ? 4 : 1)) !== 0 ? JSON_HEX[c] : c;
            });
        }
        if ((jFlags & 8) !== 0) out = '"' + out.slice(1, -1).replace(/\\(.)/g, function (m, c) { return c === '"' ? "\\u0022" : m; }) + '"';
        if (ascii) return out;
        if ((jFlags & 256) === 0) return out.replace(/[\x80-\uffff]/g, jsonU);
        if ((jFlags & 2048) === 0) out = out.replace(/[\u2028\u2029]/g, jsonU);
        return rt.utf8ToBytes(out);
    }
    function jsonEncFloat(v) {
        if (!Number.isFinite(v)) return jsonFail(7, "0");
        const s = rt.formatFloatRepr(v, "e");
        return (jFlags & 1024) !== 0 && !/[.e]/.test(s) ? s + ".0" : s;
    }
    function jsonIsList(a) {
        if (a._list && a.m.size === Number(a.next)) return true;
        let i = 0n;
        for (const k of a.m.keys()) { if (k !== i) return false; i++; }
        return true;
    }
    // Encodes a value. `ind` is the line break and indentation of its container when
    // JSON_PRETTY_PRINT is on, else "".
    function jsonEnc(v, ind) {
        if (v !== null && typeof v === "object" && v.__php === 5) v = v.v;
        switch (typeof v) {
            case "string": return jsonEncStr(v);
            case "bigint": return v.toString();
            case "boolean": return v ? "true" : "false";
            case "number": return jsonEncFloat(v);
        }
        if (v === null || v === undefined) return "null";
        if (v.__php === 1) {
            const m = v.m;
            if (m.size === 0) return jsonNone((jFlags & 16) !== 0 ? "{}" : "[]");
            if (v.hasRefs && jStack.indexOf(v) >= 0) return jsonFail(6, "null");
            const list = (jFlags & 16) === 0 && jsonIsList(v);
            const inner = ind === "" ? "" : ind + "    ", colon = ind === "" ? ":" : ": ";
            jsonEnter(v);
            let out = list ? "[" : "{", first = true;
            for (const [k, val] of m) {
                if (first) first = false; else out += ",";
                out += inner;
                if (!list) out += (typeof k === "string" ? jsonKey(k) : '"' + k + '"') + colon;
                out += jsonEnc(val, inner);
            }
            jsonLeave();
            return out + ind + (list ? "]" : "}");
        }
        if (v.__php === 2) return jsonEncObj(v, ind, true);
        if (v.__php === 3) return jsonNone("{}");
        return jsonFail(8, "null");
    }
    function jsonKey(k) {
        // JSON_NUMERIC_CHECK is for values only.
        const f = jFlags;
        jFlags = f & ~32;
        const s = jsonEncStr(k);
        jFlags = f;
        return s === "null" ? '""' : s;
    }
    function jsonEnter(v) { jStack.push(v); if (++jDepth > jMax) jsonFail(1, ""); }
    function jsonLeave() { jStack.pop(); jDepth--; }
    // The text of an empty array or object, which is one level deep too.
    function jsonNone(text) { return jDepth < jMax ? text : jsonFail(1, text); }
    function jsonEncObj(v, ind, ask) {
        if (v.cls.kind === "enum") return v.enumVal !== undefined ? jsonEnc(v.enumVal, ind) : jsonFail(11, "0");
        if (jStack.indexOf(v) >= 0) return jsonFail(6, "null");
        const js = ask ? rt.findMethod(v.cls, "jsonserialize") : null;
        if (js) {
            jStack.push(v);
            const save = [jFlags, jErr, jDepth, jMax, jStack];
            const r = rt.deref(rt.invokeMethod(v, js, [], null, v.cls, v.cls, false));
            jFlags = save[0]; jErr = save[1]; jDepth = save[2]; jMax = save[3]; jStack = save[4];
            let out;
            if (r === v) { jStack.pop(); out = jsonEncObj(v, ind, false); jStack.push(v); }
            else out = jsonEnc(r, ind);
            jStack.pop();
            return out;
        }
        const props = rt.shown(v, false), own = props === v.props;
        const elems = !own && props.__php === 1 ? props.m : null;
        const keys = own ? rt.visibleProps(v, null) : elems !== null ? Array.from(elems.keys()) : Object.keys(props);
        if (keys.length === 0) return jsonNone("{}");
        const inner = ind === "" ? "" : ind + "    ", colon = ind === "" ? ":" : ": ";
        jsonEnter(v);
        let out = "{";
        for (let i = 0; i < keys.length; i++) {
            if (i > 0) out += ",";
            const val = own ? rt.readProp(v, keys[i]) : rt.deref(elems !== null ? elems.get(keys[i]) : props[keys[i]]);
            out += inner + jsonKey(String(keys[i])) + colon + jsonEnc(val, inner);
        }
        jsonLeave();
        return out + ind + "}";
    }

    // ---- Decoder. The text, the position in it and the options of the current call: ----
    let jText = "", jPos = 0, jAssoc = false, jBig = false, jCheck = false;
    function jsonBad(code) { jErr = code; throw JSON_STOP; }
    function jsonSkip() {
        let c = jText.charCodeAt(jPos);
        while (c === 32 || c === 10 || c === 13 || c === 9) c = jText.charCodeAt(++jPos);
        return c;
    }
    // The error for a character that cannot start or follow anything here.
    function jsonUnexpected() {
        const c = jText.charCodeAt(jPos);
        jsonBad(c < 32 ? 3 : c >= 0x80 && jCheck ? 5 : 4);
    }
    const JSON_NUM = /-?(?:0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?/y;
    const JSON_ODD = /[\\\x00-\x1f]/;
    function jsonNumber() {
        JSON_NUM.lastIndex = jPos;
        const m = JSON_NUM.exec(jText);
        if (m === null) jsonUnexpected();
        const s = m[0];
        jPos += s.length;
        if (m[1] !== undefined || m[2] !== undefined) return Number(s);
        if (s.length < 16) return BigInt(Number(s));
        const v = BigInt(s);
        if (v <= rt.I64_MAX && v >= rt.I64_MIN) return v;
        return jBig ? s : Number(s);
    }
    // Reads a string; jPos is after the opening quote. Gives the UTF-8 bytes.
    function jsonString() {
        let q = jText.indexOf('"', jPos);
        if (q >= 0) {
            const s = jText.slice(jPos, q);
            if (!JSON_ODD.test(s)) {
                jPos = q + 1;
                return jCheck ? jsonUtf8(s) : s;
            }
        }
        let out = "", from = jPos;
        for (;;) {
            const c = jText.charCodeAt(jPos);
            if (!(c >= 32)) jsonBad(jCheck && !rt.isUtf8(jText.slice(from, jPos)) ? 5 : 3);
            if (c === 34) break;
            if (c !== 92) { jPos++; continue; }
            out += jText.slice(from, jPos);
            const e = jText[jPos + 1];
            jPos += 2;
            switch (e) {
                case '"': case "\\": case "/": out += e; break;
                case "b": out += "\b"; break;
                case "f": out += "\f"; break;
                case "n": out += "\n"; break;
                case "r": out += "\r"; break;
                case "t": out += "\t"; break;
                case "u": {
                    const h = jText.slice(jPos, jPos + 4);
                    if (!/^[0-9a-fA-F]{4}$/.test(h)) jsonBad(4);
                    let cp = parseInt(h, 16);
                    jPos += 4;
                    if (cp >= 0xD800 && cp < 0xE000) {
                        const lo = /^\\u([dD][c-fC-F][0-9a-fA-F]{2})/.exec(jText.slice(jPos, jPos + 6));
                        if (cp >= 0xDC00 || lo === null) jsonBad(10);
                        cp = 0x10000 + ((cp - 0xD800) << 10) + (parseInt(lo[1], 16) - 0xDC00);
                        jPos += 6;
                    }
                    out += cp < 0x80 ? String.fromCharCode(cp) : rt.utf8ToBytes(String.fromCodePoint(cp));
                    break;
                }
                default: jsonBad(e === undefined ? 3 : 4);
            }
            from = jPos;
        }
        out += jText.slice(from, jPos);
        jPos++;
        return jCheck ? jsonUtf8(out) : out;
    }
    function jsonUtf8(s) {
        if (rt.isUtf8(s)) return s;
        if ((jFlags & 0x300000) === 0) jsonBad(5);
        const t = rt.bytesToUtf8(s);
        return rt.utf8ToBytes((jFlags & 0x100000) !== 0 ? t.replaceAll("\ufffd", "") : t);
    }
    function jsonWord(w, v) {
        if (jText.slice(jPos, jPos + w.length) !== w) jsonUnexpected();
        jPos += w.length;
        return v;
    }
    function jsonDec() {
        const c = jsonSkip();
        if (c === 34) { jPos++; return jsonString(); }
        if (c === 45 || (c >= 48 && c <= 57)) return jsonNumber();
        // Text nested as deep as the limit is an error already; json_encode allows that depth.
        if (c === 91) {
            if (++jDepth >= jMax) jsonBad(1);
            jPos++;
            const a = rt.makeArr(), m = a.m;
            let i = 0n;
            let e = jsonSkip();
            if (e === 93) jPos++;
            else {
                for (;;) {
                    if (i === 0n && e === 125) jsonBad(2);
                    m.set(i++, jsonDec());
                    e = jsonSkip();
                    if (e === 44) { jPos++; continue; }
                    if (e === 93) { jPos++; break; }
                    if (e === 125) jsonBad(2);
                    jsonUnexpected();
                }
            }
            a.next = i;
            jDepth--;
            return a;
        }
        if (c === 123) {
            if (++jDepth >= jMax) jsonBad(1);
            jPos++;
            const a = jAssoc ? rt.makeArr() : null;
            const o = jAssoc ? null : rt.allocInstance(rt.classes.get("stdclass"));
            let e = jsonSkip();
            if (e === 125) jPos++;
            else {
                if (e === 93) jsonBad(2);
                for (;;) {
                    if (e !== 34) jsonUnexpected();
                    jPos++;
                    const k = jsonString();
                    if (jsonSkip() !== 58) jsonUnexpected();
                    jPos++;
                    const v = jsonDec();
                    if (a !== null) rt.arrSetInPlace(a, k, v);
                    else {
                        if (k.length > 0 && k.charCodeAt(0) === 0) jsonBad(9);
                        o.props[k] = v;
                    }
                    e = jsonSkip();
                    if (e === 44) { jPos++; e = jsonSkip(); continue; }
                    if (e === 125) { jPos++; break; }
                    if (e === 93) jsonBad(2);
                    jsonUnexpected();
                }
            }
            jDepth--;
            return a !== null ? a : o;
        }
        if (c === 116) return jsonWord("true", true);
        if (c === 102) return jsonWord("false", false);
        if (c === 110) return jsonWord("null", null);
        return jsonUnexpected();
    }
    // Decodes `s`. Returns undefined after an error, with its number in jErr.
    function jsonParse(s, assoc, depth, flags) {
        jText = s; jPos = 0; jErr = 0; jDepth = 0; jMax = depth; jFlags = flags;
        jAssoc = assoc; jBig = (flags & 2) !== 0; jCheck = !rt.isUtf8(s);
        try {
            const v = jsonDec();
            jsonSkip();
            if (jPos < s.length) jsonUnexpected();
            return v;
        } catch (e) {
            if (e !== JSON_STOP) throw e;
            return undefined;
        } finally { jText = ""; }
    }
    rt.jsonParse = function (s, assoc) { return jsonParse(s, assoc, 512, 0); };

    function throwJson(code) {
        const e = rt.newError("JsonException", JSON_MSG[code]);
        e.props["code"] = BigInt(code);
        throw e;
    }
    reg("json_encode", function (val, flags, depth) {
        const fast = R.__nJsonEnc(val, flags, depth);
        if (fast !== undefined) { lastJsonErr = 0; return fast; }
        const f = flags === undefined ? 0 : Number(rt.toInt(flags));
        jFlags = f; jErr = 0; jDepth = 0; jStack = [];
        jMax = depth === undefined ? 512 : Number(rt.toInt(depth));
        let s = false;
        try { s = jsonEnc(val, (f & 128) !== 0 ? "\n" : ""); } catch (e) { if (e !== JSON_STOP) throw e; }
        jStack = [];
        if ((f & 4194304) !== 0 && (f & 512) === 0) {
            if (jErr !== 0) throwJson(jErr);
            return s;
        }
        setJsonErr(jErr);
        return s;
    });
    function depthArg(depth, fn) {
        if (depth === undefined) return 512;
        const d = Number(rt.toInt(depth));
        if (d <= 0) rt.throwError("ValueError", fn + "(): Argument #" + (fn === "json_decode" ? 3 : 2) + " ($depth) must be greater than 0");
        return d;
    }
    reg("json_decode", function (json, assoc, depth, flags) {
        const fast = R.__nJsonDec(json, assoc, depth, flags);
        if (fast !== undefined) { lastJsonErr = 0; return fast; }
        const f = flags === undefined ? 0 : Number(rt.toInt(flags));
        const as = assoc === undefined || rt.deref(assoc) === null ? (f & 1) !== 0 : rt.truthy(assoc);
        const v = jsonParse(rt.toStr(json), as, depthArg(depth, "json_decode"), f);
        if ((f & 4194304) !== 0) {
            if (jErr !== 0) throwJson(jErr);
            return v;
        }
        setJsonErr(jErr);
        return v === undefined ? null : v;
    });
    reg("json_validate", function (json, depth, flags) {
        jsonParse(rt.toStr(json), true, depthArg(depth, "json_validate"), flags === undefined ? 0 : Number(rt.toInt(flags)));
        setJsonErr(jErr);
        return jErr === 0;
    });
    reg("json_last_error", function () {
        return _hasFastInit ? __zipp_php_fast_init(0) : BigInt(lastJsonErr);
    });
    reg("json_last_error_msg", function () {
        return JSON_MSG[_hasFastInit ? Number(__zipp_php_fast_init(0)) : lastJsonErr];
    });


    // ---- Date / Time ----
    let defaultTz = "UTC";
    rt._lastDateErrors = null;

    function isLeapYear(y) {
        return (y % 4 === 0 && y % 100 !== 0) || (y % 400 === 0);
    }
    function daysInMonth(y, m) {
        const md = [0, 31, isLeapYear(y) ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        return (m >= 1 && m <= 12) ? md[m] : 0;
    }

    function resolveTzOffsetSec(tzName, tsSec) {
        if (!tzName || tzName === "UTC" || tzName === "GMT" || tzName === "Etc/UTC" || tzName === "Etc/GMT" || tzName === "Z") {
            return 0;
        }
        const fixed = /^([+-])(\d{2}):?(\d{2})(?::?(\d{2}))?$/.exec(tzName);
        if (fixed) {
            const sign = fixed[1] === "-" ? -1 : 1;
            return sign * (Number(fixed[2]) * 3600 + Number(fixed[3]) * 60 + Number(fixed[4] || 0));
        }
        try {
            if (typeof Intl === "object" && Intl && typeof Intl.DateTimeFormat === "function") {
                const d = new Date(tsSec * 1000);
                const dtf = new Intl.DateTimeFormat("en-US", {
                    timeZone: tzName,
                    year: "numeric", month: "2-digit", day: "2-digit",
                    hour: "2-digit", minute: "2-digit", second: "2-digit",
                    hourCycle: "h23"
                });
                const parts = dtf.formatToParts(d);
                let y = 0, mo = 1, da = 1, h = 0, mi = 0, se = 0;
                for (let i = 0; i < parts.length; i++) {
                    const p = parts[i];
                    if (p.type === "year") y = Number(p.value);
                    else if (p.type === "month") mo = Number(p.value);
                    else if (p.type === "day") da = Number(p.value);
                    else if (p.type === "hour") h = Number(p.value) % 24;
                    else if (p.type === "minute") mi = Number(p.value);
                    else if (p.type === "second") se = Number(p.value);
                }
                const wallMs = Date.UTC(y, mo - 1, da, h, mi, se);
                return Math.round((wallMs - Math.floor(tsSec) * 1000) / 1000);
            }
        } catch (_) {}
        return 0;
    }
    rt._resolveTzOffsetSec = resolveTzOffsetSec;

    function formatOffsetStr(offSec, withColon) {
        const sign = offSec < 0 ? "-" : "+";
        const abs = Math.abs(Math.trunc(offSec));
        const hh = String(Math.floor(abs / 3600)).padStart(2, "0");
        const mm = String(Math.floor((abs % 3600) / 60)).padStart(2, "0");
        return withColon ? (sign + hh + ":" + mm) : (sign + hh + mm);
    }

    function isoWeekInfo(Y, M, D) {
        const target = new Date(Date.UTC(Y, M - 1, D));
        const dayNr = (target.getUTCDay() + 6) % 7;
        target.setUTCDate(target.getUTCDate() - dayNr + 3);
        const firstThu = target.valueOf();
        const isoYear = target.getUTCFullYear();
        target.setUTCMonth(0, 1);
        if (target.getUTCDay() !== 4) {
            target.setUTCMonth(0, 1 + ((4 - target.getUTCDay()) + 7) % 7);
        }
        const week = 1 + Math.ceil((firstThu - target.valueOf()) / 604800000);
        return { week: week, year: isoYear };
    }

    function formatPhpDate(fmt, tsSec, tzOrUtc, us) {
        const tzName = (tzOrUtc === true) ? "UTC" : (tzOrUtc === false || tzOrUtc === undefined || tzOrUtc === null) ? defaultTz : String(tzOrUtc);
        const offSec = resolveTzOffsetSec(tzName, tsSec);
        const usec = ((Math.trunc(us || 0) % 1000000) + 1000000) % 1000000;
        const msec = Math.floor(usec / 1000);
        const d = new Date((Math.floor(tsSec) + offSec) * 1000);
        const Y = d.getUTCFullYear();
        const M = d.getUTCMonth() + 1;
        const D = d.getUTCDate();
        const W = d.getUTCDay();
        const H = d.getUTCHours();
        const I = d.getUTCMinutes();
        const S = d.getUTCSeconds();
        const pad2 = n => String(n).padStart(2, "0");
        const days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const daysFull = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        const mons = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        const monsFull = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let out = "";
        for (let i = 0; i < fmt.length; i++) {
            const ch = fmt[i];
            if (ch === "\\" && i + 1 < fmt.length) { out += fmt[++i]; continue; }
            switch (ch) {
                case "Y": out += (Y < 0 ? "-" + String(-Y).padStart(4, "0") : String(Y).padStart(4, "0")); break;
                case "y": out += String(Math.abs(Y)).padStart(2, "0").slice(-2); break;
                case "m": out += pad2(M); break;
                case "n": out += String(M); break;
                case "M": out += mons[M - 1]; break;
                case "F": out += monsFull[M - 1]; break;
                case "t": out += String(daysInMonth(Y, M)); break;
                case "L": out += isLeapYear(Y) ? "1" : "0"; break;
                case "d": out += pad2(D); break;
                case "j": out += String(D); break;
                case "S": out += (D >= 11 && D <= 13) ? "th" : (D % 10 === 1 ? "st" : D % 10 === 2 ? "nd" : D % 10 === 3 ? "rd" : "th"); break;
                case "D": out += days[W]; break;
                case "l": out += daysFull[W]; break;
                case "w": out += String(W); break;
                case "N": out += String(W === 0 ? 7 : W); break;
                case "z": {
                    const startYr = Date.UTC(Y, 0, 1);
                    const curDay = Date.UTC(Y, M - 1, D);
                    out += String(Math.floor((curDay - startYr) / 86400000));
                    break;
                }
                case "W": out += pad2(isoWeekInfo(Y, M, D).week); break;
                case "o": out += String(isoWeekInfo(Y, M, D).year).padStart(4, "0"); break;
                case "H": out += pad2(H); break;
                case "G": out += String(H); break;
                case "h": out += pad2((H % 12) || 12); break;
                case "g": out += String((H % 12) || 12); break;
                case "i": out += pad2(I); break;
                case "s": out += pad2(S); break;
                case "v": out += String(msec).padStart(3, "0"); break;
                case "u": out += String(usec).padStart(6, "0"); break;
                case "a": out += H < 12 ? "am" : "pm"; break;
                case "A": out += H < 12 ? "AM" : "PM"; break;
                case "U": out += String(Math.floor(tsSec)); break;
                case "Z": out += String(offSec); break;
                case "c": out += formatPhpDate("Y-m-d\\TH:i:sP", tsSec, tzName, usec); break;
                case "r": out += formatPhpDate("D, d M Y H:i:s O", tsSec, tzName, usec); break;
                case "P": out += formatOffsetStr(offSec, true); break;
                case "p": out += offSec === 0 ? "Z" : formatOffsetStr(offSec, true); break;
                case "O": out += formatOffsetStr(offSec, false); break;
                case "e": out += tzName || "UTC"; break;
                case "T": {
                    if (tzName === "UTC" || tzName === "GMT") out += tzName;
                    else if (/^[+-]/.test(tzName)) out += "GMT" + formatOffsetStr(offSec, true);
                    else {
                        let abbr = formatOffsetStr(offSec, false);
                        try {
                            const ps = new Intl.DateTimeFormat("en-US", { timeZone: tzName, timeZoneName: "short" }).formatToParts(new Date(Math.floor(tsSec) * 1000));
                            for (let k = 0; k < ps.length; k++) if (ps[k].type === "timeZoneName") { abbr = ps[k].value; break; }
                        } catch (_) {}
                        out += abbr;
                    }
                    break;
                }
                case "I": {
                    const jan = resolveTzOffsetSec(tzName, Date.UTC(Y, 0, 1) / 1000);
                    const jul = resolveTzOffsetSec(tzName, Date.UTC(Y, 6, 1) / 1000);
                    out += (jan !== jul && offSec === Math.max(jan, jul)) ? "1" : "0";
                    break;
                }
                default: out += ch; break;
            }
        }
        return out;
    }
    rt._formatPhpDate = formatPhpDate;

    function buildLastErrorsArr(spec) {
        if (!spec || (spec.warnings.length === 0 && spec.errors.length === 0)) return false;
        const a = rt.makeArr();
        const wa = rt.makeArr();
        const ea = rt.makeArr();
        for (let i = 0; i < spec.warnings.length; i++) rt.arrSetInPlace(wa, BigInt(spec.warnings[i][0]), spec.warnings[i][1]);
        for (let i = 0; i < spec.errors.length; i++) rt.arrSetInPlace(ea, BigInt(spec.errors[i][0]), spec.errors[i][1]);
        rt.arrSetInPlace(a, "warning_count", BigInt(spec.warnings.length));
        rt.arrSetInPlace(a, "warnings", wa);
        rt.arrSetInPlace(a, "error_count", BigInt(spec.errors.length));
        rt.arrSetInPlace(a, "errors", ea);
        return a;
    }
    rt._getDateLastErrors = function () {
        return buildLastErrorsArr(rt._lastDateErrors);
    };

    const _hasPerf = typeof performance === "object" && performance !== null && typeof performance.now === "function";
    const _epochBaseMs = Date.now();
    const _perfBaseMs = _hasPerf ? performance.now() : 0;
    function nowHighResMs() {
        return _hasPerf ? (_epochBaseMs + (performance.now() - _perfBaseMs)) : Date.now();
    }
    rt._nowHighResMs = nowHighResMs;

    function extractTzName(tzArg) {
        tzArg = rt.deref(tzArg);
        if (tzArg && tzArg.__php === 2 && tzArg.__name) return tzArg.__name;
        if (typeof tzArg === "string" && tzArg.length > 0) return tzArg;
        return null;
    }

    function parseFracUs(fracStr) {
        if (!fracStr) return 0;
        const s = fracStr.slice(0, 6).padEnd(6, "0");
        return Number(s) || 0;
    }

    // The parser is in dates.js. Without a base the text is relative to now.
    function parsePhpDateTime(str, tzName, baseSec, baseUs, modify) {
        const zone = tzName || defaultTz || "UTC";
        if (baseSec === undefined) {
            const ms = nowHighResMs();
            baseSec = Math.floor(ms / 1000);
            baseUs = Math.floor((ms - baseSec * 1000) * 1000) % 1000000;
        }
        return rt._parseDate(String(str), zone, baseSec, baseUs || 0, modify === true);
    }
    rt._parsePhpDateTime = parsePhpDateTime;

    function parseDateByFormat(fmt, str, tzArg) {
        const effTz = extractTzName(tzArg) || defaultTz || "UTC";
        const nowMs = nowHighResMs();
        const nowSec = Math.floor(nowMs / 1000);
        const nowOff = resolveTzOffsetSec(effTz, nowSec);
        const nowD = new Date((nowSec + nowOff) * 1000);
        let Y = nowD.getUTCFullYear(), M = nowD.getUTCMonth() + 1, D = nowD.getUTCDate();
        let H = nowD.getUTCHours(), I = nowD.getUTCMinutes(), S = nowD.getUTCSeconds();
        let us = Math.floor(((nowMs - nowSec * 1000) * 1000)) % 1000000;
        let hasY = false, hasM = false, hasD = false, hasH = false, hasI = false, hasS = false, hasUs = false;
        let hasUnix = false, unixTs = 0;
        let ampm = null; // "am" | "pm"
        let parsedTz = effTz;
        let allowTrailing = false;
        let resetMissing = false;
        const warnings = [];
        const errors = [];

        const monsShort = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
        const monsLong = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

        let si = 0;
        const slen = str.length;
        function readDigits(minD, maxD) {
            const start = si;
            while (si < slen && si - start < maxD && str[si] >= "0" && str[si] <= "9") si++;
            const got = si - start;
            if (got < minD) { si = start; return null; }
            return str.slice(start, si);
        }

        for (let fi = 0; fi < fmt.length; fi++) {
            const ch = fmt[fi];
            if (ch === "\\" && fi + 1 < fmt.length) {
                const lit = fmt[++fi];
                if (si >= slen || str[si] !== lit) {
                    errors.push([si, "The separation symbol could not be found"]);
                } else si++;
                continue;
            }
            if (ch === "!") {
                Y = 1970; M = 1; D = 1; H = 0; I = 0; S = 0; us = 0;
                continue;
            }
            if (ch === "|") {
                resetMissing = true;
                continue;
            }
            if (ch === "+") {
                allowTrailing = true;
                continue;
            }
            if (ch === " ") {
                while (si < slen && (str[si] === " " || str[si] === "\t")) si++;
                continue;
            }
            switch (ch) {
                case "Y": {
                    const d = readDigits(4, 4);
                    if (d === null) errors.push([si, "A four digit year could not be found"]);
                    else { Y = Number(d); hasY = true; }
                    break;
                }
                case "y": {
                    const d = readDigits(2, 2);
                    if (d === null) errors.push([si, "A two digit year could not be found"]);
                    else { const n = Number(d); Y = n >= 70 ? 1900 + n : 2000 + n; hasY = true; }
                    break;
                }
                case "m": case "n": {
                    const d = readDigits(1, 2);
                    if (d === null) errors.push([si, "A two digit month could not be found"]);
                    else { M = Number(d); hasM = true; }
                    break;
                }
                case "M": case "F": {
                    const rest = str.slice(si).toLowerCase();
                    let found = -1, mlen = 0;
                    for (let k = 0; k < 12; k++) {
                        if (rest.startsWith(monsLong[k]) && monsLong[k].length > mlen) { found = k + 1; mlen = monsLong[k].length; }
                        else if (rest.startsWith(monsShort[k]) && monsShort[k].length > mlen) { found = k + 1; mlen = monsShort[k].length; }
                    }
                    if (found < 0) errors.push([si, "A textual month could not be found"]);
                    else { M = found; si += mlen; hasM = true; }
                    break;
                }
                case "d": case "j": {
                    const d = readDigits(1, 2);
                    if (d === null) errors.push([si, "A two digit day could not be found"]);
                    else { D = Number(d); hasD = true; }
                    break;
                }
                case "H": case "G": {
                    const d = readDigits(1, 2);
                    if (d === null) errors.push([si, "A two digit hour could not be found"]);
                    else { H = Number(d); hasH = true; }
                    break;
                }
                case "h": case "g": {
                    const d = readDigits(1, 2);
                    if (d === null) errors.push([si, "A two digit hour could not be found"]);
                    else { H = Number(d); hasH = true; }
                    break;
                }
                case "a": case "A": {
                    const sub = str.slice(si, si + 2).toLowerCase();
                    if (sub === "am" || sub === "pm") { ampm = sub; si += 2; }
                    else errors.push([si, "A meridian could not be found"]);
                    break;
                }
                case "i": {
                    const d = readDigits(2, 2);
                    if (d === null) errors.push([si, "A two digit minute could not be found"]);
                    else { I = Number(d); hasI = true; }
                    break;
                }
                case "s": {
                    const d = readDigits(2, 2);
                    if (d === null) errors.push([si, "A two digit second could not be found"]);
                    else { S = Number(d); hasS = true; }
                    break;
                }
                case "v": {
                    const d = readDigits(3, 3);
                    if (d === null) errors.push([si, "A three digit millisecond could not be found"]);
                    else { us = Number(d) * 1000; hasUs = true; }
                    break;
                }
                case "u": {
                    const d = readDigits(1, 6);
                    if (d === null) errors.push([si, "Microseconds could not be found"]);
                    else { us = parseFracUs(d); hasUs = true; }
                    break;
                }
                case "U": {
                    const m = /^([+-]?\d+)/.exec(str.slice(si));
                    if (!m) errors.push([si, "A unix timestamp could not be found"]);
                    else { unixTs = Number(m[1]); hasUnix = true; parsedTz = "+00:00"; si += m[0].length; }
                    break;
                }
                case "P": case "O": case "p": case "e": case "T": {
                    const m = /^(Z|[+-]\d{2}:?\d{2}|UTC|GMT|[A-Za-z_]+\/[A-Za-z0-9_\/+-]+)/i.exec(str.slice(si));
                    if (!m) errors.push([si, "The timezone could not be found in the database"]);
                    else { parsedTz = m[1] === "z" ? "Z" : m[1]; si += m[0].length; }
                    break;
                }
                case "D": case "l": {
                    const m = /^(Sunday|Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sun|Mon|Tue|Wed|Thu|Fri|Sat)/i.exec(str.slice(si));
                    if (!m) errors.push([si, "A textual day could not be found"]);
                    else si += m[0].length;
                    break;
                }
                case "S": {
                    const m = /^(st|nd|rd|th)/i.exec(str.slice(si));
                    if (m) si += m[0].length;
                    break;
                }
                case "?": case "*": {
                    if (ch === "?" && si < slen) si++;
                    else if (ch === "*") { while (si < slen && /[A-Za-z0-9]/.test(str[si])) si++; }
                    break;
                }
                default: {
                    if (si >= slen) {
                        errors.push([si, "Not enough data available to satisfy format"]);
                    } else if (str[si] !== ch) {
                        errors.push([si, "The separation symbol could not be found"]);
                    } else {
                        si++;
                    }
                    break;
                }
            }
        }
        if (si < slen) {
            if (allowTrailing) warnings.push([si, "Trailing data"]);
            else errors.push([si, "Trailing data"]);
        }
        if (resetMissing) {
            if (!hasY) Y = 1970;
            if (!hasM) M = 1;
            if (!hasD) D = 1;
            if (!hasH) H = 0;
            if (!hasI) I = 0;
            if (!hasS) S = 0;
            if (!hasUs) us = 0;
        } else if (hasH || hasI || hasS || hasUs) {
            // With one part of the time given, the others are 0 instead of the current time's.
            if (!hasH) H = 0;
            if (!hasI) I = 0;
            if (!hasS) S = 0;
            if (!hasUs) us = 0;
        }
        if (ampm !== null) {
            if (ampm === "am" && H === 12) H = 0;
            else if (ampm === "pm" && H < 12) H += 12;
        }
        if (errors.length > 0) {
            rt._lastDateErrors = { warnings: warnings, errors: errors };
            return null;
        }
        let ts;
        if (hasUnix) {
            ts = unixTs;
            if (!hasUs) us = 0;
        } else {
            // Check date/time overflow (rollover produces a warning in PHP)
            const invalidDate = M < 1 || M > 12 || D < 1 || D > daysInMonth(Y, M);
            const invalidTime = H < 0 || H > 23 || I < 0 || I > 59 || S < 0 || S > 59;
            if (invalidDate || invalidTime) {
                warnings.push([si, invalidDate ? "The parsed date was invalid" : "The parsed time was invalid"]);
            }
            const wallUtc = Math.floor(Date.UTC(Y, M - 1, D, H, I, S) / 1000);
            const off1 = resolveTzOffsetSec(parsedTz, wallUtc);
            const off2 = resolveTzOffsetSec(parsedTz, wallUtc - off1);
            ts = wallUtc - off2;
        }
        rt._lastDateErrors = (warnings.length > 0 || errors.length > 0) ? { warnings: warnings, errors: errors } : null;
        return { ts: ts, us: us, tz: parsedTz };
    }
    rt._parseDateByFormat = parseDateByFormat;

    reg("time", function () { return BigInt(Math.floor(Date.now() / 1000)); });
    reg("microtime", function (asFloat) {
        const ms = nowHighResMs();
        if (asFloat && rt.truthy(asFloat)) return ms / 1000.0;
        const sec = Math.floor(ms / 1000);
        const frac = ((ms - sec * 1000) / 1000).toFixed(8);
        return frac + " " + sec;
    });
    reg("hrtime", function (asNum) {
        const ms = _hasPerf ? performance.now() : Date.now();
        const ns = BigInt(Math.round(ms * 1000000));
        if (asNum && rt.truthy(asNum)) return ns;
        const a = rt.makeArr();
        const secs = Math.floor(ms / 1000);
        rt.arrPushInPlace(a, BigInt(secs));
        rt.arrPushInPlace(a, BigInt(Math.round((ms - secs * 1000) * 1000000)));
        return a;
    });
    reg("date", function (fmt, ts) {
        const t = (ts === undefined || rt.deref(ts) === null) ? Math.floor(Date.now() / 1000) : Number(rt.toInt(ts));
        return formatPhpDate(rt.toStr(fmt), t, defaultTz, 0);
    });
    reg("gmdate", function (fmt, ts) {
        const t = (ts === undefined || rt.deref(ts) === null) ? Math.floor(Date.now() / 1000) : Number(rt.toInt(ts));
        return formatPhpDate(rt.toStr(fmt), t, "UTC", 0);
    });
    reg("checkdate", function (month, day, year) {
        const m = Number(rt.toInt(month));
        const d = Number(rt.toInt(day));
        const y = Number(rt.toInt(year));
        if (y < 1 || y > 32767 || m < 1 || m > 12 || d < 1) return false;
        return d <= daysInMonth(y, m);
    });
    reg("strtotime", function (s, base) {
        const b = (base !== undefined && rt.deref(base) !== null) ? Number(rt.toInt(base)) : Math.floor(Date.now() / 1000);
        const res = parsePhpDateTime(rt.toStr(s), defaultTz, b, 0);
        return res.ok ? BigInt(res.ts) : false;
    });
    reg("date_default_timezone_set", function (tz) {
        const name = rt.toStr(tz);
        if (!rt._isZone(name)) return false;
        defaultTz = name;
        return true;
    });
    reg("date_default_timezone_get", function () { return defaultTz; });
    reg("date_get_last_errors", function () { return rt._getDateLastErrors(); });
    reg("date_format", function (obj, fmt) {
        obj = rt.deref(obj);
        if (!obj || obj.__ts === undefined) return false;
        const tz = obj.__tz && obj.__tz.__name ? obj.__tz.__name : (obj.__tzName || defaultTz);
        return formatPhpDate(rt.toStr(fmt), obj.__ts, tz, obj.__us || 0);
    });
    reg("date_create", function (timeStr, tz) {
        return R.newObj("DateTime", arguments.length >= 2 ? [timeStr, tz] : (arguments.length === 1 ? [timeStr] : []), null, null, null, false);
    });
    reg("date_create_immutable", function (timeStr, tz) {
        return R.newObj("DateTimeImmutable", arguments.length >= 2 ? [timeStr, tz] : (arguments.length === 1 ? [timeStr] : []), null, null, null, false);
    });

    // How PHP shows a time zone: an offset, an abbreviation or an identifier.
    function zoneProps(props, tz) {
        props["timezone_type"] = /^[+-]/.test(tz) ? 1n : tz === "UTC" || tz.includes("/") ? 3n : 2n;
        props["timezone"] = tz;
        return props;
    }
    rt._zoneProps = zoneProps;
    function dateView(obj) {
        const tz = obj.__tz && obj.__tz.__name ? obj.__tz.__name : (obj.__tzName || defaultTz);
        const props = Object.assign(Object.create(null), obj.props);
        if (obj.__ts === undefined) return props;
        props["date"] = formatPhpDate("Y-m-d H:i:s.u", obj.__ts, tz, obj.__us || 0);
        return zoneProps(props, tz);
    }
    // Takes the time from the properties `dateView` gives.
    function dateFromProps(obj) {
        const date = rt.deref(obj.props["date"]), tz = rt.deref(obj.props["timezone"]);
        const parsed = typeof date === "string" && typeof tz === "string" ? parsePhpDateTime(date, tz) : { ok: false };
        if (!parsed.ok) rt.throwError("Error", "Invalid serialization data for " + obj.cls.name + " object");
        for (const k of ["date", "timezone_type", "timezone"]) delete obj.props[k];
        obj.__ts = parsed.ts;
        obj.__us = parsed.us;
        obj.__tzName = tz;
        obj.__tz = null;
    }
    // Keeps an error of the parser ("at position N (c): why") for getLastErrors().
    function noteParseError(error) {
        const m = /^at position (\d+) \([^]*?\): (.*)$/.exec(error);
        rt._lastDateErrors = { warnings: [], errors: [[Number(m[1]), m[2]]] };
    }
    function makeDateTimeClass(name, immutable) {
        return R.defClass({
            name: name, kind: "class", view: dateView,
            methods: [
                { name: "__wakeup", vis: 0, builtin: function () { dateFromProps(this); return null; } },
                {
                    name: "__set_state", vis: 0, isStatic: true,
                    builtin: function (arr) {
                        const obj = rt.allocInstance(rt.classes.get(name.toLowerCase()));
                        for (const [k, v] of rt.toArray(arr).m) obj.props[k] = rt.deref(v);
                        dateFromProps(obj);
                        return obj;
                    }
                },
                {
                    name: "__construct", vis: 0,
                    builtin: function (timeStr, tz) {
                        const s = (timeStr === undefined || rt.deref(timeStr) === null) ? "now" : rt.toStr(timeStr) || "now";
                        const tzName = extractTzName(tz) || defaultTz || "UTC";
                        const parsed = parsePhpDateTime(s, tzName);
                        if (!parsed.ok) {
                            noteParseError(parsed.error);
                            rt.throwError("DateMalformedStringException", "Failed to parse time string (" + s + ") " + parsed.error);
                        }
                        rt._lastDateErrors = null;
                        this.__ts = parsed.ts;
                        this.__us = parsed.us;
                        this.__tzName = parsed.tz;
                        if (tz && rt.deref(tz) && rt.deref(tz).__php === 2 && parsed.tz === tzName) {
                            this.__tz = rt.deref(tz);
                        } else {
                            this.__tz = null;
                        }
                    }
                },
                {
                    name: "format", vis: 0,
                    builtin: function (fmt) {
                        const tz = this.__tz && this.__tz.__name ? this.__tz.__name : (this.__tzName || defaultTz);
                        return formatPhpDate(rt.toStr(fmt), this.__ts, tz, this.__us || 0);
                    }
                },
                { name: "getTimestamp", vis: 0, builtin: function () { return BigInt(this.__ts); } },
                { name: "getMicrosecond", vis: 0, builtin: function () { return BigInt(this.__us || 0); } },
                {
                    name: "modify", vis: 0,
                    builtin: function (mod) {
                        const tz = this.__tz && this.__tz.__name ? this.__tz.__name : (this.__tzName || defaultTz);
                        const text = rt.toStr(mod);
                        const res = parsePhpDateTime(text, tz, this.__ts, this.__us || 0, true);
                        if (!res.ok) {
                            noteParseError(res.error);
                            rt.throwError("DateMalformedStringException", name + "::modify(): Failed to parse time string (" + text + ") " + res.error);
                        }
                        const ts = res.ts, us = res.us;
                        if (immutable) {
                            const copy = rt.allocInstance(this.cls);
                            copy.__ts = ts;
                            copy.__us = us;
                            copy.__tz = this.__tz || null;
                            copy.__tzName = this.__tzName || tz;
                            return copy;
                        }
                        this.__ts = ts;
                        this.__us = us;
                        return this;
                    }
                }
            ]
        });
    }
    rt._makeDateTimeClass = makeDateTimeClass;

    // ---- Crypto & Passwords (backed by Rust native `__zipp_php_crypto`) ----
    function cryptoCall(op, a, b, c) {
        if (typeof __zipp_php_crypto === "function") return __zipp_php_crypto(op, a, b, c);
        rt.throwError("Error", "Crypto native unavailable");
    }
    reg("hash", function (algo, data, bin) {
        return cryptoCall("hash", rt.toStr(algo).toLowerCase(), rt.toStr(data), !!(bin && rt.truthy(bin)));
    });
    reg("hash_hmac", function (algo, data, key, bin) {
        return cryptoCall("hmac", rt.toStr(algo).toLowerCase(), rt.toStr(data), rt.toStr(key) + "\0" + (bin && rt.truthy(bin) ? "1" : "0"));
    });
    reg("md5", function (s, bin) { return cryptoCall("hash", "md5", rt.toStr(s), !!(bin && rt.truthy(bin))); });
    reg("sha1", function (s, bin) { return cryptoCall("hash", "sha1", rt.toStr(s), !!(bin && rt.truthy(bin))); });
    reg("crc32", function (s) { return cryptoCall("crc32", rt.toStr(s), "", false); });
    reg("hash_equals", function (a, b) {
        a = rt.toStr(a); b = rt.toStr(b);
        if (a.length !== b.length) return false;
        let diff = 0;
        for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
        return diff === 0;
    });
    reg("random_bytes", function (len) {
        const n = Number(rt.toInt(len));
        if (n < 1) rt.throwError("ValueError", "random_bytes(): Argument #1 ($length) must be greater than 0");
        return cryptoCall("random_bytes", n, "", false);
    });
    reg("random_int", function (min, max) {
        const lo = rt.toInt(min), hi = rt.toInt(max);
        if (lo > hi) rt.throwError("ValueError", "random_int(): Argument #1 ($min) must be less than or equal to argument #2 ($max)");
        if (lo === hi) return lo;
        const raw = cryptoCall("random_bytes", 8, "", false);
        let u = 0n;
        for (let i = 0; i < 8; i++) u = (u << 8n) | BigInt(raw.charCodeAt(i) & 0xFF);
        return lo + (u % (hi - lo + 1n));
    });
    reg("password_hash", function (pw, algo, opts) {
        const salt = cryptoCall("random_bytes", 16, "", false);
        const saltHex = rt.funcs.get("bin2hex").builtin(salt);
        const dk = cryptoCall("pbkdf2", rt.toStr(pw), saltHex, 60000);
        return "$zipp$sha256$60000$" + saltHex + "$" + dk;
    });
    reg("password_verify", function (pw, hash) {
        const parts = rt.toStr(hash).split("$");
        if (parts.length !== 6 || parts[1] !== "zipp") return false;
        const iter = Number(parts[3]) || 60000;
        const saltHex = parts[4];
        const expected = parts[5];
        const dk = cryptoCall("pbkdf2", rt.toStr(pw), saltHex, iter);
        return rt.funcs.get("hash_equals").builtin(expected, dk);
    });

    // ---- OpenSSL symmetric encryption (`openssl_encrypt` / `openssl_decrypt`) ----
    defC("OPENSSL_RAW_DATA", 1n);
    defC("OPENSSL_ZERO_PADDING", 2n);
    const opensslCiphers = {
        "aes-128-cbc": 16n, "aes-192-cbc": 16n, "aes-256-cbc": 16n,
        "aes-128-gcm": 12n, "aes-192-gcm": 12n, "aes-256-gcm": 12n,
        "aes-128-ctr": 16n, "aes-192-ctr": 16n, "aes-256-ctr": 16n,
        "aes-128-ecb": 0n, "aes-192-ecb": 0n, "aes-256-ecb": 0n
    };
    reg("openssl_cipher_iv_length", function (cipher) {
        const c = rt.toStr(cipher).toLowerCase();
        return Object.prototype.hasOwnProperty.call(opensslCiphers, c) ? opensslCiphers[c] : false;
    });
    reg("openssl_get_cipher_methods", function (aliases) {
        const a = rt.makeArr();
        const keys = Object.keys(opensslCiphers);
        for (let i = 0; i < keys.length; i++) rt.arrPushInPlace(a, keys[i]);
        if (aliases && rt.truthy(aliases)) {
            for (let i = 0; i < keys.length; i++) rt.arrPushInPlace(a, keys[i].toUpperCase());
        }
        return a;
    });
    reg("openssl_random_pseudo_bytes", function (len, strongRef) {
        const n = Number(rt.toInt(len));
        if (n < 1) rt.throwError("ValueError", "openssl_random_pseudo_bytes(): Argument #1 ($length) must be greater than 0");
        if (strongRef && strongRef.__php === 5) strongRef.v = true;
        return cryptoCall("random_bytes", n, "", false);
    }, 2);
    reg("openssl_encrypt", function (data, cipher, key, options, iv, tagRef, aad, tagLen) {
        const fast = R.__nOsslEnc(data, cipher, key, options, iv, tagRef, aad, tagLen);
        if (fast !== undefined) return fast;
        const algo = rt.toStr(cipher).toLowerCase();
        if (!Object.prototype.hasOwnProperty.call(opensslCiphers, algo)) return false;
        const opts = (options !== undefined && rt.deref(options) !== null) ? Number(rt.toInt(options)) : 0;
        const ivStr = (iv !== undefined && rt.deref(iv) !== null) ? rt.toStr(iv) : "";
        const aadStr = (aad !== undefined && rt.deref(aad) !== null) ? rt.toStr(aad) : "";
        const tLen = (tagLen !== undefined && rt.deref(tagLen) !== null) ? Number(rt.toInt(tagLen)) : 16;
        const res = cryptoCall("aes_encrypt", [algo, rt.toStr(data), rt.toStr(key), ivStr, opts, aadStr, tLen], "", false);
        if (res === null || res === undefined || res === false) return false;
        let ct;
        if (Array.isArray(res)) {
            ct = res[0];
            if (tagRef && tagRef.__php === 5) tagRef.v = res[1];
        } else {
            ct = res;
        }
        if ((opts & 1) !== 0) return ct;
        return rt.funcs.get("base64_encode").builtin(ct);
    }, 32);
    reg("openssl_decrypt", function (data, cipher, key, options, iv, tag, aad) {
        const fast = R.__nOsslDec(data, cipher, key, options, iv, tag, aad);
        if (fast !== undefined) return fast;
        const algo = rt.toStr(cipher).toLowerCase();
        if (!Object.prototype.hasOwnProperty.call(opensslCiphers, algo)) return false;
        const opts = (options !== undefined && rt.deref(options) !== null) ? Number(rt.toInt(options)) : 0;
        let raw = rt.toStr(data);
        if ((opts & 1) === 0) {
            const dec = rt.funcs.get("base64_decode").builtin(raw, true);
            if (dec === false) return false;
            raw = dec;
        }
        const ivStr = (iv !== undefined && rt.deref(iv) !== null) ? rt.toStr(iv) : "";
        const tagStr = (tag !== undefined && rt.deref(tag) !== null) ? rt.toStr(tag) : "";
        const aadStr = (aad !== undefined && rt.deref(aad) !== null) ? rt.toStr(aad) : "";
        const res = cryptoCall("aes_decrypt", [algo, raw, rt.toStr(key), ivStr, opts, aadStr, tagStr], "", false);
        return (res === null || res === undefined || res === false) ? false : res;
    });

    // ---- Output buffering builtins ----
    reg("ob_start", function (cb) {
        rt.obStack.push({ chunks: [], cb: cb !== undefined && rt.deref(cb) !== null ? rt.deref(cb) : null });
        return true;
    });
    reg("ob_get_level", function () { return BigInt(rt.obStack.length); });
    reg("ob_get_contents", function () {
        if (rt.obStack.length === 0) return false;
        return rt.obStack[rt.obStack.length - 1].chunks.join("");
    });
    reg("ob_get_length", function () {
        if (rt.obStack.length === 0) return false;
        return BigInt(rt.obStack[rt.obStack.length - 1].chunks.join("").length);
    });
    reg("ob_clean", function () {
        if (rt.obStack.length === 0) return false;
        rt.obStack[rt.obStack.length - 1].chunks.length = 0;
        return true;
    });
    reg("ob_end_clean", function () {
        if (rt.obStack.length === 0) return false;
        rt.obStack.pop();
        return true;
    });
    reg("ob_get_clean", function () {
        if (rt.obStack.length === 0) return false;
        const top = rt.obStack.pop();
        return top.chunks.join("");
    });
    reg("ob_flush", function () {
        if (rt.obStack.length === 0) return false;
        const top = rt.obStack[rt.obStack.length - 1];
        const text = top.chunks.join("");
        top.chunks.length = 0;
        if (rt.obStack.length > 1) rt.obStack[rt.obStack.length - 2].chunks.push(text);
        else rt.writeRaw(text);
        return true;
    });
    reg("ob_end_flush", function () {
        if (rt.obStack.length === 0) return false;
        const top = rt.obStack.pop();
        let text = top.chunks.join("");
        if (top.cb !== null) text = rt.toStr(rt.call(top.cb, [text, 9n], null, null, false));
        if (rt.obStack.length > 0) rt.obStack[rt.obStack.length - 1].chunks.push(text);
        else rt.writeRaw(text);
        return true;
    });

    // ---- Filesystem (Rust native `__zipp_php_fs`; contents and streams are in streams.js) ----
    const fsCall = function (op, a, b, c) { return rt.fsCall(op, a, b, c); };

    reg("file_exists", function (p) { return !!fsCall("exists", rt.toStr(p), "", ""); });
    reg("is_file", function (p) { return !!fsCall("is_file", rt.toStr(p), "", ""); });
    reg("is_dir", function (p) { return !!fsCall("is_dir", rt.toStr(p), "", ""); });
    reg("is_readable", function (p) { return !!fsCall("exists", rt.toStr(p), "", ""); });
    reg("is_writable", function (p) { return !!fsCall("exists", rt.toStr(p), "", ""); });
    reg("filesize", function (p) { const r = fsCall("size", rt.toStr(p), "", ""); return r === null ? false : BigInt(r); });
    reg("filemtime", function (p) { const r = fsCall("mtime", rt.toStr(p), "", ""); return r === null ? false : BigInt(r); });
    reg("mkdir", function (p, mode, rec) { return !!fsCall("mkdir", rt.toStr(p), rec && rt.truthy(rec) ? "1" : "0", ""); });
    reg("rmdir", function (p) { return !!fsCall("rmdir", rt.toStr(p), "", ""); });
    reg("unlink", function (p) { return !!fsCall("unlink", rt.toStr(p), "", ""); });
    reg("rename", function (a, b) { return !!fsCall("rename", rt.toStr(a), rt.toStr(b), ""); });
    reg("copy", function (a, b) { return !!fsCall("copy", rt.toStr(a), rt.toStr(b), ""); });
    reg("realpath", function (p) { const r = fsCall("realpath", rt.toStr(p), "", ""); return r === null ? false : r; });
    reg("getcwd", function () { return fsCall("cwd", "", "", "") || "/"; });
    reg("sys_get_temp_dir", function () { return fsCall("tmpdir", "", "", "") || "/tmp"; });
    defC("GLOB_ERR", 1n);
    defC("GLOB_MARK", 2n);
    defC("GLOB_NOSORT", 4n);
    defC("GLOB_NOCHECK", 16n);
    defC("GLOB_NOESCAPE", 64n);
    defC("GLOB_BRACE", 1024n);
    defC("GLOB_ONLYDIR", 8192n);
    defC("GLOB_AVAILABLE_FLAGS", 9303n);
    reg("glob", function (pattern, flags) {
        const fl = (flags !== undefined && rt.deref(flags) !== null) ? Number(rt.toInt(flags)) : 0;
        const list = fsCall("glob", rt.toStr(pattern), String(fl), "");
        if (!Array.isArray(list)) return false;
        const out = rt.makeArr();
        for (let i = 0; i < list.length; i++) rt.arrPushInPlace(out, list[i]);
        return out;
    });
    function buildStatArr(raw) {
        if (!Array.isArray(raw) || raw.length < 13) return false;
        const a = rt.makeArr();
        const keys = ["dev", "ino", "mode", "nlink", "uid", "gid", "rdev", "size", "atime", "mtime", "ctime", "blksize", "blocks"];
        for (let i = 0; i < 13; i++) rt.arrSetInPlace(a, BigInt(i), BigInt(Math.trunc(raw[i])));
        for (let i = 0; i < 13; i++) rt.arrSetInPlace(a, keys[i], BigInt(Math.trunc(raw[i])));
        return a;
    }
    reg("stat", function (p) { return buildStatArr(fsCall("stat", rt.toStr(p), "", "")); });
    reg("lstat", function (p) { return buildStatArr(fsCall("stat", rt.toStr(p), "", "")); });
    reg("dirname", function (p, levels) {
        let s = rt.toStr(p).replace(/\\/g, "/");
        const n = levels === undefined ? 1 : Math.max(1, Number(rt.toInt(levels)));
        for (let i = 0; i < n; i++) {
            s = s.replace(/\/+$/, "");
            const idx = s.lastIndexOf("/");
            if (idx < 0) return ".";
            s = idx === 0 ? "/" : s.slice(0, idx);
        }
        return s;
    });
    reg("basename", function (p, suffix) {
        let s = rt.toStr(p).replace(/\\/g, "/").replace(/\/+$/, "");
        const idx = s.lastIndexOf("/");
        if (idx >= 0) s = s.slice(idx + 1);
        if (suffix !== undefined) {
            const suf = rt.toStr(suffix);
            if (suf && s.endsWith(suf)) s = s.slice(0, s.length - suf.length);
        }
        return s;
    });
    reg("pathinfo", function (p, flags) {
        const dir = rt.funcs.get("dirname").builtin(p);
        const base = rt.funcs.get("basename").builtin(p);
        const dot = base.lastIndexOf(".");
        const ext = dot > 0 ? base.slice(dot + 1) : "";
        const fname = dot > 0 ? base.slice(0, dot) : base;
        if (flags !== undefined) {
            const f = Number(rt.toInt(flags));
            if (f === 1) return dir;
            if (f === 2) return base;
            if (f === 4) return ext;
            if (f === 8) return fname;
        }
        const out = rt.makeArr();
        rt.arrSetInPlace(out, "dirname", dir);
        rt.arrSetInPlace(out, "basename", base);
        if (ext) rt.arrSetInPlace(out, "extension", ext);
        rt.arrSetInPlace(out, "filename", fname);
        return out;
    });

    defC("SEEK_SET", 0n);
    defC("SEEK_CUR", 1n);
    defC("SEEK_END", 2n);

    // ---- filter_var ----
    reg("filter_var", function (val, filter) {
        val = rt.deref(val);
        const f = filter === undefined ? 516 : Number(rt.toInt(filter));
        const s = rt.toStr(val);
        if (f === 274) return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(s) ? s : false; // EMAIL
        if (f === 273) return /^https?:\/\/[^\s/$.?#].[^\s]*$/i.test(s) ? s : false; // URL
        if (f === 257) { const p = rt.parseNumericString(s); return (p && p.isInt) ? p.iv : false; } // INT
        if (f === 259) { const p = rt.parseNumericString(s); return p ? p.fv : false; } // FLOAT
        if (f === 258) { // BOOL
            const lo = s.trim().toLowerCase();
            if (["1", "true", "on", "yes"].includes(lo) || val === true || val === 1n) return true;
            if (["0", "false", "off", "no", ""].includes(lo) || val === false || val === 0n) return false;
            return false;
        }
        if (f === 275) { // IPv4/IPv6 basic
            const parts = s.split(".");
            if (parts.length === 4 && parts.every(x => /^\d+$/.test(x) && Number(x) <= 255)) return s;
            if (s.includes(":") && /^[0-9a-fA-F:]+$/.test(s)) return s;
            return false;
        }
        return s;
    });
})(__zipp_php);
