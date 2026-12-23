// Compiled code holds the functions a script declares; each way to give one another value.
const errs = [];
const eq = (w, a, b) => { if (!Object.is(a, b)) errs.push(w + ": " + String(a) + " not " + String(b)); };
function a1(x) { return x + 1; }
function b1(n) { let s = 0; for (let i = 0; i < n; i++) s += a1(i); return s; }
for (let i = 0; i < 300; i++) eq("a1 warm", b1(100), 5050);
globalThis.a1 = (x) => x + 2;
eq("globalThis write", b1(100), 5150);
for (let i = 0; i < 300; i++) eq("a1 again", b1(100), 5150);
globalThis.a1 = (x) => x;
eq("second write", b1(100), 4950);

function a2(x) { return x + 1; }
function b2(n) { let s = 0; for (let i = 0; i < n; i++) s += a2(i); return s; }
for (let i = 0; i < 300; i++) b2(100);
(0, eval)("a2 = function (x) { return x * 2; }");
eq("eval write", b2(100), 9900);

function a3(x) { return x + 1; }
function b3(n) { let s = 0; for (let i = 0; i < n; i++) s += a3(i); return s; }
for (let i = 0; i < 300; i++) b3(100);
new Function("a3 = (x) => 7;")();
eq("new Function write", b3(100), 700);

function a4(x) { return x + 1; }
function b4(n) { let s = 0; for (let i = 0; i < n; i++) s += a4(i); return s; }
for (let i = 0; i < 300; i++) b4(100);
(0, eval)("function a4(x) { return x + 3; }");
eq("eval redeclares", b4(100), 5250);

// Mid loop, by a call the loop makes.
function a5(x) { return 1; }
function mid5(i) { if (i === 5000) globalThis.a5 = () => 1000; }
function b5(n) { let s = 0; for (let i = 0; i < n; i++) { s += a5(i); mid5(i); } return s; }
eq("mid loop", b5(10000), 5001 + 1000 * 4999);

// Mid loop, by a getter, with the callee inlined in an inlined callee.
function a6(x) { return x & 1; }
function c6(x) { return a6(x) + 1; }
function b6(o, n) { let s = 0; for (let i = 0; i < n; i++) { s += c6(i); s += o.g; } return s; }
let count6 = 0;
const o6 = { get g() { if (++count6 === 7000) globalThis.a6 = () => 10; return 0; } };
eq("mid loop, nested", b6(o6, 10000), (() => { let s = 0; for (let i = 0; i < 10000; i++) s += (i < 7000 ? (i & 1) : 10) + 1; return s; })());

// Mid recursion.
function even(n) { return n === 0 ? true : odd(n - 1); }
function odd(n) { return n === 0 ? false : even(n - 1); }
for (let i = 0; i < 3000; i++) eq("even", even(20 + (i & 1)), (i & 1) === 0);
function down(n) { if (n === 50) globalThis.down2 = (m) => -m; return n === 0 ? 0 : 1 + down2(n - 1); }
function down2(n) { return n === 0 ? 0 : 1 + down(n - 1); }
for (let i = 0; i < 2000; i++) eq("down", down(30), 30);
eq("mid recursion", down(60), 10 + 1 - 49);

// An accessor put over the name, and its deletion.
function a7(x) { return x + 1; }
function b7(n) { let s = 0; for (let i = 0; i < n; i++) s += a7(i); return s; }
for (let i = 0; i < 300; i++) b7(100);
let reads = 0;
try {
  Object.defineProperty(globalThis, "a7", { get() { reads++; return (x) => 2; }, configurable: true });
  eq("accessor", b7(100), 200); eq("accessor reads", reads, 100);
} catch (e) { eq("accessor refused", e.constructor.name, "TypeError"); eq("kept", b7(100), 5050); }

// A sloppy assignment in a function that is first called late.
function a8(x) { return x + 1; }
function b8(n) { let s = 0; for (let i = 0; i < n; i++) s += a8(i); return s; }
function late8() { a8 = (x) => 3; }
for (let i = 0; i < 300; i++) b8(100);
late8();
eq("late assignment", b8(100), 300);

// Something that is no function.
function a9(x) { return x + 1; }
function b9(n) { let s = 0; for (let i = 0; i < n; i++) s += a9(i); return s; }
for (let i = 0; i < 300; i++) b9(100);
globalThis.a9 = 5;
let threw = 0; try { b9(100); } catch (e) { threw = e instanceof TypeError ? 1 : 2; }
eq("not a function", threw, 1);

// Compared, passed and used as an object, not just called.
function a10() {} a10.k = 3;
function b10(f, n) { let s = 0; for (let i = 0; i < n; i++) { if (f === a10) s += a10.k; } return s; }
for (let i = 0; i < 300; i++) eq("identity", b10(a10, 100), 300);
const old10 = a10; a10.k = 4;
eq("property", b10(a10, 100), 400);
globalThis.a10 = Object.assign(() => 0, { k: 1 });
eq("identity after", b10(old10, 100), 0); eq("identity new", b10(a10, 100), 100);

// `new` and `instanceof`.
function P(x) { this.x = x; } P.prototype.get = function () { return this.x; };
function mk(n) { let s = 0; for (let i = 0; i < n; i++) { const p = new P(i); if (p instanceof P) s += p.get(); } return s; }
for (let i = 0; i < 300; i++) eq("new", mk(100), 4950);
globalThis.P = class { constructor(x) { this.x = 2 * x; } get() { return this.x; } };
eq("new after", mk(100), 9900);

// A closure over the old function lives on.
function a11(x) { return x + 1; }
function b11(f, n) { let s = 0; for (let i = 0; i < n; i++) s += f(i) + a11(i); return s; }
const keep = a11;
for (let i = 0; i < 300; i++) b11(keep, 100);
globalThis.a11 = (x) => 0;
eq("old one kept", b11(keep, 100), 5050);
for (let i = 0; i < 300; i++) eq("after", b11(keep, 100), 5050);
console.log(errs.length ? errs.join("\n") : "ok");
