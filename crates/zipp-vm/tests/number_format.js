// toFixed, toPrecision and toExponential write their digits into one buffer.
let bad = 0;
const eq = (got, want, what) => { if (got !== want) { bad++; console.log("BAD", what, got, "expected", want); } };
const F = [
  [0, 0, "0"], [0, 2, "0.00"], [-0, 2, "0.00"], [1.005, 2, "1.00"], [1.45, 1, "1.4"], [8.345, 2, "8.35"], [0.5, 0, "1"], [1.5, 0, "2"], [2.5, 0, "3"],
  [-2.5, 0, "-3"], [-0.5, 0, "-1"], [-0.4, 0, "-0"], [1e21, 2, "1e+21"], [123.456, 0, "123"], [123.456, 1, "123.5"], [0.000001, 7, "0.0000010"],
  [1e-10, 2, "0.00"], [5e-324, 3, "0.000"], [999.995, 2, "1000.00"], [0.1, 20, "0.10000000000000000555"], [1000000000000000128, 1, "1000000000000000128.0"],
  [NaN, 2, "NaN"], [Infinity, 2, "Infinity"], [-Infinity, 2, "-Infinity"], [123456789012345680000, 3, "123456789012345683968.000"],
];
for (const [x, d, want] of F) eq(x.toFixed(d), want, `${x}.toFixed(${d})`);
const P = [
  [0, 1, "0"], [0, 4, "0.000"], [1, 4, "1.000"], [123.456, 4, "123.5"], [123.456, 2, "1.2e+2"], [0.000123, 2, "0.00012"], [0.00000123, 2, "0.0000012"],
  [0.000000123, 2, "1.2e-7"], [99.99, 3, "100"], [1e21, 3, "1.00e+21"], [1.25, 2, "1.3"], [1.35, 2, "1.4"], [-1.25, 2, "-1.3"], [1e-7, 1, "1e-7"],
  [5e-324, 5, "4.9407e-324"], [1.7976931348623157e308, 21, "1.79769313486231570815e+308"], [35, 1, "4e+1"], [25, 1, "3e+1"], [NaN, 3, "NaN"], [Infinity, 3, "Infinity"],
];
for (const [x, d, want] of P) eq(x.toPrecision(d), want, `${x}.toPrecision(${d})`);
const E = [
  [0, undefined, "0e+0"], [0, 2, "0.00e+0"], [123456, 2, "1.23e+5"], [123456, undefined, "1.23456e+5"], [0.00015, 0, "1e-4"], [0.00025, 0, "3e-4"], [-1.5, 0, "-2e+0"], [25, 0, "3e+1"],
  [12345, 3, "1.235e+4"], [5e-324, undefined, "5e-324"], [1.7976931348623157e308, 3, "1.798e+308"], [NaN, 2, "NaN"], [-Infinity, 2, "-Infinity"],
];
for (const [x, d, want] of E) eq(x.toExponential(d), want, `${x}.toExponential(${d})`);
// Every width there is, against the digits BigInt arithmetic gives.
const exact = (x, d) => { // x >= 0 with a power-of-two denominator
  let q = 0n; while (x !== Math.floor(x)) { x *= 2; q++; }
  const n = BigInt(x) * 10n ** BigInt(d), den = 1n << q, r = (2n * n + den) / (2n * den);
  let s = r.toString().padStart(d + 1, "0");
  return d ? s.slice(0, -d) + "." + s.slice(-d) : s;
};
let seed = 7;
const rnd = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
for (let k = 0; k < 4000; k++) {
  const x = rnd() * 10 ** (k % 12) / (1 + (k % 7)), d = k % 41;
  eq(x.toFixed(d), exact(x, d), `${x}.toFixed(${d})`);
}
for (const f of [() => (1).toFixed(101), () => (1).toFixed(-1), () => (1).toPrecision(0), () => (1).toPrecision(101), () => (1).toExponential(101)]) {
  let e; try { f(); } catch (x) { e = x; }
  eq(e instanceof RangeError, true, "a RangeError");
}
eq((1.5).toFixed(100).length, 102, "a hundred digits");
eq((1.5).toPrecision(100).length, 101, "a hundred digits of precision");
eq((1 / 3).toExponential(100).length, 105, "a hundred digits after the point");
console.log(bad === 0 ? "ok" : "failed " + bad);
