/* ZIPP PHP runtime - more of PHP's own functions and constants: seeded random numbers, string distance and
 * wrapping, HTML entities, array set functions with callbacks, dates from parts, introspection. Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const reg = rt.regFn;
    const defC = function (k, v) { rt.consts.set(k, v); };
    const builtin = function (name) { return rt.funcs.get(name).builtin; };
    const strArg = function (v) { return rt.toStr(v); };
    const optional = function (v) { return v === undefined || rt.deref(v) === null; };
    rt.arrFrom = function (list) {
        const out = rt.makeArr();
        for (const v of list) rt.arrPushInPlace(out, v);
        return out;
    };
    const callInt =function (cb, a, b) { return Number(rt.toInt(rt.deref(rt.call(cb, [a, b], null, null, false)))); };

    for (const [name, value] of [
        ["PHP_ZTS", false], ["PHP_DEBUG", false], ["PHP_SHLIB_SUFFIX", "so"], ["PHP_FD_SETSIZE", 1024n],
        ["PHP_OUTPUT_HANDLER_START", 1n], ["PHP_OUTPUT_HANDLER_WRITE", 0n], ["PHP_OUTPUT_HANDLER_FLUSH", 4n],
        ["PHP_OUTPUT_HANDLER_CLEAN", 2n], ["PHP_OUTPUT_HANDLER_FINAL", 8n], ["PHP_OUTPUT_HANDLER_CONT", 0n],
        ["PHP_OUTPUT_HANDLER_END", 8n], ["PHP_OUTPUT_HANDLER_CLEANABLE", 16n], ["PHP_OUTPUT_HANDLER_FLUSHABLE", 32n],
        ["PHP_OUTPUT_HANDLER_REMOVABLE", 64n], ["PHP_OUTPUT_HANDLER_STDFLAGS", 112n],
        ["PHP_OUTPUT_HANDLER_STARTED", 4096n], ["PHP_OUTPUT_HANDLER_DISABLED", 8192n],
        ["UPLOAD_ERR_OK", 0n], ["UPLOAD_ERR_INI_SIZE", 1n], ["UPLOAD_ERR_FORM_SIZE", 2n], ["UPLOAD_ERR_PARTIAL", 3n],
        ["UPLOAD_ERR_NO_FILE", 4n], ["UPLOAD_ERR_NO_TMP_DIR", 6n], ["UPLOAD_ERR_CANT_WRITE", 7n],
        ["UPLOAD_ERR_EXTENSION", 8n], ["HASH_HMAC", 1n], ["JSON_UNESCAPED_LINE_TERMINATORS", 2048n],
        ["JSON_ERROR_NON_BACKED_ENUM", 11n], ["PCRE_VERSION_MAJOR", 10n], ["PCRE_VERSION_MINOR", 44n],
        ["EXTR_PREFIX_INVALID", 4n], ["EXTR_PREFIX_IF_EXISTS", 5n], ["EXTR_IF_EXISTS", 6n], ["EXTR_REFS", 256n],
        ["INI_USER", 1n], ["INI_PERDIR", 2n], ["INI_SYSTEM", 4n], ["INI_ALL", 7n], ["INI_SCANNER_NORMAL", 0n],
        ["INI_SCANNER_RAW", 1n], ["INI_SCANNER_TYPED", 2n], ["ENT_IGNORE", 4n], ["LOG_EMERG", 0n], ["LOG_ALERT", 1n],
        ["LOG_CRIT", 2n], ["LOG_ERR", 3n], ["LOG_WARNING", 4n], ["LOG_NOTICE", 5n], ["LOG_INFO", 6n],
        ["LOG_DEBUG", 7n], ["LOG_USER", 8n], ["LOG_PID", 1n], ["PATHINFO_ALL", 15n], ["CHAR_MAX", 127n],
        ["FILE_NO_DEFAULT_CONTEXT", 16n], ["PASSWORD_BCRYPT_DEFAULT_COST", 12n], ["STREAM_CLIENT_CONNECT", 4n],
        ["M_SQRTPI", 1.772453850905516], ["M_2_SQRTPI", 1.1283791670955126], ["M_LNPI", 1.1447298858494002],
        ["M_EULER", 0.5772156649015329], ["M_SQRT3", 1.7320508075688772]
    ]) defC(name, value);

    // ---- Random numbers: PHP's Mersenne Twister, so that a seed gives PHP's own sequence ----
    let mt = null, mtAt = 624;
    function mtSeed(seed) {
        mt = new Uint32Array(624);
        mt[0] = seed;
        for (let i = 1; i < 624; i++) {
            const p = mt[i - 1] ^ (mt[i - 1] >>> 30);
            mt[i] = Math.imul(p, 1812433253) + i;
        }
        mtAt = 624;
    }
    function mtNext() {
        if (mt === null) mtSeed(Math.floor(Math.random() * 4294967296));
        if (mtAt >= 624) {
            for (let i = 0; i < 624; i++) {
                const next = mt[(i + 1) % 624];
                mt[i] = mt[(i + 397) % 624] ^ (((mt[i] & 0x80000000) | (next & 0x7fffffff)) >>> 1) ^ (next & 1 ? 0x9908b0df : 0);
            }
            mtAt = 0;
        }
        let y = mt[mtAt++];
        y ^= y >>> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        return (y ^ (y >>> 18)) >>> 0;
    }
    function mtBig() { return BigInt(mtNext()) | (BigInt(mtNext()) << 32n); }
    // An integer from lo to hi, both included.
    function range(lo, hi) {
        let span = BigInt.asUintN(64, hi - lo);
        if (span === 0n) return lo;
        const wide = span > 0xFFFFFFFFn, next = wide ? mtBig : function () { return BigInt(mtNext()); };
        const top = wide ? 0xFFFFFFFFFFFFFFFFn : 0xFFFFFFFFn;
        let r = next();
        if (span !== top) {
            span += 1n;
            if ((span & (span - 1n)) === 0n) r &= span - 1n;
            else {
                const limit = top - top % span - 1n;
                while (r > limit) r = next();
                r %= span;
            }
        }
        return BigInt.asIntN(64, lo + r);
    }
    const below = function (n) { return Number(range(0n, BigInt(n - 1))); };
    function seed(v) { mtSeed(optional(v) ? Math.floor(Math.random() * 4294967296) : Number(BigInt.asUintN(32, rt.toInt(v)))); return null; }
    reg("mt_srand", seed);
    reg("srand", seed);
    reg("mt_getrandmax", function () { return 2147483647n; });
    reg("getrandmax", function () { return 2147483647n; });
    reg("mt_rand", function (lo, hi) {
        if (lo === undefined) return BigInt(mtNext() >>> 1);
        if (hi === undefined) rt.throwError("ArgumentCountError", "mt_rand() expects exactly 2 arguments, 1 given");
        lo = rt.toInt(lo);
        hi = rt.toInt(hi);
        if (hi < lo) rt.throwError("ValueError", "mt_rand(): Argument #2 ($max) must be greater than or equal to argument #1 ($min)");
        return range(lo, hi);
    });
    reg("rand", function (lo, hi) {
        if (lo === undefined) return BigInt(mtNext() >>> 1);
        if (hi === undefined) rt.throwError("ArgumentCountError", "rand() expects exactly 2 arguments, 1 given");
        lo = rt.toInt(lo);
        hi = rt.toInt(hi);
        return hi < lo ? range(hi, lo) : range(lo, hi);
    });
    reg("lcg_value", function () { return Math.random(); });
    function shuffled(list) {
        for (let left = list.length - 1; left > 0; left--) {
            const at = below(left + 1);
            const other = list[at];
            list[at] = list[left];
            list[left] = other;
        }
        return list;
    }
    reg("shuffle", function (ref) {
        const a = rt.asArr(ref, "shuffle"), out = rt.makeArr();
        for (const v of shuffled(Array.from(a.m.values()))) rt.arrPushInPlace(out, v);
        if (rt.isRef(ref)) ref.v = out;
        return true;
    }, 1);
    reg("str_shuffle", function (s) { return shuffled(strArg(s).split("")).join(""); });
    reg("array_rand", function (arr, num) {
        const keys = Array.from(rt.asArr(arr, "array_rand").m.keys());
        const n = optional(num) ? 1 : Number(rt.toInt(num));
        if (keys.length === 0) rt.throwError("ValueError", "array_rand(): Argument #1 ($array) must not be empty");
        if (n === 1) return keys[below(keys.length)];
        if (n < 1 || n > keys.length) rt.throwError("ValueError", "array_rand(): Argument #2 ($num) must be between 1 and the number of elements in argument #1 ($array)");
        // The smaller of the kept and the dropped keys is drawn, and the result keeps the array's order.
        const drop = n > keys.length >> 1, drawn = new Set();
        while (drawn.size < (drop ? keys.length - n : n)) drawn.add(below(keys.length));
        const out = rt.makeArr();
        for (let i = 0; i < keys.length; i++) if (drawn.has(i) !== drop) rt.arrPushInPlace(out, keys[i]);
        return out;
    });

    // ---- Strings ----
    reg("strncasecmp", function (a, b, n) {
        const len = Number(rt.toInt(n));
        if (len < 0) rt.throwError("ValueError", "strncasecmp(): Argument #3 ($length) must be greater than or equal to 0");
        return builtin("strcasecmp")(strArg(a).slice(0, len), strArg(b).slice(0, len));
    });
    reg("strchr", function (h, n, before) { return builtin("strstr")(h, n, before); });
    reg("stristr", function (h, n, before) {
        h = strArg(h);
        const at = rt.asciiLower(h).indexOf(rt.asciiLower(strArg(n)));
        if (at < 0) return false;
        return before !== undefined && rt.truthy(before) ? h.slice(0, at) : h.slice(at);
    });
    reg("strripos", function (h, n, off) { return builtin("strrpos")(rt.asciiLower(strArg(h)), rt.asciiLower(strArg(n)), off); });
    reg("strcoll", function (a, b) { return builtin("strcmp")(a, b); });
    reg("substr_compare", function (a, b, off, len, ci) {
        a = strArg(a);
        b = strArg(b);
        let at = Number(rt.toInt(off));
        if (at < 0) at = Math.max(0, a.length + at);
        if (at > a.length) rt.throwError("ValueError", "substr_compare(): Argument #3 ($offset) must be contained in argument #1 ($main_str)");
        a = a.slice(at);
        if (!optional(len)) {
            const n = Number(rt.toInt(len));
            if (n < 0) rt.throwError("ValueError", "substr_compare(): Argument #4 ($length) must be greater than or equal to 0");
            a = a.slice(0, n);
            b = b.slice(0, n);
        }
        return builtin(ci !== undefined && rt.truthy(ci) ? "strcasecmp" : "strcmp")(a, b);
    });
    reg("str_rot13", function (s) {
        return strArg(s).replace(/[a-zA-Z]/g, function (c) {
            const base = c <= "Z" ? 65 : 97;
            return String.fromCharCode((c.charCodeAt(0) - base + 13) % 26 + base);
        });
    });
    // Length of the longest common part and, around it, of the parts to its left and right.
    function similar(a, b) {
        if (a.length === 0 || b.length === 0) return 0;
        let max = 0, pa = 0, pb = 0;
        for (let i = 0; i + max < a.length; i++) {
            for (let j = 0; j + max < b.length; j++) {
                let k = 0;
                while (i + k < a.length && j + k < b.length && a.charCodeAt(i + k) === b.charCodeAt(j + k)) k++;
                if (k > max) { max = k; pa = i; pb = j; }
            }
        }
        if (max === 0) return 0;
        return max + similar(a.slice(0, pa), b.slice(0, pb)) + similar(a.slice(pa + max), b.slice(pb + max));
    }
    reg("similar_text", function (a, b, percent) {
        a = strArg(a);
        b = strArg(b);
        const n = similar(a, b);
        if (rt.isRef(percent)) percent.v = a.length + b.length === 0 ? 0 : n * 2 * 100 / (a.length + b.length);
        return BigInt(n);
    }, 4);
    reg("levenshtein", function (a, b, ins, rep, del) {
        a = strArg(a);
        b = strArg(b);
        const ci = ins === undefined ? 1 : Number(rt.toInt(ins));
        const cr = rep === undefined ? 1 : Number(rt.toInt(rep));
        const cd = del === undefined ? 1 : Number(rt.toInt(del));
        let row = [];
        for (let j = 0; j <= b.length; j++) row.push(j * ci);
        for (let i = 0; i < a.length; i++) {
            const next = [row[0] + cd];
            for (let j = 0; j < b.length; j++) {
                next.push(Math.min(row[j] + (a.charCodeAt(i) === b.charCodeAt(j) ? 0 : cr), row[j + 1] + cd, next[j] + ci));
            }
            row = next;
        }
        return BigInt(row[b.length]);
    });
    reg("soundex", function (s) {
        const codes = "01230120022455012623010202";
        let out = "", last = "";
        for (const c of strArg(s).toUpperCase()) {
            if (c < "A" || c > "Z") continue;
            const code = codes[c.charCodeAt(0) - 65];
            if (out === "") { out = c; last = code; continue; }
            // Letters of one group count once, also with an H or W between them.
            if (c === "H" || c === "W") continue;
            if (code !== last && code !== "0") out += code;
            last = code;
            if (out.length === 4) break;
        }
        return out === "" ? "" : out.padEnd(4, "0");
    });
    reg("wordwrap", function (str, width, brk, cut) {
        const text = strArg(str);
        const w = width === undefined ? 75 : Number(rt.toInt(width));
        const b = brk === undefined ? "\n" : strArg(brk);
        const hard = cut !== undefined && rt.truthy(cut);
        if (text === "") return "";
        if (b === "") rt.throwError("ValueError", "wordwrap(): Argument #3 ($break) must not be empty");
        if (w === 0 && hard) rt.throwError("ValueError", "wordwrap(): Argument #4 ($cut_long_words) cannot be true when argument #2 ($width) is 0");
        let out = "", start = 0, space = 0;
        for (let i = 0; i < text.length; i++) {
            if (text.startsWith(b, i)) {
                out += text.slice(start, i + b.length);
                i += b.length - 1;
                start = space = i + 1;
            } else if (text[i] === " ") {
                if (i - start >= w) {
                    out += text.slice(start, i) + b;
                    start = i + 1;
                }
                space = i;
            } else if (i - start >= w && hard && start >= space) {
                out += text.slice(start, i) + b;
                start = space = i;
            } else if (i - start >= w && start < space) {
                out += text.slice(start, space) + b;
                start = space = space + 1;
            }
        }
        return out + text.slice(start);
    });
    reg("str_word_count", function (str, format, chars) {
        const f = format === undefined ? 0 : Number(rt.toInt(format));
        const more = optional(chars) ? "" : strArg(chars).replace(/[\\\]^-]/g, "\\$&");
        const words = new RegExp("[A-Za-z'\\-" + more + "]+", "g"), text = strArg(str), out = rt.makeArr();
        for (let m; (m = words.exec(text)) !== null;) {
            // A word does not start with a hyphen or quote, nor end with a hyphen.
            let word = m[0], at = m.index;
            if (at === 0) { const lead = /^['-]+/.exec(word); if (lead) { word = word.slice(lead[0].length); at += lead[0].length; } }
            if (at + word.length === text.length) word = word.replace(/-+$/, "");
            if (word === "") continue;
            if (f === 2) rt.arrSetInPlace(out, BigInt(at), word);
            else rt.arrPushInPlace(out, word);
        }
        if (f < 0 || f > 2) rt.throwError("ValueError", "str_word_count(): Argument #2 ($format) must be a valid format value");
        return f === 0 ? BigInt(out.m.size) : out;
    });
    reg("count_chars", function (str, mode) {
        const f = mode === undefined ? 0 : Number(rt.toInt(mode));
        if (f < 0 || f > 4) rt.throwError("ValueError", "count_chars(): Argument #2 ($mode) must be between 0 and 4 (inclusive)");
        const n = new Array(256).fill(0), text = strArg(str);
        for (let i = 0; i < text.length; i++) n[text.charCodeAt(i) & 255]++;
        const out = rt.makeArr();
        let chars = "";
        for (let i = 0; i < 256; i++) {
            if (f === 0 || (f === 1 && n[i] > 0) || (f === 2 && n[i] === 0)) rt.arrSetInPlace(out, BigInt(i), BigInt(n[i]));
            else if ((f === 3 && n[i] > 0) || (f === 4 && n[i] === 0)) chars += String.fromCharCode(i);
        }
        return f > 2 ? chars : out;
    });
    reg("quoted_printable_encode", function (s) {
        let out = "", line = 0;
        s = strArg(s);
        for (let i = 0; i < s.length; i++) {
            const c = s.charCodeAt(i);
            if (c === 13 && s.charCodeAt(i + 1) === 10) { out += "\r\n"; i++; line = 0; continue; }
            const plain = c >= 32 && c < 127 && c !== 61 && !(c === 32 && s.charCodeAt(i + 1) === 13);
            const part = plain ? s[i] : "=" + c.toString(16).toUpperCase().padStart(2, "0");
            if (line + part.length > 75) { out += "=\r\n"; line = 0; }
            out += part;
            line += part.length;
        }
        return out;
    });
    reg("quoted_printable_decode", function (s) {
        return strArg(s).replace(/=[ \t]*\r?\n/g, "").replace(/=([0-9A-Fa-f]{2})/g, function (_, h) { return String.fromCharCode(parseInt(h, 16)); });
    });
    reg("escapeshellarg", function (s) { return "'" + strArg(s).replace(/'/g, "'\\''") + "'"; });

    // ---- HTML entities ----
    const LATIN1 = ("nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy reg macr deg plusmn sup2 sup3 acute micro "
        + "para middot cedil sup1 ordm raquo frac14 frac12 frac34 iquest Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave "
        + "Eacute Ecirc Euml Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times Oslash Ugrave Uacute Ucirc "
        + "Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring aelig ccedil egrave eacute ecirc euml igrave iacute icirc "
        + "iuml eth ntilde ograve oacute ocirc otilde ouml divide oslash ugrave uacute ucirc uuml yacute thorn yuml").split(" ");
    const OTHERS = "OElig:338 oelig:339 Scaron:352 scaron:353 Yuml:376 fnof:402 circ:710 tilde:732 Alpha:913 Beta:914 Gamma:915 Delta:916 "
        + "Epsilon:917 Zeta:918 Eta:919 Theta:920 Iota:921 Kappa:922 Lambda:923 Mu:924 Nu:925 Xi:926 Omicron:927 Pi:928 Rho:929 "
        + "Sigma:931 Tau:932 Upsilon:933 Phi:934 Chi:935 Psi:936 Omega:937 alpha:945 beta:946 gamma:947 delta:948 epsilon:949 "
        + "zeta:950 eta:951 theta:952 iota:953 kappa:954 lambda:955 mu:956 nu:957 xi:958 omicron:959 pi:960 rho:961 sigmaf:962 "
        + "sigma:963 tau:964 upsilon:965 phi:966 chi:967 psi:968 omega:969 thetasym:977 upsih:978 piv:982 ensp:8194 emsp:8195 "
        + "thinsp:8201 zwnj:8204 zwj:8205 lrm:8206 rlm:8207 ndash:8211 mdash:8212 lsquo:8216 rsquo:8217 sbquo:8218 ldquo:8220 "
        + "rdquo:8221 bdquo:8222 dagger:8224 Dagger:8225 bull:8226 hellip:8230 permil:8240 prime:8242 Prime:8243 lsaquo:8249 "
        + "rsaquo:8250 oline:8254 frasl:8260 euro:8364 image:8465 weierp:8472 real:8476 trade:8482 alefsym:8501 larr:8592 uarr:8593 "
        + "rarr:8594 darr:8595 harr:8596 crarr:8629 lArr:8656 uArr:8657 rArr:8658 dArr:8659 hArr:8660 forall:8704 part:8706 exist:8707 "
        + "empty:8709 nabla:8711 isin:8712 notin:8713 ni:8715 prod:8719 sum:8721 minus:8722 lowast:8727 radic:8730 prop:8733 "
        + "infin:8734 ang:8736 and:8743 or:8744 cap:8745 cup:8746 int:8747 there4:8756 sim:8764 cong:8773 asymp:8776 ne:8800 "
        + "equiv:8801 le:8804 ge:8805 sub:8834 sup:8835 nsub:8836 sube:8838 supe:8839 oplus:8853 otimes:8855 perp:8869 sdot:8901 "
        + "lceil:8968 rceil:8969 lfloor:8970 rfloor:8971 lang:9001 rang:9002 loz:9674 spades:9824 clubs:9827 hearts:9829 diams:9830";
    let byName = null, byCode = null;
    function entityTables() {
        if (byName !== null) return;
        byName = new Map();
        byCode = new Map();
        const add = function (name, code) { byName.set(name, code); byCode.set(code, name); };
        for (let i = 0; i < LATIN1.length; i++) add(LATIN1[i], 160 + i);
        for (const e of OTHERS.split(" ")) { const at = e.indexOf(":"); add(e.slice(0, at), Number(e.slice(at + 1))); }
    }
    const QUOTES = 3, SUBSTITUTE = 8, IGNORE = 4, HTML5 = 48;
    // Text to entities: `all` also names the characters beyond the special ones.
    function encode(s, flags, double, all) {
        s = strArg(s);
        const f = optional(flags) ? QUOTES | SUBSTITUTE : Number(rt.toInt(flags));
        const again = double === undefined || rt.truthy(double);
        let u = rt.bytesToUtf8(s);
        if (u.includes("\ufffd") && rt.utf8ToBytes(u) !== s) {
            if ((f & IGNORE) !== 0) u = u.replace(/\ufffd/g, "");
            else if ((f & SUBSTITUTE) === 0) return "";
            s = rt.utf8ToBytes(u);
        }
        const amp = again ? /&/g : /&(?!(?:[A-Za-z][A-Za-z0-9]*|#[0-9]+|#[xX][0-9A-Fa-f]+);)/g;
        let out = (all ? u : s).replace(amp, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
        if ((f & 2) !== 0) out = out.replace(/"/g, "&quot;");
        if ((f & 1) !== 0) out = out.replace(/'/g, (f & HTML5) === 0 ? "&#039;" : "&apos;");
        if (!all) return out;
        entityTables();
        return rt.utf8ToBytes(out.replace(/[\u00a0-\uffff]/g, function (c) {
            const name = byCode.get(c.charCodeAt(0));
            return name === undefined ? c : "&" + name + ";";
        }));
    }
    function decode(s, flags, all) {
        s = strArg(s);
        if (!s.includes("&")) return s;
        const f = optional(flags) ? QUOTES | SUBSTITUTE : Number(rt.toInt(flags));
        entityTables();
        return s.replace(/&(?:#([0-9]+)|#[xX]([0-9A-Fa-f]+)|([A-Za-z][A-Za-z0-9]*));/g, function (whole, dec, hex, name) {
            let code;
            if (name === undefined) {
                code = parseInt(dec !== undefined ? dec : hex, dec !== undefined ? 10 : 16);
                if (!all && code !== 39 && code !== 34) return whole;
                const allowed = code === 9 || code === 10 || code === 13 || (code >= 32 && code < 127) || (code >= 160 && code <= 0x10FFFF && (code < 0xD800 || code > 0xDFFF));
                if (!allowed) return whole;
            } else if (name === "amp") return "&";
            else if (name === "lt") return "<";
            else if (name === "gt") return ">";
            else if (name === "quot") code = 34;
            else if (name === "apos") { if ((f & HTML5) === 0) return whole; code = 39; }
            else code = all ? byName.get(name) : undefined;
            if (code === undefined || (code === 34 && (f & 2) === 0) || (code === 39 && (f & 1) === 0)) return whole;
            return rt.utf8ToBytes(String.fromCodePoint(code));
        });
    }
    reg("htmlspecialchars", function (s, flags, enc, double) { return encode(s, flags, double, false); });
    reg("htmlentities", function (s, flags, enc, double) { return encode(s, flags, double, true); });
    reg("htmlspecialchars_decode", function (s, flags) { return decode(s, flags, false); });
    reg("html_entity_decode", function (s, flags) { return decode(s, flags, true); });
    reg("strip_tags", function (s, allowed) {
        s = strArg(s);
        allowed = allowed === undefined ? null : rt.deref(allowed);
        const keep = new Set();
        if (allowed !== null && allowed.__php === 1) for (const t of allowed.m.values()) keep.add(rt.asciiLower(rt.toStr(t)));
        else if (allowed !== null) for (const m of rt.toStr(allowed).matchAll(/<\/?([^\s>\/]+)[^>]*>/g)) keep.add(rt.asciiLower(m[1]));
        let out = "";
        for (let i = 0; i < s.length;) {
            const c = s[i];
            if (c !== "<" || i + 1 >= s.length || /[\s]/.test(s[i + 1])) {
                if (c !== "\0") out += c;
                i++;
                continue;
            }
            if (s.startsWith("<!--", i)) {
                const end = s.indexOf("-->", i);
                i = end < 0 ? s.length : end + 3;
                continue;
            }
            // To the closing bracket; brackets inside quotes do not count.
            let j = i + 1, quote = "", depth = 0;
            for (; j < s.length; j++) {
                const d = s[j];
                if (quote !== "") { if (d === quote) quote = ""; }
                else if (d === '"' || d === "'") quote = d;
                else if (d === "<") depth++;
                else if (d === ">") { if (depth === 0) break; depth--; }
            }
            const tag = s.slice(i, j + 1);
            const name = /^<\/?\s*([^\s>\/]+)/.exec(tag);
            if (name !== null && keep.has(rt.asciiLower(name[1]))) out += tag;
            i = j + 1;
        }
        return out;
    });

    // ---- Array set functions that compare with callbacks ----
    // `values` and `keys` say how each is compared: null not at all, "s" as strings, "cb" with a callback.
    function setFn(name, keep, values, keys) {
        reg(name, function () {
            let n = arguments.length;
            const keyCb = keys === "cb" ? arguments[--n] : null;
            const valueCb = values === "cb" ? arguments[--n] : null;
            for (let i = n; i < arguments.length; i++) rt.needCallable(arguments[i], name, i + 1);
            const first = rt.asArr(arguments[0], name), others = [], out = rt.makeArr();
            for (let i = 1; i < n; i++) others.push(rt.asArr(arguments[i], name, i + 1));
            for (const [k, v] of first.m) {
                const val = rt.deref(v);
                const inOther = function (b) {
                    for (const [k2, v2] of b.m) {
                        if (keys === "s" ? k2 !== k : keys === "cb" && callInt(keyCb, k, k2) !== 0) continue;
                        const val2 = rt.deref(v2);
                        if (values === "s" ? rt.toStr(val) === rt.toStr(val2) : values === null || callInt(valueCb, val, val2) === 0) return true;
                    }
                    return false;
                };
                if (keep ? others.every(inOther) : !others.some(inOther)) rt.arrSetInPlace(out, k, val);
            }
            return out;
        });
    }
    setFn("array_udiff", false, "cb", null);
    setFn("array_udiff_assoc", false, "cb", "s");
    setFn("array_udiff_uassoc", false, "cb", "cb");
    setFn("array_diff_uassoc", false, "s", "cb");
    setFn("array_diff_ukey", false, null, "cb");
    setFn("array_uintersect", true, "cb", null);
    setFn("array_uintersect_assoc", true, "cb", "s");
    setFn("array_uintersect_uassoc", true, "cb", "cb");
    setFn("array_intersect_uassoc", true, "s", "cb");
    setFn("array_intersect_ukey", true, null, "cb");
    reg("pos", builtin("current"));
    reg("iterator_apply", function (it, cb, args) {
        rt.needCallable(cb, "iterator_apply", 2);
        const list = optional(args) ? [] : Array.from(rt.toArray(args).m.values());
        const walk = R.iterStart(it, false, null);
        let n = 0n;
        while (R.iterNext(walk)) {
            n++;
            if (rt.deref(rt.call(cb, list, null, null, false)) !== true) break;
        }
        return n;
    });

    // ---- Dates from and to parts ----
    function makeTime(name, utc) {
        reg(name, function () {
            const now = Math.floor(Date.now() / 1000);
            const zone = utc ? "UTC" : builtin("date_default_timezone_get")();
            const parts = rt._formatPhpDate("G i s n j Y", now, zone, 0).split(" ").map(Number);
            for (let i = 0; i < 6 && i < arguments.length; i++) if (!optional(arguments[i])) parts[i] = Number(rt.toInt(arguments[i]));
            let year = parts[5];
            if (arguments.length > 5 && year >= 0 && year < 100) year += year < 70 ? 2000 : 1900;
            return BigInt(rt._toStamp([year, parts[3], parts[4], parts[0], parts[1], parts[2]], zone, now));
        });
    }
    makeTime("mktime", false);
    makeTime("gmmktime", true);
    reg("idate", function (format, at) { return rt.toInt(builtin("date")(format, at)); });
    reg("getdate", function (at) {
        const now = optional(at) ? BigInt(Math.floor(Date.now() / 1000)) : rt.toInt(at);
        const p = builtin("date")("s|i|G|j|w|n|Y|z|l|F", now).split("|");
        const names = ["seconds", "minutes", "hours", "mday", "wday", "mon", "year", "yday", "weekday", "month"];
        const out = rt.makeArr();
        for (let i = 0; i < 10; i++) rt.arrSetInPlace(out, names[i], i < 8 ? BigInt(Number(p[i])) : p[i]);
        rt.arrSetInPlace(out, 0n, now);
        return out;
    });
    reg("localtime", function (at, assoc) {
        const p = builtin("date")("s|i|G|j|n|Y|w|z|I", optional(at) ? undefined : at).split("|").map(Number);
        p[4]--;
        p[5] -= 1900;
        const names = ["tm_sec", "tm_min", "tm_hour", "tm_mday", "tm_mon", "tm_year", "tm_wday", "tm_yday", "tm_isdst"];
        const out = rt.makeArr(), named = assoc !== undefined && rt.truthy(assoc);
        for (let i = 0; i < 9; i++) rt.arrSetInPlace(out, named ? names[i] : BigInt(i), BigInt(p[i]));
        return out;
    });
    // The procedural names of the date classes' methods.
    for (const [name, method] of [
        ["date_add", "add"], ["date_isodate_set", "setISODate"], ["date_sub", "sub"], ["date_diff", "diff"], ["date_time_set", "setTime"],
        ["date_date_set", "setDate"], ["date_timestamp_set", "setTimestamp"], ["date_timestamp_get", "getTimestamp"],
        ["date_timezone_get", "getTimezone"], ["date_timezone_set", "setTimezone"], ["date_offset_get", "getOffset"],
        ["date_interval_format", "format"], ["timezone_name_get", "getName"], ["timezone_offset_get", "getOffset"]
    ]) {
        reg(name, function (obj) {
            return R.methodCall(obj, method, false, Array.prototype.slice.call(arguments, 1), null, null, false);
        });
    }
    // The functions give false where the methods throw.
    const orFalse = function (f) {
        return function () {
            try {
                return f.apply(null, arguments);
            } catch (e) {
                if (e && e.__php === 2 && R.instanceOf(e, "DateException")) return false;
                throw e;
            }
        };
    };
    reg("date_modify", orFalse(function (obj, text) { return R.methodCall(obj, "modify", false, [text], null, null, false); }));
    reg("date_create", orFalse(builtin("date_create")));
    reg("date_create_immutable", orFalse(builtin("date_create_immutable")));
    const createFrom = function (cls) {
        return function (format, text, zone) {
            const args = optional(zone) ? [format, text] : [format, text, zone];
            return R.staticCall(cls, "createFromFormat", args, null, null, null, null, false);
        };
    };
    reg("date_create_from_format", createFrom("DateTime"));
    reg("date_create_immutable_from_format", createFrom("DateTimeImmutable"));
    function pause(ms) {
        rt.flushStreams();
        if (typeof Atomics === "object" && typeof SharedArrayBuffer === "function") {
            try { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms); return; } catch (_) { }
        }
        for (const end = Date.now() + ms; Date.now() < end;) { }
    }
    reg("sleep", function (s) {
        const n = Number(rt.toInt(s));
        if (n < 0) rt.throwError("ValueError", "sleep(): Argument #1 ($seconds) must be greater than or equal to 0");
        pause(n * 1000);
        return 0n;
    });
    reg("usleep", function (us) {
        const n = Number(rt.toInt(us));
        if (n < 0) rt.throwError("ValueError", "usleep(): Argument #1 ($microseconds) must be greater than or equal to 0");
        pause(n / 1000);
        return null;
    });

    // ---- Network addresses ----
    reg("ip2long", function (ip) {
        const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(strArg(ip));
        if (m === null) return false;
        let n = 0;
        for (let i = 1; i < 5; i++) { if (Number(m[i]) > 255) return false; n = n * 256 + Number(m[i]); }
        return BigInt(n);
    });
    reg("long2ip", function (n) {
        const v = Number(BigInt.asUintN(32, rt.toInt(n)));
        return (v >>> 24) + "." + ((v >>> 16) & 255) + "." + ((v >>> 8) & 255) + "." + (v & 255);
    });

    // ---- Hashes ----
    const ALGOS = ["md5", "sha1", "sha256", "sha384", "sha512", "crc32b"];
    reg("hash_algos", function () { return rt.arrFrom(ALGOS); });
    reg("hash_hmac_algos", function () { return rt.arrFrom(ALGOS.slice(0, 5)); });
    reg("password_get_info", function (hash) {
        const m = /^\$2y\$(\d\d)\$.{53}$/.exec(strArg(hash)), out = rt.makeArr(), options = rt.makeArr();
        if (m !== null) rt.arrSetInPlace(options, "cost", BigInt(m[1]));
        rt.arrSetInPlace(out, "algo", m === null ? null : "2y");
        rt.arrSetInPlace(out, "algoName", m === null ? "unknown" : "bcrypt");
        rt.arrSetInPlace(out, "options", options);
        return out;
    });

    // ---- Introspection ----
    // What the compiler handles itself; the runtime knows only the names.
    for (const name of ["compact", "extract", "func_get_arg", "func_get_args", "func_num_args", "get_called_class", "get_defined_vars"]) {
        if (!rt.funcs.has(name)) reg(name, function () { rt.throwError("Error", "Cannot call " + name + "() dynamically"); });
    }
    reg("get_defined_functions", function () {
        const internal = rt.makeArr(), user = rt.makeArr(), out = rt.makeArr();
        for (const [name, fn] of rt.funcs) rt.arrPushInPlace(fn.builtin ? internal : user, name);
        rt.arrSetInPlace(out, "internal", internal);
        rt.arrSetInPlace(out, "user", user);
        return out;
    });
    reg("get_defined_constants", function () {
        const out = rt.makeArr();
        for (const [name, value] of rt.consts) rt.arrSetInPlace(out, name, value);
        return out;
    });
    reg("get_mangled_object_vars", function (obj) {
        obj = rt.deref(obj);
        const out = rt.makeArr();
        for (const key of Object.keys(obj.props)) rt.arrSetInPlace(out, key, rt.deref(obj.props[key]));
        return out;
    });
    reg("settype", function (ref, type) {
        if (!rt.isRef(ref)) return false;
        const v = ref.v;
        switch (rt.asciiLower(strArg(type))) {
            case "int": case "integer": ref.v = rt.toInt(v); return true;
            case "float": case "double": ref.v = rt.toFloat(v); return true;
            case "string": ref.v = rt.toStr(v); return true;
            case "bool": case "boolean": ref.v = rt.truthy(v); return true;
            case "array": ref.v = rt.toArray(v); return true;
            case "object": ref.v = rt.toObject(v); return true;
            case "null": ref.v = null; return true;
        }
        rt.throwError("ValueError", "settype(): Argument #2 ($type) must be a valid type");
    }, 1);
    reg("forward_static_call", function (cb) { return rt.call(cb, Array.prototype.slice.call(arguments, 1), null, null, false); });
    reg("forward_static_call_array", function (cb, args) { return builtin("call_user_func_array")(cb, args); });
    reg("gc_enable", function () { return null; });
    reg("gc_disable", function () { return null; });
    reg("gc_enabled", function () { return true; });
    reg("gc_mem_caches", function () { return 0n; });
    reg("getmypid", function () { return 1n; });
    reg("gethostname", function () { return "localhost"; });
    reg("get_current_user", function () { return "zipp"; });
    reg("php_uname", function (mode) {
        const p = { s: "Linux", n: "localhost", r: "0", v: "0", m: "x86_64" };
        const m = mode === undefined ? "a" : strArg(mode);
        return p[m] || p.s + " " + p.n + " " + p.r + " " + p.v + " " + p.m;
    });
    reg("flush", function () { return null; });
    reg("ob_implicit_flush", function () { return null; });
    reg("ob_get_flush", function () {
        if (rt.obStack.length === 0) return false;
        const text = builtin("ob_get_contents")();
        builtin("ob_end_flush")();
        return text;
    });
    reg("ob_list_handlers", function () { return rt.arrFrom(rt.obStack.map(function () { return "default output handler"; })); });
    reg("fnmatch", function (pattern, name) {
        const re = strArg(pattern).replace(/[.+^${}()|\\]/g, "\\$&").replace(/\*/g, "[^]*").replace(/\?/g, "[^]").replace(/\[!/g, "[^");
        try { return new RegExp("^" + re + "$").test(strArg(name)); } catch (_) { return false; }
    });
    for (const [name, field] of [["fileatime", "atime"], ["filectime", "ctime"], ["fileperms", "mode"], ["fileowner", "uid"], ["filegroup", "gid"], ["fileinode", "ino"]]) {
        reg(name, function (path) {
            const st = builtin("stat")(path);
            return st === false ? false : st.m.get(field);
        });
    }
    reg("filetype", function (path) {
        return builtin("is_dir")(path) ? "dir" : builtin("is_file")(path) ? "file" : false;
    });
})(__zipp_php);
