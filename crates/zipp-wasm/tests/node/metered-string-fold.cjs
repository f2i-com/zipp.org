// Run against either Node Wasm package with ZIPP_PKG=<package directory>.
"use strict";
const assert = require("node:assert/strict");
const path = require("node:path");
const vm = require("node:vm");
const { Engine } = require(process.env.ZIPP_PKG
  ? path.resolve(process.env.ZIPP_PKG, "zipp_wasm.js") : "./pkg/zipp_wasm.js");

function source(factor) {
  return `"use strict";
    function fold(text, seed) {
      var h = seed;
      for (var i = 0; i < text.length; i++) {
        h = Math.imul(h ^ text.charCodeAt(i), ${factor});
      }
      return h >>> 0;
    }`;
}

function run(src, args, budget, exhausted = false, name = "fold") {
  const engine = new Engine();
  try {
    const init = engine.initScript(src);
    assert.ok(!init?.error, init?.error);
    assert.equal(engine.setInstructionBudget(budget), true);
    const call = () => engine.callFunction(name, args);
    if (exhausted) {
      assert.throws(call);
      assert.equal(engine.lastErrorKind(), "resource");
      assert.equal(engine.renewInstructionBudget(), false);
    } else {
      const expected = vm.runInNewContext(src + "\n" + name + "(...args)", { args });
      assert.equal(call(), expected);
      return engine.resourceUsage().stepsUsed;
    }
  } finally {
    engine.dispose();
    engine.free();
  }
}

// Measure setup and a single iteration independently of batching. Exercise
// both sides of the 65,536-step heap poll and several polls in one call.
const src = source(8191);
const seed = 0x811c9dc5;
const fixed = run(src, ["", seed], 100);
const step = run(src, ["x", seed], 100) - fixed;
assert.equal(step, 10);
for (const n of [17, 6552, 6553, 6554, 24001]) {
  const args = ["Aa\0z".repeat(Math.ceil(n / 4)).slice(0, n), seed];
  const exact = fixed + step * n;
  assert.equal(run(src, args, exact), exact);
  run(src, args, exact - 1, true);
}
for (let budget = 65531; budget <= 65541; ++budget) {
  run(src, ["a".repeat(7000), seed], budget, true);
}

for (const [factor, start, text] of [
  [31, -17, "count me"], [65599, 0, "field name"], [-3, 7.75, "mixed case"],
  [16777619, 0xffffffff, "東京🍊é"], [257, -2147483648, "a\0b🌏"],
]) {
  run(source(factor), [text.repeat(300), start], 100000);
}

// Warm the same sites before replacing an intrinsic. Compare both the
// result and every observable access with an isolated Node realm.
for (const change of [
  "Math.imul = (a,b) => { hits++; return a + b; };",
  "Object.defineProperty(Math, 'imul', { get() { hits++; return multiply; } });",
  "Object.defineProperty(globalThis, 'Math', { get() { hits++; return math; } });",
  "String.prototype.charCodeAt = function(i) { hits++; return i + 9; };",
  "Object.defineProperty(String.prototype, 'charCodeAt', { get() { hits++; return read; } });",
  // The last call must still use the function captured before charCodeAt.
  "String.prototype.charCodeAt = function(i) { if (++hits === 512) Math.imul = () => 17; return i; };",
]) {
  const test = src + `
    const math = Math, multiply = Math.imul, read = String.prototype.charCodeAt;
    let hits = 0;
    fold("warmup string", 123);
    ${change}
    function check() { return fold("abcdefgh".repeat(64), 456) + "/" + hits; }`;
  run(test, [], 100000, false, "check");
}
console.log("Metered string folds match Node and preserve instruction budgets.");
