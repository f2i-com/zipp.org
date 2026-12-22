// %TypedArray%.from and copies between typed arrays, with what a program can
// see of the order they work in. Node's output is typed_array_from.txt.
const show = (n, f) => { try { console.log(n, String(f())); } catch (e) { console.log(n, "threw", e.name); } };
const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array];
for (const K of kinds) {
  show(K.name, () => [K.from("12\u{1F600}3", (c, i) => c.codePointAt(0) + i), K.from([1.5, -1, 300, "7", null, undefined, , true]), K.from(new Float64Array([1.5, -2, 1e10])), K.from(new Set([3, 3, 4])), K.from({ length: 3, 0: 9, 2: 8 }, function (x) { return x + this.k; }, { k: 1 }), new K(K.of(1, 2, 3)), new K(new Int16Array([5, -6]))].join("|"));
}
show("big", () => [BigInt64Array.from([1n, -2n], (x) => x * 2n), new BigUint64Array(BigInt64Array.of(-1n))]);
show("bigmix", () => BigInt64Array.from(new Uint8Array(1)));
show("bigmix2", () => Uint8Array.from(new BigInt64Array(1)));
show("bigmix3", () => Uint8Array.from([1n]));
show("nofn", () => Uint8Array.from([1], 5));
show("null", () => Uint8Array.from(null));
show("num", () => Uint8Array.from(5).length);
show("notiter", () => Uint8Array.from({ [Symbol.iterator]: 5 }));
show("map args", () => { const l = []; Uint8Array.from("ab", function (...a) { l.push(a.length, a.join(), typeof this); return 0; }); return l; });
show("drained first", () => { const src = [1, 2, 3]; return Uint8Array.from(src, (x, i) => { if (i === 0) { src[1] = 50; src.length = 2; } return x; }); });
show("throws midway", () => { let n = 0; try { Uint8Array.from([1, 2, 3], (x) => { n++; if (x === 2) throw new Error("x"); return x; }); } catch { return n; } });
show("holes", () => { Array.prototype[1] = 42; try { return Uint8Array.from([1, , 3]); } finally { delete Array.prototype[1]; } });
show("getter el", () => { const a = [1, 2]; Object.defineProperty(a, 0, { get() { a[1] = 9; return 5; } }); return Uint8Array.from(a); });
show("own iter", () => { const a = [1, 2]; a[Symbol.iterator] = function* () { yield 7; }; return Uint8Array.from(a); });
show("patched next", () => { const p = Object.getPrototypeOf([][Symbol.iterator]()); const n = p.next; let calls = 0; p.next = function () { calls++; return n.call(this); }; try { return Uint8Array.from([1, 2]) + "/" + calls + "/" + Uint8Array.from(new Uint8Array([4])) + "/" + calls; } finally { p.next = n; } });
show("patched str iter", () => { const o = String.prototype[Symbol.iterator]; String.prototype[Symbol.iterator] = function* () { yield "8"; }; try { return Uint8Array.from("123"); } finally { String.prototype[Symbol.iterator] = o; } });
show("patched ta iter", () => { const P = Object.getPrototypeOf(Uint8Array.prototype); const o = P[Symbol.iterator]; P[Symbol.iterator] = function* () { yield 6; }; try { return Uint8Array.from(new Uint8Array([1, 2])); } finally { P[Symbol.iterator] = o; } });
class Sub extends Uint8Array { constructor(n) { super(n); this.tag = n; } }
show("subclass", () => { const s = Sub.from("123", Number); return s + "/" + s.tag + "/" + (s instanceof Sub) + "/" + Sub.of(4, 5).tag; });
show("ctor short", () => Uint8Array.from.call(function () { return new Uint8Array(1); }, [1, 2]));
show("ctor long", () => Uint8Array.from.call(function () { return new Uint8Array(5); }, [1, 2], (x) => x * 2));
show("not ctor", () => Uint8Array.from.call({}, []));
show("abstract", () => Object.getPrototypeOf(Uint8Array).from([]));
show("detached source", () => { const u = new Uint8Array(4); u.buffer.transfer(); return Uint8Array.from(u); });
show("detach in valueOf", () => { let t; const S = function (n) { return t = new Uint8Array(n); }; const r = Uint8Array.from.call(S, [1, { valueOf() { t.buffer.transfer(); return 2; } }, 3]); return r.length; });
show("resizable", () => { const b = new ArrayBuffer(4, { maxByteLength: 8 }); const u = new Uint8Array(b); u.set([1, 2, 3, 4]); const r = Uint8Array.from(u, (x) => { b.resize(8); return x; }); return r + "/" + Uint8Array.from(u); });
show("nan bits", () => { const f = new Uint32Array([0x7fc00001]); const g = new Float32Array(f.buffer); return new Uint32Array(new Float32Array(g).buffer)[0].toString(16); });
show("offset view", () => new Uint8Array(new Uint8Array(new Uint8Array([1, 2, 3, 4, 5]).buffer, 1, 3)) + "/" + new Uint16Array(new Uint16Array(new Uint16Array([1, 2, 3, 4]).buffer, 2, 2)));
let made = 0; for (let r = 0; r < 60; r++) { const big = Uint8Array.from("x".repeat(5000), (c, i) => { const o = { i, c: c + i }; made += o.c.length; return o.i; }); if (big[4999] !== (4999 & 255)) throw new Error("bad"); }
console.log("alloc", made);
