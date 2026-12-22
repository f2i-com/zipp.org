// An array built from `...iterable` grows across the collections its iterator
// runs: elements appended after the array was promoted must stay reachable.
class It {
  constructor(n, k) { this.n = n; this.k = k; this.i = 0; }
  [Symbol.iterator]() { return this; }
  next() {
    for (let j = 0; j < this.k; j++) junk = { j };
    return this.i < this.n ? { value: { v: this.i, s: "x" + this.i++ }, done: false } : { value: undefined, done: true };
  }
}
let junk, bad = 0;
const keep = [], rest = (...r) => r;
for (let round = 0; round < 8; round++) {
  const k = 200 + round * 37;
  keep.push([{ first: round }, ...new It(300, k)], rest({ first: round }, ...new It(300, k)));
  for (let j = 0; j < 100000; j++) junk = { j, z: [j] };
  for (const arr of keep) for (let i = 1; i < arr.length; i++) if (arr[i].v !== i - 1 || arr[i].s !== "x" + (i - 1)) bad++;
}
console.log("bad", bad);
