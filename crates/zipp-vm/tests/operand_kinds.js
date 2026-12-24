// Every operator that converts its operands, on every kind of value, in loops
// hot enough for each tier. A function meets integers first and the other kind
// after, so what was compiled for the integers has to carry on.
const ops = {
  add: "a+b", sub: "a-b", mul: "a*b", div: "a/b", mod: "a%b", exp: "a**b",
  or: "a|b", and: "a&b", xor: "a^b", shl: "a<<b", shr: "a>>b", ushr: "a>>>b",
  lt: "a<b", le: "a<=b", gt: "a>b", ge: "a>=b",
  eq: "a==b", ne: "a!=b", seq: "a===b", sne: "a!==b",
  bnot: "~a", neg: "-a", plus: "+a", inc: "(t=a,t++,t)", dec: "(t=a,--t)", post: "(t=a,t++)",
  num: "Number(a)", nan: "isNaN(a)", floor: "Math.floor(a)", round: "Math.round(a)", trunc: "Math.trunc(a)",
  abs: "Math.abs(a)", sqrt: "Math.sqrt(a)", sign: "Math.sign(a)", max: "Math.max(a,b)", min: "Math.min(a,b)",
  imul: "Math.imul(a,b)", clz: "Math.clz32(a)", fround: "Math.fround(a)",
  chain: "((a|0)*3-(b>>>1))%7", both: "(a-b)+(a*b)",
};
const kinds = {
  int: [3, -7], double: [2.5, -0.75], zero: [0, -0], nullish: [null, undefined], bool: [true, false],
  nan: [NaN, 1], infinite: [Infinity, -Infinity], wide: [1e21, -1e21], edge: [2 ** 63, -(2 ** 63)],
  past: [2 ** 63 + 2048, -(2 ** 64) - 8192], shifted: [2 ** 83 + 2 ** 31, 3 * 2 ** 84], huge: [1.7976931348623157e308, 2 ** 200],
  uint: [4294967295, 4294967296.5], int32: [2147483648, -2147483649], safe: [9007199254740993, -9007199254740991],
  digits: ["12", " 0x1f "], text: ["ab", ""], numbers: ["-0", "1e3"], fraction: [5e-324, 0.1],
  object: [{ valueOf() { return 6; } }, { toString() { return "9"; } }], array: [[], [4]],
  boxed: [{ [Symbol.toPrimitive]: (hint) => (hint === "number" ? 11 : "d") }, new Number(8)],
  bigint: [5n, -6n], widebig: [2n ** 70n, -(2n ** 65n)], symbol: [Symbol.iterator, 1],
};
const show = (v) => (typeof v === "string" ? JSON.stringify(v) : typeof v === "bigint" ? v + "n" : Object.is(v, -0) ? "-0" : String(v));
const make = (op, kind) =>
  new Function("A", "B", "n", "seen", `// ${kind}
  let t, odd = 0;
  for (let i = 0; i < n; i++) {
    const a = A[i & 3], b = B[i & 3];
    const r = ${ops[op]};
    if (i < 4) seen[i] = r;
    else if (r !== seen[i & 3] && r === r) odd++;
  }
  return odd;`);

function run(f, A, B, rounds, n) {
  const seen = [0, 0, 0, 0];
  let odd = 0;
  for (let k = 0; k < rounds; k++) {
    try {
      odd += f(A, B, n, seen);
    } catch (e) {
      return e.constructor.name;
    }
  }
  return seen.map(show).join(" ") + (odd ? " CHANGED " + odd : "");
}

const INTS = [7, 9, -4, 2];
let lines = 0;
for (const op in ops) {
  const shared = make(op, "every kind");
  for (const kind in kinds) {
    const [x, y] = kinds[kind];
    const own = make(op, kind);
    const left = [5, x, y, 3], right = [2, 2, 3, x], other = [x, 4, y, y];
    const got = [];
    run(own, INTS, INTS, 6, 300);
    got.push(run(own, left, INTS, 8, 300));
    got.push(run(own, INTS, right, 4, 300));
    got.push(run(own, left, other, 4, 300));
    const again = run(shared, left, other, 4, 200);
    if (again !== got[2]) got.push("SHARED " + again);
    console.log(op + " " + kind + ": " + got.join(" | "));
    lines++;
  }
}
console.log("lines " + lines);

// A missing property counted from, as programs write it.
const counts = Object.create(null);
const words = ["a", "b", "a", "c", "b", "a"];
for (let i = 0; i < 6000; i++) {
  const w = words[i % 6];
  counts[w] = (counts[w] | 0) + 1;
}
console.log(counts.a, counts.b, counts.c);
class Reader {
  constructor() { this.at = 0; }
  next() { return this.at++ % 5 === 4 ? null : this.at; }
}
let sum = 0;
const reader = new Reader();
for (let i = 0; i < 20000; i++) sum = (sum + (reader.next() | 0) * 2 - -reader.next()) % 100003;
console.log(sum);
