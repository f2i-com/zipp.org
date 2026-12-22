/* ZIPP PHP runtime — core value model, arithmetic, comparisons, scopes, output buffering. Apache-2.0.
 *
 * Value representation on ZIPP's JS VM:
 *   null    -> PHP null
 *   boolean -> PHP bool
 *   bigint  -> PHP int (exact signed 64-bit; arithmetic overflow promotes to float)
 *   number  -> PHP float (IEEE-754 f64)
 *   string  -> PHP byte-string (Latin-1 code units U+0000..=U+00FF; O(1) strlen/index/rope concat)
 *   object with __php === 1 -> PhpArray (ordered int/string map, sticky-shared CoW)
 *   object with __php === 2 -> PhpObject (class/enum instance)
 *   object with __php === 3 -> PhpClosure / PhpFunc
 *   object with __php === 4 -> PhpResource
 *   object with __php === 5 -> PhpRef (reference cell { __php: 5, v, n })
 *
 * `n` counts what holds a cell: variables, array elements, properties, captures and running
 * calls. A holder that goes away unnoticed leaves it too high, never too low, so a cell with
 * `n === 1` in an array or a property is certain to be a plain value to PHP as well.
 */
var __zipp_php = (function () {
    "use strict";
    const R = {};
    const rt = {};
    R.__rt = rt;

    const I64_MIN = -9223372036854775808n;
    const I64_MAX = 9223372036854775807n;
    const U64_MASK = 0xFFFFFFFFFFFFFFFFn;
    rt.I64_MIN = I64_MIN;
    rt.I64_MAX = I64_MAX;

    // ---- Internal exit signal ----
    function PhpExit(code) {
        this.isPhpExit = true;
        this.code = code;
    }
    rt.PhpExit = PhpExit;

    // ---- Byte-string <-> UTF-8 helpers ----
    // Pure ASCII strings (the common case) pass through after a quick scan.
    const NON_ASCII = /[^\x00-\x7f]/;
    function isAscii(s) { return !NON_ASCII.test(s); }
    rt.isAscii = isAscii;
    function byteArray(s) {
        const bytes = new Uint8Array(s.length);
        for (let i = 0; i < s.length; i++) bytes[i] = s.charCodeAt(i) & 0xFF;
        return bytes;
    }
    function bytesToUtf8(s) {
        if (isAscii(s)) return s;
        return new TextDecoder("utf-8", { fatal: false, ignoreBOM: true }).decode(byteArray(s));
    }
    rt.isUtf8 = function (s) {
        if (isAscii(s)) return true;
        try {
            new TextDecoder("utf-8", { fatal: true }).decode(byteArray(s));
            return true;
        } catch (e) { return false; }
    };
    // Lower case for ASCII letters only, as PHP does for byte strings.
    rt.asciiLower = function (s) {
        return isAscii(s) ? s.toLowerCase() : s.replace(/[A-Z]+/g, function (m) { return m.toLowerCase(); });
    };
    function utf8ToBytes(s) {
        if (isAscii(s)) return s;
        const bytes = new TextEncoder().encode(s);
        let out = "";
        for (let i = 0; i < bytes.length; i++) out += String.fromCharCode(bytes[i]);
        return out;
    }
    rt.bytesToUtf8 = bytesToUtf8;
    rt.utf8ToBytes = utf8ToBytes;

    // ---- References & CoW sharing ----
    function isRef(v) { return v !== null && typeof v === "object" && v.__php === 5; }
    function deref(v) { return (v !== null && typeof v === "object" && v.__php === 5) ? v.v : v; }
    function mkRef(v) { return { __php: 5, v: deref(v), n: 1 }; }
    function share(v) {
        if (v !== null && typeof v === "object") {
            if (v.__php === 5) v = v.v;
            if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
        }
        return v;
    }
    R.ref = mkRef;
    R.deref = deref;
    R.share = share;
    R.rset = function (ref, v) {
        v = share(v);
        ref.v = v;
        return v;
    };
    R.rsetOwned = function (ref, v) {
        ref.v = v;
        return v;
    };
    // Another place holds `ref` from now on.
    function hold(ref) {
        if (!isRef(ref)) return mkRef(ref);
        ref.n++;
        return ref;
    }
    rt.hold = hold;
    R.hold = hold;
    // A variable leaves the cell `old` for `ref` (`$a = &$b`, a step of `foreach (... as &$a)`).
    R.rebind = function (old, ref) {
        ref = hold(ref);
        old.n--;
        return ref;
    };
    // `unset($a)`: the variable gets a cell of its own.
    R.unbind = function (old) {
        old.n--;
        return { __php: 5, v: null, n: 1 };
    };
    rt.isRef = isRef;
    rt.deref = deref;
    rt.mkRef = mkRef;
    rt.share = share;

    // ---- Error suppression & registries ----
    let suppressDepth = 0;
    let errorReportingLevel = 32767n; // E_ALL
    let errorHandler = null;
    const errorHandlerStack = [];
    let exceptionHandler = null;
    const exceptionHandlerStack = [];
    const shutdownFns = [];
    rt.suppressDepth = function () { return suppressDepth; };
    // Under `@` only the errors that end the program are reported.
    rt.errorReporting = function (v) {
        const prev = suppressDepth > 0 ? errorReportingLevel & 4437n : errorReportingLevel;
        if (v !== undefined && deref(v) !== null) errorReportingLevel = toInt(v);
        return prev;
    };
    // The handler as { cb, levels }, or null.
    rt.setErrorHandler = function (cb, levels) {
        cb = deref(cb);
        const prev = errorHandler;
        errorHandlerStack.push(prev);
        errorHandler = cb === null ? null : { cb: cb, levels: levels === undefined ? 32767n : toInt(levels) };
        return prev === null ? null : prev.cb;
    };
    rt.restoreErrorHandler = function () {
        errorHandler = errorHandlerStack.length > 0 ? errorHandlerStack.pop() : null;
        return true;
    };
    // Calls the program's error handler, if it takes errors of `level`. Returns whether it dealt
    // with this one. An error raised while the handler runs does not go to it again.
    rt.handleError = function (level, message, file, line) {
        const handler = errorHandler;
        if (handler === null || (handler.levels & level) === 0n) return false;
        errorHandler = null;
        try {
            return rt.call(handler.cb, [level, message, file, line], null, null, false) !== false;
        } finally {
            if (errorHandler === null) errorHandler = handler;
        }
    };
    rt.setExceptionHandler = function (cb) {
        const prev = exceptionHandler;
        exceptionHandlerStack.push(prev);
        exceptionHandler = cb;
        return prev;
    };
    rt.restoreExceptionHandler = function () {
        exceptionHandler = exceptionHandlerStack.length > 0 ? exceptionHandlerStack.pop() : null;
        return true;
    };
    rt.getExceptionHandler = function () { return exceptionHandler; };
    rt.registerShutdown = function (cb, args) { shutdownFns.push({ cb: cb, args: args }); };
    rt.runShutdown = function () {
        while (shutdownFns.length > 0) {
            const item = shutdownFns.shift();
            try { rt.call(item.cb, item.args, null, null, false); } catch (e) {
                if (e && e.isPhpExit) { rt.setExitStatus(e.code); break; }
            }
        }
    };
    R.supPush = function () { suppressDepth++; };
    R.supPop = function () { if (suppressDepth > 0) suppressDepth--; };

    // ---- Output buffering ----
    const obStack = [];
    let rawOutputBuf = "";
    let headersSentFlag = false;
    rt.obStack = obStack;
    rt.headersSent = function () { return headersSentFlag; };
    rt.markHeadersSent = function () { headersSentFlag = true; };
    rt.resetOutput = function () {
        obStack.length = 0;
        rawOutputBuf = "";
        headersSentFlag = false;
    };
    rt.takeRawOutput = function () {
        const out = rawOutputBuf;
        rawOutputBuf = "";
        return out;
    };
    function writeRaw(s) {
        if (s.length === 0) return;
        headersSentFlag = true;
        if (typeof __zipp_php_output === "function") {
            __zipp_php_output(s);
        } else {
            rawOutputBuf += s;
        }
    }
    function echoStr(s) {
        if (s.length === 0) return;
        if (obStack.length > 0) {
            obStack[obStack.length - 1].chunks.push(s);
        } else {
            writeRaw(s);
        }
    }
    rt.writeRaw = writeRaw;
    rt.echoStr = echoStr;
    rt.flushAllOb = function () {
        while (obStack.length > 0) {
            const top = obStack.pop();
            let text = top.chunks.join("");
            if (top.cb !== null) {
                try { text = toStr(rt.call(top.cb, [text, 9n], null, null, false)); } catch (_) {}
            }
            if (obStack.length > 0) {
                obStack[obStack.length - 1].chunks.push(text);
            } else {
                writeRaw(text);
            }
        }
    };
    R.echo = function (v) {
        echoStr(toStr(deref(v)));
    };
    R.print = function (v) {
        echoStr(toStr(deref(v)));
        return 1n;
    };
    R.exit = function (v) {
        v = deref(v);
        if (typeof v === "string") {
            echoStr(v);
            throw new PhpExit(0);
        }
        const code = (v === null || v === undefined) ? 0 : Number(toInt(v));
        throw new PhpExit(code);
    };

    // ---- Global scopes & superglobals ----
    const globalScope = new Map();
    const superglobals = new Set([
        "GLOBALS", "_SERVER", "_GET", "_POST", "_FILES",
        "_COOKIE", "_SESSION", "_REQUEST", "_ENV"
    ]);
    rt.globalScope = globalScope;
    rt.superglobals = superglobals;

    function getGlobalRef(name) {
        name = rt.toStr(name);
        let cell = globalScope.get(name);
        if (cell === undefined) {
            cell = mkRef(null);
            globalScope.set(name, cell);
        }
        return cell;
    }
    rt.getGlobalRef = getGlobalRef;
    R.gref = getGlobalRef;
    R.gget = function (key, quiet) {
        const name = rt.toStr(key);
        if (name === "GLOBALS") return makeGlobalsArray();
        const cell = globalScope.get(name);
        if (cell === undefined) return null;
        return cell.v;
    };
    R.gisset = function (key) {
        const name = rt.toStr(key);
        if (name === "GLOBALS") return true;
        const cell = globalScope.get(name);
        return cell !== undefined && cell.v !== null;
    };
    R.gset = function (key, val) {
        const name = rt.toStr(key);
        val = share(val);
        let cell = globalScope.get(name);
        if (cell === undefined) {
            cell = { __php: 5, v: val, n: 1 };
            globalScope.set(name, cell);
        } else {
            cell.v = val;
        }
        return val;
    };
    R.gsetOwned = function (key, val) {
        const name = rt.toStr(key);
        let cell = globalScope.get(name);
        if (cell === undefined) {
            cell = { __php: 5, v: val, n: 1 };
            globalScope.set(name, cell);
        } else {
            cell.v = val;
        }
        return val;
    };
    function bindName(scope, name, ref) {
        const old = scope.get(name);
        scope.set(name, hold(ref));
        if (old !== undefined) old.n--;
    }
    function unsetName(scope, name) {
        const old = scope.get(name);
        if (old !== undefined) { old.n--; scope.delete(name); }
    }
    R.gbind = function (key, ref) { bindName(globalScope, rt.toStr(key), ref); };
    R.gunset = function (key) {
        const name = rt.toStr(key);
        if (name !== "GLOBALS") unsetName(globalScope, name);
    };
    R.newScope = function () { return new Map(); };

    // `$GLOBALS` returns a live PhpArray snapshot/proxy over globalScope.
    function makeGlobalsArray() {
        const arr = rt.makeArr();
        arr.hasRefs = true;
        for (const [k, cell] of globalScope) {
            if (k === "GLOBALS") continue;
            arr._list = false; arr._e = null;
            arr.m.set(k, hold(cell));
        }
        return arr;
    }

    R.sget = function (scope, name, quiet) {
        if (name === "GLOBALS") return makeGlobalsArray();
        const target = superglobals.has(name) ? globalScope : scope;
        const cell = target.get(name);
        if (cell === undefined) return null;
        return cell.v;
    };
    R.sref = function (scope, name) {
        const target = superglobals.has(name) ? globalScope : scope;
        let cell = target.get(name);
        if (cell === undefined) {
            cell = mkRef(null);
            target.set(name, cell);
        }
        return cell;
    };
    R.sset = function (scope, name, val) {
        val = share(val);
        const target = superglobals.has(name) ? globalScope : scope;
        let cell = target.get(name);
        if (cell === undefined) {
            cell = { __php: 5, v: val, n: 1 };
            target.set(name, cell);
        } else {
            cell.v = val;
        }
        return val;
    };
    R.ssetOwned = function (scope, name, val) {
        const target = superglobals.has(name) ? globalScope : scope;
        let cell = target.get(name);
        if (cell === undefined) {
            cell = { __php: 5, v: val, n: 1 };
            target.set(name, cell);
        } else {
            cell.v = val;
        }
        return val;
    };
    R.sbind = function (scope, name, ref) {
        bindName(superglobals.has(name) ? globalScope : scope, name, ref);
    };
    R.sunset = function (scope, name) {
        unsetName(superglobals.has(name) ? globalScope : scope, name);
    };
    R.stref = function (fnObj, name, initFn) {
        if (!fnObj.statics) fnObj.statics = new Map();
        let cell = fnObj.statics.get(name);
        if (cell === undefined) {
            const val = initFn ? share(deref(initFn())) : null;
            cell = { __php: 5, v: val, n: 1 };
            fnObj.statics.set(name, cell);
        }
        return cell;
    };

    // ---- Constants & Functions registries ----
    const funcs = new Map();       // canonical lowercase fqn -> PhpFunc/builtin
    const consts = new Map();      // fqn (case-sensitive in PHP 8) -> value
    const includedFiles = new Set();
    // Lower-case names that some function or method with a by-reference parameter has.
    const refNames = Object.create(null);
    rt.refNames = refNames;
    R.refNames = refNames;
    rt.funcs = funcs;
    rt.consts = consts;
    rt.includedFiles = includedFiles;

    R.defConst = function (name, val) {
        consts.set(name, share(deref(val)));
    };
    R.getConst = function (fqn, fallback) {
        if (consts.has(fqn)) return consts.get(fqn);
        if (fallback !== null && consts.has(fallback)) return consts.get(fallback);
        // Case-insensitive lookup for true/false/null just in case
        const lo = fqn.toLowerCase();
        if (lo === "true") return true;
        if (lo === "false") return false;
        if (lo === "null") return null;
        rt.throwError("Error", 'Undefined constant "' + fqn + '"');
    };

    // ---- Type conversions (PHP 8.x) ----
    function truthy(v) {
        v = deref(v);
        if (v === null || v === undefined || v === false) return false;
        if (v === true) return true;
        if (typeof v === "bigint") return v !== 0n;
        if (typeof v === "number") return v !== 0.0; // Note: NaN is truthy in PHP!
        if (typeof v === "string") return v.length > 0 && v !== "0";
        if (typeof v === "object") {
            if (v.__php === 1) return v.m.size > 0;
            return true;
        }
        return true;
    }

    // Returns null (not numeric) or { isInt, iv, fv, oflow }. `oflow` is the sign of an
    // integer string that is outside int64 (`iv` is then saturated), otherwise 0.
    function parseNumericString(s) {
        let i = 0, n = s.length;
        if (n === 0) return null;
        // Only whitespace, a sign, '.' or a digit can start a numeric string.
        const c0 = s.charCodeAt(0);
        if (c0 > 57 || (c0 < 48 && c0 !== 45 && c0 !== 43 && c0 !== 46 && c0 !== 32 && (c0 < 9 || c0 > 13))) return null;
        while (i < n && (s.charCodeAt(i) === 32 || s.charCodeAt(i) === 9 || s.charCodeAt(i) === 10 || s.charCodeAt(i) === 13 || s.charCodeAt(i) === 11 || s.charCodeAt(i) === 12)) i++;
        let j = n;
        while (j > i && (s.charCodeAt(j - 1) === 32 || s.charCodeAt(j - 1) === 9 || s.charCodeAt(j - 1) === 10 || s.charCodeAt(j - 1) === 13 || s.charCodeAt(j - 1) === 11 || s.charCodeAt(j - 1) === 12)) j--;
        if (i === j) return null;
        const t = s.slice(i, j);
        if (/^[+-]?\d+$/.test(t)) return intToken(t);
        if (/^[+-]?(\d+\.\d*|\.\d+|\d+)([eE][+-]?\d+)?$/.test(t)) return floatToken(t);
        return null;
    }
    rt.parseNumericString = parseNumericString;

    // Digits with an optional sign: an int64, or a float when out of range.
    function intToken(t) {
        if (t.length <= 15) {
            const f = Number(t);
            return { isInt: true, iv: BigInt(f), fv: f, oflow: 0 };
        }
        const bi = BigInt(t);
        if (bi >= I64_MIN && bi <= I64_MAX) return { isInt: true, iv: bi, fv: Number(bi), oflow: 0 };
        return { isInt: false, iv: bi < 0n ? I64_MIN : I64_MAX, fv: Number(t), oflow: bi < 0n ? -1 : 1 };
    }
    // PHP converts a float string to int by saturating, unlike a float value, which wraps.
    function floatToken(t) {
        const f = Number(t);
        let iv;
        if (f >= 9223372036854775808) iv = I64_MAX;
        else if (f < -9223372036854775808) iv = I64_MIN;
        else iv = floatToInt64(f);
        return { isInt: false, iv: iv, fv: f, oflow: 0 };
    }

    function parseLeadingNumeric(s) {
        // Used for `(int)` / `(float)` casts on strings (leading whitespace + sign + digits).
        let i = 0, n = s.length;
        while (i < n && (s.charCodeAt(i) === 32 || s.charCodeAt(i) === 9 || s.charCodeAt(i) === 10 || s.charCodeAt(i) === 13 || s.charCodeAt(i) === 11 || s.charCodeAt(i) === 12)) i++;
        const rest = s.slice(i);
        const mf = /^[+-]?(\d+\.\d*|\.\d+|\d+)([eE][+-]?\d+)?/.exec(rest);
        if (!mf) return { isInt: true, iv: 0n, fv: 0.0, oflow: 0 };
        const tok = mf[0];
        if (!tok.includes(".") && !tok.includes("e") && !tok.includes("E")) return intToken(tok);
        return floatToken(tok);
    }
    rt.parseLeadingNumeric = parseLeadingNumeric;

    function floatToInt64(f) {
        if (!Number.isFinite(f)) return 0n;
        const t = Math.trunc(f);
        if (t === 0) return 0n;
        // PHP wraps floats >= 2^63 via two's complement mod 2^64 on x86-64/standard builds or clamps
        if (t >= -9223372036854775808 && t < 9223372036854775808) {
            return BigInt(t);
        }
        return BigInt.asIntN(64, BigInt(Math.trunc(t)));
    }
    rt.floatToInt64 = floatToInt64;

    function toInt(v) {
        v = deref(v);
        if (typeof v === "bigint") return v;
        if (typeof v === "number") return floatToInt64(v);
        if (v === true) return 1n;
        if (v === false || v === null || v === undefined) return 0n;
        if (typeof v === "string") return parseLeadingNumeric(v).iv;
        if (typeof v === "object") {
            if (v.__php === 1) return v.m.size > 0 ? 1n : 0n;
            if (v.__php === 4) return BigInt(v.id || 1);
            return 1n;
        }
        return 0n;
    }

    function toFloat(v) {
        v = deref(v);
        if (typeof v === "number") return v;
        if (typeof v === "bigint") return Number(v);
        if (v === true) return 1.0;
        if (v === false || v === null || v === undefined) return 0.0;
        if (typeof v === "string") return parseLeadingNumeric(v).fv;
        if (typeof v === "object") {
            if (v.__php === 1) return v.m.size > 0 ? 1.0 : 0.0;
            return 1.0;
        }
        return 0.0;
    }

    // ---- Float to text ----
    // `[digits, decpt]` of a positive finite float: value = 0.digits * 10^decpt, trailing zeros removed.
    function floatDigits(exp) {
        const e = exp.indexOf("e");
        let d = exp.charAt(0) + exp.slice(2, e);
        let n = d.length;
        while (n > 1 && d.charCodeAt(n - 1) === 48) n--;
        if (n < d.length) d = d.slice(0, n);
        return [d, Number(exp.slice(e + 1)) + 1];
    }
    // `x.toExponential(p - 1)` rounds an exact tie up; PHP rounds it to even.
    function expHalfEven(x, p) {
        const s = x.toExponential(p - 1);
        const e = s.indexOf("e");
        const last = s.charCodeAt(e - 1);
        if ((last & 1) === 0) return s;
        const k = p - 1 - Number(s.slice(e + 1));
        return isTie(x, k) ? s.slice(0, e - 1) + String.fromCharCode(last - 1) + s.slice(e) : s;
    }
    // Is `x` (positive) exactly half way between two decimals with `k` digits after the point?
    // x * 10^k = j + 1/2 needs x to be an odd multiple of 2^-(k+1).
    function isTie(x, k) {
        if (k >= 0) {
            if (k > 1000) return false;
            const y = x * Math.pow(2, k + 1);
            return y < 9007199254740992 && y % 2 === 1;
        }
        const u = 10n ** BigInt(-k);
        return Number.isInteger(x) && BigInt(x) % u === u / 2n;
    }
    // The layout of C's %G: an exponent below -4 or from `prec` digits on, otherwise plain.
    function layoutG(neg, d, decpt, prec, expChar) {
        const sign = neg ? "-" : "";
        if (decpt < -3 || decpt > prec) {
            const e = decpt - 1;
            return sign + d.charAt(0) + "." + (d.length > 1 ? d.slice(1) : "0") + expChar + (e < 0 ? "-" : "+") + Math.abs(e);
        }
        if (decpt <= 0) return sign + "0." + "0".repeat(-decpt) + d;
        if (d.length <= decpt) return sign + d + "0".repeat(decpt - d.length);
        return sign + d.slice(0, decpt) + "." + d.slice(decpt);
    }
    // %.{prec}G as used by echo, string conversion and sprintf("%G").
    function formatFloatG(n, prec, expChar) {
        if (n !== n) return "NAN";
        if (n === Infinity) return "INF";
        if (n === -Infinity) return "-INF";
        if (n === 0) return Object.is(n, -0) ? "-0" : "0";
        const a = Math.abs(n);
        const fd = floatDigits(expHalfEven(a, prec));
        return layoutG(n < 0, fd[0], fd[1], prec, expChar);
    }
    // echo, print, string casts and interpolation (`precision = 14`).
    function formatFloat(n) {
        if (n < 100000000000000 && n > -100000000000000) {
            const s = String(n);
            // At most 14 significant digits and no exponent: the shortest form is the answer.
            if (s.length <= 15 && (n >= 0.0001 || n <= -0.0001)) return s;
        }
        return formatFloatG(n, 14, "E");
    }
    // var_dump, var_export, serialize and json_encode (`serialize_precision = -1`):
    // the shortest text that reads back as the same float.
    function formatFloatRepr(n, expChar) {
        if (n !== n) return "NAN";
        if (n === Infinity) return "INF";
        if (n === -Infinity) return "-INF";
        if (n === 0) return Object.is(n, -0) ? "-0" : "0";
        const a = Math.abs(n);
        if (a >= 0.0001 && a < 100000000000000000) return String(n);
        const fd = floatDigits(a.toExponential());
        return layoutG(n < 0, fd[0], fd[1], 17, expChar || "E");
    }
    rt.formatFloat = formatFloat;
    rt.formatFloatG = formatFloatG;
    rt.formatFloatRepr = formatFloatRepr;
    rt.expHalfEven = expHalfEven;
    // `x.toFixed(d)` with exact ties rounded to even and all digits of large values (C's %.{d}f).
    // The sign is kept, also for -0.
    rt.fixedHalfEven = function (x, d) {
        const neg = x < 0 || Object.is(x, -0);
        const a = Math.abs(x);
        let s;
        if (a >= 1e21) {
            s = BigInt(a).toString();
            if (d > 0) s += "." + "0".repeat(d);
        } else {
            const dd = d > 100 ? 100 : d;
            s = a.toFixed(dd);
            const last = s.charCodeAt(s.length - 1);
            if ((last & 1) === 1 && isTie(a, dd)) s = s.slice(0, -1) + String.fromCharCode(last - 1);
            if (d > dd) s += "0".repeat(d - dd);
        }
        return neg ? "-" + s : s;
    };

    function toStr(v) {
        v = deref(v);
        if (typeof v === "string") return v;
        if (v === null || v === undefined || v === false) return "";
        if (v === true) return "1";
        if (typeof v === "bigint") return v.toString();
        if (typeof v === "number") return formatFloat(v);
        if (typeof v === "object") {
            if (v.__php === 1) return "Array";
            if (v.__php === 2) {
                const m = rt.findMethod(v.cls, "__tostring");
                if (m) {
                    const res = rt.invokeMethod(v, m, [], null, v.cls, v.cls, false);
                    if (typeof res !== "string") {
                        rt.throwError("Error", v.cls.name + "::__toString(): Return value must be of type string");
                    }
                    return res;
                }
                rt.throwError("Error", "Object of class " + v.cls.name + " could not be converted to string");
            }
            if (v.__php === 3) {
                rt.throwError("Error", "Object of class Closure could not be converted to string");
            }
            if (v.__php === 4) return "Resource id #" + (v.id || 1);
        }
        return String(v);
    }

    // An arithmetic operand as int (bigint) or float (number); undefined when PHP rejects the type.
    function numOperand(v) {
        if (typeof v === "bigint" || typeof v === "number") return v;
        if (typeof v === "string") {
            const p = parseNumericString(v);
            if (p !== null) return p.isInt ? p.iv : p.fv;
            if (!/^[ \t\n\r\v\f]*[+-]?(\d|\.\d)/.test(v)) return undefined;
            const lead = parseLeadingNumeric(v);
            return lead.isInt ? lead.iv : lead.fv;
        }
        if (v === null || v === undefined || v === false) return 0n;
        return v === true ? 1n : undefined;
    }
    // An operand of `%`, `|`, `&`, `^`, `<<`, `>>` as int; undefined when PHP rejects the type.
    function intOperand(v) {
        if (typeof v === "bigint") return v;
        if (typeof v === "string") {
            const p = parseNumericString(v);
            if (p !== null) return p.iv;
            return /^[ \t\n\r\v\f]*[+-]?(\d|\.\d)/.test(v) ? parseLeadingNumeric(v).iv : undefined;
        }
        const n = numOperand(v);
        return typeof n === "number" ? floatToInt64(n) : n;
    }
    function operandType(v) {
        if (v === null || v === undefined) return "null";
        switch (typeof v) {
            case "bigint": return "int";
            case "number": return "float";
            case "string": return "string";
            case "boolean": return "bool";
        }
        if (v.__php === 1) return "array";
        if (v.__php === 2) return v.cls.name;
        return v.__php === 4 ? "resource" : "Closure";
    }
    // The type name in messages about one value: like `operandType`, but true and false by value.
    function valueName(v) { return typeof v === "boolean" ? String(v) : operandType(v); }
    rt.valueName = valueName;
    function operandError(op, a, b) {
        rt.throwError("TypeError", "Unsupported operand types: " + operandType(a) + " " + op + " " + operandType(b));
    }

    function clampInt64OrFloat(bi) {
        if (bi >= I64_MIN && bi <= I64_MAX) return bi;
        return Number(bi);
    }
    rt.clampInt64OrFloat = clampInt64OrFloat;
    rt.numOperand = numOperand;

    // ---- Arithmetic ----
    R.add = function (a, b) {
        a = deref(a); b = deref(b);
        // Array union: `$a + $b` keeps keys from `$a`, appends missing keys from `$b`.
        if (a && a.__php === 1 && b && b.__php === 1) {
            const out = rt.cloneArr(a);
            for (const [k, v] of b.m) {
                if (!out.m.has(k)) {
                    out._list = false; out._e = null;
                    out.m.set(k, share(deref(v)));
                    if (typeof k === "bigint" && k >= out.next) out.next = k + 1n;
                }
            }
            return out;
        }
        const na = numOperand(a), nb = numOperand(b);
        if (na === undefined || nb === undefined) operandError("+", a, b);
        if (typeof na === "bigint" && typeof nb === "bigint") return addInt(na, nb);
        return Number(na) + Number(nb);
    };
    // On overflow the result is the float operation on the operands, not the rounded exact result.
    function addInt(a, b) {
        const r = a + b;
        return r >= I64_MIN && r <= I64_MAX ? r : Number(a) + Number(b);
    }
    function mulInt(a, b) {
        const r = a * b;
        return r >= I64_MIN && r <= I64_MAX ? r : Number(a) * Number(b);
    }
    R.sub = function (a, b) {
        a = deref(a); b = deref(b);
        const na = numOperand(a), nb = numOperand(b);
        if (na === undefined || nb === undefined) operandError("-", a, b);
        if (typeof na === "bigint" && typeof nb === "bigint") {
            const r = na - nb;
            return r >= I64_MIN && r <= I64_MAX ? r : Number(na) - Number(nb);
        }
        return Number(na) - Number(nb);
    };
    R.mul = function (a, b) {
        a = deref(a); b = deref(b);
        const na = numOperand(a), nb = numOperand(b);
        if (na === undefined || nb === undefined) operandError("*", a, b);
        if (typeof na === "bigint" && typeof nb === "bigint") return mulInt(na, nb);
        return Number(na) * Number(nb);
    };
    R.div = function (a, b) {
        a = deref(a); b = deref(b);
        const na = numOperand(a), nb = numOperand(b);
        if (na === undefined || nb === undefined) operandError("/", a, b);
        if (nb === 0n || nb === 0) rt.throwError("DivisionByZeroError", "Division by zero");
        if (typeof na === "bigint" && typeof nb === "bigint") {
            if (na === I64_MIN && nb === -1n) return Number(na) / -1.0;
            if (na % nb === 0n) return na / nb;
            return Number(na) / Number(nb);
        }
        return Number(na) / Number(nb);
    };
    R.mod = function (a, b) {
        a = deref(a); b = deref(b);
        const ia = intOperand(a), ib = intOperand(b);
        if (ia === undefined || ib === undefined) operandError("%", a, b);
        if (ib === 0n) rt.throwError("DivisionByZeroError", "Modulo by zero");
        return ib === -1n ? 0n : ia % ib;
    };
    R.pow = function (a, b) {
        a = deref(a); b = deref(b);
        const na = numOperand(a), nb = numOperand(b);
        if (na === undefined || nb === undefined) operandError("**", a, b);
        if (typeof na === "bigint" && typeof nb === "bigint" && nb >= 0n) return powInt(na, nb);
        return Math.pow(Number(na), Number(nb));
    };
    // Repeated squaring like PHP's, including where it changes to floats on overflow.
    function powInt(base, i) {
        if (i === 0n) return 1n;
        if (base === 0n) return 0n;
        let acc = 1n;
        while (i >= 1n) {
            if ((i & 1n) === 1n) {
                i -= 1n;
                const r = mulInt(acc, base);
                if (typeof r === "number") return r * Math.pow(Number(base), Number(i));
                acc = r;
            } else {
                i >>= 1n;
                const r = mulInt(base, base);
                if (typeof r === "number") return Number(acc) * Math.pow(r, Number(i));
                base = r;
            }
        }
        return acc;
    }
    rt.addInt = addInt;
    rt.mulInt = mulInt;
    R.concat = function (a, b) { return toStr(a) + toStr(b); };
    // PHP compiles unary plus and minus to a multiplication by 1 or -1.
    R.uplus = function (a) { return R.mul(a, 1n); };
    R.uneg = function (a) {
        a = deref(a);
        if (typeof a === "number") return -a;
        return R.mul(a, -1n);
    };

    // ---- Bitwise (64-bit int, or byte-wise on two strings) ----
    function strBitOp(a, b, op) {
        const n = Math.min(a.length, b.length);
        let out = "";
        for (let i = 0; i < n; i++) {
            const x = a.charCodeAt(i), y = b.charCodeAt(i);
            out += String.fromCharCode(op === 0 ? (x & y) : op === 1 ? (x | y) : (x ^ y));
        }
        // `|` keeps the tail of the longer string; `&` and `^` stop at the shorter one.
        return op === 1 ? out + (a.length > n ? a : b).slice(n) : out;
    }
    R.band = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "string" && typeof b === "string") return strBitOp(a, b, 0);
        const ia = intOperand(a), ib = intOperand(b);
        if (ia === undefined || ib === undefined) operandError("&", a, b);
        return ia & ib;
    };
    R.bor = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "string" && typeof b === "string") return strBitOp(a, b, 1);
        const ia = intOperand(a), ib = intOperand(b);
        if (ia === undefined || ib === undefined) operandError("|", a, b);
        return ia | ib;
    };
    R.bxor = function (a, b) {
        a = deref(a); b = deref(b);
        if (typeof a === "string" && typeof b === "string") return strBitOp(a, b, 2);
        const ia = intOperand(a), ib = intOperand(b);
        if (ia === undefined || ib === undefined) operandError("^", a, b);
        return ia ^ ib;
    };
    R.bnot = function (a) {
        a = deref(a);
        if (typeof a === "bigint") return ~a;
        if (typeof a === "number") return ~floatToInt64(a);
        if (typeof a === "string") {
            let out = "";
            for (let i = 0; i < a.length; i++) out += String.fromCharCode((~a.charCodeAt(i)) & 0xFF);
            return out;
        }
        rt.throwError("TypeError", "Cannot perform bitwise not on " + valueName(a));
    };
    R.shl = function (a, b) {
        a = deref(a); b = deref(b);
        const ia = intOperand(a), ib = intOperand(b);
        if (ia === undefined || ib === undefined) operandError("<<", a, b);
        if (ib < 0n) rt.throwError("ArithmeticError", "Bit shift by negative number");
        if (ib >= 64n) return 0n;
        return BigInt.asIntN(64, (ia & U64_MASK) << ib);
    };
    R.shr = function (a, b) {
        a = deref(a); b = deref(b);
        const ia = intOperand(a), ib = intOperand(b);
        if (ia === undefined || ib === undefined) operandError(">>", a, b);
        if (ib < 0n) rt.throwError("ArithmeticError", "Bit shift by negative number");
        if (ib >= 64n) return ia < 0n ? -1n : 0n;
        return BigInt.asIntN(64, ia >> ib);
    };

    // ---- Increment / Decrement (PHP semantics!) ----
    R.inc = function (v) {
        v = deref(v);
        if (typeof v === "bigint") return clampInt64OrFloat(v + 1n);
        if (typeof v === "number") return v + 1.0;
        if (v === null || v === undefined) return 1n;
        if (typeof v === "boolean") return v;
        if (typeof v === "string") {
            if (v === "") return "1";
            const p = parseNumericString(v);
            if (p !== null) return p.isInt ? clampInt64OrFloat(p.iv + 1n) : p.fv + 1.0;
            // PHP alphanumeric string increment ('a' -> 'b', 'z' -> 'aa', 'a9' -> 'b0')
            const chars = v.split("");
            let carry = true;
            for (let i = chars.length - 1; i >= 0 && carry; i--) {
                const c = chars[i].charCodeAt(0);
                if (c >= 48 && c <= 56) { chars[i] = String.fromCharCode(c + 1); carry = false; }
                else if (c === 57) { chars[i] = "0"; }
                else if (c >= 97 && c <= 121) { chars[i] = String.fromCharCode(c + 1); carry = false; }
                else if (c === 122) { chars[i] = "a"; }
                else if (c >= 65 && c <= 89) { chars[i] = String.fromCharCode(c + 1); carry = false; }
                else if (c === 90) { chars[i] = "A"; }
                else { carry = false; }
            }
            if (carry) {
                const first = chars[0].charCodeAt(0);
                chars.unshift(first === 48 ? "1" : first === 97 ? "a" : "A");
            }
            return chars.join("");
        }
        rt.throwError("TypeError", "Cannot increment " + valueName(v));
    };
    R.dec = function (v) {
        v = deref(v);
        if (typeof v === "bigint") return clampInt64OrFloat(v - 1n);
        if (typeof v === "number") return v - 1.0;
        if (v === null || v === undefined) return null;
        if (typeof v === "boolean") return v;
        if (typeof v === "string") {
            if (v === "") return -1n;
            const p = parseNumericString(v);
            if (p !== null) return p.isInt ? clampInt64OrFloat(p.iv - 1n) : p.fv - 1.0;
            return v;
        }
        rt.throwError("TypeError", "Cannot decrement " + valueName(v));
    };

    // ---- PHP 8.x Comparisons (==, ===, <=>, <, <=, >, >=) ----
    function strictEq(a, b) {
        a = deref(a); b = deref(b);
        if (a === b) return true;
        if (a && a.__php === 1 && b && b.__php === 1) {
            if (a.m.size !== b.m.size) return false;
            const ia = a.m.entries(), ib = b.m.entries();
            for (let i = 0; i < a.m.size; i++) {
                const ea = ia.next().value, eb = ib.next().value;
                if (ea[0] !== eb[0]) return false;
                if (!strictEq(ea[1], eb[1])) return false;
            }
            return true;
        }
        return false;
    }

    function cmpNum(a, b) {
        if (typeof a === "bigint" && typeof b === "bigint") {
            return a < b ? -1n : a > b ? 1n : 0n;
        }
        // PHP converts the int of a mixed pair to float before it compares.
        if (typeof a === "bigint") a = Number(a);
        else if (typeof b === "bigint") b = Number(b);
        if (a !== a || b !== b) return NaN;
        return a < b ? -1n : a > b ? 1n : 0n;
    }
    // Two numeric strings. Integers beyond int64 on the same side compare as text when
    // their floats are equal, so different ids do not become equal.
    function cmpNumericStrings(a, pa, b, pb) {
        if (pa.isInt && pb.isInt) return pa.iv < pb.iv ? -1n : pa.iv > pb.iv ? 1n : 0n;
        if (pa.oflow !== 0 && pa.oflow === pb.oflow && pa.fv === pb.fv) return cmpText(a, b);
        if (pa.isInt) {
            if (pb.oflow !== 0) return pb.oflow > 0 ? -1n : 1n;
        } else if (pb.isInt) {
            if (pa.oflow !== 0) return pa.oflow > 0 ? 1n : -1n;
        } else if (pa.fv === pb.fv && !Number.isFinite(pa.fv)) return cmpText(a, b);
        return cmpNum(pa.fv, pb.fv);
    }
    function cmpText(a, b) { return a < b ? -1n : a > b ? 1n : 0n; }

    // NaN stands for "no order": every operator is false and `<=>` gives 1.
    // The order of two objects by the state they keep beside their properties: dates by their time,
    // array objects by their elements. undefined when that does not decide it.
    function cmpSlots(a, b) {
        if (a.__ts !== undefined && b.__ts !== undefined) {
            const x = a.__ts === b.__ts ? a.__us || 0 : a.__ts, y = a.__ts === b.__ts ? b.__us || 0 : b.__ts;
            return x < y ? -1n : x > y ? 1n : 0n;
        }
        if (a.__arr !== undefined && b.__arr !== undefined && a.cls === b.cls) {
            const c = phpCmp(a.__arr, b.__arr);
            return c === 0n ? undefined : c;
        }
        return undefined;
    }
    function isEnumCase(v) { return v !== null && typeof v === "object" && v.__php === 2 && v.cls.kind === "enum"; }
    function phpCmp(a, b) {
        a = deref(a); b = deref(b);
        // Same scalar type fast paths
        if (typeof a === "bigint" && typeof b === "bigint") return a < b ? -1n : a > b ? 1n : 0n;
        if (typeof a === "number" && typeof b === "number") return cmpNum(a, b);
        if (typeof a === "string" && typeof b === "string") {
            const pa = parseNumericString(a);
            if (pa !== null) {
                const pb = parseNumericString(b);
                if (pb !== null) return cmpNumericStrings(a, pa, b, pb);
            }
            return a < b ? -1n : a > b ? 1n : 0n;
        }
        // Null or bool vs anything (except two arrays/objects handled below)
        if (typeof a === "boolean" || typeof b === "boolean") {
            if (isEnumCase(a) || isEnumCase(b)) return NaN;
            const ba = truthy(a) ? 1n : 0n, bb = truthy(b) ? 1n : 0n;
            return ba < bb ? -1n : ba > bb ? 1n : 0n;
        }
        if (a === null || b === null) {
            if (a === null && b === null) return 0n;
            if (a === null) {
                if (typeof b === "string") return b === "" ? 0n : -1n;
                // Every other type compares with null as a bool.
                return truthy(b) ? -1n : 0n;
            }
            const r = phpCmp(b, a);
            return Number.isNaN(r) ? NaN : -r;
        }
        // Number vs Number or Numeric String (PHP 8.0+ rule!)
        const aIsNum = typeof a === "bigint" || typeof a === "number";
        const bIsNum = typeof b === "bigint" || typeof b === "number";
        if (aIsNum && bIsNum) return cmpNum(a, b);
        if (aIsNum && typeof b === "string") {
            const pb = parseNumericString(b);
            if (pb !== null) return cmpNum(a, pb.isInt ? pb.iv : pb.fv);
            if (a !== a) return NaN;
            // PHP 8.0+: number vs non-numeric string compares as string!
            const sa = toStr(a);
            return sa < b ? -1n : sa > b ? 1n : 0n;
        }
        if (typeof a === "string" && bIsNum) {
            const pa = parseNumericString(a);
            if (pa !== null) return cmpNum(pa.isInt ? pa.iv : pa.fv, b);
            if (b !== b) return NaN;
            const sb = toStr(b);
            return a < sb ? -1n : a > sb ? 1n : 0n;
        }
        // Arrays
        if (a && a.__php === 1 && b && b.__php === 1) {
            if (a.m.size !== b.m.size) return a.m.size < b.m.size ? -1n : 1n;
            for (const [k, va] of a.m) {
                if (!b.m.has(k)) return NaN; // incomparable
                const c = phpCmp(va, b.m.get(k));
                if (c !== 0n) return c;
            }
            return 0n;
        }
        // Objects of same class: compare properties
        if (a && a.__php === 2 && b && b.__php === 2) {
            if (a === b) return 0n;
            const slots = cmpSlots(a, b);
            if (slots !== undefined) return slots;
            // Objects of different classes and enum cases have no order: only `<=>` gives 1.
            if (a.cls !== b.cls || a.cls.kind === "enum") return NaN;
            const ka = Object.keys(a.props), kb = Object.keys(b.props);
            if (ka.length !== kb.length) return ka.length < kb.length ? -1n : 1n;
            for (let i = 0; i < ka.length; i++) {
                const k = ka[i];
                if (b.props[k] === undefined) return NaN;
                const c = phpCmp(a.props[k], b.props[k]);
                if (c !== 0n) return c;
            }
            return 0n;
        }
        if (isEnumCase(a) || isEnumCase(b)) return NaN;
        // An object against a scalar: a string uses __toString(), a number compares with 1.
        if (b && (b.__php === 2 || b.__php === 3) && !(a && a.__php)) {
            const r = phpCmp(b, a);
            return Number.isNaN(r) ? NaN : -r;
        }
        if (a && (a.__php === 2 || a.__php === 3) && !(b && b.__php)) {
            if (typeof b !== "string") return cmpNum(1n, b);
            if (a.__php === 2 && rt.findMethod(a.cls, "__tostring")) return phpCmp(toStr(a), b);
            return 1n;
        }
        const ta = a ? a.__php : 0, tb = b ? b.__php : 0;
        // A resource compares by its number, with the number a string starts with.
        if (ta === 4 && tb !== 2 && tb !== 3) return tb === 1 ? -1n : phpCmp(toInt(a), typeof b === "string" ? toFloat(b) : b);
        if (tb === 4 && ta !== 2 && ta !== 3) return ta === 1 ? 1n : phpCmp(typeof a === "string" ? toFloat(a) : a, toInt(b));
        if (ta === 2 || ta === 3) {
            if (a === b) return 0n;
            return (tb === 2 || tb === 3) ? NaN : 1n;
        }
        if (tb === 2 || tb === 3) return -1n;
        return ta === 1 ? 1n : -1n;
    }

    function looseEq(a, b) {
        a = deref(a); b = deref(b);
        if (a === b) {
            return !(typeof a === "number" && Number.isNaN(a));
        }
        if (a && a.__php === 2 && b && b.__php === 2) {
            const slots = cmpSlots(a, b);
            if (slots !== undefined) return slots === 0n;
            if (a.cls !== b.cls || a.cls.kind === "enum") return false;
            const ka = Object.keys(a.props), kb = Object.keys(b.props);
            if (ka.length !== kb.length) return false;
            for (let i = 0; i < ka.length; i++) {
                const k = ka[i];
                if (b.props[k] === undefined || !looseEq(a.props[k], b.props[k])) return false;
            }
            return true;
        }
        const c = phpCmp(a, b);
        return c === 0n;
    }

    R.truthy = truthy;
    R.not = function (v) { return !truthy(v); };
    R.empty = function (v) { return !truthy(v); };
    R.eq = looseEq;
    R.neq = function (a, b) { return !looseEq(a, b); };
    R.seq = strictEq;
    R.sneq = function (a, b) { return !strictEq(a, b); };
    R.cmp = function (a, b) {
        const c = phpCmp(a, b);
        return Number.isNaN(c) ? 1n : c;
    };
    R.lt = function (a, b) { const c = phpCmp(a, b); return c === -1n; };
    R.lte = function (a, b) { const c = phpCmp(a, b); return c === -1n || c === 0n; };
    R.gt = function (a, b) { const c = phpCmp(a, b); return c === 1n; };
    R.gte = function (a, b) { const c = phpCmp(a, b); return c === 1n || c === 0n; };

    R.intNumber = function (v) { return Number(toInt(v)); };
    R.cast = function (kind, v) {
        v = deref(v);
        switch (kind) {
            case 0: return toInt(v);
            case 1: return toFloat(v);
            case 2: return toStr(v);
            case 3: return truthy(v);
            case 4: return rt.toArray(v);
            case 5: return rt.toObject(v);
            case 6: return null;
            default: return v;
        }
    };

    rt.truthy = truthy;
    rt.toInt = toInt;
    rt.toFloat = toFloat;
    rt.toStr = toStr;
    rt.strictEq = strictEq;
    rt.looseEq = looseEq;
    rt.phpCmp = phpCmp;

    return R;
})();
