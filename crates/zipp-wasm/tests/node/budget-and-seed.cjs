// Two host-controlled properties, both of which failed in the field.
//
// 1. The instruction budget is a lifetime total. That bounds a runaway script
//    and also puts a fuse on every long-running embedder — an emulator spent it
//    in seconds and its engine was disposed mid-frame. Renewal has to restore
//    the budget WITHOUT restoring anything else.
//
// 2. The fingerprint mixer is a chain of bijections, so an unkeyed digest can
//    be inverted and SOLVED for a collision. The pair below was constructed
//    that way against the unkeyed build; keyed, it must separate.
const { Engine } = require("./pkg/zipp_wasm.js");

let pass = 0;
let fail = 0;
function check(label, ok, detail) {
  if (ok) { pass++; console.log(`  ok   ${label}`); }
  else { fail++; console.log(`  FAIL ${label}${detail ? " — " + detail : ""}`); }
}

// ── 1. Budget renewal ──────────────────────────────────────────────────────
function burner() {
  const e = new Engine();
  const r = e.initScript("function burn(n){let i=0;let s=0;while(i<n){s=s+i;i=i+1}return s}");
  if (r && r.error) throw new Error("initScript: " + r.error);
  return e;
}

// The interpreter can execute an increment, a backward jump and the next
// condition in one dispatch. Each instruction still has its own budget tick.
{
  function count(limit, n) {
    const e = new Engine();
    try {
      e.initScript("function sum(n){let s=0;for(let i=0;i<n;++i)s+=i;return s}");
      if (!e.setInstructionBudget(limit)) throw Error("budget rejected");
      const value = e.callFunction("sum", [n]);
      if (value !== n * (n - 1) / 2) throw Error("incorrect sum");
      return e.resourceUsage().stepsUsed;
    } catch (err) {
      if (e.lastErrorKind() !== "resource" || e.renewInstructionBudget()) throw err;
      return -1;
    } finally {
      e.dispose();
      e.free();
    }
  }
  const base = count(100, 0);
  const step = count(100, 1) - base;
  const exact = base + 2 * step;
  check("loop charges the same steps on both iterations",
        base > 0 && step > 0 && count(exact, 2) === exact);
  let exhausted = true;
  for (let i = 1; i < exact; ++i) exhausted &&= count(i, 2) === -1;
  check("every smaller loop budget is exhausted", exhausted);
}

// Check long reductions across meter polls and at the last instruction.
// Include signed zero, overflow of the integer accumulator and a non-integer
// limit which must take the ordinary comparison path.
for (const [term, start, limit, bound = 'n'] of [
  ['i', 0, 130001], ['i % 11', 0, 65538], ['i * 0.125', -3.75, 90001],
  ['i * -2.5', 0, 40000], ['i % 3', 0, 8.25], ['i * -0', -0, 512],
  ['a[i]', 0, 70001, 'a.length'], ['a[i]', -12.5, 32769],
  ['p.x', -0.75, 32769], ['a[i].length', 0, 8193, 'a.length'],
]) {
  const setup = term === 'a[i]' ? 'const a=[];for(let j=0;j<n;j++)a.push(j);'
    : term === 'a[i].length' ? 'const a=[];for(let j=0;j<n;j++)a.push("a🌏");'
    : term === 'p.x' ? 'const p={x:0.1};' : '';
  const src = `function sum(n){${setup}let s=${Object.is(start,-0) ? '-0' : start};for(let i=0;i<${bound};i++)s+=${term};return s}`;
  const expected = Function(src + ';return sum')();
  function run(budget, n = limit) {
    const e = new Engine();
    try {
      e.initScript(src);
      if (!e.setInstructionBudget(budget)) throw Error('budget rejected');
      const value = e.callFunction('sum', [n]);
      if (!Object.is(value, expected(n))) throw Error('incorrect sum for ' + term);
      return e.resourceUsage().stepsUsed;
    } catch (err) {
      if (e.lastErrorKind() !== 'resource') throw err;
      return -1;
    } finally {
      e.dispose();
      e.free();
    }
  }
  // Neither probe is long enough for batching. The ordinary loop gives
  // the expected cost independently of the fast path's own accounting.
  const fixed = run(1000, 0);
  const exact = fixed + Math.ceil(limit) * (run(1000, 1) - fixed);
  check(`numeric reduction ${term} with limit ${limit} respects the exact budget`,
    exact > 1 && run(exact) === exact && run(exact - 1) === -1);
}

// Bail before a guest conversion, inherited element or own getter. Each
// side effect must run exactly once and the next trip must reload length.
for (const edit of [
  'a[6] = {valueOf(){calls++;a.length=7;return 42}}',
  'delete a[6];Object.setPrototypeOf(a,{get 6(){calls++;a[7]=20;return 2}})',
  'Object.defineProperty(a,6,{get(){calls++;a.length=7;return 42}})',
]) {
  const src = `function sum(){let calls=0;const a=[1,2,3,4,5,6,7,8,9];${edit};
    let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s+1000*calls}`;
  const e = new Engine();
  try {
    e.initScript(src);
    check('array reduction resumes before ' + edit, e.callFunction('sum', []) === Function(src + ';return sum()')());
  } finally { e.dispose(); e.free(); }
}

// An array of strings can change to a receiver with observable length.
{
  const src = `function sum(){let calls=0;
    const a=["","a","🌏","abcd","e",{get length(){calls++;a[6]="";return 7}},"xx"];
    let s=0;for(let i=0;i<a.length;i++)s+=a[i].length;return s+1000*calls}`;
  const e = new Engine();
  try {
    e.initScript(src);
    check('string lengths resume before a getter', e.callFunction('sum', []) === Function(src + ';return sum()')());
  } finally { e.dispose(); e.free(); }
}

// A repeated field read can invoke guest code. Its effects must be visible
// on the next iteration even when the receiver itself never changes.
for (const init of [
  '{get x(){return ++calls}}',
  'Object.create({get x(){return ++calls}})',
  '{x:{valueOf(){calls++;p.x=6;return 4}}}',
  'new Proxy({x:2},{get(o,k){return o[k]+ ++calls}})',
]) {
  const src = `function sum(){let calls=0;const p=${init};
    let s=0;for(let i=0;i<50;i++)s+=p.x;return s+1000*calls}`;
  const e = new Engine();
  try {
    e.initScript(src);
    check('field reads preserve effects for ' + init, e.callFunction('sum', []) === Function(src + ';return sum()')());
  } finally { e.dispose(); e.free(); }
}

// An immediate keyed read can use the snapshot position as a slot hint.
// Reading a different object with identical keys takes the ordinary path
// through exactly the same bytecode, giving an independent step count.
{
  const source = `function walk(i) {
    const a = {x:3, y:5, z:7}, b = {x:3, y:5, z:7};
    const o = [a, b][i];
    let s = 0;
    for (const k in a) s += o[k];
    return s;
  }`;
  function run(i, budget) {
    const e = new Engine();
    try {
      e.initScript(source);
      if (!e.setInstructionBudget(budget)) throw Error('budget rejected');
      if (e.callFunction('walk', [i]) !== 15) throw Error('incorrect keyed read');
      return e.resourceUsage().stepsUsed;
    } catch (err) {
      if (e.lastErrorKind() !== 'resource') throw err;
      return -1;
    } finally { e.dispose(); e.free(); }
  }
  const exact = run(1, 1000);
  check('for-in reads preserve the ordinary budget',
    exact > 1 && run(0, exact) === exact && run(0, exact - 1) === -1);
}

// Fusing the literal and the index into a private accumulator must still
// charge the original six instructions per iteration plus five fixed steps.
{
  function run(budget) {
    const e = new Engine();
    try {
      e.initScript('function build(n){let s="";for(let i=0;i<n;i++)s+="ab"+i;return s.length;}');
      if (!e.setInstructionBudget(budget)) throw Error("budget rejected");
      if (e.callFunction("build", [14]) !== 46) throw Error("wrong length");
      return e.resourceUsage().stepsUsed;
    } catch (err) {
      if (e.lastErrorKind() !== "resource" || e.renewInstructionBudget()) throw err;
      return -1;
    } finally { e.dispose(); e.free(); }
  }
  const exact = 5 + 6 * 14;
  check("literal and index appends keep their original budget",
    run(exact) === exact && run(exact - 1) === -1);
}

// The same call site must handle integer overflow, observable coercions
// and a replacement callee after an intrinsic call.
{
  const e = new Engine();
  try {
    e.initScript(`function mul(a,b) { return Math.imul(a,b); }
      function change() {
        let order = "";
        const x = mul({valueOf(){order+="a";return -1}}, {valueOf(){order+="b";return 3}});
        Math.imul = function(a,b){return this === Math ? a+b : 0};
        return order + "/" + x + "/" + mul(4,5);
      }`);
    check("imul wraps signed integers and respects coercion and replacement",
      e.callFunction("mul", [2147483647, 2]) === -2 &&
      e.callFunction("change", []) === "ab/-3/9");
  } finally { e.dispose(); e.free(); }
}

// The key list is fixed, but deletion, getters and prototype reads are live.
for (const [init, edit] of [
  ['{a:1,b:2,c:3}', 'delete o.b; o.c = 17'],
  ['{a:1,b:2,c:3}', 'Object.defineProperty(o,"b",{get(){calls++;return 12}})'],
  ['{a:1,b:2,c:3}', 'delete o.b; Object.setPrototypeOf(o,{b:20})'],
  ['{a:1,3:4,0:2,"@@literal":9}', ''],
  ['[1,,3,4]', 'delete o[2]; o[3] = 12'],
]) {
  const source = `function walk() {
    const o = ${init};
    let calls = 0, s = 0;
    for (const k in o) {
      s += o[k];
      s *= 7;
      if (k === "a" || k === "0") { ${edit} }
    }
    return s + calls * 1000;
  }`;
  const e = new Engine();
  try {
    e.initScript(source);
    check('for-in reads ' + init + ' ' + edit,
      e.callFunction('walk', []) === Function(source + ';return walk()')());
  } finally { e.dispose(); e.free(); }
}

// A cached field read after an indexed element still consumes its own
// instruction. Vary the field offset and exercise an accessor that replaces
// the receiver, so neither the value nor the shape can be reused blindly.
{
  const source = `function fields(n) {
    const a = [{x:1}, {pad:0,x:2}, {x:3,pad:0}];
    let s=0;
    for(let i=0;i<n;i++) s+=a[i%3].x;
    return s;
  }`;
  function run(n, budget) {
    const e = new Engine();
    try {
      e.initScript(source);
      if (!e.setInstructionBudget(budget)) throw Error("budget rejected");
      if (e.callFunction("fields", [n]) !== 2*n) throw Error("wrong field");
      return e.resourceUsage().stepsUsed;
    } catch (err) {
      if (e.lastErrorKind() !== "resource" || e.renewInstructionBudget()) throw err;
      return -1;
    } finally { e.dispose(); e.free(); }
  }
  const first = run(3, 1000), extra = run(6, 1000) - first;
  const exact = first + extra * 3;
  check("indexed field reads preserve the per-instruction budget",
    first > 0 && extra > 0 && run(12, exact) === exact && run(12, exact - 1) === -1);
  const e = new Engine();
  try {
    e.initScript(`function replace(){
      let calls=0,s=0;
      const a=[{x:1},{other:0,x:2},{get x(){calls++;a[2]={x:4};return 3}}];
      for(let i=0;i<9;i++)s+=a[i%3].x;
      return 100*calls+s;
    }`);
    check("a getter can replace the element at a cached read site",
      e.callFunction("replace", []) === 120);
  } finally { e.dispose(); e.free(); }
}

// A recursive call opens a fresh register window and returns into the
// suspended caller. Derive the per-frame cost from one descent so an
// omitted dispatch tick on a deep call or return cannot pass unnoticed.
{
  function run(depth, budget) {
    const e = new Engine();
    try {
      e.initScript("let visited=0;function walk(n){visited++;if(n===0)return visited;return walk(n-1)+3}");
      if (!e.setInstructionBudget(budget)) throw Error("budget rejected");
      if (e.callFunction("walk", [depth]) !== 1 + 4 * depth) throw Error("incorrect return value");
      return e.resourceUsage().stepsUsed;
    } catch (err) {
      if (e.lastErrorKind() !== "resource") throw err;
      return -1;
    } finally { e.dispose(); e.free(); }
  }
  const base = run(0, 1000), step = run(1, 1000) - base;
  const exact = base + 128 * step;
  check("recursive calls preserve the exact step boundary",
    base > 0 && step > 0 && run(128, exact) === exact && run(128, exact - 1) === -1);
}

// Reuse a window after both a normal return and an unwind. Missing
// parameters must not inherit values from the previous call at that depth.
for (const width of [3, 40]) {
  const params = Array.from({ length: width }, (_, i) => "p" + i);
  const src = `
    "use strict";
    function read(${params}) {
      if (this !== undefined) throw "receiver";
      if (p0 === 1) throw p1;
      return [p0, p1, p${width - 1}].join("/");
    }
    function run() {
      let s = read(${params.map((_, i) => i + 2)});
      try { read(1, 9); } catch (v) { s += ":" + v; }
      return s + ":" + read(8) + ":" + read();
    }`;
  const e = new Engine();
  try {
    e.initScript(src);
    check("fresh parameters and caller result across " + width + " formals",
      e.callFunction("run", []) === Function(src + ";return run()")());
  } finally { e.dispose(); e.free(); }
}

// A staged literal must own all its fields before the caller reuses their
// registers. Check the largest staged literal and the wider append path.
for (const width of [1, 16, 17]) {
  const fields = Array.from({ length: width }, (_, i) => "k" + i + ": box(n++)");
  const src = `
    function box(n) { return {v:n}; }
    function make(n) { return {${fields}}; }
    function run() {
      const a = make(3), b = make(99);
      return [a.k0.v, a.k${width-1}.v, b.k0.v, b.k${width-1}.v].join("/");
    }`;
  const e = new Engine();
  try {
    e.initScript(src);
    check("nested literal fields survive register reuse at width " + width,
      e.callFunction("run", []) === Function(src + ";return run()")());
  } finally { e.dispose(); e.free(); }
}

// Without renewal the budget is spent after about seven calls of ~8M steps.
{
  const e = burner();
  let calls = 0;
  try { for (let i = 0; i < 40; i++) { e.callFunction("burn", [1_000_000]); calls++; } } catch {}
  check("unrenewed, the lifetime budget still stops the engine", calls > 0 && calls < 40, `survived ${calls}`);
  try { e.dispose(); } catch {}
}

// Renewing before each call, the same work continues indefinitely.
{
  const e = burner();
  let calls = 0;
  let err = "";
  try {
    for (let i = 0; i < 60; i++) {
      check.renewed = e.renewInstructionBudget();
      e.callFunction("burn", [1_000_000]);
      calls++;
    }
  } catch (x) { err = String(x && x.message ? x.message : x); }
  check("renewed each call, 60 calls (~480M steps) all run", calls === 60, `survived ${calls}${err ? " — " + err : ""}`);
  try { e.dispose(); } catch {}
}

// A host may SIZE the budget. An embedder that runs the same script on more than
// one runtime needs their budgets to agree; this is the knob. 20 calls of ~8M
// steps is ~160M — well past the 50M default, well inside a 200M request.
{
  const e = burner();
  const accepted = e.setInstructionBudget(200_000_000);
  let calls = 0;
  let err = "";
  try { for (let i = 0; i < 20; i++) { e.callFunction("burn", [1_000_000]); calls++; } }
  catch (x) { err = String(x && x.message ? x.message : x); }
  check("setInstructionBudget is accepted on a fresh engine", accepted === true);
  check("a 200M budget runs 20 calls (~160M steps) that the default could not", calls === 20, `survived ${calls}${err ? " — " + err : ""}`);
  try { e.dispose(); } catch {}
}

// The fuse stays: a request beyond the ceiling is clamped, never unbounded, and
// a budget that has been spent cannot be re-sized after the fact.
{
  const e = burner();
  let calls = 0;
  try { for (let i = 0; i < 40; i++) { e.callFunction("burn", [1_000_000]); calls++; } } catch {}
  const late = e.setInstructionBudget(200_000_000);
  check("a spent budget cannot be re-sized", late === false && calls < 40, `late=${late} calls=${calls}`);
  try { e.dispose(); } catch {}
}
{
  const e = burner();
  const huge = e.setInstructionBudget(Number.MAX_VALUE);
  const nan = e.setInstructionBudget(NaN);
  check("an absurd request is clamped rather than refused (the engine keeps a budget)", huge === true && nan === true, `huge=${huge} nan=${nan}`);
  try { e.dispose(); } catch {}
}

// THE IMPORTANT ONE: renewal must not restore any OTHER ceiling. set_limits
// would have reset heap_limit and output_limit to unlimited, because setup
// applies those after it.
{
  const e = new Engine();
  const r = e.initScript(`
    let held = []
    function hoard(rounds) {
      let i = 0
      try {
        while (i < rounds) { held.push(new Uint8Array(8 * 1024 * 1024)); i = i + 1 }
        return "survived:" + held.length
      } catch (err) { return "stopped:" + held.length }
    }
  `);
  if (r && r.error) throw new Error("initScript: " + r.error);
  for (let i = 0; i < 20; i++) e.renewInstructionBudget();
  let verdict;
  try { verdict = "returned:" + e.callFunction("hoard", [64]); }
  catch (x) { verdict = "host-threw:" + String(x && x.message ? x.message : x); }
  check("the memory budget survives repeated renewal", /memory budget/i.test(verdict), verdict);
  try { e.dispose(); } catch {}
}

// A spent budget stays spent: renewal must not resurrect a torn-down engine.
{
  const e = burner();
  try { for (let i = 0; i < 40; i++) e.callFunction("burn", [1_000_000]); } catch {}
  let renewed = true;
  try { renewed = e.renewInstructionBudget(); } catch { renewed = false; }
  check("renewal refuses an engine that already spent a budget", renewed === false, String(renewed));
  try { e.dispose(); } catch {}
}

// ── 2. The keyed fingerprint ───────────────────────────────────────────────
// Constructed against the unkeyed mixer by inverting it: two different values
// with byte-identical digests. Keyed, the host must see them differ.
const COLLISION_A = "[1, 1.5]";
const COLLISION_B = "[2, 8.51056402837524553247e-19]";

function digestOf(seedLo, seedHi, literal) {
  const e = new Engine();
  const r = e.initScript(`let state = ${literal}`);
  if (r && r.error) throw new Error("initScript: " + r.error);
  if (seedLo !== null) e.setFingerprintSeed(seedLo, seedHi);
  const idx = r.state ? r.state.index : (r["state"] && r["state"].index);
  const fp = e.getGlobalsFingerprint([idx])[0];
  e.dispose();
  return fp;
}

{
  // Unkeyed, the constructed pair collides. This is the defect, pinned so a
  // future change cannot quietly reintroduce it by dropping the key.
  const a0 = digestOf(null, null, COLLISION_A);
  const b0 = digestOf(null, null, COLLISION_B);
  check("unkeyed, the constructed pair still collides (the defect)", a0 === b0, `${a0} vs ${b0}`);

  // Keyed with the same key, they separate.
  const a1 = digestOf(0x9e3779b9, 0x7f4a7c15, COLLISION_A);
  const b1 = digestOf(0x9e3779b9, 0x7f4a7c15, COLLISION_B);
  check("keyed, the constructed collision separates", a1 !== b1, `${a1} vs ${b1}`);

  // The key changes the digest, so an attacker cannot precompute against it.
  const a2 = digestOf(0x12345678, 0x9abcdef0, COLLISION_A);
  check("a different key gives a different digest", a1 !== a2, `${a1} vs ${a2}`);

  // Same key, same value, same digest — the property the host relies on.
  const a3 = digestOf(0x9e3779b9, 0x7f4a7c15, COLLISION_A);
  check("same key and value still digest identically", a1 === a3, `${a1} vs ${a3}`);
}

console.log(`\n${pass} passed, ${fail} failed`);
if (fail > 0) process.exit(1);
