"use strict";
// The Lua runtime: values, tables, metatables, operators and errors.
//
// nil is `undefined`; booleans and functions are JavaScript's; a string holds
// one character of code 0-255 for each byte. An integer is a number up to
// 2^53 - 1 in magnitude and a BigInt beyond. A float is a number too, unless
// it is whole and within that range: then it is a $F, so that 1 and 1.0
// differ. A call gives one value, or an array of any other number of values.
//
// Names with letters no Lua string can hold are the runtime's own:
//   ᴀ  the array part: [undefined, t[1], ..., t[n]], its last entry never nil
//   ʜ  a Map of the keys that are neither strings nor in the array, or null
//   ᴍ  the record of the metatable
//   ᴘ  on a metatable, that record
//   ɢ  on a function, the generator with the same body
// Fields with string keys are plain properties. One assigned nil may stay as
// `undefined`.

const $MAX = 9007199254740991;
const $isArray = Array.isArray;
const $floor = n => Math.floor(n);

class $F {
  constructor(n) { this.ɴ = n; }
}

// What `ᴍ` holds. ᴛ: the metatable; ɪ: its `__index` when that is a table;
// ᴡ: it has no `__newindex`.
class $Meta {
  constructor(mt, index, plain) { this.ᴛ = mt; this.ɪ = index; this.ᴡ = plain; }
}

const $E = [undefined]; // the array part of tables without one: never written
const $NX = {};
const $M0 = new $Meta(undefined, $NX, true);
const $0 = []; // no values
$NX.ᴀ = $E; $NX.ʜ = null; $NX.ᴍ = $M0;

// The position of the last call that may need one; -1 - n for a call by the
// library, with n arguments.
let $L = 0;

const $new = () => ({ ᴀ: $E, ʜ: null, ᴍ: $M0 });
// Whether a number has no fraction and is in the range of exact integers.
// Adding and taking away $R rounds to a whole number, which costs the JIT less
// than a call of Math.floor; near the ends of the range it may miss some.
const $R = 6755399441055744;
const $whole = n => n <= $MAX && n >= -$MAX && (n + $R - $R === n || n === Math.floor(n));
const $bx = n => $whole(n) ? new $F(n) : n;
const $raw = v => typeof v === "number" ? v : typeof v === "bigint" ? Number(v) : v.ɴ;
const $1 = r => $isArray(r) ? r[0] : r;
const $arr = r => $isArray(r) ? r : [r];

// A BigInt as an integer of 64 bits.
function $int64(b) {
  let n = Number(b);
  if (n <= $MAX && n >= -$MAX) return n;
  if (n < 9223372036854770000 && n > -9223372036854770000) return b;
  n = Number(b = BigInt.asIntN(64, b));
  return n <= $MAX && n >= -$MAX ? n : b;
}

// An integer as a BigInt. The last one made is kept, for constants.
let $bigOf = 0, $bigIs = 0n;
function $big(v) {
  if (typeof v === "bigint") return v;
  if (v !== $bigOf) $bigIs = BigInt($bigOf = v);
  return $bigIs;
}

const $isint = v => typeof v === "number" ? $whole(v) : typeof v === "bigint";
const $isnum = v => typeof v === "number" || typeof v === "bigint" || v instanceof $F;

// The integer equal to a number, or undefined.
function $toint(v) {
  if (typeof v === "bigint") return v;
  const n = typeof v === "number" ? v : v.ɴ;
  if (n !== Math.floor(n)) return undefined;
  if (n <= $MAX && n >= -$MAX) return n + 0;
  return n >= -9223372036854775808 && n < 9223372036854775808 ? $int64(BigInt(n)) : undefined;
}

// ---- positions and errors ----

const $chunks = [];
function $chunk(base, name, text) { $chunks.push({ base, name, text, sites: null }); }

function $site(s) {
  if (s < 0) return ["", "", "", "#" + (-1 - s)];
  for (let i = $chunks.length - 1; i >= 0; i--) {
    const c = $chunks[i];
    if (s >= c.base) {
      if (c.sites === null) c.sites = c.text.split("\n").map(l => l.split("|"));
      return [c.name, ...(c.sites[s - c.base] ?? ["?"])];
    }
  }
  return ["?", "?"];
}

const $where = s => {
  if (s < 0) return "";
  const p = $site(s);
  return p[0] + ":" + p[1] + ": ";
};
const $named = (s, i) => { const d = $site(s)[2 + i]; return d ? " (" + d + ")" : ""; };
function $throw(s, message) { throw $where(s) + message; }

// A library function's error is at the place that called it.
const $err = message => $throw($L, message);

function $badarg(i, name, message) {
  if (($site($L)[3] ?? "").startsWith("method")) {
    if (--i === 0) $err("calling '" + name + "' on bad self (" + message + ")");
  }
  $err("bad argument #" + i + " to '" + name + "' (" + message + ")");
}
// The site of a call ends in "#" and the number of its arguments, with a "+"
// when the last one may be several.
function $expected(i, name, want, v) {
  const site = $site($L), n = site[site.length - 1], method = (site[3] ?? "").startsWith("method") ? 1 : 0;
  const missing = v === undefined && n[0] === "#" && !n.endsWith("+") && Number(n.slice(1)) + method < i;
  $badarg(i, name, want + " expected, got " + (missing ? "no value" : $typename(v)));
}

function $typename(v) {
  const n = $event(v, "__name");
  return typeof n === "string" ? n : $type(v);
}

// error(v, level) called at `site` in a function that was called at `caller`
function $fail(v, level, site, caller) {
  if (typeof v === "string") {
    level = $optint(level, 1, 2, "error");
    if (level === 1) v = $where(site) + v;
    else if (level === 2 && caller >= 0) v = $where(caller) + v;
  }
  throw v;
}
// Where the function that calls `error` was called, when it was noted.
let $B = -1;
function $error(v, level) {
  const caller = $B;
  $B = -1;
  $fail(v, level === undefined ? 1 : level, $L, caller);
}

// os.exit: nothing catches it
class $Exit {
  constructor(code) { this.code = code; }
}

// What pcall gives for something caught.
function $caught(e) {
  if (e instanceof $Exit) throw e;
  if (e instanceof Error) {
    const m = String(e.message);
    if (e instanceof RangeError && m.includes("stack")) return "stack overflow";
    if (e instanceof RangeError && m.includes("string length")) return "not enough memory";
    return (e.name === "Error" ? "" : e.name + ": ") + m;
  }
  return e;
}

// ---- types ----

function $type(v) {
  switch (typeof v) {
    case "undefined": return "nil";
    case "object": return v.ᴀ !== undefined ? "table" : v instanceof $F ? "number" : v.ᴋ;
    case "bigint": return "number";
    default: return typeof v;
  }
}

const $ids = new WeakMap();
let $lastId = 0x55d0c8a02a0;
function $address(v) {
  let id = $ids.get(v);
  if (id === undefined) $ids.set(v, id = $lastId += 64);
  return "0x" + id.toString(16).padStart(14, "0");
}

// A number that is not a small integer, as "%.14g" and then ".0" when that
// looks like an integer.
function $fstr(n) {
  let s;
  if (n !== n) return "nan"; // C may print a sign; JavaScript does not show it
  if (n === Infinity) return "inf";
  if (n === -Infinity) return "-inf";
  if (n === 0) return Object.is(n, -0) ? "-0.0" : "0.0";
  s = "" + n;
  const a = n < 0 ? -n : n;
  // The shortest digits that give `n` back are those of %.14g if so few.
  if (a < 1e-4 || a >= 1e14 || s.length > 15) s = $fmtg(n, 14, false);
  return /^-?\d+$/.test(s) ? s + ".0" : s;
}

function $nstr(v) {
  if (typeof v === "number") return v === Math.floor(v) && v <= $MAX && v >= -$MAX ? "" + v : $fstr(v);
  return typeof v === "bigint" ? "" + v : $fstr(v.ɴ);
}

function $tostring(v) {
  switch (typeof v) {
    case "string": return v;
    case "number": case "bigint": return $nstr(v);
    case "undefined":
      if (arguments.length === 0) $badarg(1, "tostring", "value expected");
      return "nil";
    case "boolean": return v ? "true" : "false";
    case "function": return "function: " + $address(v);
  }
  if (v instanceof $F) return $fstr(v.ɴ);
  const h = $event(v, "__tostring");
  if (h !== undefined) {
    const s = $1($callee(h)(v));
    if (typeof s === "string") return s;
    if (!$isnum(s)) $err("'__tostring' must return a string");
    return $nstr(s);
  }
  const n = $event(v, "__name");
  if (v.ᴋ === "userdata") return $showfile(v);
  return (typeof n === "string" ? n : $type(v)) + ": " + $address(v);
}

const $DEC = /^[-+]?\d+$/, $FLT = /^[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?$/;
const $HEX = /^([-+]?)0[xX]([0-9a-fA-F]*)(?:\.([0-9a-fA-F]*))?(?:[pP]([-+]?\d+))?$/;

// The number a string stands for, or undefined (§3.4.3).
function $tonum(s) {
  s = s.replace(/^[ \t-\r]+|[ \t-\r]+$/g, "");
  if ($DEC.test(s)) {
    const n = Number(s);
    if (n <= $MAX && n >= -$MAX) return n + 0;
    const b = BigInt(s[0] === "+" ? s.slice(1) : s);
    return b >= -9223372036854775808n && b <= 9223372036854775807n ? $int64(b) : n;
  }
  if ($FLT.test(s)) return $bx(Number(s));
  const m = $HEX.exec(s);
  if (m === null || (m[2] === "" && !m[3])) return undefined;
  if (m[3] === undefined && m[4] === undefined) {
    const b = BigInt("0x" + m[2]);
    return $int64(m[1] === "-" ? -b : b);
  }
  let digits = (m[2] + (m[3] ?? "")).replace(/^0+(?=.)/, "");
  let e = Number(m[4] ?? 0) - 4 * (m[3] ?? "").length;
  if (digits.length > 30) {
    // Of the rest it only matters whether there is anything.
    e += 4 * (digits.length - 30);
    digits = digits.slice(0, 29) + (/[^0]/.test(digits.slice(29)) ? 1 : 0);
  }
  let n = Number(BigInt("0x" + digits));
  // Two steps, as 2^e alone may be out of range.
  e = Math.max(-4000, Math.min(4000, e));
  const half = Math.trunc(e / 2);
  n = n * 2 ** half * 2 ** (e - half);
  return $bx(m[1] === "-" ? -n : n);
}

// A number, or a string that stands for one; undefined for anything else.
const $asnum = v => typeof v === "string" ? $tonum(v) : $isnum(v) ? v : undefined;

// ---- tables ----

// The names every JavaScript object has: such a field goes by the name with
// "Ā" added.
const $OWN = {
  __proto__: null, hasOwnProperty: 1, propertyIsEnumerable: 1, isPrototypeOf: 1, valueOf: 1, toString: 1,
  toLocaleString: 1, __defineGetter__: 1, __defineSetter__: 1, __lookupGetter__: 1, __lookupSetter__: 1,
  ["__proto__"]: 1, constructor: 1,
};

function $gets(t, k) {
  const v = t[k];
  return (typeof v === "function" || typeof v === "object") && $OWN[k] === 1 ? t[k + "Ā"] : v;
}

function $sets(t, k, v) {
  // The runtime looks metamethods up when they are set.
  const c = k.charCodeAt(0);
  if ($OWN[k] === 1) k += "Ā";
  if (v === undefined) {
    if (t[k] !== undefined) delete t[k];
  } else t[k] = v;
  if (c === 95 && t.ᴘ !== undefined) $refresh(t);
}

// The key a Map holds for a number: 1.0 is 1.
function $mapkey(k) {
  if (typeof k === "number") return k === Math.floor(k) && (k > $MAX || k < -$MAX) ? $toint(k) ?? k : k;
  return k instanceof $F ? k.ɴ + 0 : k;
}

// t[k] without metamethods
function $get(t, k) {
  if (typeof k === "string") return $gets(t, k);
  if (k instanceof $F) k = k.ɴ + 0;
  if (typeof k === "number") {
    if (k > 0 && k < t.ᴀ.length && $whole(k)) return t.ᴀ[k];
    if (t.ʜ === null) return undefined;
    return t.ʜ.get($mapkey(k));
  }
  return t.ʜ === null ? undefined : t.ʜ.get(k);
}

function $trim(a) {
  while (a.length > 1 && a[a.length - 1] === undefined) a.pop();
  return a;
}

// Moves the keys that now follow the array from the map to it.
function $migrate(t) {
  const h = t.ʜ, a = t.ᴀ;
  let v;
  while ((v = h.get(a.length)) !== undefined) {
    h.delete(a.length);
    a.push(v);
  }
  if (h.size === 0) t.ʜ = null;
}

// Whether more than half of 1..n would be in use for some n: then the array
// takes those keys, as the reference implementation does on a rehash.
function $rehash(t) {
  const h = t.ʜ;
  if (h.size <= h.ɴ) return; // tried with as many
  const counts = new Array(54).fill(0);
  let total = 0;
  for (const k of h.keys()) {
    if (typeof k === "number" && k > 0 && k === Math.floor(k)) {
      counts[k === 1 ? 0 : Math.ceil(Math.log2(k))]++;
      total++;
    }
  }
  const a = t.ᴀ, last = a.length - 1;
  const fit = used => {
    let seen = 0, size = 0;
    for (let i = 0, p = 1; i < 31 && total + used > p / 2; i++, p *= 2) {
      seen += counts[i];
      if (p > last && seen + used > p / 2) size = p;
    }
    return size;
  };
  let size = fit(last);
  if (size === 0) return;
  // Holes do not count.
  let used = 0;
  for (let i = 1; i <= last; i++) if (a[i] !== undefined) used++;
  if (used < last) size = fit(used);
  if (size === 0) {
    h.ɴ = h.size;
    return;
  }
  const b = a.slice();
  while (b.length <= size) {
    const k = b.length, v = h.get(k);
    if (v !== undefined) h.delete(k);
    b.push(v);
  }
  t.ᴀ = $trim(b);
  if (h.size === 0) t.ʜ = null;
  else $migrate(t);
}

// t[k] = v without metamethods, for a key that is not a string
function $setn(t, k, v) {
  if (k instanceof $F) k = k.ɴ + 0;
  if (typeof k === "number") {
    const a = t.ᴀ, n = a.length;
    if (k > 0 && k <= n && $whole(k)) {
      if (k < n) {
        a[k] = v;
        if (v === undefined && k === n - 1) $trim(a);
        return;
      }
      if (v === undefined) return;
      if (a === $E) t.ᴀ = [undefined, v];
      else a.push(v);
      if (t.ʜ !== null) $migrate(t);
      return;
    }
    // One past a hole, when the reference implementation would have room.
    if (k > n && k <= 1024 && k === Math.floor(k) && (k & (k - 1)) === 0 && 2 * (n - 1) >= k && v !== undefined && t.ʜ === null) {
      while (a.length < k) a.push(undefined);
      a.push(v);
      return;
    }
    k = $mapkey(k);
  }
  let h = t.ʜ;
  if (v === undefined) {
    if (h !== null) h.delete(k);
    return;
  }
  if (h === null) h = t.ʜ = new Map();
  h.set(k, v);
  const n = h.size;
  if (typeof k === "number" && k > 0 && n >= 4 && (n & (n - 1)) === 0) $rehash(t);
}

function $badkey(k, s) {
  if (k === undefined) $throw(s, "table index is nil");
  if (k !== k) $throw(s, "table index is NaN");
}

const $set = (t, k, v) => typeof k === "string" ? $sets(t, k, v) : $setn(t, k, v);

// ---- metatables ----

const $SM = $new(); // the metatable of strings
const $S = $new(); // the string library
$SM.__index = $S;

function $record(mt, s) {
  if (mt === undefined) return $M0;
  if (typeof mt !== "object" || mt.ᴀ === undefined) {
    $L = s;
    $badarg(2, "setmetatable", "nil or table expected");
  }
  if (mt.ᴘ === undefined) mt.ᴘ = new $Meta(mt, $NX, true);
  $refresh(mt);
  return mt.ᴘ;
}
function $refresh(mt) {
  const m = mt.ᴘ, i = mt.__index;
  m.ɪ = typeof i === "object" && i.ᴀ !== undefined ? i : $NX;
  m.ᴡ = mt.__newindex === undefined;
}

// A metamethod of any value, or undefined.
function $event(v, name) {
  if (typeof v === "object") return v.ᴍ?.ᴛ?.[name];
  return typeof v === "string" ? $SM[name] : undefined;
}

// `h` as a function to call.
const $callee = h => typeof h === "function" ? h : $callable(h, $L);
// The same for the metamethod `event` of an operator.
const $meta = (h, event) => typeof h === "function" ? h
  : $event(h, "__call") !== undefined ? $callable(h, $L)
  : $err("attempt to call a " + $typename(h) + " value (metamethod '" + event.slice(2) + "')");

// The error of a value that cannot be called comes with the call: after its
// arguments.
function $callable(f, s) {
  const h = $event(f, "__call");
  if (h === undefined) return () => $throw(s, "attempt to call a " + $typename(f) + " value" + $named(s, 0));
  const g = typeof h === "function" ? h : $callable(h, s);
  const w = (...a) => g(f, ...a);
  if (g.ɢ !== undefined) w.ɢ = (...a) => g.ɢ(f, ...a);
  return w;
}

const $badindex = (t, s) => $throw(s, "attempt to index a " + $typename(t) + " value" + $named(s, 0));

// t[k]
function $index(t, k, s) {
  for (let i = 0; i < 2000; i++) {
    let h;
    if (typeof t === "object" && t.ᴀ !== undefined) {
      const v = typeof k === "string" ? $gets(t, k) : $get(t, k);
      if (v !== undefined || t.ᴍ === $M0) return v;
      h = t.ᴍ.ᴛ.__index;
      if (h === undefined) return undefined;
    } else if ((h = $event(t, "__index")) === undefined) $badindex(t, s);
    if (typeof h === "function") {
      $L = s;
      return $1(h(t, k));
    }
    t = h;
  }
  $throw(s, "'__index' chain too long; possibly a loop");
}

// t[k] = v
function $setindex(t, k, v, s) {
  const a = t?.ᴀ;
  if (a !== undefined && k === a.length && v !== undefined && t.ʜ === null && t.ᴍ.ᴡ) {
    if (a === $E) t.ᴀ = [undefined, v];
    else a.push(v);
    return;
  }
  for (let i = 0; i < 2000; i++) {
    let h;
    if (typeof t === "object" && t.ᴀ !== undefined) {
      if (t.ᴍ.ᴡ || $get(t, k) !== undefined) {
        if (typeof k === "string") $sets(t, k, v);
        else {
          if (k === undefined || k !== k) $badkey(k, s);
          $setn(t, k, v);
        }
        return;
      }
      h = t.ᴍ.ᴛ.__newindex;
    } else if ((h = $event(t, "__newindex")) === undefined) $badindex(t, s);
    if (typeof h === "function") {
      $L = s;
      h(t, k, v);
      return;
    }
    t = h;
  }
  $throw(s, "'__newindex' chain too long; possibly a loop");
}

// t[#t + 1] = v
function $push(t, v, s) {
  if (t?.ᴍ === $M0 && v !== undefined && t.ʜ === null) {
    if (t.ᴀ === $E) t.ᴀ = [undefined, v];
    else t.ᴀ.push(v);
  } else $setindex(t, $add($len(t, s), 1, s), v, s);
}

function $insert(t, v, s) {
  if (t?.ᴍ === $M0 && v !== undefined && t.ʜ === null) {
    if (t.ᴀ === $E) t.ᴀ = [undefined, v];
    else t.ᴀ.push(v);
    return $0;
  }
  $L = s;
  return $table_insert(t, v);
}

// The method `m` of `o`, as a function.
function $method(o, m, s) {
  const f = $index(o, m, s);
  if (typeof f === "function") return f;
  const h = $event(f, "__call");
  if (h === undefined) return () => $throw(s, "attempt to call a " + $typename(f) + " value (method '" + m + "')");
  return $callable(f, s);
}

// Constructor parts: `a` with the values of `r` after it, and [k] = v pairs.
function $app(a, r) {
  if ($isArray(r)) for (let i = 0; i < r.length; i++) a.push(r[i]);
  else a.push(r);
  return a[0] === undefined ? $trim(a) : a;
}
function $keyed(t, list, s) {
  for (let i = 0; i < list.length; i += 2) {
    const k = list[i];
    if (k === undefined || k !== k) $badkey(k, s);
    if ($get(t, k) === undefined || typeof k === "string" || k >= t.ᴀ.length) $set(t, k, list[i + 1]);
  }
  return t;
}

// #v
function $len(v, s) {
  if (typeof v === "string") return v.length;
  const h = $event(v, "__len");
  if (h !== undefined) {
    $L = s;
    return $1($meta(h, "__len")(v, v));
  }
  if (typeof v === "object" && v.ᴀ !== undefined) return v.ᴀ.length - 1;
  $throw(s, "attempt to get length of a " + $typename(v) + " value" + $named(s, 0));
}

// ---- arithmetic ----

function $noarith(what, a, b, s) {
  const second = $isnum(a) || (what === "perform arithmetic on" && $asnum(a) !== undefined);
  $throw(s, "attempt to " + what + " a " + $typename(second ? b : a) + " value" + $named(s, second ? 1 : 0));
}

// The general case. `big` works on BigInts, `real` on numbers.
function $arith(event, a, b, s, big, real) {
  const x = $asnum(a), y = $asnum(b);
  if (x !== undefined && y !== undefined) {
    if (big !== null && $isint(x) && $isint(y)) {
      const i = $big(x);
      return $int64(big(i, $big(y), s));
    }
    return $bx(real($raw(x), $raw(y)));
  }
  const h = $event(a, event) ?? $event(b, event);
  if (h === undefined) $noarith("perform arithmetic on", a, b, s);
  $L = s;
  return $1($meta(h, event)(a, b));
}

const $bigadd = (x, y) => x + y, $realadd = (x, y) => x + y;
function $add(a, b, s) {
  if (typeof a === "number" && typeof b === "number") {
    const r = a + b;
    if (r <= $MAX && r >= -$MAX) return $whole(a) && $whole(b) ? r : $bx(r);
  } else if (typeof a === "bigint" && typeof b === "number" && $whole(b)) return $int64(a + $big(b));
  return $arith("__add", a, b, s, $bigadd, $realadd);
}
const $bigsub = (x, y) => x - y, $realsub = (x, y) => x - y;
function $sub(a, b, s) {
  if (typeof a === "number" && typeof b === "number") {
    const r = a - b;
    if (r <= $MAX && r >= -$MAX) return $whole(a) && $whole(b) ? r : $bx(r);
  }
  return $arith("__sub", a, b, s, $bigsub, $realsub);
}
const $bigmul = (x, y) => x * y, $realmul = (x, y) => x * y;
function $mul(a, b, s) {
  if (typeof a === "number" && typeof b === "number") {
    const r = a * b;
    if (r <= $MAX && r >= -$MAX) return $whole(a) && $whole(b) ? r + 0 : $bx(r);
    if ($whole(a) && $whole(b)) return $int64(BigInt(a) * $big(b));
  }
  return $arith("__mul", a, b, s, $bigmul, $realmul);
}
const $realdiv = (x, y) => x / y;
function $div(a, b, s) {
  return typeof a === "number" && typeof b === "number" ? $bx(a / b) : $arith("__div", a, b, s, null, $realdiv);
}
const $realpow = (x, y) => y === 2 ? x * x : x === 1 || (x === -1 && (y === Infinity || y === -Infinity)) ? 1 : Math.pow(x, y);
function $pow(a, b, s) {
  return typeof a === "number" && typeof b === "number" ? $bx($realpow(a, b)) : $arith("__pow", a, b, s, null, $realpow);
}
function $bigidiv(x, y, s) {
  if (y === 0n) $throw(s, "attempt to divide by zero");
  const q = x / y;
  return q * y !== x && (x < 0n) !== (y < 0n) ? q - 1n : q;
}
const $realidiv = (x, y) => Math.floor(x / y);
function $idiv(a, b, s) {
  if (typeof a === "number" && typeof b === "number" && b !== 0) {
    const r = Math.floor(a / b);
    if (!$whole(a) || !$whole(b)) return $bx(r);
    // The quotient is exact only while it cannot round up to the next one.
    if (a < 4503599627370496 && a > -4503599627370496) return r + 0;
  }
  return $arith("__idiv", a, b, s, $bigidiv, $realidiv);
}
function $bigmod(x, y, s) {
  if (y === 0n) $throw(s, "attempt to perform 'n%0'");
  const r = x % y;
  return r !== 0n && (r < 0n) !== (y < 0n) ? r + y : r;
}
function $fmod(x, y) {
  const r = x % y;
  return r !== 0 && (r < 0) !== (y < 0) ? r + y : r;
}
function $mod(a, b, s) {
  if (typeof a === "number" && typeof b === "number" && b !== 0) {
    const r = $fmod(a, b);
    return $whole(a) && $whole(b) ? r + 0 : $bx(r);
  }
  if (typeof a === "bigint" && typeof b === "number" && b > 0 && $whole(b)) {
    const r = Number(a % $big(b));
    return r < 0 ? r + b : r;
  }
  return $arith("__mod", a, b, s, $bigmod, $fmod);
}
function $unm(a, s) {
  if (typeof a === "number") return $whole(a) ? 0 - a : $bx(-a);
  const x = $asnum(a);
  if (x !== undefined) return $isint(x) ? $int64(-BigInt(x)) : $bx(-$raw(x));
  const h = $event(a, "__unm");
  if (h === undefined) $noarith("perform arithmetic on", a, a, s);
  $L = s;
  return $1($meta(h, "__unm")(a, a));
}

// ---- bitwise operators ----

// Operands above 32 bits are worked on in halves: ToInt32 of a number is its
// low half also when it is negative.
function $bitwise(event, a, b, s, op, low) {
  if (typeof a === "number" && typeof b === "number" && $whole(a) && $whole(b) && low !== null) {
    const hi = low(Math.floor(a / 4294967296), Math.floor(b / 4294967296));
    const r = hi * 4294967296 + (low(a | 0, b | 0) >>> 0);
    if (r >= -$MAX) return r;
  }
  // Unlike in arithmetic, strings are not converted.
  if (!$isnum(a) || !$isnum(b)) {
    const h = $event(a, event) ?? $event(b, event);
    if (h === undefined) $noarith("perform bitwise operation on", a, b, s);
    $L = s;
    return $1($meta(h, event)(a, b));
  }
  const i = $toint(a), j = $toint(b);
  if (i === undefined || j === undefined) {
    $throw(s, "number" + $named(s, i === undefined ? 0 : 1) + " has no integer representation");
  }
  const x = $big(i);
  return $int64(op(x, $big(j)));
}
const $band = (a, b, s) => $bitwise("__band", a, b, s, (x, y) => x & y, (x, y) => x & y);
const $bor = (a, b, s) => $bitwise("__bor", a, b, s, (x, y) => x | y, (x, y) => x | y);
const $bxor = (a, b, s) => $bitwise("__bxor", a, b, s, (x, y) => x ^ y, (x, y) => x ^ y);
function $bigshl(x, n) {
  if (n <= -64n || n >= 64n) return 0n;
  return n >= 0n ? x << n : BigInt.asUintN(64, x) >> -n;
}
function $shl(a, b, s) {
  if (typeof a === "number" && typeof b === "number" && a >= 0 && b >= 0 && b < 53 && $whole(a) && $whole(b)) {
    const r = a * 2 ** b;
    if (r <= $MAX) return r;
  }
  return $bitwise("__shl", a, b, s, $bigshl, null);
}
function $shr(a, b, s) {
  if (typeof a === "number" && typeof b === "number" && a >= 0 && b >= 0 && b < 53 && $whole(a) && $whole(b)) {
    return Math.floor(a / 2 ** b);
  }
  return $bitwise("__shr", a, b, s, (x, n) => $bigshl(x, -n), null);
}
const $bnot = (a, s) => typeof a === "number" && a < $MAX && $whole(a) ? -1 - a : $bitwise("__bnot", a, a, s, x => ~x, null);

// ---- comparison ----

// a == b, when `a === b` is not enough
function $eq(a, b) {
  if (a === b) return true;
  if (typeof a === "object" && typeof b === "object") {
    if (a instanceof $F) return b instanceof $F && a.ɴ === b.ɴ;
    if (a.ᴀ === undefined || b.ᴀ === undefined) return false;
    const h = $event(a, "__eq") ?? $event(b, "__eq");
    if (h === undefined) return false;
    const r = $1($meta(h, "__eq")(a, b));
    return r !== undefined && r !== false;
  }
  return $isnum(a) && $isnum(b) && $numeq(a, b);
}
const $numeq = (a, b) => (a instanceof $F ? a.ɴ : a) == (b instanceof $F ? b.ɴ : b);

function $nocompare(a, b, s) {
  const x = $typename(a), y = $typename(b);
  $throw(s, x === y ? "attempt to compare two " + x + " values" : "attempt to compare " + x + " with " + y);
}
function $order(event, a, b, s) {
  const h = $event(a, event) ?? $event(b, event);
  if (h === undefined || (typeof a === "string" && typeof b === "string")) $nocompare(a, b, s);
  $L = s;
  const r = $1($meta(h, event)(a, b));
  return r !== undefined && r !== false;
}
// JavaScript compares a BigInt with a number by value.
function $lt(a, b, s) {
  if (typeof a === "string" && typeof b === "string") return a < b;
  if ($isnum(a) && $isnum(b)) return (a instanceof $F ? a.ɴ : a) < (b instanceof $F ? b.ɴ : b);
  return $order("__lt", a, b, s);
}
function $le(a, b, s) {
  if (typeof a === "string" && typeof b === "string") return a <= b;
  if ($isnum(a) && $isnum(b)) return (a instanceof $F ? a.ɴ : a) <= (b instanceof $F ? b.ɴ : b);
  return $order("__le", a, b, s);
}

// ---- concatenation ----

const $texty = v => typeof v === "string" || $isnum(v);
// v1 .. v2 .. vn, from the right
function $concat(list, s) {
  let r = list[list.length - 1];
  for (let i = list.length - 2; i >= 0; i--) {
    const a = list[i];
    if ($texty(a) && $texty(r)) {
      r = (typeof a === "string" ? a : $nstr(a)) + (typeof r === "string" ? r : $nstr(r));
      continue;
    }
    const h = $event(a, "__concat") ?? $event(r, "__concat");
    if (h === undefined) {
      const bad = $texty(a) ? r : a;
      $throw(s, "attempt to concatenate a " + $typename(bad) + " value" + (bad === a ? $named(s, i) : bad === list[i + 1] ? $named(s, i + 1) : ""));
    }
    $L = s;
    r = $1($meta(h, "__concat")(a, r));
  }
  return r;
}

// ---- loops ----

// A numeric `for` whose values are not all small integers. `v` gives the
// variable for a counter.
class $FloatFor {
  constructor(i, n, d) { this.i = i; this.n = n; this.d = d; }
  v(i) { return $bx(i); }
}
class $IntFor {
  constructor(i, n, d) { this.i = i; this.n = n; this.d = d; }
  v(i) { return i; }
}
class $BigFor {
  constructor(from, count, by) { this.i = 0; this.n = count - 1; this.d = 1; this.from = from; this.by = by; }
  v(i) { return $int64(this.from + this.by * BigInt(i)); }
}
const $fornum = (v, what, s) => $asnum(v) ?? $throw(s, "bad 'for' " + what + " (number expected, got " + $typename(v) + ")");
function $forprep(i, n, d, s) {
  if ($isint(i) && $isint(d)) {
    n = $fornum(n, "limit", s);
    if (d === 0) $throw(s, "'for' step is zero");
    let limit;
    if ($isint(n)) limit = BigInt(n);
    else {
      limit = $raw(n);
      // No integer lies between the start and a limit beyond them all.
      if (limit !== limit || (d > 0 ? limit < -9223372036854775808 : limit >= 9223372036854775808)) return new $IntFor(1, 0, 1);
      limit = d > 0 ? Math.floor(limit) : Math.ceil(limit);
      limit = limit >= 9223372036854775807 ? 9223372036854775807n : limit <= -9223372036854775808 ? -9223372036854775808n : BigInt(limit);
    }
    const from = BigInt(i), by = BigInt(d);
    if (by > 0n ? from > limit : from < limit) return new $IntFor(1, 0, 1);
    const last = limit + by;
    if (typeof i === "number" && typeof d === "number" && last <= 9007199254740991n && last >= -9007199254740991n) {
      return new $IntFor(i, Number(limit), d);
    }
    return new $BigFor(from, Number((limit - from) / by) + 1, by);
  }
  const limit = $raw($fornum(n, "limit", s)), step = $raw($fornum(d, "step", s)), from = $raw($fornum(i, "initial value", s));
  if (step === 0) $throw(s, "'for' step is zero");
  return new $FloatFor(from, limit, step);
}
const $limit = (n, s) => $raw($fornum(n, "limit", s));
const $step = (d, s) => d !== 0 ? d : $throw(s, "'for' step is zero");

// pairs(t) without metamethods, as a loop uses it: next() moves to a pair,
// k and v are its parts. Fields may be changed or removed on the way.
class $Iterator {
  constructor(t) { this.t = t; this.k = undefined; this.v = undefined; this.i = 0; this.part = 0; this.keys = null; }
  next() {
    const t = this.t;
    if (this.part === 0) {
      const a = t.ᴀ;
      let i = this.i;
      while (++i < a.length) {
        const v = a[i];
        if (v !== undefined) {
          this.i = this.k = i;
          this.v = v;
          return true;
        }
      }
      this.part = 1;
      this.keys = $names(t);
      this.i = -1;
    }
    if (this.part === 1) {
      const keys = this.keys;
      let i = this.i;
      while (++i < keys.length) {
        const k = keys[i], v = t[k];
        if (v !== undefined) {
          this.i = i;
          this.k = k.charCodeAt(k.length - 1) > 255 ? k.slice(0, -1) : k;
          this.v = v;
          return true;
        }
      }
      if (t.ʜ === null) return false;
      this.part = 2;
      this.keys = t.ʜ.keys();
    }
    for (;;) {
      const e = this.keys.next();
      if (e.done) return false;
      const v = $get(t, e.value);
      if (v !== undefined) {
        this.k = e.value;
        this.v = v;
        return true;
      }
    }
  }
}
// The properties of a table that are fields.
function $names(t) {
  const keys = Object.keys(t);
  let n = 0;
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i];
    if (k.length !== 1 || k.charCodeAt(0) < 256) keys[n++] = k;
  }
  keys.length = n;
  return keys;
}
// The same for a function, state and first value.
class $Stepper {
  constructor(f, s, c) { this.f = f; this.s = s; this.k = c; this.v = undefined; }
  next() {
    const r = this.f(this.s, this.k);
    if ($isArray(r)) { this.k = r[0]; this.v = r[1]; } else { this.k = r; this.v = undefined; }
    return this.k !== undefined;
  }
}

function $iterate(t, s) {
  $L = s;
  if (typeof t === "object" && t.ᴀ !== undefined && (t.ᴍ === $M0 || t.ᴍ.ᴛ.__pairs === undefined)) return new $Iterator(t);
  const [f, state, first] = $pairs(t);
  if (f === $next) $iterated(state);
  return new $Stepper(typeof f === "function" ? f : $callable(f, s), state, first);
}
const $iterated = t => typeof t === "object" && t.ᴀ !== undefined ? t : $err("bad argument #1 to 'for iterator' (table expected, got " + $typename(t) + ")");
const $indexable = (t, s) => typeof t === "object" || typeof t === "string" ? t
  : $throw(s, "bad argument #1 to 'ipairs' (table expected, got " + $typename(t) + ")");

// for ... in f, s, c, x: `b` is an iterator in place of `f`, or null.
class $Generic {
  constructor(f, s, c, x, b) { this.f = f; this.s = s; this.c = c; this.x = x; this.b = b; }
}
function $generic(list, site) {
  let f = list[0];
  const s = list[1], c = list[2];
  if (f === $next && c === undefined) {
    $L = site;
    return new $Generic(f, s, c, list[3], new $Iterator($iterated(s)));
  }
  if (typeof f !== "function") {
    if ($event(f, "__call") === undefined) $throw(site, "attempt to call a " + $typename(f) + " value (for iterator 'for iterator')");
    f = $callable(f, site);
  }
  return new $Generic(f, s, c, list[3], null);
}

// ---- variables to be closed ----

function $closable(v, s, name) {
  if (v !== undefined && v !== false && $event(v, "__close") === undefined) {
    $throw(s, "variable " + (name ?? $named(s, 0).replace(/ \(\w+ (.*)\)/, "$1")) + " got a non-closable value");
  }
}
function $close(v, failed, e) {
  if (v === undefined || v === false || e instanceof $Exit) return;
  $meta($event(v, "__close"), "__close")(v, failed ? $caught(e) : undefined);
}
$close.ɢ = function* (v, failed, e) {
  if (v === undefined || v === false || e instanceof $Exit) return;
  const f = $meta($event(v, "__close"), "__close");
  e = failed ? $caught(e) : undefined;
  if (f.ɢ === undefined) f(v, e);
  else yield* f.ɢ(v, e);
};

// ---- functions that may be suspended ----

function $both(f, g) {
  f.ɢ = g;
  return f;
}
// A function of which there is only the generator.
function $drive(g) {
  const f = (...a) => {
    const it = g(...a), before = $driven;
    $driven = true;
    try {
      let r = it.next();
      while (!r.done) r = it.throw($nosuspend());
      return r.value;
    } finally {
      $driven = before;
    }
  };
  f.ɢ = g;
  return f;
}
let $driven = false; // whether such a call is under way in the coroutine
const $nosuspend = () => $running === null ? "attempt to yield from outside a coroutine" : "attempt to yield across a C-call boundary";
let $running = null;

// select(n, ...)
function $rest(n, list) {
  if (n === "#") return list.length;
  n = $argint(n, 1, "select");
  if (n < 0) n = list.length + n + 1;
  if (n < 1) $badarg(1, "select", "index out of range");
  return n === 1 ? list : list.slice(n - 1);
}
function $rest1(n, list, s) {
  if (n > 0 && typeof n === "number" && n === Math.floor(n)) return list[n - 1];
  $L = s;
  return $1($rest(n, list));
}
