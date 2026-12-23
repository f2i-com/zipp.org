// Parameters that held whole numbers when their function was compiled, then something else.
const errs = [];
const eq = (w, a, b) => { if (!Object.is(a, b) && errs.length < 20) errs.push(w + ": " + String(a) + " not " + String(b)); };
const odd = [0.5, -0, NaN, Infinity, -Infinity, 2147483647, -2147483648, 2147483648, 4294967296, 1e300, undefined, null, true, "7", "x", 12n,
  { valueOf() { return 3; } }, [4], [], () => 1];
const run = (f, args) => { try { return f(...args); } catch (e) { return e.constructor.name; } };
// Each function, a slow copy of it that is never compiled, and what warms it.
const shapes = [
  ["add", "(a, b) => a + b", 2], ["sub", "(a, b) => a - b", 2], ["mul", "(a, b) => a * b", 2], ["mod", "(a, b) => a % b", 2],
  ["cmp", "(a, b) => (a < b ? 1 : 0) + (a <= b ? 2 : 0) + (a > b ? 4 : 0) + (a >= b ? 8 : 0)", 2],
  ["eq", "(a, b) => (a === b ? 1 : 0) + (a == b ? 2 : 0) + (a !== b ? 4 : 0)", 2],
  ["bits", "(a, b) => (a & b) + (a | b) * 3 + (a ^ b) - (a << 1) + (a >> 1) + (a >>> 3)", 2],
  ["unary", "(a) => [-a, +a, ~a, !a, a++, a--, ++a, --a].map(String).join()", 1],
  ["neg", "(a) => -a", 1], ["back", "(a) => a", 1], ["type", "(a) => typeof a", 1], ["div", "(a, b) => a / b", 2],
  ["incr", "(a) => { a++; return a; }", 1], ["decr", "(a) => { a -= 1; return a; }", 1], ["text", "(a, b) => a + '|' + b", 2],
  ["count", "(n) => { let s = 0; for (let i = 0; i < n && i < 50; i++) s += i; return s; }", 1],
  ["count from", "(a, n) => { let s = 0; for (let i = a; i < n; i++) { s += i; if (s > 1e6 || s < -1e6) break; } return s; }", 2],
  ["count down", "(n) => { let s = 0, k = 0; while (n > 0 && k++ < 50) { s += n; n -= 1; } return s; }", 1],
  ["phi", "(a, b) => { let x = a; if (b > 2) x = a + b; else if (b < 0) x = b; return x; }", 2],
  ["reassigned", "(a, b) => { if (a > b) a = 'big'; return a + b; }", 2],
  ["imul", "(a, b) => Math.imul(a, b) + Math.max(a, b)", 2], ["clz", "(a) => Math.clz32(a)", 1],
  ["index", "(a, b) => [10, 20, 30, 40][a] + [1, 2, 3, 4][b & 3]", 2],
  ["char", "(a) => 'abcdef'.charCodeAt(a) + 'abcdef'[a]", 1],
  ["args", "function (a, b) { return arguments.length + a + b; }", 2],
  ["default", "(a, b = a + 1) => a * b", 2],
  ["overflow", "(a, b) => a + b + a + b + a + b", 2],
  ["closure", "(a, b) => { const f = () => a + b; a += 1; return f(); }", 2],
];
const make = (src) => (0, eval)("(" + src + ")");
for (const [name, src, n] of shapes) {
  for (let round = 0; round < 3; round++) {
    const f = make(src), slow = (args) => run(make(src), args);
    const call = make(n === 1 ? "(f, a) => f(a)" : "(f, a, b) => f(a, b)");
    for (let i = 0; i < 2500; i++) call(f, i % 7, (i % 5) - 1);
    for (const a of odd) for (const b of n === 1 ? [0] : round ? [1, a] : odd)
      { const args = [a, b].slice(0, n); eq(name + " " + typeof a + " " + typeof b, run(call, [f, ...args]), slow(args)); }
    eq(name + " missing", run(f, []), slow([]));
    for (let i = 0; i < 2500; i++) call(f, i % 7 + (round & 1) / 2, (i % 5) - 1);
    eq(name + " whole again", run(call, [f, 3, 2]), slow([3, 2].slice(0, n)));
  }
}
// Declared functions, which call one another and themselves.
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
function gcd(a, b) { return b === 0 ? a : gcd(b, a % b); }
function ack(m, n) { return m === 0 ? n + 1 : n === 0 ? ack(m - 1, 1) : ack(m - 1, ack(m, n - 1)); }
function isEven(n) { return n === 0 ? true : isOdd(n - 1); }
function isOdd(n) { return n === 0 ? false : isEven(n - 1); }
function pow(b, e) { return e === 0 ? 1 : e % 2 ? b * pow(b, e - 1) : pow(b * b, e / 2); }
function steps(n) { let k = 0; while (n !== 1) { n = n % 2 === 0 ? n / 2 : 3 * n + 1; k++; } return k; }
function sumTo(n, acc) { return n <= 0 ? acc : sumTo(n - 1, acc + n); }
function hanoi(n, a, b, c) { return n === 0 ? 0 : hanoi(n - 1, a, c, b) + 1 + hanoi(n - 1, c, b, a); }
for (let i = 0; i < 400; i++) {
  eq("fib", fib(10), 55); eq("gcd", gcd(1071, 462), 21); eq("ack", ack(2, 3), 9); eq("even", isEven(20), true);
  eq("pow", pow(3, 13), 1594323); eq("steps", steps(27), 111); eq("sumTo", sumTo(20, 0), 210); eq("hanoi", hanoi(5, 1, 2, 3), 31);
}
eq("fib of a half", fib(6.5), fib(5.5) + fib(4.5)); eq("fib small half", fib(1.5), 1.5);
eq("gcd of halves", gcd(7.5, 2.5), 2.5); eq("gcd -0", gcd(-0, 5), 5); eq("gcd to -0", 1 / gcd(-4, 0), -0.25); eq("mod -0", 1 / (gcd(0, -4)), -0.25);
eq("pow of a half", pow(0.5, 9), 1 / 512); eq("pow wide", pow(3, 41), 3 * Math.pow(3, 40)); eq("pow huge", pow(10, 300) > 1e299, true);
eq("sumTo wide", sumTo(100, 2147483600), 2147488650); eq("sumTo half", sumTo(3, 0.5), 6.5); eq("sumTo text", sumTo(3, ""), "321");
eq("steps wide", steps(113383), 247); eq("steps big", steps(4294967296), 32);
for (let i = 0; i < 400; i++) { eq("fib after", fib(10), 55); eq("gcd after", gcd(1071, 462), 21); eq("sumTo after", sumTo(20, 0), 210); }
console.log(errs.length ? errs.join("\n") : "ok");
