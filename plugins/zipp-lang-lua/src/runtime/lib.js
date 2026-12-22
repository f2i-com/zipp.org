// The rest of the standard library (§6) and the start of the program.
// `__lua` is the plugin's native function; its first argument says which.

const $native = __lua;

// ---- output ----

let $pending = "";
// What is written goes out at once on a terminal, and as `setvbuf` says.
let $buffer = $native(20) ? "no" : "full";
function $write(s) {
  $pending += s;
  if ($pending.length > 8192 || $buffer === "no" || ($buffer === "line" && s.includes("\n"))) $flush();
}
function $flush() {
  if ($pending !== "") {
    const s = $pending;
    $pending = "";
    $native(0, 1, s);
  }
}
function $print(...list) {
  let s = "";
  for (let i = 0; i < list.length; i++) {
    const v = list[i];
    if (i > 0) s += "\t";
    s += typeof v === "string" ? v : $tostring(v);
  }
  $write(s + "\n");
  return $0;
}

// ---- basic functions (§6.1) ----

function $assert(v, message) {
  if (v !== undefined && v !== false) return arguments.length === 1 ? v : [...arguments];
  if (arguments.length === 0) $badarg(1, "assert", "value expected");
  throw arguments.length === 1 ? "assertion failed!" : message;
}
function $rawequal(a, b) {
  return a === b || ($isnum(a) && $isnum(b) && $numeq(a, b));
}
const $rawget = (t, k) => $get($argtab(t, 1, "rawget"), k);
function $rawset(t, k, v) {
  $argtab(t, 1, "rawset");
  if (k === undefined || k !== k) $badkey(k, $L);
  $set(t, k, v);
  return t;
}
const $rawlen = v => typeof v === "string" ? v.length : typeof v === "object" && v.ᴀ !== undefined ? v.ᴀ.length - 1
  : $badarg(1, "rawlen", "table or string expected");
function $getmetatable(v) {
  const mt = typeof v === "string" ? $SM : typeof v === "object" ? v.ᴍ?.ᴛ : undefined;
  return mt?.__metatable ?? mt;
}
function $setmetatable(t, mt) {
  $argtab(t, 1, "setmetatable");
  if (mt === undefined ? arguments.length < 2 : typeof mt !== "object" || mt.ᴀ === undefined) $expected(2, "setmetatable", "nil or table", mt);
  if (t.ᴍ !== $M0 && t.ᴍ.ᴛ.__metatable !== undefined) $err("cannot change a protected metatable");
  t.ᴍ = mt?.ᴘ ?? $record(mt, $L);
  return t;
}
function $tonumber(v, base) {
  if (base === undefined) {
    if (typeof v === "string") return $tonum(v);
    if ($isnum(v)) return v;
    if (arguments.length === 0) $badarg(1, "tonumber", "value expected");
    return undefined;
  }
  if (typeof v !== "string") $expected(1, "tonumber", "string", v);
  base = $argint(base, 2, "tonumber");
  if (base < 2 || base > 36) $badarg(2, "tonumber", "base out of range");
  const m = /^[ \t-\r]*([-+]?)([0-9a-zA-Z]+)[ \t-\r]*$/.exec(v);
  if (m === null) return undefined;
  let n = 0n;
  for (const c of m[2]) {
    const d = parseInt(c, 36);
    if (d >= base) return undefined;
    n = n * BigInt(base) + BigInt(d);
  }
  return $int64(m[1] === "-" ? -n : n);
}
const $select = (n, ...list) => $rest(n, list);

// The fields of a table in the order `next` gives them, with the place of the
// last one asked for. A field removed on the way keeps its place.
const $walks = new WeakMap();
function $walk(t) {
  const keys = $names(t).map(k => k.charCodeAt(k.length - 1) > 255 ? k.slice(0, -1) : k);
  if (t.ʜ !== null) for (const k of t.ʜ.keys()) keys.push(k);
  const w = { keys, i: -1 };
  $walks.set(t, w);
  return w;
}
function $next(t, k) {
  $argtab(t, 1, "next");
  const a = t.ᴀ;
  if (k instanceof $F) k = k.ɴ + 0;
  let w = $walks.get(t);
  if (k === undefined || (typeof k === "number" && k > 0 && k < a.length && $whole(k))) {
    for (let i = k === undefined ? 1 : k + 1; i < a.length; i++) if (a[i] !== undefined) return [i, a[i]];
    // Is there a first field? Then the rest is listed only when asked for.
    if (k === undefined && w !== undefined && w.first !== undefined) {
      const v = $get(t, w.first);
      if (v !== undefined) return [w.first, v];
    }
    w = $walk(t);
  } else if (w === undefined || w.keys[w.i] !== k) {
    const first = w?.first;
    w = $walk(t);
    const at = w.keys.indexOf(k);
    if (at < 0) {
      // An array element that was the last one and is gone.
      if (typeof k === "number" && k > 0 && k === Math.floor(k)) return $after(t, w);
      $err("invalid key to 'next'");
    }
    // The field given as the first one is, whatever has been added since.
    if (k === first && at > 0) {
      w.keys.splice(at, 1);
      w.keys.unshift(k);
      w.i = 0;
    } else w.i = at;
  }
  return $after(t, w);
}
function $after(t, w) {
  const keys = w.keys;
  while (++w.i < keys.length) {
    const v = $get(t, keys[w.i]);
    if (v !== undefined) {
      if (w.first === undefined) w.first = keys[w.i];
      return [keys[w.i], v];
    }
  }
  return undefined;
}
function $pairs(t) {
  const h = $event(t, "__pairs");
  if (h !== undefined) {
    const r = $arr($callee(h)(t));
    return [r[0], r[1], r[2]];
  }
  if (arguments.length === 0) $badarg(1, "pairs", "table expected, got no value");
  return [$next, t, undefined];
}
function $inext(t, i) {
  i = $add(i, 1, $L);
  const v = $index(t, i, $L);
  return v === undefined ? undefined : [i, v];
}
function $ipairs(t) {
  if (arguments.length === 0) $badarg(1, "ipairs", "table expected, got no value");
  return [$inext, $indexable(t, $L), 0];
}

function $pcall(f, ...args) {
  if (arguments.length === 0) $badarg(1, "pcall", "value expected");
  try {
    $L = -1 - args.length;
    if (typeof f !== "function") f = $callable(f, $L);
    const r = f(...args);
    return $isArray(r) ? [true, ...r] : [true, r];
  } catch (e) {
    return [false, $caught(e)];
  }
}
$pcall.ɢ = function* (f, ...args) {
  try {
    $L = -1 - args.length;
    if (typeof f !== "function") f = $callable(f, $L);
    const r = f.ɢ === undefined ? f(...args) : yield* f.ɢ(...args);
    return $isArray(r) ? [true, ...r] : [true, r];
  } catch (e) {
    return [false, $caught(e)];
  }
};
// The handler runs after the call has been left: a traceback in it is empty.
function $handled(h, e) {
  e = $caught(e);
  for (let i = 0; i < 10; i++) {
    try {
      return [false, $1($callee(h)(e))];
    } catch (x) {
      e = $caught(x);
    }
  }
  return [false, "error in error handling"];
}
function $xpcall(f, h, ...args) {
  if (typeof h !== "function") $expected(2, "xpcall", "function", h);
  try {
    $L = -1 - args.length;
    if (typeof f !== "function") f = $callable(f, $L);
    const r = f(...args);
    return $isArray(r) ? [true, ...r] : [true, r];
  } catch (e) {
    return $handled(h, e);
  }
}
$xpcall.ɢ = function* (f, h, ...args) {
  if (typeof h !== "function") $expected(2, "xpcall", "function", h);
  try {
    $L = -1 - args.length;
    if (typeof f !== "function") f = $callable(f, $L);
    const r = f.ɢ === undefined ? f(...args) : yield* f.ɢ(...args);
    return $isArray(r) ? [true, ...r] : [true, r];
  } catch (e) {
    return $handled(h, e);
  }
};

// Warnings are off until "@on".
let $warnings = false;
function $warn(...list) {
  for (let i = 0; i < Math.max(list.length, 1); i++) list[i] = $argstr(list[i], i + 1, "warn");
  if (list.length === 1 && list[0][0] === "@") {
    if (list[0] === "@on" || list[0] === "@off") $warnings = list[0] === "@on";
  } else if ($warnings) {
    $flush();
    $native(7, 2, "Lua warning: " + list.join("") + "\n");
  }
  return $0;
}

// The engine collects garbage by itself and does not say how much there is.
function $collectgarbage(what) {
  what = what === undefined ? "collect" : $argstr(what, 1, "collectgarbage");
  switch (what) {
    case "count": return new $F(64);
    case "collect": case "stop": case "restart": case "setpause": case "setstepmul": return 0;
    case "step": case "isrunning": return true;
    case "incremental": case "generational": return "incremental";
  }
  $badarg(1, "collectgarbage", "invalid option '" + what + "'");
}

// ---- chunks and modules (§6.3) ----

let $nextbase = 0;
// The name of a chunk as messages show it.
function $shortname(name) {
  if (name[0] === "=") return name.slice(1, 60);
  if (name[0] === "@") return name.length > 60 ? "..." + name.slice(-56) : name.slice(1);
  const line = name.split("\n", 1)[0];
  return '[string "' + (line.length < name.length || line.length > 44 ? line.slice(0, 45) + "..." : line) + '"]';
}
// The main function of a chunk, or its syntax error as [undefined, message].
function $compile(text, name, env) {
  if (text[0] === "\x1b") return [undefined, "unsupported: a precompiled chunk"];
  $nextbase += 1048576;
  const js = $native(1, text, $shortname(name), $nextbase);
  if (js[0] === "\x01") return [undefined, js.slice(1)];
  return (0, eval)(js)(env);
}
function $load(chunk, name, mode, env) {
  let text = chunk;
  if (typeof chunk === "function") {
    text = "";
    try {
      for (;;) {
        const s = $1(chunk());
        if (s === undefined || s === "") break;
        if (typeof s !== "string") throw "reader function must return a string";
        text += s;
      }
    } catch (e) {
      return [undefined, $caught(e)];
    }
  } else if (typeof text !== "string") $expected(1, "load", "string", chunk);
  name = name === undefined ? (typeof chunk === "string" ? chunk : "=(load)") : $argstr(name, 2, "load");
  if (mode !== undefined && !$argstr(mode, 3, "load").includes("t")) {
    return [undefined, "attempt to load a text chunk (mode is '" + mode + "')"];
  }
  return $compile(text, name, arguments.length > 3 ? env : $G);
}
function $readall(path) {
  const r = path === undefined ? $native(3, 0, -1) : $native(18, $path(path));
  // A first line that starts with "#" is for the system.
  return typeof r === "string" ? r.replace(/^(?:\xef\xbb\xbf)?#[^\n]*/, "") : [undefined, "cannot open " + path];
}
function $loadfile(path, mode, env) {
  if (path !== undefined) path = $argstr(path, 1, "loadfile");
  const text = $readall(path);
  if (typeof text !== "string") return text;
  if (mode !== undefined && !$argstr(mode, 2, "loadfile").includes("t")) {
    return [undefined, "attempt to load a text chunk (mode is '" + mode + "')"];
  }
  return $compile(text, path === undefined ? "=stdin" : "@" + path, arguments.length > 2 ? env : $G);
}
function $dofile(path) {
  const f = $loadfile(path);
  if ($isArray(f)) throw f[1];
  return f();
}
function $searchpath(name, path) {
  name = $argstr(name, 1, "searchpath").replaceAll(".", "/");
  let tried = "";
  for (const t of $argstr(path, 2, "searchpath").split(";")) {
    const file = t.replaceAll("?", name);
    if (file === "") continue;
    if (typeof $native(18, $path(file)) === "string") return file;
    tried += "\n\tno file '" + file + "'";
  }
  return [undefined, tried.slice(1)];
}
function $require(name) {
  name = $argstr(name, 1, "require");
  const loaded = $argtab($G_package.loaded, 1, "require");
  const have = $get(loaded, name);
  if ($truthy(have)) return have;
  let f = typeof $G_package.preload === "object" ? $get($G_package.preload, name) : undefined, file = ":preload:";
  if (f === undefined) {
    const path = $G_package.path;
    if (typeof path !== "string") $err("'package.path' must be a string");
    file = $searchpath(name, path);
    if ($isArray(file)) $err("module '" + name + "' not found:\n\tno field package.preload['" + name + "']\n" + file[1]);
    f = $loadfile(file);
    if ($isArray(f)) $err("error loading module '" + name + "' from file '" + file + "':\n\t" + f[1]);
  }
  const v = $1($callee(f)(name, file));
  if (v !== undefined) $set(loaded, name, v);
  else if ($get(loaded, name) === undefined) $set(loaded, name, true);
  return [$get(loaded, name), file];
}

// ---- table (§6.6) ----

// Whether the elements of `t` can be moved in its array directly.
const $direct = t => t.ʜ === null && (t.ᴍ === $M0 || (t.ᴍ.ᴡ && t.ᴍ.ᴛ.__len === undefined && t.ᴍ.ᴛ.__index === undefined));
const $length = (t, name) => {
  if (typeof t !== "object" || (t.ᴀ === undefined && $event(t, "__index") === undefined)) $expected(1, name, "table", t);
  const n = $len(t, $L);
  return typeof n === "number" && $whole(n) ? n : $toint($asnum(n) ?? 0.5) ?? $err("object length is not an integer");
};
// A position, exact however large, and the ones after and before it.
const $argpos = (v, i, name) => typeof v === "number" && $whole(v) ? v : $argbig(v, i, name);
const $after1 = k => typeof k === "number" && k < $MAX ? k + 1 : $add(k, 1);
const $before1 = k => typeof k === "number" && k > -$MAX ? k - 1 : $sub(k, 1);
function $table_insert(t, pos, v) {
  const e = $after1($length(t, "insert"));
  if (arguments.length === 2) {
    $setindex(t, e, pos, $L);
    return $0;
  }
  if (arguments.length !== 3) $err("wrong number of arguments to 'insert'");
  pos = $argpos(pos, 2, "insert");
  if (pos < 1 || pos > e) $badarg(2, "insert", "position out of bounds");
  if ($direct(t)) {
    if (pos === e) $setn(t, pos, v);
    else t.ᴀ.splice(pos, 0, v);
    return $0;
  }
  for (let i = e; i > pos;) {
    const to = i;
    $setindex(t, to, $index(t, i = $before1(i), $L), $L);
  }
  $setindex(t, pos, v, $L);
  return $0;
}
function $table_remove(t, pos) {
  const n = $length(t, "remove");
  if (arguments.length < 2) pos = n;
  else {
    pos = $argpos(pos, 2, "remove");
    const e = $after1(n);
    if (e !== pos && (pos < 1 || pos > e) && !(n === 0 && pos === 0)) $badarg(2, "remove", "position out of bounds");
  }
  if ($direct(t) && pos > 0 && pos <= n) {
    const a = t.ᴀ, v = pos === n ? a.pop() : a.splice(pos, 1)[0];
    $trim(a);
    return v;
  }
  const v = $index(t, pos, $L);
  while (pos < n) {
    const to = pos;
    $setindex(t, to, $index(t, pos = $after1(pos), $L), $L);
  }
  if (pos <= n || v !== undefined) $setindex(t, pos, undefined, $L);
  return v;
}
function $table_concat(t, sep, i, j) {
  const n = j === undefined ? $length(t, "concat") : ($argtab(t, 1, "concat"), $argpos(j, 4, "concat"));
  sep = sep === undefined ? "" : $argstr(sep, 2, "concat");
  i = i === undefined ? 1 : $argpos(i, 3, "concat");
  let s = "";
  if (i > n) return s;
  for (let k = i;; k = $after1(k)) {
    const v = t.ᴀ[k] ?? $index(t, k, $L);
    if (k > i) s += sep;
    if (typeof v === "string") s += v;
    else if ($isnum(v)) s += $nstr(v);
    else $err("invalid value (at index " + k + ") in table for 'concat'");
    if (k >= n) return s;
  }
}
function $table_unpack(t, i, j) {
  i = i === undefined ? 1 : $argpos(i, 2, "unpack");
  if (j === undefined) j = typeof t === "object" && t.ᴍ === $M0 && t.ᴀ !== undefined ? t.ᴀ.length - 1 : $len(t, $L);
  else j = $argpos(j, 3, "unpack");
  if (i > j) return $0;
  if (Number(j) - Number(i) >= 999999) $err("too many results to unpack");
  if (i >= 1 && t.ᴀ !== undefined && j < t.ᴀ.length && t.ᴍ === $M0) return t.ᴀ.slice(i, j + 1);
  const r = [];
  for (;; i = $after1(i)) {
    r.push($index(t, i, $L));
    if (i >= j) return r;
  }
}
function $table_pack(...list) {
  const t = $new();
  t.n = list.length;
  if (list.length > 0) {
    list.unshift(undefined);
    t.ᴀ = $trim(list);
  }
  return t;
}
function $table_move(a, f, e, t, b) {
  $argtab(a, 1, "move");
  f = $argpos(f, 2, "move");
  e = $argpos(e, 3, "move");
  t = $argpos(t, 4, "move");
  b = b === undefined ? a : $argtab(b, 5, "move");
  if (e < f) return b;
  const most = 9223372036854775807n;
  if (f <= 0 && BigInt(e) >= most + BigInt(f)) $badarg(3, "move", "too many elements to move");
  if (t > 0 && BigInt(t) + BigInt(e) - BigInt(f) > most) $badarg(4, "move", "destination wrap around");
  // Numbers stay exact as far as anyone waits for.
  const n = Number(BigInt(e) - BigInt(f));
  if (t > e || t <= f || a !== b) for (let i = 0; i <= n; i++) $setindex(b, $add(t, i), $index(a, $add(f, i), $L), $L);
  else {
    const end = $int64(BigInt(t) + BigInt(e) - BigInt(f));
    for (let i = 0; i <= n; i++) $setindex(b, $sub(end, i), $index(a, $sub(e, i), $L), $L);
  }
  return b;
}
const $less = (a, b) => typeof a === "number" && typeof b === "number" ? a < b : $lt(a, b, $L);
// Sorts by merging: `less` is asked only whether one element comes before
// another, so one that contradicts itself gives some order and not an error.
function $mergesort(a, less) {
  const n = a.length;
  for (let lo = 0; lo < n; lo += 8) {
    const hi = lo + 8 < n ? lo + 8 : n;
    for (let i = lo + 1; i < hi; i++) {
      const v = a[i];
      let j = i - 1;
      while (j >= lo && less(v, a[j])) {
        a[j + 1] = a[j];
        j--;
      }
      a[j + 1] = v;
    }
  }
  let from = a, to = new Array(n);
  for (let w = 8; w < n; w *= 2) {
    for (let lo = 0; lo < n; lo += 2 * w) {
      const mid = Math.min(lo + w, n), hi = Math.min(lo + 2 * w, n);
      let i = lo, j = mid, k = lo;
      if (j < hi && !less(from[j], from[j - 1])) j = hi, i = lo;
      else {
        while (i < mid && j < hi) to[k++] = less(from[j], from[i]) ? from[j++] : from[i++];
        while (i < mid) to[k++] = from[i++];
        while (j < hi) to[k++] = from[j++];
        continue;
      }
      for (; k < hi; k++) to[k] = from[k];
    }
    [from, to] = [to, from];
  }
  return from;
}
function $table_sort(t, cmp) {
  const n = $length(t, "sort");
  if (n < 2) return $0;
  if (n >= 0x7fffffff) $badarg(1, "sort", "array too big");
  if (cmp !== undefined && typeof cmp !== "function") $expected(2, "sort", "function", cmp);
  const direct = $direct(t);
  let list;
  if (direct) list = t.ᴀ.slice(1);
  else {
    list = [];
    for (let i = 1; i <= n; i++) list.push($index(t, i, $L));
  }
  if (cmp === undefined) {
    let numbers = true, strings = true;
    for (let i = 0; i < n; i++) {
      const y = typeof list[i];
      numbers &&= y === "number" && list[i] === list[i];
      strings &&= y === "string";
    }
    if (numbers) list.sort((x, y) => x - y);
    else if (strings) list.sort();
    else list = $mergesort(list, $less);
  } else {
    list = $mergesort(list, (x, y) => {
      let r = cmp(x, y);
      if (typeof r === "object") r = $1(r);
      return r !== undefined && r !== false;
    });
  }
  if (direct && $direct(t) && t.ᴀ.length === n + 1) {
    list.unshift(undefined);
    t.ᴀ = $trim(list);
  } else for (let i = 0; i < n; i++) $setindex(t, i + 1, list[i], $L);
  return $0;
}

// ---- math (§6.7) ----

function $real(v, name, s) {
  $L = s;
  return $raw($argnum(v, 1, name));
}
const $real1 = name => {
  const f = Math[name];
  return v => $bx(f($raw($argnum(v, 1, name))));
};
const $math_sqrt = $real1("sqrt"), $math_sin = $real1("sin"), $math_cos = $real1("cos"), $math_tan = $real1("tan");
const $math_asin = $real1("asin"), $math_acos = $real1("acos"), $math_exp = $real1("exp");
const $math_atan = (y, x) => $bx(Math.atan2($raw($argnum(y, 1, "atan")), x === undefined ? 1 : $raw($argnum(x, 2, "atan"))));
function $math_log(x, base) {
  x = $raw($argnum(x, 1, "log"));
  if (base === undefined) return $bx(Math.log(x));
  base = $raw($argnum(base, 2, "log"));
  return $bx(base === 2 ? Math.log2(x) : base === 10 ? Math.log10(x) : Math.log(x) / Math.log(base));
}
const $math_deg = x => $bx($raw($argnum(x, 1, "deg")) * (180 / Math.PI));
const $math_rad = x => $bx($raw($argnum(x, 1, "rad")) * (Math.PI / 180));
const $rounded = (name, f) => v => {
  const x = $argnum(v, 1, name);
  if ($isint(x)) return x;
  const n = f($raw(x));
  return $toint(n) ?? n;
};
const $math_floor = $rounded("floor", Math.floor), $math_ceil = $rounded("ceil", Math.ceil);
function $math_abs(v) {
  const x = $argnum(v, 1, "abs");
  return typeof x === "bigint" ? $int64(x < 0n ? -x : x) : typeof x === "number" ? Math.abs(x) : new $F(Math.abs(x.ɴ));
}
function $math_max(...list) {
  let r = list.length === 0 ? $badarg(1, "max", "value expected") : $argnum(list[0], 1, "max");
  for (let i = 1; i < list.length; i++) {
    const v = $argnum(list[i], i + 1, "max");
    if ($lt(r, v, $L)) r = v;
  }
  return r;
}
function $math_min(...list) {
  let r = list.length === 0 ? $badarg(1, "min", "value expected") : $argnum(list[0], 1, "min");
  for (let i = 1; i < list.length; i++) {
    const v = $argnum(list[i], i + 1, "min");
    if ($lt(v, r, $L)) r = v;
  }
  return r;
}
function $math_fmod(a, b) {
  const x = $argnum(a, 1, "fmod"), y = $argnum(b, 2, "fmod");
  if ($isint(x) && $isint(y)) {
    if (y === 0) $badarg(2, "fmod", "zero");
    return $int64(BigInt(x) % BigInt(y));
  }
  return $bx($raw(x) % $raw(y));
}
function $math_modf(v) {
  const x = $argnum(v, 1, "modf");
  if ($isint(x)) return [x, new $F(0)];
  const n = $raw(x);
  if (n === Infinity || n === -Infinity) return [n, new $F(0)];
  const i = Math.trunc(n);
  return [$bx(i), $bx(n - i)];
}
const $math_tointeger = v => {
  const n = typeof v === "string" ? $tonum(v) : $isnum(v) ? v : undefined;
  return n === undefined ? undefined : $toint(n);
};
const $math_type = function (v) {
  if (arguments.length === 0) $badarg(1, "type", "value expected");
  return $isint(v) ? "integer" : $isnum(v) ? "float" : undefined;
};
const $math_ult = (a, b) => BigInt.asUintN(64, BigInt($argbig(a, 1, "ult"))) < BigInt.asUintN(64, BigInt($argbig(b, 2, "ult")));

// xoshiro256**, as the reference implementation has it, in halves of 32 bits.
const $rs = new Int32Array(8); // low and high of each of the four words
let $rlo = 0, $rhi = 0;
function $draw() {
  const s = $rs;
  let lo = s[2], hi = s[3];
  // s[1] * 5, rotated left by 7, times 9
  let l = (lo >>> 0) * 5, h = Math.imul(hi, 5) + Math.floor(l / 4294967296) | 0;
  l |= 0;
  const l7 = l << 7 | h >>> 25, h7 = h << 7 | l >>> 25;
  const n = (l7 >>> 0) * 9;
  $rlo = n | 0;
  $rhi = Math.imul(h7, 9) + Math.floor(n / 4294967296) | 0;
  s[4] ^= s[0]; s[5] ^= s[1];
  s[6] ^= lo; s[7] ^= hi;
  s[2] ^= s[4]; s[3] ^= s[5];
  s[0] ^= s[6]; s[1] ^= s[7];
  s[4] ^= lo << 17;
  s[5] ^= hi << 17 | lo >>> 15;
  // rotated left by 45
  lo = s[6];
  hi = s[7];
  s[6] = hi << 13 | lo >>> 19;
  s[7] = lo << 13 | hi >>> 19;
}
function $seed(a, b) {
  a = BigInt.asUintN(64, a);
  b = BigInt.asUintN(64, b);
  $rs.set([Number(a & 0xffffffffn) | 0, Number(a >> 32n) | 0, 255, 0, Number(b & 0xffffffffn) | 0, Number(b >> 32n) | 0, 0, 0]);
  for (let i = 0; i < 16; i++) $draw();
}
function $random() {
  $draw();
  return (($rhi >>> 0) * 2097152 + ($rlo >>> 11)) / 9007199254740992;
}
function $math_random(a, b) {
  if (arguments.length === 0) return $bx($random());
  let low = 1, up = a;
  if (arguments.length > 2) $err("wrong number of arguments");
  if (arguments.length === 2) {
    low = $argbig(a, 1, "random");
    up = $argbig(b, 2, "random");
  } else {
    up = $argbig(a, 1, "random");
    if (up === 0) {
      $draw();
      return $int64(BigInt($rhi) << 32n | BigInt($rlo >>> 0));
    }
  }
  if (low > up) $badarg(arguments.length, "random", "interval is empty");
  $draw();
  if (typeof low === "number" && typeof up === "number" && up - low < 4294967296) {
    const n = up - low;
    let lim = n;
    lim |= lim >>> 1; lim |= lim >>> 2; lim |= lim >>> 4; lim |= lim >>> 8; lim |= lim >>> 16;
    let r = ($rlo & lim) >>> 0;
    while (r > n) {
      $draw();
      r = ($rlo & lim) >>> 0;
    }
    return low + r;
  }
  const n = BigInt.asUintN(64, BigInt(up) - BigInt(low)), lim = (1n << BigInt(n.toString(2).length)) - 1n;
  const bits = () => BigInt.asUintN(64, BigInt($rhi) << 32n | BigInt($rlo >>> 0)) & lim;
  let r = bits();
  while (r > n) {
    $draw();
    r = bits();
  }
  return $int64(BigInt(low) + r);
}
function $math_randomseed(a, b) {
  let i, j = 0;
  if (arguments.length === 0) i = $native(21);
  else {
    const n = $argnum(a, 1, "randomseed");
    i = $toint(n) ?? Math.trunc($raw(n) * 1e6 % 1e15);
    if (i !== i) i = 0;
    if (b !== undefined) j = $argbig(b, 2, "randomseed");
  }
  $seed(BigInt(i), BigInt(j));
  return [i, j];
}

// ---- os (§6.9) ----

const $path = p => p.includes("\0") ? "" : p;
const $os_clock = () => $bx($native(16));
const $os_time = t => {
  if (t === undefined) return Math.floor(Date.now() / 1000);
  $argtab(t, 1, "time");
  const field = (k, or) => {
    const v = $index(t, k, $L);
    if (v === undefined) return or === undefined ? $err("field '" + k + "' missing in date table") : or;
    const n = $asnum(v), i = n === undefined ? undefined : $toint(n);
    if (i === undefined) $err("field '" + k + "' is not an integer");
    if (typeof i !== "number" || i > 2147483647 || i < -2147483648) $err("field '" + k + "' is out-of-bound");
    return i;
  };
  const year = field("year"), month = field("month"), day = field("day");
  const r = $native(17, year - 1900, month - 1, day, field("hour", 12), field("min", 0), field("sec", 0),
    t.isdst === undefined ? -1 : t.isdst ? 1 : 0);
  if (r === undefined) $err("time result cannot be represented in this installation");
  $datefields(t, r[1], true);
  return r[0];
};
function $datefields(t, f, local) {
  t.year = f[5] + 1900; t.month = f[4] + 1; t.day = f[3];
  t.hour = f[2]; t.min = f[1]; t.sec = f[0];
  t.yday = f[7] + 1; t.wday = f[6] + 1;
  if (f[8] >= 0) t.isdst = f[8] > 0;
  return t;
}
function $os_date(format, time) {
  format = format === undefined ? "%c" : $argstr(format, 1, "date");
  time = time === undefined ? Math.floor(Date.now() / 1000) : $argint(time, 2, "date");
  const utc = format[0] === "!";
  if (utc) format = format.slice(1);
  if (format.startsWith("*t")) {
    const f = $native(19, "", time, utc);
    if (f === undefined) $err("date result cannot be represented in this installation");
    return $datefields($new(), f, !utc);
  }
  for (const m of format.matchAll(/%(E[cCxXyY]|O[deHImMSuUVwWy]|[^])?/g)) {
    if (m[1] === undefined || (m[1].length === 1 && !"aAbBcCdDeFgGhHIjmMnprRStTuUVwWxXyYzZ%".includes(m[1]))) {
      $badarg(1, "date", "invalid conversion specifier '" + format.slice(m.index) + "'");
    }
  }
  return $native(19, format, time, utc) ?? $err("date result cannot be represented in this installation");
}
const $os_difftime = (a, b) => $bx($raw($argnum(a, 1, "difftime")) - $raw($argnum(b, 2, "difftime")));
const $os_getenv = name => $native(15, $argstr(name, 1, "getenv"));
function $os_exit(code) {
  throw new $Exit(code === undefined || code === true ? 0 : code === false ? 1 : $argint(code, 1, "exit"));
}
// [message, number] of a failed file operation, as the library gives it.
const $failed = (r, path) => [undefined, (path === undefined ? "" : path + ": ") + r[0], r[1]];
const $done = (r, path) => r === true ? true : $failed(r, path);
const $os_remove = path => $done($native(12, $path(path = $argstr(path, 1, "remove"))), path);
const $os_rename = (a, b) => $done($native(13, $path(a = $argstr(a, 1, "rename")), $path($argstr(b, 2, "rename"))), a);
const $os_tmpname = () => $native(14) ?? $err("unable to generate a unique filename");
const $os_setlocale = l => l === undefined || l === "" || l === "C" || l === "POSIX" ? "C" : undefined;
const $os_execute = c => c === undefined ? false : $err("unsupported: os.execute");

// ---- io (§6.8) ----

const $filemeta = $new();
// A file as Lua sees it; `ʟ` is the runtime's part.
class $File {
  constructor(id) {
    this.ᴋ = "userdata";
    this.ᴍ = $record($filemeta, 0);
    this.ʟ = { self: this, id, open: true };
  }
}
const $showfile = f => f.ʟ.open ? "file (" + $address(f) + ")" : "file (closed)";
const $stdin = new $File(0).ʟ, $stdout = new $File(1).ʟ, $stderr = new $File(2).ʟ;
let $input = $stdin, $output = $stdout;
const $argfile = (f, name) => {
  if (!(f instanceof $File)) $expected(1, name, "FILE*", f);
  if (!f.ʟ.open) $err("attempt to use a closed file");
  return f.ʟ;
};
function $fwrite(f, list, first) {
  let s = "";
  for (let i = 0; i < list.length; i++) {
    const v = list[i];
    s += typeof v === "string" ? v : $isnum(v) ? $nstr(v) : $expected(i + first, "write", "string", v);
  }
  if (f === $stdout) {
    $write(s);
    return f.self;
  }
  if (f === $stderr) $flush();
  const r = $native(7, f.id, s);
  return r === true ? f.self : $failed(r);
}
const $io_write = (...list) => $output.open ? $fwrite($output, list, 1) : $err("default output file is closed");
function $freadone(f, format) {
  if ($isnum(format)) {
    const n = $argint(format, 2, "read");
    return $native(3, f.id, n);
  }
  switch ($argstr(format, 2, "read").replace(/^\*/, "")[0]) {
    case "l": return $native(4, f.id, false);
    case "L": return $native(4, f.id, true);
    case "a": return $native(3, f.id, -1) ?? "";
    case "n": {
      const s = $native(6, f.id);
      return s === undefined ? undefined : $tonum(s);
    }
  }
  $badarg(2, "read", "invalid format");
}
function $fread(f, formats) {
  if (f === $stdin) $flush();
  if (formats.length === 0) return $freaderr($native(4, f.id, false));
  if (formats.length === 1) return $freaderr($freadone(f, formats[0]));
  const r = [];
  for (const x of formats) {
    const v = $freadone(f, x);
    r.push(v);
    if (v === undefined || $isArray(v)) break;
  }
  return r;
}
const $freaderr = v => $isArray(v) ? $failed(v) : v;
const $io_read = (...formats) => $input.open ? $fread($input, formats) : $err("default input file is closed");
function $flines(f, formats, close) {
  return () => {
    if (!f.open) $err("file is already closed");
    const r = $fread(f, formats);
    if ($1(r) === undefined) {
      if ($isArray(r) && r.length === 3 && r[1] !== undefined) $err(r[1]);
      if (close) $fclose(f);
    }
    return r;
  };
}
function $fclose(f) {
  if (f.id <= 2) $flush();
  f.open = false;
  return $done($native(9, f.id));
}
const $openfile = (path, mode) => {
  const r = $native(2, $path(path), mode);
  return $isArray(r) ? $failed(r, path) : new $File(r);
};
function $io_open(path, mode) {
  path = $argstr(path, 1, "open");
  mode = mode === undefined ? "r" : $argstr(mode, 2, "open");
  if (!/^[rwa]\+?b?$/.test(mode)) $badarg(2, "open", "invalid mode");
  return $openfile(path, mode);
}
const $io_std = (get, set, mode, name) => f => {
  if (f === undefined) return get().self;
  if (typeof f === "string") {
    f = $openfile(f, mode);
    if ($isArray(f)) $err("cannot open file '" + f[1].replace(/: (?=[^:]*$)/, "' (") + ")");
  }
  set($argfile(f, name));
  return f;
};
const $io_lib = {
  open: $io_open,
  write: $io_write,
  read: $io_read,
  close: f => $fclose(f === undefined ? $output : $argfile(f, "close")),
  input: $io_std(() => $input, f => { $input = f; }, "r", "input"),
  output: $io_std(() => $output, f => { $output = f; }, "w", "output"),
  lines(path, ...formats) {
    if (path === undefined) return $flines($input, formats, false);
    const f = $openfile($argstr(path, 1, "lines"), "r");
    // The file is also the value that a loop closes.
    return $isArray(f) ? $err(f[1]) : [$flines(f.ʟ, formats, true), undefined, undefined, f];
  },
  type: f => f instanceof $File ? (f.ʟ.open ? "file" : "closed file") : undefined,
  tmpfile() {
    const path = $os_tmpname();
    return $openfile(path, "w+");
  },
  popen: () => $err("'popen' not supported"),
};
const $file_lib = {
  write: (f, ...list) => $fwrite($argfile(f, "write"), list, 2),
  read: (f, ...formats) => $fread($argfile(f, "read"), formats),
  lines: (f, ...formats) => $flines($argfile(f, "lines"), formats, false),
  close: f => $fclose($argfile(f, "close")),
  flush: f => {
    f = $argfile(f, "flush");
    if (f.id === 1) $flush();
    const r = $native(10, f.id);
    return r === true ? f.self : $failed(r);
  },
  seek(f, whence, offset) {
    f = $argfile(f, "seek");
    whence = whence === undefined ? "cur" : $argstr(whence, 2, "seek");
    const i = ["set", "cur", "end"].indexOf(whence);
    if (i < 0) $badarg(2, "seek", "invalid option '" + whence + "'");
    if (f.id === 1) $flush();
    const r = $native(8, f.id, i, $optint(offset, 3, 0, "seek"));
    return $isArray(r) ? $failed(r) : r;
  },
  setvbuf(f, mode) {
    f = $argfile(f, "setvbuf");
    mode = $argstr(mode, 2, "setvbuf");
    if (!["no", "full", "line"].includes(mode)) $badarg(2, "setvbuf", "invalid option '" + mode + "'");
    if (f === $stdout) {
      $flush();
      $buffer = mode;
    }
    return true;
  },
};
$io_lib.flush = () => $file_lib.flush($output.self);

// ---- coroutine (§6.2) ----

// As with files, `ʟ` is the runtime's part of what Lua sees.
class $Thread {
  constructor(f, status) {
    this.ᴋ = "thread";
    this.ʟ = { self: this, f, it: null, status, failed: false, error: undefined };
  }
}
const $main_thread = new $Thread(null, "running").ʟ;
const $argthread = (co, name) => co instanceof $Thread ? co.ʟ : $expected(1, name, "coroutine", co);
const $coroutine_create = f => new $Thread($argfun(f, 1, "create"), "suspended");

// Runs `co` to its next yield or its end. Gives what a call would.
function $resume(co, args) {
  const from = $running, driven = $driven;
  $driven = false;
  (from ?? $main_thread).status = "normal";
  $running = co;
  co.status = "running";
  try {
    let r;
    if (co.it === null) {
      if (co.f.ɢ === undefined) {
        r = co.f(...args);
        co.status = "dead";
        return r;
      }
      co.it = co.f.ɢ(...args);
      r = co.it.next();
    } else r = co.it.next(args.length === 1 ? args[0] : args);
    co.status = r.done ? "dead" : "suspended";
    return r.value;
  } catch (e) {
    co.status = "dead";
    co.failed = true;
    throw co.error = $caught(e);
  } finally {
    $running = from;
    $driven = driven;
    (from ?? $main_thread).status = "running";
  }
}
const $unready = co => "cannot resume " + (co.status === "dead" ? "dead" : "non-suspended") + " coroutine";
function $coroutine_resume(co, ...args) {
  co = $argthread(co, "resume");
  if (co.status !== "suspended") return [false, $unready(co)];
  try {
    const r = $resume(co, args);
    return $isArray(r) ? [true, ...r] : [true, r];
  } catch (e) {
    return [false, $caught(e)];
  }
}
function $coroutine_wrap(f) {
  const co = new $Thread($argfun(f, 1, "wrap"), "suspended").ʟ;
  return (...args) => {
    const at = $L;
    if (co.status !== "suspended") $throw(at, $unready(co));
    try {
      return $resume(co, args);
    } catch (e) {
      e = $caught(e);
      throw typeof e === "string" ? $where(at) + e : e;
    }
  };
}
const $coroutine_yield = () => { throw $nosuspend(); };
$coroutine_yield.ɢ = function* (...list) {
  return yield list.length === 1 ? list[0] : list;
};
const $coroutine_status = co => $argthread(co, "status").status;
const $coroutine_running = () => [($running ?? $main_thread).self, $running === null];
// A function that is not suspended with its caller cannot yield.
const $coroutine_isyieldable = co => co !== undefined && !["running", "normal"].includes($argthread(co, "isyieldable").status);
$coroutine_isyieldable.ɢ = function* (co) {
  return $running !== null && !$driven && (co === undefined || $argthread(co, "isyieldable") !== $main_thread);
};
function $coroutine_close(co) {
  co = $argthread(co, "close");
  if (co.status !== "suspended" && co.status !== "dead") $err("cannot close a " + co.status + " coroutine");
  const failed = co.failed;
  co.failed = false;
  if (co.status === "suspended") {
    const from = $running, driven = $driven;
    (from ?? $main_thread).status = "normal";
    $running = co;
    $driven = true;
    co.status = "running";
    try {
      let r = co.it?.return($0);
      while (r !== undefined && !r.done) r = co.it.throw($nosuspend());
    } catch (e) {
      return [false, $caught(e)];
    } finally {
      co.status = "dead";
      $running = from;
      $driven = driven;
      (from ?? $main_thread).status = "running";
    }
  }
  return failed ? [false, co.error] : true;
}

// ---- debug (§6.10) ----

const $nodebug = name => () => $err("unsupported: debug." + name);
const $debug_lib = {
  // There is no record of the calls that led here.
  traceback(message, level) {
    if (message instanceof $Thread) message = level;
    if (message !== undefined && typeof message !== "string" && !$isnum(message)) return message;
    return (message === undefined ? "" : $tostring(message) + "\n") + "stack traceback:\n\t[C]: in ?";
  },
  getinfo(f, what) {
    const t = $new();
    if (typeof f === "function") {
      t.func = f;
      t.what = "Lua";
      t.source = "=?";
      t.short_src = "?";
      t.currentline = -1;
      t.linedefined = -1;
      t.nups = 0;
      return t;
    }
    const level = $argint(f, 1, "getinfo");
    if (level < 0 || level > 200) return undefined;
    // Only the caller of getinfo has a known place.
    const [name, line] = level === 1 ? $site($L) : ["?", "-1"];
    t.what = "Lua";
    t.source = "@" + name;
    t.short_src = name;
    t.currentline = Number(line);
    t.namewhat = "";
    return t;
  },
  getmetatable: v => typeof v === "string" ? $SM : typeof v === "object" ? v.ᴍ?.ᴛ : undefined,
  setmetatable(v, mt) {
    if (typeof v !== "object" || v.ᴀ === undefined) $err("unsupported: debug.setmetatable of a " + $type(v));
    v.ᴍ = $record(mt, $L);
    return v;
  },
  gethook: () => $0,
  setcstacklimit: () => 200,
};
for (const n of ["debug", "getlocal", "getregistry", "getupvalue", "getuservalue", "sethook", "setlocal", "setupvalue",
  "setuservalue", "upvalueid", "upvaluejoin"]) $debug_lib[n] = $nodebug(n);

// ---- the global table ----

const $GT = $new();
function $library(t, list) {
  for (const k in list) $sets(t, k, list[k]);
  return t;
}
$library($S, {
  byte: $string_byte, char: $string_char, dump: $string_dump, find: $string_find, format: $string_format,
  gmatch: $string_gmatch, gsub: $string_gsub, len: $string_len, lower: $string_lower, match: $string_match,
  pack: $string_pack, packsize: $string_packsize, rep: $string_rep, reverse: $string_reverse, sub: $string_sub,
  unpack: $string_unpack, upper: $string_upper,
});
$library($filemeta, { __index: $library($new(), $file_lib), __name: "FILE*", __close: f => { if (f.ʟ.open) $fclose(f.ʟ); } });
$record($filemeta, 0);
const $G_package = $library($new(), {
  config: "/\n;\n?\n!\n-\n", cpath: "", loaded: $new(), preload: $new(), searchpath: $searchpath,
  path: $native(15, "LUA_PATH_5_4") ?? $native(15, "LUA_PATH") ?? "./?.lua;./?/init.lua",
  loadlib: () => $err("unsupported: package.loadlib"),
});
const $io_table = $library($new(), $io_lib);
$library($io_table, { stdin: $stdin.self, stdout: $stdout.self, stderr: $stderr.self });
const $libraries = {
  string: $S,
  table: $library($new(), {
    concat: $table_concat, insert: $table_insert, move: $table_move, pack: $table_pack, remove: $table_remove,
    sort: $table_sort, unpack: $table_unpack,
  }),
  math: $library($new(), {
    abs: $math_abs, acos: $math_acos, asin: $math_asin, atan: $math_atan, ceil: $math_ceil, cos: $math_cos,
    deg: $math_deg, exp: $math_exp, floor: $math_floor, fmod: $math_fmod, huge: Infinity, log: $math_log,
    max: $math_max, maxinteger: 9223372036854775807n, min: $math_min, mininteger: -9223372036854775808n,
    modf: $math_modf, pi: Math.PI, rad: $math_rad, random: $math_random, randomseed: $math_randomseed,
    sin: $math_sin, sqrt: $math_sqrt, tan: $math_tan, tointeger: $math_tointeger, type: $math_type, ult: $math_ult,
  }),
  os: $library($new(), {
    clock: $os_clock, date: $os_date, difftime: $os_difftime, execute: $os_execute, exit: $os_exit,
    getenv: $os_getenv, remove: $os_remove, rename: $os_rename, setlocale: $os_setlocale, time: $os_time,
    tmpname: $os_tmpname,
  }),
  io: $io_table,
  coroutine: $library($new(), {
    close: $coroutine_close, create: $coroutine_create, isyieldable: $coroutine_isyieldable,
    resume: $coroutine_resume, running: $coroutine_running, status: $coroutine_status, wrap: $coroutine_wrap,
    yield: $coroutine_yield,
  }),
  utf8: $library($new(), {
    char: $utf8_char, charpattern: "[\0-\x7f\xc2-\xfd][\x80-\xbf]*", codepoint: $utf8_codepoint, codes: $utf8_codes,
    len: $utf8_len, offset: $utf8_offset,
  }),
  debug: $library($new(), $debug_lib),
  package: $G_package,
};
const $G = $GT;
$library($GT, $libraries);
$library($GT, {
  _VERSION: "Lua 5.4", _G: $GT, assert: $assert, collectgarbage: $collectgarbage, dofile: $dofile, error: $error,
  getmetatable: $getmetatable, ipairs: $ipairs, load: $load, loadfile: $loadfile, next: $next, pairs: $pairs,
  pcall: $pcall, print: $print, rawequal: $rawequal, rawget: $rawget, rawlen: $rawlen, rawset: $rawset,
  require: $require, select: $select, setmetatable: $setmetatable, tonumber: $tonumber, tostring: $tostring,
  type: function (v) { return arguments.length === 0 ? $badarg(1, "type", "value expected") : $type(v); },
  warn: $warn, xpcall: $xpcall,
});
$library($G_package.loaded, $libraries);
$G_package.loaded._G = $GT;
$seed(BigInt($native(21)), 0n);

// Runs a program. `make` gives its main function for a global table.
function $start_program(make = (0, eval)($native(24))) {
  const args = $native(22), arg = $new();
  for (let i = 0; i < args.length; i++) $setn(arg, i, args[i]);
  $GT.arg = arg;
  let code = 0, message;
  try {
    make($GT)(...args.slice(1));
  } catch (e) {
    if (e instanceof $Exit) code = e.code;
    else {
      code = 1;
      e = $caught(e);
      try {
        message = typeof e === "string" || $isnum(e) || $event(e, "__tostring") !== undefined ? $tostring(e)
          : "(error object is a " + $type(e) + " value)";
      } catch (x) {
        message = "error in error handling";
      }
    }
  }
  $flush();
  $native(23, code, message);
}
