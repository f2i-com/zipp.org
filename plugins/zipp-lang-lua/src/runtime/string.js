// The string library: patterns, format, pack (§6.4).

const $argstr = (v, i, name) => {
  if (typeof v === "string") return v;
  if ($isnum(v)) return $nstr(v);
  $expected(i, name, "string", v);
};
// An integer argument. Those beyond 2^53 are only counts and positions here,
// where a rounded one does as well.
const $argint = (v, i, name) => {
  if (typeof v === "number" && v === Math.floor(v) && v <= $MAX && v >= -$MAX) return v;
  return Number($argbig(v, i, name));
};
const $argbig = (v, i, name) => {
  const n = $asnum(v);
  if (n === undefined) $expected(i, name, "number", v);
  return $toint(n) ?? $badarg(i, name, "number has no integer representation");
};
const $optint = (v, i, or, name) => v === undefined ? or : $argint(v, i, name);
const $argnum = (v, i, name) => $asnum(v) ?? $expected(i, name, "number", v);
const $argtab = (v, i, name) => typeof v === "object" && v.ᴀ !== undefined ? v : $expected(i, name, "table", v);
const $argfun = (v, i, name) => typeof v === "function" ? v : $expected(i, name, "function", v);

function $string_len(s) { return $argstr(s, 1, "len").length; }
function $string_sub(s, i, j) {
  if (typeof s !== "string") s = $argstr(s, 1, "sub");
  if (typeof i !== "number" || !$whole(i)) i = $argint(i, 2, "sub");
  if (j === undefined) j = -1;
  else if (typeof j !== "number" || !$whole(j)) j = $argint(j, 3, "sub");
  const n = s.length;
  if (i < 0) i = i < -n ? 1 : n + i + 1;
  else if (i === 0) i = 1;
  if (j < 0) j = n + j + 1;
  return i > j ? "" : s.substring(i - 1, j);
}
function $string_byte(s, i, j) {
  if (typeof s !== "string") s = $argstr(s, 1, "byte");
  i = $optint(i, 2, 1, "byte");
  const n = s.length;
  if (j === undefined) {
    // One byte, or no value.
    if (i < 0) i += n + 1;
    return i >= 1 && i <= n ? s.charCodeAt(i - 1) : $0;
  }
  j = $argint(j, 3, "byte");
  if (i < 0) i = Math.max(n + i + 1, 1);
  else if (i === 0) i = 1;
  j = j < 0 ? n + j + 1 : Math.min(j, n);
  const r = [];
  for (; i <= j; i++) r.push(s.charCodeAt(i - 1));
  return r;
}
function $string_char(...codes) {
  let s = "";
  for (let i = 0; i < codes.length; i++) {
    const c = $argint(codes[i], i + 1, "char");
    if (c < 0 || c > 255) $badarg(i + 1, "char", "value out of range");
    s += String.fromCharCode(c);
  }
  return s;
}
function $string_rep(s, n, sep) {
  s = $argstr(s, 1, "rep");
  n = $argint(n, 2, "rep");
  sep = sep === undefined ? "" : $argstr(sep, 3, "rep");
  if (n <= 0) return "";
  if ((s.length + sep.length) * n > 536870000) $err("resulting string too large");
  return sep === "" ? s.repeat(n) : (s + sep).repeat(n - 1) + s;
}
function $string_reverse(s) {
  s = $argstr(s, 1, "reverse");
  let r = "";
  for (let i = s.length - 1; i >= 0; i--) r += s[i];
  return r;
}
// Only ASCII letters have a case, as in the C locale.
const $nonascii = /[\x80-\xff]/;
const $string_lower = s => (s = $argstr(s, 1, "lower"), $nonascii.test(s) ? s.replace(/[A-Z]+/g, x => x.toLowerCase()) : s.toLowerCase());
const $string_upper = s => (s = $argstr(s, 1, "upper"), $nonascii.test(s) ? s.replace(/[a-z]+/g, x => x.toUpperCase()) : s.toUpperCase());

// ---- patterns ----

// Each class as the inside of a JavaScript one.
const $CLASS = {
  a: "A-Za-z", c: "\\x00-\\x1f\\x7f", d: "0-9", g: "!-~", l: "a-z",
  p: "!-\\/:-@\\[-`{-~", s: "\\t-\\r ", u: "A-Z", w: "0-9A-Za-z", x: "0-9A-Fa-f",
  z: "\\x00",
};
// The complement of each, within 0-255.
const $OTHER = {
  a: "\\x00-@\\[-`{-\\xff", c: " -~\\x80-\\xff", d: "\\x00-\\/:-\\xff", g: "\\x00- \\x7f-\\xff",
  l: "\\x00-`{-\\xff", p: "\\x00- 0-9A-Za-z\\x7f-\\xff", s: "\\x00-\\x08\\x0e-\\x1f!-\\xff",
  u: "\\x00-@\\[-\\xff", w: "\\x00-\\/:-@\\[-`{-\\xff", x: "\\x00-\\/:-@G-`g-\\xff",
  z: "\\x01-\\xff",
};
const $quote = c => {
  const n = c.charCodeAt(0);
  return n >= 48 && n <= 57 || n >= 65 && n <= 90 || n >= 97 && n <= 122 ? c : "\\x" + n.toString(16).padStart(2, "0");
};
// What `%c` stands for inside a class.
function $escape(c) {
  const l = c.toLowerCase();
  return $CLASS[l] === undefined ? $quote(c) : c === l ? $CLASS[l] : $OTHER[l];
}

// A pattern, ready to run. `re` is null for one with `%b`, which is matched
// step by step. `at` tells which captures are positions.
class $Pattern {
  constructor(p, re, anchored, at) {
    this.p = p; this.re = re; this.anchored = anchored; this.at = at;
    this.groups = at.length;
    this.positions = at.includes(true);
  }
}

const $patterns = new Map();
function $pattern(p) {
  let c = $patterns.get(p);
  if (c === undefined) {
    if ($patterns.size > 500) $patterns.clear();
    $patterns.set(p, c = $translate(p));
  }
  return c;
}

function $setend(p, i) {
  // `i` is after the "[".
  if (p[i] === "^") i++;
  do {
    if (i >= p.length) $err("malformed pattern (missing ']')");
    if (p[i++] === "%") {
      if (i >= p.length) $err("malformed pattern (missing ']')");
      i++;
    }
  } while (p[i] !== "]" || i >= p.length);
  return i;
}
// The set p[i..end), between the brackets, for a JavaScript class.
function $setbody(p, i, end) {
  let s = "";
  const not = p[i] === "^";
  if (not) i++;
  while (i < end) {
    if (p[i] === "%") {
      s += $escape(p[i + 1]);
      i += 2;
    } else if (p[i + 1] === "-" && i + 2 < end) {
      if (p[i] <= p[i + 2]) s += $quote(p[i]) + "-" + $quote(p[i + 2]);
      i += 3;
    } else s += $quote(p[i++]);
  }
  return (not ? "^" : "") + s;
}

function $translate(p) {
  const anchored = p[0] === "^";
  const n = p.length, at = [], open = [];
  let re = "", balanced = false, i = anchored ? 1 : 0;
  while (i < n) {
    const c = p[i];
    let one;
    if (c === "(") {
      if (at.length >= 32) $err("too many captures");
      if (p[i + 1] === ")") {
        at.push(true);
        re += "()";
        i += 2;
      } else {
        open.push(at.length);
        at.push(false);
        re += "(";
        i++;
      }
      continue;
    }
    if (c === ")") {
      if (open.length === 0) $err("invalid pattern capture");
      open.pop();
      re += ")";
      i++;
      continue;
    }
    if (c === "$" && i + 1 === n) {
      re += "$";
      break;
    }
    if (c === "%") {
      if (i + 1 >= n) $err("malformed pattern (ends with '%')");
      const e = p[i + 1];
      if (e === "b") {
        if (i + 3 >= n) $err("malformed pattern (missing arguments to '%b')");
        balanced = true;
        i += 4;
        continue;
      }
      if (e === "f") {
        if (p[i + 2] !== "[") $err("missing '[' after '%f' in pattern");
        const end = $setend(p, i + 3), set = "[" + $setbody(p, i + 3, end) + "]";
        // Both ends of the subject count as "\0".
        const nul = new RegExp(set).test("\0");
        re += nul ? "(?<!^|" + set + ")(?=" + set + "|$)" : "(?<!" + set + ")(?=" + set + ")";
        i = end + 1;
        continue;
      }
      if (e >= "0" && e <= "9") {
        const k = e.charCodeAt(0) - 49;
        if (k < 0 || k >= at.length || open.includes(k)) $err("invalid capture index %" + (k + 1));
        // A repetition mark after it is a character of its own.
        re += at[k] ? "(?!)" : "(?:\\" + (k + 1) + ")";
        i += 2;
        continue;
      }
      one = "[" + $escape(e) + "]";
      i += 2;
    } else if (c === "[") {
      const end = $setend(p, i + 1), body = $setbody(p, i + 1, end);
      one = body === "" ? "(?!)" : body === "^" ? "[^]" : "[" + body + "]";
      i = end + 1;
    } else {
      one = c === "." ? "[^]" : $quote(c);
      i++;
    }
    const r = p[i];
    if (r === "*" || r === "+" || r === "?") {
      re += one + r;
      i++;
    } else if (r === "-") {
      re += one + "*?";
      i++;
    } else re += one;
  }
  if (open.length > 0) $err("unfinished capture");
  if (balanced) return new $Pattern(p, null, anchored, at);
  return new $Pattern(p, new RegExp(re, (anchored ? "y" : "g") + (at.includes(true) ? "d" : "")), anchored, at);
}

// The matcher of the reference implementation, for patterns with `%b`. Gives
// the end of a match at `s`, or -1; `caps` gets [start, length] of each
// capture, with length -1 for an open one and -2 for a position.
function $matcher(src, p, caps) {
  const single = (s, i, ep) => {
    if (s >= src.length) return false;
    const c = src[s];
    switch (p[i]) {
      case ".": return true;
      case "%": return new RegExp("[" + $escape(p[i + 1]) + "]").test(c);
      case "[": {
        const body = $setbody(p, i + 1, ep - 1);
        return body === "^" || (body !== "" && new RegExp("[" + body + "]").test(c));
      }
      default: return p[i] === c;
    }
  };
  const match = (s, i) => {
    for (;;) {
      if (i >= p.length) return s;
      const c = p[i];
      if (c === "(") {
        const at = p[i + 1] === ")";
        caps.push([s, at ? -2 : -1]);
        const r = match(s, i + (at ? 2 : 1));
        if (r === -1) caps.pop();
        return r;
      }
      if (c === ")") {
        let l = caps.length - 1;
        while (caps[l][1] !== -1) l--;
        caps[l][1] = s - caps[l][0];
        const r = match(s, i + 1);
        if (r === -1) caps[l][1] = -1;
        return r;
      }
      if (c === "$" && i + 1 === p.length) return s === src.length ? s : -1;
      if (c === "%") {
        const e = p[i + 1];
        if (e === "b") {
          if (src[s] !== p[i + 2]) return -1;
          const open = p[i + 2], close = p[i + 3];
          let depth = 1, k = s + 1;
          for (; k < src.length; k++) {
            if (src[k] === close) {
              if (--depth === 0) break;
            } else if (src[k] === open) depth++;
          }
          if (k >= src.length) return -1;
          s = k + 1;
          i += 4;
          continue;
        }
        if (e === "f") {
          const end = $setend(p, i + 3), body = $setbody(p, i + 3, end);
          const inside = ch => body === "^" || (body !== "" && new RegExp("[" + body + "]").test(ch));
          if (inside(s === 0 ? "\0" : src[s - 1]) || !inside(s < src.length ? src[s] : "\0")) return -1;
          i = end + 1;
          continue;
        }
        if (e >= "0" && e <= "9") {
          const [from, len] = caps[e.charCodeAt(0) - 49];
          if (len < 0 || src.substr(s, len) !== src.substr(from, len)) return -1;
          s += len;
          i += 2;
          continue;
        }
      }
      const ep = c === "%" ? i + 2 : c === "[" ? $setend(p, i + 1) + 1 : i + 1;
      const r = p[ep];
      if (r === "?") {
        if (single(s, i, ep)) {
          const e = match(s + 1, ep + 1);
          if (e !== -1) return e;
        }
        i = ep + 1;
      } else if (r === "*" || r === "+") {
        let k = 0;
        while (single(s + k, i, ep)) k++;
        for (; k >= (r === "+" ? 1 : 0); k--) {
          const e = match(s + k, ep + 1);
          if (e !== -1) return e;
        }
        return -1;
      } else if (r === "-") {
        for (;;) {
          const e = match(s, ep + 1);
          if (e !== -1) return e;
          if (!single(s, i, ep)) return -1;
          s++;
        }
      } else {
        if (!single(s, i, ep)) return -1;
        s++;
        i = ep;
      }
    }
  };
  return match;
}

// The first match of `c` in `s` from `from`: as `exec` gives it, but the
// captures are final (positions are numbers) and `end` is where it ends.
function $exec(c, s, from) {
  const re = c.re;
  if (re !== null) {
    re.lastIndex = from;
    const m = re.exec(s);
    if (m === null) return null;
    m.end = m.index + m[0].length;
    if (c.positions) {
      for (let i = 0; i < c.groups; i++) if (c.at[i]) m[i + 1] = m.indices[i + 1][0] + 1;
    }
    return m;
  }
  const p = c.anchored ? c.p.slice(1) : c.p;
  for (; from <= s.length; from++) {
    const caps = [], end = $matcher(s, p, caps)(from, 0);
    if (end !== -1) {
      const m = [s.slice(from, end), ...caps.map(([i, n]) => n === -2 ? i + 1 : s.substr(i, n))];
      m.index = from;
      m.end = end;
      return m;
    }
    if (c.anchored) break;
  }
  return null;
}

// The captures, or the whole match when there are none.
function $captures(c, m) {
  if (c.groups === 0) return m[0];
  if (c.groups === 1) return m[1];
  const r = [];
  for (let i = 1; i <= c.groups; i++) r.push(m[i]);
  return r;
}

const $SPECIALS = /[\^$*+?.()[\]%-]/;
function $start(init, n, name) {
  const i = $optint(init, 3, 1, name);
  return i > 0 ? i - 1 : i === 0 ? 0 : i < -n ? 0 : n + i;
}
function $string_find(s, p, init, plain) {
  s = $argstr(s, 1, "find");
  p = $argstr(p, 2, "find");
  const from = init === undefined ? 0 : $start(init, s.length, "find");
  if (from > s.length) return undefined;
  if ((plain !== undefined && plain !== false) || !$SPECIALS.test(p)) {
    const i = s.indexOf(p, from);
    return i < 0 ? undefined : [i + 1, i + p.length];
  }
  const c = $pattern(p), m = $exec(c, s, from);
  if (m === null) return undefined;
  const r = [m.index + 1, m.end];
  for (let i = 1; i <= c.groups; i++) r.push(m[i]);
  return r;
}
function $string_match(s, p, init) {
  s = $argstr(s, 1, "match");
  p = $argstr(p, 2, "match");
  const from = init === undefined ? 0 : $start(init, s.length, "match");
  if (from > s.length) return undefined;
  const c = $pattern(p), m = $exec(c, s, from);
  return m === null ? undefined : $captures(c, m);
}
function $string_gmatch(s, p, init) {
  s = $argstr(s, 1, "gmatch");
  p = $argstr(p, 2, "gmatch");
  // Here "^" is not special.
  const c = $pattern(p[0] === "^" ? "%" + p : p);
  let from = init === undefined ? 0 : $start(init, s.length, "gmatch"), last = -1;
  return () => {
    while (from <= s.length) {
      const m = $exec(c, s, from);
      if (m === null) break;
      if (m.end === last) {
        from++;
        continue;
      }
      from = last = m.end;
      return $captures(c, m);
    }
    from = s.length + 1;
    return undefined;
  };
}
// What replaces the match `m`: `parts` is the text around the numbers of
// captures in a replacement string.
function $template(r, c) {
  const parts = [];
  let text = "";
  for (let i = 0; i < r.length; i++) {
    if (r[i] !== "%") {
      text += r[i];
      continue;
    }
    const e = r[++i];
    if (e === "%") text += "%";
    else if (e >= "0" && e <= "9") {
      const k = Number(e);
      if (k > Math.max(c.groups, 1)) $err("invalid capture index %" + k + " in replacement string");
      parts.push(text, c.groups === 0 ? 0 : k);
      text = "";
    } else $err("invalid use of '%' in replacement string");
  }
  parts.push(text);
  return parts;
}
function $string_gsub(s, p, r, max) {
  s = $argstr(s, 1, "gsub");
  p = $argstr(p, 2, "gsub");
  const c = $pattern(p);
  const limit = max === undefined ? Infinity : $argint(max, 4, "gsub");
  let kind = typeof r, parts = null;
  if (kind !== "function") {
    if (kind === "string" || $isnum(r)) {
      kind = "string";
      r = $argstr(r, 3, "gsub");
      if (r.includes("%")) parts = $template(r, c);
    } else if (kind !== "object" || r.ᴀ === undefined) $expected(3, "gsub", "string/function/table", r);
  }
  let out = "", copied = 0, from = 0, last = -1, count = 0;
  while (count < limit && from <= s.length) {
    const m = $exec(c, s, from);
    if (m === null) break;
    if (m.end === last) {
      // An empty match right after the last one does not count.
      if (c.anchored) break;
      from++;
      continue;
    }
    count++;
    let v;
    if (parts !== null) {
      v = parts[0];
      for (let i = 1; i < parts.length; i += 2) v += m[parts[i]] + parts[i + 1];
    } else if (kind === "string") v = r;
    else {
      const first = c.groups === 0 ? m[0] : m[1];
      if (kind === "function") v = $1(c.groups < 2 ? r(first) : r(...$captures(c, m)));
      else v = $index(r, first, $L);
      if (v === undefined || v === false) v = m[0];
      else if (typeof v !== "string") {
        if (!$isnum(v)) $err("invalid replacement value (a " + $type(v) + ")");
        v = $nstr(v);
      }
    }
    out += s.substring(copied, m.index) + v;
    copied = from = last = m.end;
    if (c.anchored) break;
  }
  return [copied === 0 && out === "" ? s : out + s.substring(copied), count];
}

// ---- format ----

const $formats = new Map();
// "text", then a [flags, width, precision, letter] and "text" for each item.
function $parseformat(f) {
  const out = [];
  let text = "", i = 0;
  while (i < f.length) {
    const c = f[i++];
    if (c !== "%") {
      text += c;
      continue;
    }
    if (f[i] === "%") {
      text += "%";
      i++;
      continue;
    }
    const m = /^([-+ #0]*)(\d*)(?:\.(\d*))?([^]?)/.exec(f.slice(i, i + 40));
    if (m[0].length > 21) $err("invalid format (too long)");
    const spec = "%" + m[0], letter = m[4];
    const allowed = { d: "-+0 ", i: "-+0 ", u: "-0", x: "-#0", X: "-#0", o: "-#0", c: "-", s: "-", p: "-", q: "",
      a: "-+#0 ", A: "-+#0 ", e: "-+#0 ", E: "-+#0 ", f: "-+#0 ", g: "-+#0 ", G: "-+#0 " }[letter];
    if (letter === "q" && spec !== "%q") $err("specifier '%q' cannot have modifiers");
    if (letter === "" || allowed === undefined || m[2].length > 2 || (m[3] ?? "").length > 2 || m[1].length > 5
      || [...m[1]].some(x => !allowed.includes(x)) || (m[3] !== undefined && (letter === "c" || letter === "p"))) {
      $err("invalid conversion '" + spec + "' to 'format'");
    }
    out.push(text, [m[1], Number(m[2]), m[3] === undefined ? -1 : Number(m[3]), letter]);
    text = "";
    i += m[0].length;
  }
  out.push(text);
  return out;
}

// `digits` of a number whose sign is `sign`, in a field.
function $field(sign, digits, flags, width, zero) {
  const n = width - sign.length - digits.length;
  if (n <= 0) return sign + digits;
  if (flags.includes("-")) return sign + digits + " ".repeat(n);
  return zero && flags.includes("0") ? sign + "0".repeat(n) + digits : " ".repeat(n) + sign + digits;
}
const $plus = (negative, flags) => negative ? "-" : flags.includes("+") ? "+" : flags.includes(" ") ? " " : "";

// The digits of |x|, as C gives them. JavaScript rounds a tie away from zero
// and C to even; a tie has few digits, so all of them can be looked at.
function $fixed(x, p) {
  if (x >= 1e21) {
    const s = BigInt(x).toString();
    return p > 0 ? s + "." + "0".repeat(p) : s;
  }
  let s = x.toFixed(Math.min(p, 100));
  // Twice a tie is odd as a number of the last digit.
  const twice = p < 23 ? x * 10 ** p * 2 : 1;
  if (p < 60 && twice % 2 === 1) {
    const full = x.toFixed(Math.min(p + 52, 100)), k = full.length - (Math.min(p + 52, 100) - p);
    if (full[k] === "5" && /^50*$/.test(full.slice(k)) && Number(full) === x) {
      // The digit before a tie must be even.
      const cut = p === 0 ? full.slice(0, k - 1) : full.slice(0, k);
      if ("02468".includes(cut[cut.length - 1])) s = cut;
    }
  }
  return s;
}
function $scientific(x, p) {
  let s = x.toExponential(Math.min(p, 100));
  if (p < 40 && x !== 0 && (p > 13 || /5(?:e|$)/.test("" + x))) {
    const full = x.toExponential(Math.min(p + 40, 100));
    const [d, e] = full.split("e"), k = p + 2;
    if (d[k] === "5" && /^50*$/.test(d.slice(k)) && Number(full) === x) {
      const cut = p === 0 ? d[0] : d.slice(0, k);
      if ("02468".includes(cut[cut.length - 1])) s = cut + "e" + e;
    }
  }
  return s.replace(/e([-+])(\d)$/, "e$10$2");
}
// %g of x with p digits; `keep` keeps the zeros at the end.
function $fmtg(x, p, keep) {
  const sign = x < 0 || Object.is(x, -0) ? "-" : "";
  x = Math.abs(x);
  if (p === 0) p = 1;
  if (x === 0) return sign + (keep && p > 1 ? "0." + "0".repeat(p - 1) : "0");
  let s = $scientific(x, p - 1);
  const e = Number(s.slice(s.indexOf("e") + 1));
  if (e >= -4 && e < p) s = $fixed(x, p - 1 - e);
  if (!keep && s.includes(".")) s = s.replace(/\.?0+(e|$)/, "$1");
  return sign + s;
}
function $fmta(x, p) {
  if (x === 0) return "0x0" + (p > 0 ? "." + "0".repeat(p) : "") + "p+0";
  let e = Math.floor(Math.log2(x));
  if (e < -1022) e = -1022;
  let m = e < -1000 ? x * 2 ** 1000 / 2 ** (e + 1000) : x / 2 ** e;
  if (m >= 2) { m /= 2; e++; }
  if (m < 1 && e > -1022) { m *= 2; e--; }
  let d = BigInt(m * 4503599627370496); // 1 + 52 bits
  let n = 13;
  if (p >= 0 && p < 13) {
    const drop = BigInt(4 * (13 - p)), half = 1n << (drop - 1n), low = d & ((1n << drop) - 1n);
    d >>= drop;
    if (low > half || (low === half && (d & 1n) === 1n)) d++;
    n = p;
  }
  let s = d.toString(16).padStart(n + 1, "0");
  let frac = s.slice(s.length - n);
  s = s.slice(0, s.length - n);
  if (n === 0) frac = "";
  if (p < 0) frac = frac.replace(/0+$/, "");
  else frac = frac.padEnd(p, "0");
  return "0x" + s + (frac === "" ? "" : "." + frac) + "p" + (e < 0 ? "-" : "+") + Math.abs(e);
}

function $quoted(v) {
  switch (typeof v) {
    case "string": {
      let s = '"';
      for (let i = 0; i < v.length; i++) {
        const c = v[i], n = v.charCodeAt(i);
        if (c === '"' || c === "\\") s += "\\" + c;
        else if (c === "\n") s += "\\\n";
        else if (n < 32 || n === 127) {
          const d = v.charCodeAt(i + 1);
          s += "\\" + (d >= 48 && d <= 57 ? String(n).padStart(3, "0") : n);
        } else s += c;
      }
      return s + '"';
    }
    case "undefined": return "nil";
    case "boolean": return v ? "true" : "false";
    case "bigint": return v === -9223372036854775808n ? "0x8000000000000000" : "" + v;
  }
  if (!$isnum(v)) $err("bad argument #2 to 'format' (value has no literal form)");
  if (typeof v === "number" && $whole(v)) return "" + v;
  const n = $raw(v);
  if (n === Infinity) return "1e9999";
  if (n === -Infinity) return "-1e9999";
  if (n !== n) return "(0/0)";
  return n === Math.floor(n) ? (n < 0 || Object.is(n, -0) ? "-" : "") + $fmta(Math.abs(n), -1) : (n < 0 ? "-" : "") + $fmta(Math.abs(n), -1);
}

function $formatone(spec, v, i, given) {
  const flags = spec[0], width = spec[1], letter = spec[3];
  let p = spec[2];
  if (given < i) $badarg(i, "format", "no value");
  switch (letter) {
    case "s": {
      let s = typeof v === "string" ? v : $tostring(v);
      if (s.includes("\0")) $badarg(i, "format", "string contains zeros");
      if (p >= 0) s = s.slice(0, p);
      return $field("", s, flags, width, false);
    }
    case "d": case "i": {
      let n = $argbig(v, i, "format");
      const neg = n < 0;
      let s = "" + (neg ? -n : n);
      if (p >= 0) s = p === 0 && s === "0" ? "" : s.padStart(p, "0");
      return $field($plus(neg, flags), s, flags, width, p < 0);
    }
    case "u": case "x": case "X": case "o": {
      const n = $argbig(v, i, "format");
      let s = (n < 0 ? BigInt.asUintN(64, BigInt(n)) : n).toString(letter === "u" ? 10 : letter === "o" ? 8 : 16);
      if (p >= 0) s = p === 0 && s === "0" ? "" : s.padStart(p, "0");
      let pre = "";
      if (flags.includes("#")) {
        if (letter === "o") { if (s[0] !== "0") s = "0" + s; } else if (n != 0) pre = "0x";
      }
      s = $field(pre, s, flags, width, p < 0);
      return letter === "X" ? s.toUpperCase() : s;
    }
    case "c": return $field("", String.fromCharCode($argint(v, i, "format") & 255), flags, width, false);
    case "q": return $quoted(v);
    case "p": {
      const o = typeof v === "function" || (typeof v === "object" && !(v instanceof $F));
      return $field("", o ? $address(v) : "(null)", flags, width, false);
    }
  }
  const x = $raw($argnum(v, i, "format"));
  const neg = x < 0 || Object.is(x, -0), a = Math.abs(x), lower = letter.toLowerCase();
  let s;
  if (a !== a || a === Infinity) s = $field($plus(neg, flags), a !== a ? "nan" : "inf", flags, width, false);
  else {
    if (p < 0 && lower !== "a") p = 6;
    s = lower === "f" ? $fixed(a, p) : lower === "e" ? $scientific(a, p)
      : lower === "g" ? $fmtg(a, p, flags.includes("#")) : $fmta(a, p);
    if (flags.includes("#") && !s.includes(".")) s = s.includes("e") ? s.replace("e", ".e") : s + ".";
    if (lower === "a") s = $field($plus(neg, flags) + "0x", s.slice(2), flags, width, true);
    else s = $field($plus(neg, flags), s, flags, width, true);
  }
  return letter === lower ? s : s.toUpperCase();
}
function $string_format(f, ...args) {
  f = $argstr(f, 1, "format");
  let items = $formats.get(f);
  if (items === undefined) {
    if ($formats.size > 500) $formats.clear();
    $formats.set(f, items = $parseformat(f));
  }
  let s = items[0];
  for (let i = 1, k = 0; i < items.length; i += 2, k++) {
    const spec = items[i], v = args[k];
    if (spec[1] === 0 && spec[2] === -1 && spec[0] === "") {
      // The plain forms.
      if (spec[3] === "s" && typeof v === "string") { s += v + items[i + 1]; continue; }
      if (spec[3] === "d" && typeof v === "number" && $whole(v)) { s += v + items[i + 1]; continue; }
    }
    s += $formatone(spec, v, k + 2, args.length + 1) + items[i + 1];
  }
  return s;
}

// ---- pack ----

// Calls `item` with each option of a format: [letter, size, padding]. `at` is
// the place of the first, on which alignment depends.
function $layout(f, name, item, at = 0) {
  let little = true, max = 1, i = 0;
  const number = or => {
    const m = /^\d+/.exec(f.slice(i, i + 12));
    if (m === null) return or;
    i += m[0].length;
    return Number(m[0]);
  };
  const size = or => {
    const n = number(or);
    if (n < 1 || n > 16) $err("integral size (" + n + ") out of limits [1,16]");
    return n;
  };
  const option = () => {
    const c = f[i++];
    switch (c) {
      case "b": case "B": return [c, 1, 1];
      case "h": case "H": return [c, 2, 2];
      case "l": case "L": case "j": case "J": case "T": return [c, 8, 8];
      case "i": case "I": { const n = size(4); return [c, n, n]; }
      case "f": return [c, 4, 4];
      case "d": case "n": return ["d", 8, 8];
      case "s": { const n = size(8); return [c, n, n]; }
      case "c": {
        const n = number(-1);
        if (n < 0) $err("missing size for format option 'c'");
        return [c, n, 0];
      }
      case "z": case "x": return [c, c === "x" ? 1 : 0, 0];
      case " ": return [c, 0, 0];
      case "<": case "=": little = true; return [" ", 0, 0];
      case ">": little = false; return [" ", 0, 0];
      case "!": max = size(8); return [" ", 0, 0];
      default: $err("invalid format option '" + c + "'");
    }
  };
  while (i < f.length) {
    let [c, n, align] = [f[i], 0, 0];
    if (c === "X") {
      i++;
      if (i >= f.length || f[i] === "X") $badarg(1, name, "invalid next option for option 'X'");
      align = option()[2];
      if (align === 0) $badarg(1, name, "invalid next option for option 'X'");
    } else [c, n, align] = option();
    let pad = 0;
    align = Math.min(align, max);
    if (align > 1) {
      if ((align & (align - 1)) !== 0) $badarg(1, name, "format asks for alignment not power of 2");
      pad = (align - at % align) % align;
    }
    at += pad;
    at += item(c, n, pad, little, at);
  }
  return at;
}
const $bytes = (b, n, little) => {
  let s = "";
  for (let i = 0; i < n; i++, b >>= 8n) s = little ? s + String.fromCharCode(Number(b & 255n)) : String.fromCharCode(Number(b & 255n)) + s;
  return s;
};
const $number = (s, little) => {
  let b = 0n;
  for (let i = 0; i < s.length; i++) b = b << 8n | BigInt(s.charCodeAt(little ? s.length - 1 - i : i));
  return b;
};
const $dv = new DataView(new ArrayBuffer(8));
function $string_pack(f, ...args) {
  f = $argstr(f, 1, "pack");
  let out = "", k = 0;
  $layout(f, "pack", (c, n, pad, little) => {
    out += "\0".repeat(pad);
    const i = k + 2, v = args[k];
    if (!" xX".includes(c)) k++;
    let s = "";
    switch (c) {
      case "b": case "h": case "l": case "j": case "i": case "B": case "H": case "L": case "J": case "T": case "I": {
        const b = BigInt($argbig(v, i, "pack")), bits = BigInt(8 * n);
        if (n < 8) {
          if ("bhlji".includes(c) ? b < -(1n << bits - 1n) || b >= 1n << bits - 1n : BigInt.asUintN(64, b) >= 1n << bits) {
            $badarg(i, "pack", "bhlji".includes(c) ? "integer overflow" : "unsigned overflow");
          }
        }
        s = $bytes("bhlji".includes(c) ? b : BigInt.asUintN(64, b), n, little);
        break;
      }
      case "f": $dv.setFloat32(0, $raw($argnum(v, i, "pack"))); s = $bytes(BigInt($dv.getUint32(0)), 4, little); break;
      case "d": $dv.setFloat64(0, $raw($argnum(v, i, "pack"))); s = $bytes($dv.getBigUint64(0), 8, little); break;
      case "c": {
        s = $argstr(v, i, "pack");
        if (s.length > n) $badarg(i, "pack", "string longer than given size");
        s = s.padEnd(n, "\0");
        break;
      }
      case "s": {
        const x = $argstr(v, i, "pack");
        if (n < 8 && x.length >= 2 ** (8 * n)) $badarg(i, "pack", "string length does not fit in given size");
        s = $bytes(BigInt(x.length), n, little) + x;
        break;
      }
      case "z": {
        const x = $argstr(v, i, "pack");
        if (x.includes("\0")) $badarg(i, "pack", "string contains zeros");
        s = x + "\0";
        break;
      }
      case "x": s = "\0";
    }
    out += s;
    return s.length;
  });
  return out;
}
function $string_packsize(f) {
  return $layout($argstr(f, 1, "packsize"), "packsize", (c, n, pad, little, at) => {
    if (c === "s" || c === "z") $badarg(1, "packsize", "variable-length format");
    if (at + n > 0x7fffffff) $badarg(1, "packsize", "format result too large");
    return n;
  });
}
function $string_unpack(f, s, pos) {
  f = $argstr(f, 1, "unpack");
  s = $argstr(s, 2, "unpack");
  const start = $start(pos, s.length, "unpack");
  if (start > s.length) $badarg(3, "unpack", "initial position out of string");
  const out = [];
  let at = start;
  const take = n => {
    if (at + n > s.length) $badarg(2, "unpack", "data string too short");
    at += n;
    return s.slice(at - n, at);
  };
  let moved = 0;
  $layout(f, "unpack", (c, n, pad, little) => {
    moved = at;
    take(pad);
    switch (c) {
      case "b": case "h": case "l": case "j": case "i": case "B": case "H": case "L": case "J": case "T": case "I": {
        let b = $number(take(n), little);
        if ("bhlji".includes(c)) b = BigInt.asIntN(8 * n, b);
        if (n > 8 && b !== BigInt.asIntN(64, b) && b !== BigInt.asUintN(64, b)) $err(n + "-byte integer does not fit into Lua Integer");
        out.push($int64(b));
        break;
      }
      case "f": $dv.setUint32(0, Number($number(take(4), little))); out.push($bx($dv.getFloat32(0))); break;
      case "d": $dv.setBigUint64(0, $number(take(8), little)); out.push($bx($dv.getFloat64(0))); break;
      case "c": out.push(take(n)); break;
      case "s": out.push(take(Number($number(take(n), little)))); break;
      case "z": {
        const e = s.indexOf("\0", at);
        if (e < 0) $badarg(2, "unpack", "unfinished string for format 'z'");
        out.push(take(e - at));
        at++;
        break;
      }
      case "x": take(1);
    }
    return at - moved - pad;
  }, start);
  out.push(at + 1);
  return out;
}
const $string_dump = () => $err("unsupported: string.dump (functions have no portable binary form)");

// ---- utf8 ----

// The code point at s[i] and the position after it, or null (§6.5).
function $decode(s, i, lax) {
  const c = s.charCodeAt(i);
  if (c < 0x80) return [c, i + 1];
  if (!(c >= 0xc0) || c > 0xfd) return null;
  let n = 1, mask = 0x20;
  while (c & mask) { n++; mask >>= 1; }
  let v = c & (mask - 1);
  for (let k = 1; k <= n; k++) {
    const d = s.charCodeAt(i + k);
    if ((d & 0xc0) !== 0x80) return null;
    v = v * 64 + (d & 0x3f);
  }
  if (v < [0, 0x80, 0x800, 0x10000, 0x200000, 0x4000000][n]) return null;
  if (!lax && (v > 0x10ffff || (v >= 0xd800 && v <= 0xdfff))) return null;
  return [v, i + 1 + n];
}
function $utf8_char(...codes) {
  let s = "";
  codes.forEach((v, i) => {
    let c = $argint(v, i + 1, "char");
    if (c < 0 || c > 0x7fffffff) $badarg(i + 1, "char", "value out of range");
    if (c < 0x80) s += String.fromCharCode(c);
    else {
      let tail = "", first = 0x3f;
      do {
        tail = String.fromCharCode(0x80 | c % 64) + tail;
        c = Math.floor(c / 64);
        first >>= 1;
      } while (c > first);
      s += String.fromCharCode((~first << 1 & 0xff) | c) + tail;
    }
  });
  return s;
}
const $upos = (v, or, i, name, n) => {
  const p = $optint(v, i, or, name);
  return p >= 0 ? p : -p > n ? 0 : n + p + 1;
};
const $truthy = v => v !== undefined && v !== false;
function $utf8_len(s, i, j, lax) {
  s = $argstr(s, 1, "len");
  i = $upos(i, 1, 2, "len", s.length) - 1;
  j = $upos(j, -1, 3, "len", s.length) - 1;
  if (i < 0 || i > s.length) $badarg(2, "len", "initial position out of bounds");
  if (j >= s.length) $badarg(3, "len", "final position out of bounds");
  let n = 0;
  while (i <= j) {
    const d = $decode(s, i, $truthy(lax));
    if (d === null) return [undefined, i + 1];
    i = d[1];
    n++;
  }
  return n;
}
function $utf8_codepoint(s, i, j, lax) {
  s = $argstr(s, 1, "codepoint");
  i = $upos(i, 1, 2, "codepoint", s.length);
  j = $upos(j, i, 3, "codepoint", s.length);
  if (i < 1) $badarg(2, "codepoint", "out of bounds");
  if (j > s.length) $badarg(3, "codepoint", "out of bounds");
  const r = [];
  for (i--; i < j;) {
    const d = $decode(s, i, $truthy(lax));
    if (d === null) $err("invalid UTF-8 code");
    r.push(d[0]);
    i = d[1];
  }
  return r;
}
const $iscont = (s, i) => (s.charCodeAt(i) & 0xc0) === 0x80;
function $utf8_offset(s, n, i) {
  s = $argstr(s, 1, "offset");
  n = $argint(n, 2, "offset");
  i = $upos(i, n >= 0 ? 1 : s.length + 1, 3, "offset", s.length) - 1;
  if (i < 0 || i > s.length) $badarg(3, "offset", "position out of bounds");
  if (n === 0) {
    while (i > 0 && $iscont(s, i)) i--;
    return i + 1;
  }
  if ($iscont(s, i)) $err("initial position is a continuation byte");
  if (n < 0) {
    while (n < 0 && i > 0) {
      do i--; while (i > 0 && $iscont(s, i));
      n++;
    }
  } else {
    n--;
    while (n > 0 && i < s.length) {
      do i++; while ($iscont(s, i));
      n--;
    }
  }
  return n === 0 ? i + 1 : undefined;
}
function $utf8_codes(s, lax) {
  s = $argstr(s, 1, "codes");
  lax = $truthy(lax);
  if ($iscont(s, 0)) $badarg(1, "codes", "invalid UTF-8 code");
  return [(s, i) => {
    // `i` is where the last character starts, from 1.
    s = $argstr(s, 1, "for iterator");
    i = Number(i);
    if (!(i >= 0)) return undefined;
    while ($iscont(s, i)) i++;
    if (i >= s.length) return undefined;
    const d = $decode(s, i, lax);
    if (d === null || $iscont(s, d[1])) $err("invalid UTF-8 code");
    return [i + 1, d[0]];
  }, s, 0];
}
