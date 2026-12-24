// Slices, trims, changes of case and searches of strings of every kind, in
// loops hot enough to be compiled, against the same methods written out by
// code units. Results are kept across calls, so a shared one that changed
// would be seen.
const subjects = [
  "", "a", "ab", "42", "07 is a number", "the quick brown fox jumps over the lazy dog",
  '<div class="content main">The quick brown fox jumps over the lazy dog and runs away</div>',
  "abcabcabcabcabcabcabcabcabcabcabcabcabcabcabcabc", "x".repeat(300) + "needle" + "y".repeat(40),
  "é", "éa", "naïve café, déjà vu: the quick brown fox", "plain text first, then ünïcödé and plain again at the end",
  "日本語のテキスト", "mixed 日本 text with 語 inside and a long ascii tail to follow it",
  "😀", "a😀b", "smile 😀 and 😃 again 😀 end", "😀😀😀😀", "lone \ud83d half", "\ude00tail", "a\ud83d", "\ud83d\ud83d\ude00\ude00",
  "  spaces  ", "\t\n tabs \r\n", "    ", " \u00a0nbsp\u00a0 ", "MiXeD CaSe TeXt", "ALREADY UPPER", "already lower", "Straße İstanbul",
];
const needles = ["", "a", "ab", "abc", "fox", "the", "content main", "needle", "quick brown fox jumps over the lazy dog", "é", "ï", "語", "日本", "😀", "\ud83d", "\ude00", "\ude00 and", "zzz", " ", "42"];
const rope = (s) => { let r = ""; const k = Math.max(1, s.length >> 2); for (let i = 0; i < s.length; i += k) r += s.slice(i, i + k); return r; };
const units = (s, a, b) => { let r = ""; for (let i = a; i < b; i++) r += String.fromCharCode(s.charCodeAt(i)); return r; };
const clamp = (v, n) => Math.min(Math.max(v, 0), n);
const at = (s, n, i) => { if (i < 0 || i + n.length > s.length) return false; for (let k = 0; k < n.length; k++) if (s.charCodeAt(i + k) !== n.charCodeAt(k)) return false; return true; };
const ref = {
  slice(s, a, b = s.length) { const n = s.length; a = a < 0 ? Math.max(a + n, 0) : Math.min(a, n); b = b < 0 ? Math.max(b + n, 0) : Math.min(b, n); return a < b ? units(s, a, b) : ""; },
  substring(s, a, b = s.length) { a = clamp(a, s.length); b = clamp(b, s.length); return units(s, Math.min(a, b), Math.max(a, b)); },
  indexOf(s, n, p = 0) { for (let i = clamp(p, s.length); i + n.length <= s.length; i++) if (at(s, n, i)) return i; return -1; },
  lastIndexOf(s, n, p = Infinity) { for (let i = Math.min(clamp(p, s.length), s.length - n.length); i >= 0; i--) if (at(s, n, i)) return i; return -1; },
  includes(s, n, p = 0) { return ref.indexOf(s, n, p) >= 0; },
  startsWith(s, n, p = 0) { return at(s, n, clamp(p, s.length)); },
  endsWith(s, n, p = Infinity) { return at(s, n, clamp(p, s.length) - n.length); },
};
let bad = 0, sum = 0, checks = 0;
const kept = [];
function check(what, got, want) {
  checks++;
  if (got !== want && bad++ < 20) console.log("WRONG", what, JSON.stringify(got), JSON.stringify(want));
  sum = (sum * 31 + (typeof got === "string" ? got.length * 7 + (got.charCodeAt(got.length >> 1) || 1) : Number(got))) | 0;
}
function slices(s, name, points) {
  for (const a of points) {
    const one = s.slice(a), two = s.substring(a);
    check("slice", one, ref.slice(s, a)); check("substring", two, ref.substring(s, a));
    for (const b of points) {
      const x = s.slice(a, b), y = s.substring(a, b);
      check("slice", x, ref.slice(s, a, b)); check("substring", y, ref.substring(s, a, b));
      if (kept.length < 3000) kept.push([x, ref.slice(s, a, b)]);
    }
  }
}
function searches(s, n, points) {
  check("indexOf", s.indexOf(n), ref.indexOf(s, n)); check("lastIndexOf", s.lastIndexOf(n), ref.lastIndexOf(s, n));
  check("includes", s.includes(n), ref.includes(s, n)); check("startsWith", s.startsWith(n), ref.startsWith(s, n)); check("endsWith", s.endsWith(n), ref.endsWith(s, n));
  check("indexOf undefined", s.indexOf(n, undefined), ref.indexOf(s, n)); check("endsWith undefined", s.endsWith(n, undefined), ref.endsWith(s, n)); check("lastIndexOf undefined", s.lastIndexOf(n, undefined), ref.lastIndexOf(s, n));
  for (const p of points) {
    check("indexOf at", s.indexOf(n, p), ref.indexOf(s, n, p)); check("lastIndexOf at", s.lastIndexOf(n, p), ref.lastIndexOf(s, n, p));
    check("includes at", s.includes(n, p), ref.includes(s, n, p)); check("startsWith at", s.startsWith(n, p), ref.startsWith(s, n, p)); check("endsWith at", s.endsWith(n, p), ref.endsWith(s, n, p));
  }
}
for (const flat of subjects) {
  const n = flat.length;
  const points = [...new Set([-n - 1, -9, -2, -1, 0, 1, 2, 3, 5, 9, 17, 26, n >> 1, n - 3, n - 1, n, n + 4])];
  for (const s of [flat, rope(flat)]) {
    slices(s, "", points);
    for (const needle of needles) searches(s, needle, points);
    for (const needle of needles) searches(rope(flat), needle, [1, n >> 1]);
  }
}
for (const [x, want] of kept) check("kept", x, want);
console.log("checked", checks, "wrong", bad, "sum", sum);

// Trims and changes of case.
{
  let out = "";
  for (let r = 0; r < 60; r++) {
    out = "";
    for (const s of subjects) out += JSON.stringify([s.trim(), s.trimStart(), s.trimEnd(), s.toUpperCase(), s.toLowerCase()].map((t) => t.length + t.slice(0, 3) + t.slice(-3)));
  }
  let h = 0; for (let i = 0; i < out.length; i++) h = (h * 33 + out.charCodeAt(i)) | 0;
  console.log("text", out.length, h, JSON.stringify("\t\u00a0 a b \ufeff\n".trim()), JSON.stringify("\u0085x\u0085".trim()));
}
// A result that is extended in place must not change the one handed out before.
{
  const s = "an identifier_name and some more text", seen = [];
  for (let i = 0; i < 400; i++) { let t = s.slice(3, 18); if (i & 1) t += i; seen.push(t); let u = s.slice(3, 40).trim(); u += "!"; seen.push(u); }
  console.log("shared", new Set(seen).size, seen[798], seen[0], seen[799]);
}
// Arguments the direct path leaves alone, and methods replaced by the program.
{
  const s = "some text to look in", log = [];
  const pos = { valueOf() { log.push("pos"); return 5; } }, str = { toString() { log.push("str"); return "t"; } };
  let t = 0;
  for (let i = 0; i < 300; i++) t += s.indexOf("t", 5.7) + s.indexOf("t", "5") + s.indexOf("t", NaN) + s.lastIndexOf("t", NaN) + s.slice("2", null).length + s.slice(1.5, 9.9).length + (s.startsWith("t", true) ? 1 : 0) + s.indexOf(undefined) + s.indexOf("t", null) + s.indexOf("t", Infinity) + s.indexOf("t", -Infinity);
  console.log("converted", t, s.indexOf(str, pos), s.slice(pos), log.join());
  const fail = (f) => { try { return f(); } catch (e) { return e.constructor.name; } };
  console.log(fail(() => s.startsWith(/a/)), fail(() => s.includes(/a/, 1)), fail(() => s.indexOf(Symbol())), fail(() => s.slice(1n)), fail(() => "x".startsWith.call(null, "x")));
  const run = () => { let r = 0; for (let i = 0; i < 300; i++) r += s.slice(2, 6).length + s.indexOf("t", 6) + (s.startsWith("text", 5) ? 1 : 0) + s.trim().length; return r; };
  const before = run();
  const { slice, indexOf, startsWith, trim } = String.prototype;
  String.prototype.slice = function () { return "xy"; }; const a = run();
  String.prototype.indexOf = () => 1000; const b = run();
  String.prototype.startsWith = () => false; String.prototype.trim = function () { return [1, 2, 3]; }; const c = run();
  Object.assign(String.prototype, { slice, indexOf, startsWith, trim });
  console.log("replaced", before, a, b, c, run());
}
// Many arguments, of functions and of what the engine calls for them.
{
  const f0 = (...xs) => xs.length + xs.reduce((a, b) => a + b, 0), f8 = (a, b, c, d, e, f, g, h) => a - b + c * 2 - d + e * 3 - f + g * 4 - (h ?? 100);
  let s = 0;
  for (let i = 0; i < 400; i++) { s += f0() + f0(i) + f0(i, 1) + f0(i, 1, 2) + f0(i, 1, 2, 3, 4, 5, 6, 7, 8, 9); s += f8(i, 1, 2, 3, 4, 5, 6, 7) + f8(i, 1, 2, 3, 4, 5, 6) + Math.max(i, 1, 2, 3, 4, 5) + "a".concat(i, 1, 2, 3).length + [].concat(i, [1], 2).length + String.fromCharCode(65, 66, 67, 68).length; }
  console.log("arguments", s);
}
