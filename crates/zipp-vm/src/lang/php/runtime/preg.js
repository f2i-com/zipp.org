/* ZIPP PHP runtime — preg_* functions. A PCRE pattern is translated to a JS regular
 * expression with the same meaning. Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const reg = rt.regFn;

    let lastErr = 0;
    // Compiled code may call the native `preg_match` directly, which does not know of the last
    // error. After one, the next call goes through here and clears it.
    const nativeMatch = R.__nPregMatch;
    function matchAfterError(pat, subj, matchesRef, flags, offset) {
        const r = nativeMatch(pat, subj, matchesRef, flags, offset);
        if (r !== undefined) { lastErr = 0; R.__nPregMatch = nativeMatch; }
        return r;
    }
    function setErr(code) {
        lastErr = code;
        if (code !== 0) R.__nPregMatch = matchAfterError;
    }
    const ERR_MSG = ["No error", "Internal error", "Backtrack limit exhausted", "Recursion limit exhausted",
        "Malformed UTF-8 characters, possibly incorrectly encoded",
        "The offset did not correspond to the beginning of a valid UTF-8 code point", "JIT stack limit exhausted"];

    // ---- Pattern translation ----
    // Thrown for a pattern that PCRE rejects too: the function returns false.
    const BAD = { badPattern: true };
    function bad() { throw BAD; }
    function unsupported(what) { rt.throwError("Error", "preg: " + what + " is not supported"); }

    const POSIX = {
        alpha: "a-zA-Z", digit: "0-9", alnum: "a-zA-Z0-9", upper: "A-Z", lower: "a-z", space: "\\t-\\r ",
        blank: "\\t ", punct: "!-\\/:-@\\[-`{-~", print: " -~", graph: "!-~", cntrl: "\\x00-\\x1f\\x7f",
        xdigit: "0-9a-fA-F", word: "a-zA-Z0-9_", ascii: "\\x00-\\x7f"
    };
    const POSIX_U = {
        alpha: "\\p{L}", digit: "\\p{Nd}", alnum: "\\p{L}\\p{N}", upper: "\\p{Lu}", lower: "\\p{Ll}",
        space: "\\t-\\r\\x85\\p{Z}\\u180e", punct: "\\p{P}$+<=>\\^`|~", cntrl: "\\p{Cc}",
        print: "\\p{L}\\p{M}\\p{N}\\p{P}\\p{S}\\p{Zs}\\p{Cf}", graph: "\\p{L}\\p{M}\\p{N}\\p{P}\\p{S}\\p{Cf}",
        blank: "\\t\\p{Zs}\\u180e", xdigit: "0-9a-fA-F", word: "\\p{L}\\p{N}\\p{Mn}\\p{Pc}", ascii: "\\x00-\\x7f"
    };
    const propCache = new Map();
    // The JS spelling of a Unicode property name, or undefined if there is no such property.
    function propName(name) {
        let r = propCache.get(name);
        if (r !== undefined || propCache.has(name)) return r;
        const cands = [];
        const m = /^(sc|script|scx|script_extensions)[:=](.*)$/i.exec(name.replace(/\s/g, ""));
        const word = (m ? m[2] : name).replace(/[\s-]/g, "");
        const cap = word.toLowerCase().replace(/(^|_)[a-z]/g, function (c) { return c.toUpperCase(); });
        if (m) cands.push((/^(sc|script)$/i.test(m[1]) ? "Script=" : "Script_Extensions=") + cap);
        else if (word === "L&") cands.push("LC");
        else cands.push(word, cap, "Script_Extensions=" + word, "Script_Extensions=" + cap);
        for (let i = 0; i < cands.length && r === undefined; i++) {
            try { new RegExp("\\p{" + cands[i] + "}", "u"); r = cands[i]; } catch (e) { r = undefined; }
        }
        propCache.set(name, r);
        return r;
    }

    const LIT = /[\^$\\.*+?()[\]{}|\/]/;
    function litSrc(ch) { return LIT.test(ch) ? "\\" + ch : ch; }
    function clsSrc(ch) { return ch === "\\" || ch === "]" || ch === "[" || ch === "^" || ch === "-" ? "\\" + ch : ch; }

    // Parses the pattern of `c` for one variant of subjects:
    //   uni   the subject has non-ASCII characters and the pattern has the u modifier
    //   nl    the subject ends with a newline (`$` also matches before it)
    //   plain only "\n" ends lines in the subject and it is not the last character
    // A capture opens as a {open} token and gets its JS group number when the tokens are joined.
    function translate(c, uni, nl, plain) {
        const src = c.body, n = src.length, utf = c.utf;
        const S = uni ? POSIX_U : POSIX;
        const HS = uni ? "\\t \\xa0\\u1680\\u180e\\u2000-\\u200a\\u202f\\u205f\\u3000" : "\\t \\xa0";
        const VS = uni ? "\\n-\\r\\x85\\u2028\\u2029" : "\\n-\\r\\x85";
        const st = { uflag: uni, kPhys: null, skip: null, lazy: false, usesDollar: false, usesLines: false };
        const START = plain ? "(?<![^])" : "^", END = plain ? "(?![^])" : "$";
        const groups = [];
        const names = [];
        let nlog = 0, i = 0, lookbehind = 0, total = -1;

        function countGroups() {
            if (total >= 0) return total;
            total = 0;
            let cls = false;
            for (let k = 0; k < n; k++) {
                const ch = src[k];
                if (ch === "\\") k++;
                else if (cls) { if (ch === "]") cls = false; }
                else if (ch === "[") { cls = true; if (src[k + 1] === "]") k++; }
                else if (ch === "(" && (src[k + 1] !== "?" || /^\?(P?<[^=!]|')/.test(src.slice(k + 1, k + 5))) && src[k + 1] !== "*") total++;
            }
            return total;
        }
        function newGroup(name) {
            const id = ++nlog;
            if (name !== null) {
                let known = false;
                for (let k = 0; k < names.length; k++) if (names[k][0] === name) known = true;
                if (known && !c.dupNames && !groups[id]) bad();
                if (!known) names.push([name, id]);
            }
            return id;
        }
        function byName(name) {
            for (let k = 0; k < names.length; k++) if (names[k][0] === name) return names[k][1];
            return 0;
        }
        function hexNum(max) {
            let s = "";
            while (s.length < max && /[0-9a-fA-F]/.test(src[i] || "")) s += src[i++];
            return s;
        }
        function chr(v) {
            if (!(v <= (utf ? 0x10FFFF : 0xFF)) || (v >= 0xD800 && v < 0xE000)) bad();
            return String.fromCodePoint(v);
        }
        function braced() {
            const e = src.indexOf("}", i);
            if (e < 0) bad();
            const s = src.slice(i + 1, e);
            i = e + 1;
            return s;
        }
        // Reads an escape after the backslash. Returns {ch} for a character, {set, neg} for a
        // class, or {atom} for one that is only valid outside a class.
        function escape(inCls) {
            if (i >= n) bad();
            let e = src[i++];
            if (e >= "\uD800" && e <= "\uDBFF" && i < n) e += src[i++];
            switch (e) {
                case "a": return { ch: "\x07" };
                case "e": return { ch: "\x1b" };
                case "f": return { ch: "\f" };
                case "n": return { ch: "\n" };
                case "r": return { ch: "\r" };
                case "t": return { ch: "\t" };
                case "c": { if (i >= n) bad(); return { ch: String.fromCharCode(src[i++].toUpperCase().charCodeAt(0) ^ 64) }; }
                case "x": {
                    if (src[i] === "{") {
                        const h = braced().trim();
                        if (!/^[0-9a-fA-F]+$/.test(h)) bad();
                        return { ch: chr(parseInt(h, 16)) };
                    }
                    return { ch: chr(parseInt(hexNum(2) || "0", 16)) };
                }
                case "o": {
                    if (src[i] !== "{") bad();
                    const o = braced().trim();
                    if (!/^[0-7]+$/.test(o)) bad();
                    return { ch: chr(parseInt(o, 8)) };
                }
                case "d": return { set: S.digit, neg: false };
                case "D": return { set: S.digit, neg: true };
                case "w": return { set: uni ? S.word : "\\w", neg: false };
                case "W": return { set: uni ? S.word : "\\w", neg: true };
                case "s": return { set: S.space, neg: false };
                case "S": return { set: S.space, neg: true };
                case "h": return { set: HS, neg: false };
                case "H": return { set: HS, neg: true };
                case "v": return { set: VS, neg: false };
                case "V": return { set: VS, neg: true };
                case "p": case "P": {
                    let name;
                    if (src[i] === "{") name = braced();
                    else { if (i >= n) bad(); name = src[i++]; }
                    let neg = e === "P";
                    if (name[0] === "^") { neg = !neg; name = name.slice(1); }
                    st.uflag = true;
                    if (name === "Any") return { set: "\\x00-\\u{10FFFF}", neg: neg };
                    if (name === "Xan") return { set: "\\p{L}\\p{N}", neg: neg };
                    if (name === "Xwd") return { set: POSIX_U.word, neg: neg };
                    if (name === "Xsp" || name === "Xps") return { set: POSIX_U.space, neg: neg };
                    const p = propName(name);
                    if (p === undefined) bad();
                    return { set: (neg ? "\\P{" : "\\p{") + p + "}", neg: false };
                }
            }
            if (e === "0" || (inCls && e >= "1" && e <= "7")) {
                let o = e;
                while (o.length < 3 && src[i] >= "0" && src[i] <= "7") o += src[i++];
                return { ch: chr(parseInt(o, 8)) };
            }
            if (inCls) {
                if (e === "b") return { ch: "\b" };
                if (/[0-9A-Za-z]/.test(e)) bad();
                return { ch: e };
            }
            if (e >= "1" && e <= "9") {
                let d = e;
                while (src[i] >= "0" && src[i] <= "9") d += src[i++];
                if (d.length === 1 || Number(d) <= countGroups()) return { atom: backref(Number(d)) };
                i -= d.length;
                if (e >= "8") bad();
                d = "";
                while (d.length < 3 && src[i] >= "0" && src[i] <= "7") d += src[i++];
                return { ch: chr(parseInt(d, 8)) };
            }
            switch (e) {
                case "N": return { set: "\\n", neg: true };
                case "R": return { atom: "(?:\\r\\n|(?!\\r\\n)[" + VS + "])" };
                case "b": return { assert: uni ? "(?:(?<=[" + S.word + "])(?![" + S.word + "])|(?<![" + S.word + "])(?=[" + S.word + "]))" : "\\b" };
                case "B": return { assert: uni ? "(?:(?<=[" + S.word + "])(?=[" + S.word + "])|(?<![" + S.word + "])(?![" + S.word + "]))" : "\\B" };
                case "A": return { assert: START };
                case "z": return { assert: END };
                case "Z": st.usesDollar = true; return { assert: nl ? "(?=\\n?" + END + ")" : END };
                case "G": return { assert: { startAt: true } };
                case "K": {
                    if (st.kPhys !== null) unsupported("more than one \\K in a pattern");
                    st.kPhys = { open: "K" };
                    return { assert: [st.kPhys, ")"] };
                }
                case "g": {
                    if (src[i] === "<" || src[i] === "'") return { atom: call(quoted()) };
                    const r = src[i] === "{" ? braced() : (/^[+-]?\d+/.exec(src.slice(i, i + 6)) || bad())[0];
                    if (src[i - 1] !== "}") i += r.length;
                    return { atom: backrefTo(r) };
                }
                case "k": {
                    if (src[i] === "{") return { atom: backrefTo(braced()) };
                    if (src[i] === "<" || src[i] === "'") return { atom: backrefTo(quoted()) };
                    return bad();
                }
                case "X": return unsupported("\\X");
                case "C": return unsupported("\\C");
            }
            if (/[0-9A-Za-z]/.test(e)) bad();
            return { ch: e };
        }
        function quoted() {
            const e = src.indexOf(src[i] === "<" ? ">" : "'", i + 1);
            if (e < 0) bad();
            const s = src.slice(i + 1, e);
            i = e + 1;
            return s;
        }
        function backref(k) { return { ref: k }; }
        function backrefTo(r) {
            if (/^-\d+$/.test(r)) return backref(nlog + 1 - Number(r.slice(1)));
            if (/^\+?\d+$/.test(r)) return backref(r[0] === "+" ? nlog + Number(r) : Number(r));
            return { refName: r };
        }
        function call(r) {
            if (r === "R" || r === "0") return { call: 0 };
            if (/^[+-]\d+$/.test(r)) return { call: r[0] === "-" ? nlog + 1 - Number(r.slice(1)) : nlog + Number(r) };
            if (/^\d+$/.test(r)) return { call: Number(r) };
            return { callName: r };
        }
        // A character class. Complements such as \W next to other members cannot be written
        // inside a JS class: they become alternatives.
        function klass(fl) {
            i++;
            let neg = false, set = "";
            const alts = [];
            if (src[i] === "^") { neg = true; i++; }
            let first = true, quote = false;
            const add = function (s, isNeg) {
                if (!isNeg) set += s;
                else alts.push("[^" + s + "]");
            };
            for (;; first = false) {
                if (i >= n) bad();
                let ch = src[i], item = null;
                if (quote) {
                    if (ch === "\\" && src[i + 1] === "E") { quote = false; i += 2; continue; }
                    i++;
                    item = { ch: ch };
                } else if (ch === "]" && !first) { i++; break; }
                else if (ch === "\\") {
                    i++;
                    if (src[i] === "Q") { quote = true; i++; continue; }
                    if (src[i] === "E") { i++; continue; }
                    item = escape(true);
                } else if (ch === "[" && (src[i + 1] === ":" || src[i + 1] === "." || src[i + 1] === "=")) {
                    const m = /^\[:(\^?)([a-z]+):\]/.exec(src.slice(i, i + 16));
                    if (m) {
                        if (S[m[2]] === undefined) bad();
                        i += m[0].length;
                        item = { set: S[m[2]], neg: m[1] === "^" };
                    } else { i++; item = { ch: "[" }; }
                } else {
                    i++;
                    if (ch >= "\uD800" && ch <= "\uDBFF" && i < n) ch += src[i++];
                    item = { ch: ch };
                }
                if (item.ch === undefined) { add(item.set, item.neg); continue; }
                // A range needs a character on both sides, otherwise the hyphen stands for itself.
                if (!quote && src[i] === "-" && src[i + 1] !== "]" && i + 1 < n) {
                    const back = i;
                    i++;
                    let hi;
                    if (src[i] === "\\" && src[i + 1] !== "Q" && src[i + 1] !== "E") { i++; hi = escape(true); }
                    else if (src[i] === "[" && src[i + 1] === ":") hi = {};
                    else { let h = src[i++]; if (h >= "\uD800" && h <= "\uDBFF" && i < n) h += src[i++]; hi = { ch: h }; }
                    if (hi.ch !== undefined) {
                        if (hi.ch.codePointAt(0) < item.ch.codePointAt(0)) bad();
                        if (item.ch.length > 1 || hi.ch.length > 1) st.uflag = true;
                        set += clsSrc(item.ch) + "-" + clsSrc(hi.ch);
                        continue;
                    }
                    i = back + 1;
                    set += clsSrc(item.ch) + "\\-";
                    continue;
                }
                if (item.ch.length > 1) st.uflag = true;
                set += clsSrc(item.ch);
            }
            if (alts.length === 0) return neg ? (set === "" ? "[^]" : "[^" + set + "]") : "[" + set + "]";
            if (!neg && set === "" && alts.length === 1) return alts[0];
            const all = (set === "" ? "" : "[" + set + "]|") + alts.join("|");
            return neg ? "(?:(?!" + all + ")[^])" : "(?:" + all + ")";
        }
        function flagSet(fl, text) {
            let on = true;
            for (let k = 0; k < text.length; k++) {
                const f = text[k];
                if (f === "-") on = false;
                else if (f === "^") { fl.i = fl.m = fl.s = fl.x = fl.nc = false; }
                else if (f === "n") fl.nc = on;
                else if (f === "J") c.dupNames = on;
                else fl[f] = on;
            }
        }
        // In extended mode whitespace and line comments can separate tokens,
        // including the two verbs and branch separator in (*SKIP)(*F) | ...
        function skipExtended() {
            while (i < n) {
                const ch = src[i];
                if (ch === " " || (ch >= "\t" && ch <= "\r")) i++;
                else if (ch === "#") { while (i < n && src[i] !== "\n") i++; }
                else break;
            }
        }
        // Reads one branch list up to ")" or the end. `reset` holds the group numbers of (?|...).
        function alternatives(fl, reset, top) {
            const out = [];
            let branch = [], atom = null;
            const push = function () {
                if (atom !== null) { branch.push(atom.src); atom = null; }
            };
            const endBranch = function () { push(); out.push(branch); branch = []; };
            for (;;) {
                if (fl.x) skipExtended();
                if (i >= n) { if (!top) bad(); break; }
                const ch = src[i];
                if (ch === ")") { if (top) bad(); break; }
                if (ch === "|") {
                    i++; endBranch(); out.push("|"); st.lazy = true;
                    if (reset) { if (nlog > reset.max) reset.max = nlog; nlog = reset.start; }
                    continue;
                }
                // Quantifiers
                let q = null;
                if (ch === "*" || ch === "+" || ch === "?") { q = ch; i++; }
                else if (ch === "{") {
                    const m = /^\{ *(?:(\d+)(?: *(,) *(\d*))?|, *(\d+)) *\}/.exec(src.slice(i, i + 40));
                    if (m) {
                        i += m[0].length;
                        const lo = m[1] === undefined ? 0 : Number(m[1]);
                        const hi = m[4] !== undefined ? Number(m[4]) : m[2] === undefined ? lo : m[3] === "" ? Infinity : Number(m[3]);
                        if (lo > 65535 || (hi !== Infinity && (hi > 65535 || hi < lo))) bad();
                        q = lo === hi ? "{" + lo + "}" : "{" + lo + "," + (hi === Infinity ? "" : hi) + "}";
                    }
                }
                if (q !== null) {
                    if (atom === null) bad();
                    const a = atom.assert ? ["(?:", atom.src, ")"] : atom.src;
                    if (src[i] === "+") {
                        i++;
                        if (lookbehind > 0 || (atom.single && neverNext(atom.src, fl))) atom = { src: [a, q] };
                        else { st.lazy = true; atom = { src: atomic([a, q]) }; }
                    } else {
                        const lazy = src[i] === "?" ? !fl.U : !!fl.U;
                        if (src[i] === "?") i++;
                        if (lazy) st.lazy = true;
                        atom = { src: [a, lazy ? q + "?" : q] };
                    }
                    push();
                    atom = null;
                    continue;
                }
                push();
                atom = readAtom(fl, top);
            }
            endBranch();
            if (reset && reset.max > nlog) nlog = reset.max;
            return out;
        }
        // Is the next thing in the pattern something that a character of `set` cannot start?
        // Then giving characters back never helps, and a possessive quantifier is a greedy one.
        function neverNext(set, fl) {
            if (i >= n) return true;
            const ch = src[i];
            if (typeof set !== "string" || set[0] !== "[" || fl.i || fl.x || LIT.test(ch) && ch !== "/") return ch === "$" && i + 1 === n && typeof set === "string";
            const nx = src[i + 1];
            if (nx === "*" || nx === "?" || nx === "{") return false;
            try { return !new RegExp(set, st.uflag ? "u" : "").test(ch); } catch (e) { return false; }
        }
        function atomic(x) {
            const o = { open: "atomic" };
            return ["(?=", o, x, "))", { iref: o }];
        }
        function withCase(fl, s) {
            return !!fl.i === !!c.icase ? s : [fl.i ? "(?i:" : "(?-i:", s, ")"];
        }
        function literal(fl, ch) {
            // Bytes above 0x7f have no case in PCRE without the u modifier.
            if (!utf && fl.i && ch > "\x7f") return { src: c.icase ? "(?-i:" + ch + ")" : ch, single: true };
            if (ch.length > 1) st.uflag = true;
            return { src: withCase(fl, litSrc(ch)), single: true };
        }
        function readAtom(fl, top) {
            let ch = src[i];
            if (ch === "\\") {
                i++;
                if (src[i] === "Q") {
                    let e = src.indexOf("\\E", i);
                    if (e < 0) e = n;
                    const text = src.slice(i + 1, e);
                    i = Math.min(n, e + 2);
                    if (text === "") return { src: "", assert: true };
                    let head = "";
                    for (let k = 0; k < text.length - 1; k++) head += litSrc(text[k]);
                    const last = literal(fl, text[text.length - 1]);
                    if (head === "") return last;
                    // Only the last character takes a following quantifier.
                    return /^[*+?{]/.test(src.slice(i, i + 1)) ? { src: [withCase(fl, head), "(?:", last.src, ")"] } : { src: withCase(fl, head + litSrc(text[text.length - 1])) };
                }
                if (src[i] === "E") { i++; return { src: "", assert: true }; }
                const e = escape(false);
                if (e.ch !== undefined) return literal(fl, e.ch);
                if (e.set !== undefined) {
                    const s = e.set === "\\w" ? (e.neg ? "\\W" : "\\w") : (e.neg ? "[^" : "[") + e.set + "]";
                    return { src: withCase(fl, s), single: true };
                }
                if (e.assert !== undefined) return { src: e.assert, assert: true };
                return { src: withCase(fl, e.atom) };
            }
            if (ch === "[") return { src: withCase(fl, klass(fl)), single: true };
            if (ch === ".") { i++; return { src: fl.s ? "[^]" : "[^\\n]", single: true }; }
            if (ch === "^") {
                i++;
                if (!fl.m) return { src: START, assert: true };
                st.usesLines = true;
                return { src: plain ? "^" : "(?:^|(?<=\\n)(?!$))", assert: true };
            }
            if (ch === "$") {
                i++;
                if (fl.m) { st.usesLines = true; return { src: plain ? "$" : "(?=\\n|$)", assert: true }; }
                if (c.dollarEnd) return { src: END, assert: true };
                st.usesDollar = true;
                return { src: nl ? "(?=\\n?" + END + ")" : END, assert: true };
            }
            if (ch === "(") return group(fl, top);
            i++;
            if (ch >= "\uD800" && ch <= "\uDBFF" && i < n) ch += src[i++];
            return literal(fl, ch);
        }
        function body(fl, reset) {
            const r = alternatives(fl, reset || null, false);
            i++;
            return r;
        }
        function capture(fl, name) {
            const id = newGroup(name);
            const g = { open: id };
            if (!groups[id]) groups[id] = [];
            groups[id].push(g);
            g.body = body(Object.assign({}, fl), null);
            return { src: [g, g.body, ")"] };
        }
        function group(fl, top) {
            const at = i;
            i++;
            if (src[i] === "*") {
                const e = src.indexOf(")", i);
                if (e < 0) bad();
                const verb = src.slice(i + 1, e);
                i = e + 1;
                if (verb === "F" || verb === "FAIL") return { src: "(?!)" };
                if (verb === "SKIP" && top) {
                    if (fl.x) skipExtended();
                    if (src.startsWith("(*F)", i)) i += 4;
                    else if (src.startsWith("(*FAIL)", i)) i += 7;
                    else unsupported("the verb (*SKIP)");
                    if (fl.x) skipExtended();
                    if (i === n || src[i] === "|") {
                        // `skipped(*SKIP)(*F)|wanted`: mark the match, the search goes on after it.
                        if (st.skip === null) st.skip = [];
                        const o = { open: "skip" };
                        st.skip.push(o);
                        return { src: [o, ")"] };
                    }
                }
                unsupported("the verb (*" + verb + ")");
            }
            if (src[i] !== "?") {
                if (!fl.nc) return capture(fl, null);
                return { src: ["(?:", body(Object.assign({}, fl)), ")"] };
            }
            i++;
            const ch = src[i];
            if (ch === "#") {
                const e = src.indexOf(")", i);
                if (e < 0) bad();
                i = e + 1;
                return { src: "", assert: true };
            }
            if (ch === ":") { i++; return { src: ["(?:", body(Object.assign({}, fl)), ")"] }; }
            if (ch === "|") { i++; return { src: ["(?:", body(Object.assign({}, fl), { start: nlog, max: nlog }), ")"] }; }
            if (ch === ">") { i++; const b = body(Object.assign({}, fl)); return { src: lookbehind > 0 ? ["(?:", b, ")"] : (st.lazy = true, atomic(b)) }; }
            if (ch === "=" || ch === "!") {
                i++;
                const save = lookbehind;
                lookbehind = 0;
                const b = body(Object.assign({}, fl));
                lookbehind = save;
                return { src: ["(?" + ch, b, ")"], assert: true };
            }
            if (ch === "<" && (src[i + 1] === "=" || src[i + 1] === "!")) {
                const k = src[i + 1];
                i += 2;
                lookbehind++;
                const b = body(Object.assign({}, fl));
                lookbehind--;
                return { src: ["(?<" + k, b, ")"], assert: true };
            }
            if (ch === "<" || ch === "'" || (ch === "P" && src[i + 1] === "<")) {
                if (ch === "P") i++;
                const name = quoted();
                if (!/^[A-Za-z_\x80-\uffff][\w\x80-\uffff]*$/.test(name) || name.length > 128) bad();
                return capture(fl, name);
            }
            if (ch === "P" && (src[i + 1] === "=" || src[i + 1] === ">")) {
                const e = src.indexOf(")", i);
                if (e < 0) bad();
                const name = src.slice(i + 2, e), isRef = src[i + 1] === "=";
                i = e + 1;
                return { src: isRef ? withCase(fl, { refName: name }) : { callName: name } };
            }
            if (ch === "(") return conditional(fl);
            const r = /^(R|[+-]?\d+|&[^)]+)\)/.exec(src.slice(i, i + 140));
            if (r) {
                i += r[0].length;
                return { src: r[1][0] === "&" ? { callName: r[1].slice(1) } : call(r[1]) };
            }
            const f = /^([\^imnsxUJ-]*)([:)])/.exec(src.slice(i, i + 20));
            if (!f) {
                if (ch === "C") unsupported("a callout");
                i = at;
                bad();
            }
            i += f[0].length;
            if (f[2] === ")") { flagSet(fl, f[1]); return { src: "", assert: true }; }
            const inner = Object.assign({}, fl);
            flagSet(inner, f[1]);
            return { src: ["(?:", body(inner), ")"] };
        }
        function conditional(fl) {
            const m = /^\((?:(DEFINE)|[?*]?)/.exec(src.slice(i));
            if (m[1]) {
                i += 8;
                body(Object.assign({}, fl));
                return { src: "", assert: true };
            }
            if (!/^\(\?<?[=!]/.test(src.slice(i, i + 4))) unsupported("a conditional group on a capture");
            const neg = src[i + 2] === "!" || src[i + 3] === "!";
            const test = group(fl, false).src;
            const alts = alternatives(Object.assign({}, fl), null, false);
            i++;
            const bar = alts.indexOf("|");
            if (bar >= 0 && alts.indexOf("|", bar + 1) >= 0) bad();
            const yes = bar < 0 ? alts : alts.slice(0, bar), no = bar < 0 ? [] : alts.slice(bar + 1);
            const flip = [test[0].replace(neg ? "!" : "=", neg ? "=" : "!"), test[1], test[2]];
            return { src: ["(?:", test, yes, "|", flip, no, ")"] };
        }

        const fl = { i: c.icase, m: c.multi, s: c.dotall, x: c.extended, U: c.ungreedy, nc: c.noCapture };
        const tree = alternatives(fl, null, true);
        return { tree: tree, groups: groups, names: names, nlog: nlog, st: st, byName: byName };
    }

    // Joins the tokens. `first` is the number of JS groups that come before the pattern.
    function join(t, first, maxDepth, maxLen) {
        const out = [];
        let phys = first, len = 0, over = false, truncated = false;
        const refs = [];
        const map = [];
        for (let k = 0; k <= t.nlog; k++) map.push([]);
        const num = new Map();
        const walk = function (x, depth, local) {
            if (over) return;
            if (typeof x === "string") { out.push(x); len += x.length; if (len > maxLen) over = true; return; }
            if (Array.isArray(x)) { for (let k = 0; k < x.length; k++) walk(x[k], depth, local); return; }
            if (x.open !== undefined) {
                const user = typeof x.open === "number";
                if (local !== null && x.open !== "atomic") { out.push("(?:"); return; }
                phys++;
                if (user) map[x.open].push(phys);
                (local === null ? num : local).set(x, phys);
                out.push("(");
                return;
            }
            if (x.iref !== undefined) { out.push("(?:\\" + (local === null ? num : local).get(x.iref) + ")"); return; }
            if (x.startAt) { out.push("(?<![^])"); return; }
            if (x.ref !== undefined || x.refName !== undefined) {
                const g = x.ref !== undefined ? x.ref : t.byName(x.refName);
                if (g < 1 || g > t.nlog) bad();
                refs.push(out.length, g);
                out.push("");
                return;
            }
            // A subroutine call or recursion: write the group out again without its captures.
            const g = x.call !== undefined ? x.call : t.byName(x.callName);
            if (g < 0 || g > t.nlog || (x.callName !== undefined && g === 0)) bad();
            if (depth >= maxDepth) { truncated = true; out.push("(?!)"); return; }
            out.push("(?:");
            walk(g === 0 ? t.tree : t.groups[g][0].body, depth + 1, new Map());
            out.push(")");
        };
        walk(t.tree, 0, null);
        if (over) return null;
        for (let k = 0; k < refs.length; k += 2) {
            const p = map[refs[k + 1]];
            out[refs[k]] = p.length === 0 ? "" : "(?:\\" + p.join("\\") + ")";
        }
        return { src: out.join(""), map: map, count: phys, num: num, truncated: truncated };
    }

    function build(c, bits) {
        const uni = (bits & 1) !== 0;
        const t = translate(c, uni, (bits & 2) !== 0, (bits & 4) !== 0);
        c.usesDollar = t.st.usesDollar;
        c.usesLines = t.st.usesLines;
        const retry = (bits & 16) !== 0;
        let flags = retry ? "y" : c.anchored ? "gy" : "g";
        if (c.icase) flags += "i";
        if ((bits & 4) !== 0) flags += "m";
        if (t.st.uflag) flags += "u";
        if (t.st.kPhys !== null || (bits & 8) !== 0) flags += "d";
        let j, re;
        for (let depth = 48; ; depth >>= 1) {
            if (depth < 3) unsupported("a pattern with this much recursion");
            j = join(t, retry ? 1 : 0, depth, 60000);
            if (j === null) continue;
            // The second pass over a place with an empty match only accepts a longer one.
            const src = retry ? "(?=([^]*))(?:" + j.src + ")(?!\\1$)" : j.src;
            try { re = new RegExp(src, flags); break; } catch (e) {
                // Recursive PCRE expansions can fit the length budget but exceed the
                // sandbox's nesting limit. Retry with fewer copies of that group.
                if (!j.truncated || depth === 3 || !String(e).endsWith("Regular expression nesting exceeds the sandbox limit")) bad();
            }
        }
        const k = t.st.kPhys !== null ? j.num.get(t.st.kPhys) : 0;
        let same = !retry && j.count === t.nlog && k === 0;
        for (let g = 1; same && g <= t.nlog; g++) same = j.map[g].length === 1 && j.map[g][0] === g;
        c.count = t.nlog;
        c.names = t.names;
        const skip = t.st.skip === null ? null : t.st.skip.map(function (o) { return j.num.get(o); });
        return { re: re, map: same ? null : j.map, count: t.nlog, k: k, skip: skip, retry: t.st.lazy, bits: bits };
    }

    const cache = new Map();
    const CLOSE = { "(": ")", "[": "]", "{": "}", "<": ">" };
    // Splits the delimiters and modifiers off. Returns null for a pattern that PCRE rejects.
    function compile(pattern) {
        const p = typeof pattern === "string" ? pattern : rt.toStr(pattern);
        let c = cache.get(p);
        if (c === undefined) {
            c = parsePattern(p);
            if (cache.size > 1024) cache.clear();
            cache.set(p, c);
        }
        setErr(c === null ? 1 : 0);
        return c;
    }
    function parsePattern(p) {
        let s = 0;
        while (s < p.length && /\s/.test(p[s])) s++;
        const open = p[s];
        if (open === undefined || /[0-9A-Za-z\\\0]/.test(open)) return null;
        const close = CLOSE[open] || open;
        let end = -1;
        for (let k = s + 1, depth = 1; k < p.length; k++) {
            const ch = p[k];
            if (ch === "\\") k++;
            else if (ch === close && --depth === 0) { end = k; break; }
            else if (ch === open && close !== open) depth++;
        }
        if (end < 0) return null;
        const c = {
            body: p.slice(s + 1, end), utf: false, icase: false, multi: false, dotall: false, extended: false,
            ungreedy: false, noCapture: false, dollarEnd: false, anchored: false, dupNames: false,
            usesDollar: true, usesLines: true, count: 0, names: null, variants: []
        };
        for (let k = end + 1; k < p.length; k++) {
            switch (p[k]) {
                case "i": c.icase = true; break;
                case "m": c.multi = true; break;
                case "s": c.dotall = true; break;
                case "x": c.extended = true; break;
                case "u": c.utf = true; break;
                case "U": c.ungreedy = true; break;
                case "D": c.dollarEnd = true; break;
                case "A": c.anchored = true; break;
                case "J": c.dupNames = true; break;
                case "n": c.noCapture = true; break;
                case "S": case "X": case " ": case "\n": case "\r": break;
                default: return null;
            }
        }
        for (;;) {
            // Options at the very start apply to the whole pattern.
            let m = /^\(\*(UTF8?|UCP)\)/.exec(c.body);
            if (m) { c.utf = true; c.body = c.body.slice(m[0].length); continue; }
            m = /^\(\?([imsxUn]+)\)/.exec(c.body);
            if (!m) break;
            if (m[1].includes("i")) c.icase = true;
            if (m[1].includes("m")) c.multi = true;
            if (m[1].includes("s")) c.dotall = true;
            if (m[1].includes("x")) c.extended = true;
            if (m[1].includes("U")) c.ungreedy = true;
            if (m[1].includes("n")) c.noCapture = true;
            c.body = c.body.slice(m[0].length);
        }
        if (/^\\G/.test(c.body)) { c.anchored = true; c.body = c.body.slice(2); }
        if (c.utf && !rt.isAscii(c.body)) {
            if (!rt.isUtf8(c.body)) return null;
            c.body = rt.bytesToUtf8(c.body);
        }
        try { variant(c, "", false, 0); } catch (e) { if (e === BAD) return null; throw e; }
        return c;
    }
    // The compiled form for this subject. `extra` is 8 for match offsets and 16 for the
    // second pass after an empty match.
    function variant(c, text, uni, extra) {
        let bits = extra | (uni ? 1 : 0);
        if (c.usesDollar || c.usesLines) {
            const nl = text.length > 0 && text.charCodeAt(text.length - 1) === 10;
            if (nl) bits |= 2;
            else if (c.usesLines && text.indexOf("\r") < 0 && !(uni && /[\u2028\u2029]/.test(text))) bits |= 4;
        }
        const v = c.variants[bits];
        return v !== undefined ? v : (c.variants[bits] = build(c, bits));
    }

    // ---- Matching ----
    // The subject as the pattern sees it: bytes, or characters with the u modifier.
    // Returns null when it is not valid UTF-8.
    function subjectText(c, s) {
        if (!c.utf || rt.isAscii(s)) return s;
        if (!rt.isUtf8(s)) { setErr(4); return null; }
        return rt.bytesToUtf8(s);
    }
    // Brings a match in the form [whole, group 1, ...] with index, end and, if asked for, at[].
    function normal(v, m, text, wantAt) {
        const out = [m[0]];
        const map = v.map;
        for (let g = 1; g <= v.count; g++) {
            let x;
            if (map === null) x = m[g];
            else { const p = map[g]; for (let k = 0; k < p.length && x === undefined; k++) x = m[p[k]]; }
            out.push(x);
        }
        const end = m.index + m[0].length;
        out.index = m.index;
        if (v.k !== 0 && m[v.k] !== undefined) {
            out.index = m.indices[v.k][0];
            out[0] = text.slice(out.index, end);
        }
        out.end = end;
        if (wantAt) {
            const at = [out.index];
            for (let g = 1; g <= v.count; g++) {
                let x = -1;
                if (map === null) { if (m.indices[g] !== undefined) x = m.indices[g][0]; }
                else { const p = map[g]; for (let k = 0; k < p.length && x < 0; k++) if (m.indices[p[k]] !== undefined) x = m.indices[p[k]][0]; }
                at.push(x);
            }
            out.at = at;
        }
        return out;
    }
    // The next match at or after `pos`, or null.
    function next(v, text, pos, wantAt) {
        const re = v.re;
        for (;;) {
            re.lastIndex = pos;
            const m = re.exec(text);
            if (m === null) return null;
            if (v.skip !== null) {
                let hit = false;
                for (let k = 0; k < v.skip.length; k++) if (m[v.skip[k]] !== undefined) hit = true;
                if (hit) { pos = m[0].length === 0 ? m.index + 1 : m.index + m[0].length; if (pos > text.length) return null; continue; }
            }
            if (v.map === null && !wantAt) { m.end = m.index + m[0].length; return m; }
            return normal(v, m, text, wantAt);
        }
    }
    // Calls fn for each match, as PCRE's global matching does. fn returns false to stop.
    function each(c, text, uni, pos, wantAt, fn) {
        const v = variant(c, text, uni, wantAt ? 8 : 0);
        for (;;) {
            let m = next(v, text, pos, wantAt);
            if (m === null) return;
            for (;;) {
                if (fn(m) === false) return;
                pos = m.end;
                if (m.end !== m.index) break;
                // After an empty match: a longer one here, else go on with the next character.
                m = v.retry && pos < text.length ? next(variant(c, text, uni, wantAt ? 24 : 16), text, pos, wantAt) : null;
                if (m === null) {
                    if (pos >= text.length) return;
                    const cu = text.charCodeAt(pos);
                    pos += uni && cu >= 0xD800 && cu < 0xDC00 ? 2 : 1;
                    break;
                }
            }
        }
    }
    // Converts positions in the text to byte offsets. Positions mostly grow.
    function byteOffsets(text, uni) {
        if (!uni) return function (p) { return p; };
        let at = 0, bytes = 0;
        return function (p) {
            if (p < at) { at = 0; bytes = 0; }
            bytes += rt.utf8ToBytes(text.slice(at, p)).length;
            at = p;
            return bytes;
        };
    }
    // A byte offset argument as a position in the text, or -1 when it is out of range.
    function startAt(s, text, offset) {
        if (offset === undefined) return 0;
        let off = Number(rt.toInt(offset));
        if (off < 0) off = Math.max(0, s.length + off);
        if (off > s.length) { setErr(1); return -1; }
        if (text === s) return off;
        if (off < s.length && (s.charCodeAt(off) & 0xC0) === 0x80) { setErr(5); return -1; }
        return rt.bytesToUtf8(s.slice(0, off)).length;
    }
    function value(x, uni, unmNull) {
        return x === undefined ? (unmNull ? null : "") : uni ? rt.utf8ToBytes(x) : x;
    }
    // The array for one match. Groups without a name have one entry, others two.
    function matchArray(c, m, uni, flags, offs) {
        const capOff = (flags & 256) !== 0, unmNull = (flags & 512) !== 0;
        let limit = c.count + 1;
        if (!unmNull) while (limit > 1 && m[limit - 1] === undefined) limit--;
        const names = c.names, arr = rt.makeArr();
        if (!capOff && names.length === 0) {
            const map = arr.m;
            for (let g = 0; g < limit; g++) map.set(BigInt(g), value(m[g], uni, unmNull));
            arr.next = BigInt(limit);
            return arr;
        }
        for (let g = 0; g < limit; g++) {
            let v = value(m[g], uni, unmNull);
            if (capOff) {
                const pair = rt.makeArr();
                rt.arrPushInPlace(pair, v);
                rt.arrPushInPlace(pair, BigInt(m[g] === undefined ? -1 : offs(m.at[g])));
                v = pair;
            }
            for (let k = 0; k < names.length; k++) if (names[k][1] === g) rt.arrSetInPlace(arr, names[k][0], rt.share(v));
            rt.arrSetInPlace(arr, BigInt(g), v);
        }
        return arr;
    }

    function pregMatch(pat, subj, matchesRef, flags, offset) {
        const c = compile(pat);
        if (c === null) return false;
        const s = typeof subj === "string" ? subj : rt.toStr(subj);
        const text = subjectText(c, s);
        const wantRef = matchesRef !== undefined && matchesRef !== null && matchesRef.__php === 5;
        const uni = text !== s;
        const f = flags === undefined ? 0 : Number(rt.toInt(flags));
        const pos = text === null ? -1 : startAt(s, text, offset);
        if (pos < 0) { if (wantRef) matchesRef.v = rt.EMPTY_COW_ARR; return false; }
        const wantAt = wantRef && (f & 256) !== 0;
        const m = next(variant(c, text, uni, wantAt ? 8 : 0), text, pos, wantAt);
        if (m === null) { if (wantRef) matchesRef.v = rt.EMPTY_COW_ARR; return 0n; }
        if (wantRef) matchesRef.v = matchArray(c, m, uni, f, wantAt ? byteOffsets(text, uni) : null);
        return 1n;
    }
    reg("preg_match", function (pat, subj, matchesRef, flags, offset) {
        const fast = R.__nPregMatch(pat, subj, matchesRef, flags, offset);
        if (fast !== undefined) { lastErr = 0; return fast; }
        return pregMatch(pat, subj, matchesRef, flags, offset);
    }, 4);

    reg("preg_match_all", function (pat, subj, matchesRef, flags, offset) {
        const c = compile(pat);
        if (c === null) return false;
        const s = rt.toStr(subj), text = subjectText(c, s), uni = text !== s;
        const f = flags === undefined || rt.deref(flags) === null ? 0 : Number(rt.toInt(flags));
        if ((f & 3) === 3) rt.throwError("ValueError", "preg_match_all(): Argument #4 ($flags) must be a PREG_* constant");
        const wantRef = matchesRef !== undefined && rt.isRef(matchesRef);
        const pos = text === null ? -1 : startAt(s, text, offset);
        if (pos < 0) { if (wantRef) matchesRef.v = rt.makeArr(); return false; }
        const capOff = (f & 256) !== 0, unmNull = (f & 512) !== 0, setOrder = (f & 2) !== 0;
        const offs = byteOffsets(text, uni);
        const out = rt.makeArr(), cols = [];
        if (wantRef && !setOrder) for (let g = 0; g <= c.count; g++) cols.push(rt.makeArr());
        let total = 0;
        each(c, text, uni, pos, wantRef && capOff, function (m) {
            total++;
            if (!wantRef) return;
            if (setOrder) { rt.arrPushInPlace(out, matchArray(c, m, uni, f, offs)); return; }
            for (let g = 0; g <= c.count; g++) {
                let v = value(m[g], uni, unmNull);
                if (capOff) {
                    const pair = rt.makeArr();
                    rt.arrPushInPlace(pair, v);
                    rt.arrPushInPlace(pair, BigInt(m[g] === undefined ? -1 : offs(m.at[g])));
                    v = pair;
                }
                rt.arrPushInPlace(cols[g], v);
            }
        });
        if (wantRef) {
            for (let g = 0; g < cols.length; g++) {
                for (let k = 0; k < c.names.length; k++) if (c.names[k][1] === g) rt.arrSetInPlace(out, c.names[k][0], rt.share(cols[g]));
                rt.arrSetInPlace(out, BigInt(g), cols[g]);
            }
            matchesRef.v = out;
        }
        return BigInt(total);
    }, 4);

    // Splits a replacement into literal text and group numbers, as PHP reads `\1`, `$1` and `${1}`.
    function parseReplacement(r) {
        if (r.indexOf("$") < 0 && r.indexOf("\\") < 0) return r;
        const parts = [];
        let lit = "", last = "";
        for (let k = 0; k < r.length;) {
            const ch = r[k];
            if (ch === "\\" || ch === "$") {
                if (last === "\\") { lit = lit.slice(0, -1) + ch; k++; last = ""; continue; }
                const m = /^(?:[\\$](\d\d?)|\$\{(\d\d?)\})/.exec(r.slice(k, k + 5));
                if (m) {
                    if (lit !== "") parts.push(lit);
                    lit = "";
                    parts.push(Number(m[1] === undefined ? m[2] : m[1]));
                    k += m[0].length;
                    continue;
                }
            }
            lit += ch;
            last = ch;
            k++;
        }
        if (parts.length === 0) return lit;
        if (lit !== "") parts.push(lit);
        return parts;
    }
    // Replaces up to `limit` matches in one subject. `make` gives the replacement text in bytes.
    // Returns null after an error.
    function replaceOne(c, s, limit, count, make) {
        const text = subjectText(c, s);
        if (text === null) return null;
        const uni = text !== s;
        if (typeof make === "string" && limit < 0 && count === null && !uni) {
            const v = variant(c, text, false, 0);
            if (!v.retry && v.k === 0 && v.skip === null && make.indexOf("$") < 0) return text.replace(v.re, make);
        }
        let out = "", last = 0, done = 0;
        if (limit !== 0) {
            const flags = typeof make === "function" ? make.flags : 0;
            const offs = (flags & 256) !== 0 ? byteOffsets(text, uni) : null;
            each(c, text, uni, 0, offs !== null, function (m) {
                const between = text.slice(last, m.index);
                out += uni ? rt.utf8ToBytes(between) : between;
                if (typeof make === "string") out += make;
                else if (typeof make === "function") out += make(m, uni, offs);
                else {
                    for (let k = 0; k < make.length; k++) {
                        const p = make[k];
                        if (typeof p === "string") out += p;
                        else if (p <= c.count && m[p] !== undefined) out += uni ? rt.utf8ToBytes(m[p]) : m[p];
                    }
                }
                last = m.end;
                return ++done !== limit;
            });
        }
        if (count !== null) count.n += done;
        if (done === 0) return s;
        const rest = text.slice(last);
        return out + (uni ? rt.utf8ToBytes(rest) : rest);
    }
    function isArr(v) { return v !== null && typeof v === "object" && v.__php === 1; }
    // Applies fn to the subject or to each element of an array of subjects. Elements with an
    // error are left out.
    function overSubjects(subj, countRef, count, fn, keepOnlyChanged) {
        subj = rt.deref(subj);
        let res;
        if (isArr(subj)) {
            res = rt.makeArr();
            for (const [k, v] of subj.m) {
                const before = count.n, r = fn(rt.toStr(v));
                if (r !== null && !(keepOnlyChanged && count.n === before)) rt.arrSetInPlace(res, k, r);
            }
        } else {
            res = fn(rt.toStr(subj));
            if (keepOnlyChanged && count.n === 0) res = null;
        }
        if (countRef !== undefined && rt.isRef(countRef)) countRef.v = BigInt(count.n);
        return res;
    }
    function limitArg(limit) { return limit === undefined || rt.deref(limit) === null ? -1 : Number(rt.toInt(limit)); }

    function pregReplace(name, pat, rep, subj, limit, countRef, onlyChanged) {
        pat = rt.deref(pat); rep = rt.deref(rep);
        if (isArr(rep) && !isArr(pat)) rt.throwError("TypeError", name + "(): Argument #1 ($pattern) must be of type array when argument #2 ($replacement) is an array, string given");
        const pats = isArr(pat) ? Array.from(pat.m.values()) : [pat];
        const reps = isArr(rep) ? Array.from(rep.m.values()) : null;
        const one = reps === null ? parseReplacement(rt.toStr(rep)) : null;
        const lim = limitArg(limit);
        const count = { n: 0 };
        const counted = onlyChanged || (countRef !== undefined && rt.isRef(countRef));
        lastErr = 0;
        return overSubjects(subj, countRef, count, function (s) {
            for (let k = 0; k < pats.length; k++) {
                const c = compile(rt.deref(pats[k]));
                if (c === null) return null;
                const make = one !== null ? one : k < reps.length ? parseReplacement(rt.toStr(reps[k])) : "";
                s = replaceOne(c, s, lim, counted ? count : null, make);
                if (s === null) return null;
            }
            return s;
        }, onlyChanged);
    }
    reg("preg_replace", function (pat, rep, subj, limit, countRef) {
        return pregReplace("preg_replace", pat, rep, subj, limit, countRef, false);
    }, 16);
    reg("preg_filter", function (pat, rep, subj, limit, countRef) {
        return pregReplace("preg_filter", pat, rep, subj, limit, countRef, true);
    }, 16);

    // `pairs` is a list of [pattern, callback].
    function replaceCallbacks(pairs, subj, limit, countRef, flags) {
        const f = flags === undefined ? 0 : Number(rt.toInt(flags));
        const lim = limitArg(limit), count = { n: 0 };
        lastErr = 0;
        return overSubjects(subj, countRef, count, function (s) {
            for (let k = 0; k < pairs.length; k++) {
                const c = compile(pairs[k][0]);
                if (c === null) return null;
                const cb = pairs[k][1];
                const make = function (m, uni, offs) {
                    return rt.toStr(rt.call(cb, [matchArray(c, m, uni, f, offs)], null, null, false));
                };
                make.flags = f;
                s = replaceOne(c, s, lim, count, make);
                if (s === null) return null;
            }
            return s;
        }, false);
    }
    reg("preg_replace_callback", function (pat, cb, subj, limit, countRef, flags) {
        rt.needCallable(cb, "preg_replace_callback", 2);
        pat = rt.deref(pat);
        const pats = isArr(pat) ? Array.from(pat.m.values()) : [pat];
        return replaceCallbacks(pats.map(function (p) { return [rt.deref(p), cb]; }), subj, limit, countRef, flags);
    }, 16);
    reg("preg_replace_callback_array", function (map, subj, limit, countRef, flags) {
        map = rt.deref(map);
        if (!isArr(map)) rt.throwError("TypeError", "preg_replace_callback_array(): Argument #1 ($pattern) must be of type array, " + rt.valueName(map) + " given");
        return replaceCallbacks(Array.from(map.m.entries()).map(function (e) { return [String(e[0]), rt.deref(e[1])]; }), subj, limit, countRef, flags);
    }, 8);

    reg("preg_split", function (pat, subj, limit, flags) {
        const c = compile(pat);
        if (c === null) return false;
        const s = rt.toStr(subj), text = subjectText(c, s), uni = text !== s;
        if (text === null) return false;
        let lim = limitArg(limit);
        if (lim === 0) lim = -1;
        const f = flags === undefined ? 0 : Number(rt.toInt(flags));
        const noEmpty = (f & 1) !== 0, delim = (f & 2) !== 0, capOff = (f & 4) !== 0;
        const offs = capOff ? byteOffsets(text, uni) : null;
        const out = rt.makeArr();
        const add = function (seg, at) {
            const v = uni ? rt.utf8ToBytes(seg) : seg;
            if (!capOff) { rt.arrPushInPlace(out, v); return; }
            const pair = rt.makeArr();
            rt.arrPushInPlace(pair, v);
            rt.arrPushInPlace(pair, BigInt(offs(at)));
            rt.arrPushInPlace(out, pair);
        };
        let last = 0;
        if (lim !== 1) {
            each(c, text, uni, 0, capOff && delim, function (m) {
                if (!noEmpty || m.index !== last) {
                    add(text.slice(last, m.index), last);
                    if (lim > 0) lim--;
                }
                if (delim) {
                    let count = c.count;
                    while (count > 0 && m[count] === undefined) count--;
                    for (let g = 1; g <= count; g++) {
                        if (!noEmpty || (m[g] !== undefined && m[g] !== "")) add(m[g] === undefined ? "" : m[g], capOff && m.at[g] >= 0 ? m.at[g] : 0);
                    }
                }
                last = m.end;
                return lim < 0 || lim > 1;
            });
        }
        if (!noEmpty || last < text.length) add(text.slice(last), last);
        return out;
    });

    reg("preg_grep", function (pat, arr, flags) {
        const c = compile(pat);
        if (c === null) return false;
        const a = rt.deref(arr);
        if (!isArr(a)) rt.throwError("TypeError", "preg_grep(): Argument #2 ($array) must be of type array, " + rt.valueName(a) + " given");
        const inv = flags !== undefined && (Number(rt.toInt(flags)) & 1) !== 0;
        const out = rt.makeArr();
        for (const [k, v] of a.m) {
            const s = rt.toStr(v), text = subjectText(c, s);
            if (text === null) break;
            if ((next(variant(c, text, text !== s, 0), text, 0, false) !== null) !== inv) rt.arrSetInPlace(out, k, v);
        }
        return out;
    });
    reg("preg_quote", function (s, delim) {
        s = rt.toStr(s).replace(/[.\\+*?\[\^\]$(){}=!<>|:\-#]/g, "\\$&").replace(/\0/g, "\\000");
        if (delim !== undefined && rt.deref(delim) !== null) {
            const d = rt.toStr(delim)[0];
            if (d && !/[.\\+*?\[\^\]$(){}=!<>|:\-#\0]/.test(d)) s = s.split(d).join("\\" + d);
        }
        return s;
    });
    reg("preg_last_error", function () { return BigInt(lastErr); });
    reg("preg_last_error_msg", function () { return ERR_MSG[lastErr]; });
})(__zipp_php);
