const out = [];
const it = (n, f, k = 9) => ({ i: 0, next() { return { value: this.i, done: this.i++ >= k }; }, [Symbol.iterator]() { return this; }, return() { out.push(n); return f(); } });
const T = () => { throw new Error('T'); }, ok = () => ({}), num = () => 5;
const cases = {
  continueThrows() { l: for (const q of [1, 2]) for (const x of it('a', T)) continue l; },
  breakThrows() { l: for (const q of [1, 2]) for (const x of it('b', T)) break l; },
  outerCloses() { l: for (const q of it('c0', ok)) for (const x of it('c1', T)) break l; },
  bothThrow() { l: { for (const q of it('c0', T)) for (const x of it('c1', T)) break l; } },
  finallyFirst() { l: for (const q of [1]) { for (const x of it('d', ok)) { try { continue l; } finally { out.push('f'); } } } },
  finallyBetween() { l: for (const q of [1]) { for (const x of it('d1', ok)) { try { for (const y of it('d2', ok)) { try { break l; } finally { out.push('f2'); } } } finally { out.push('f1'); } } } },
  returnThrows() { for (const x of it('e', T)) { return 1; } },
  caughtBetween() { l: for (const q of [1]) { try { for (const x of it('f1', T)) for (const y of it('f2', T)) continue l; } catch (e) { out.push('c' + e.message); } } },
  block() { l: { for (const x of it('g', T)) break l; } },
  ownCatch() { l: for (const q of [1]) { for (const x of it('h1', ok)) for (const y of it('h2', T)) { try { break l; } catch (e) { out.push('wrong'); } } } },
  ownCatchContinue() { l: for (const q of [1, 2]) { for (const y of it('i', T)) { try { continue l; } catch (e) { out.push('wrong'); } } } },
  notAnObject() { l: for (const q of [1]) for (const x of it('j', num)) continue l; },
  finallyOverrides() { l: for (const q of [1, 2]) { for (const x of it('k', ok, 3)) { try { break l; } finally { continue; } } out.push('ended'); } },
  finallyThrows() { l: for (const q of [1, 2]) { for (const x of it('m', T)) { try { break l; } finally { throw new Error('F'); } } } },
  sharedExit() { let n = 0; l: for (const q of [1, 2, 3, 4]) { for (const x of it('n' + q, ok)) { if (q === 1) continue l; if (q === 2 && x === 2) continue l; if (q === 3 && x === 1) break l; n++; } } out.push(n); },
  threeDeep() { a: for (const p of [1, 2]) b: for (const q of it('o1', ok)) for (const r of it('o2', ok)) for (const s of it('o3', ok)) { if (p === 1) continue a; if (q === 0) continue b; break a; } },
  switchInside() { l: for (const q of [1, 2]) for (const x of it('p', ok)) switch (x) { case 0: continue; case 1: continue l; } },
  whileOuter() { let i = 0; l: while (i++ < 3) for (const x of it('q', ok)) { if (i === 2) break l; continue l; } },
  generator() { function* g() { try { yield 1; yield 2; } finally { out.push('g closed'); } } l: for (const q of [1, 2]) for (const x of g()) { if (x === 2) continue l; } },
  insideGenerator() { function* g() { l: for (const q of [1, 2]) for (const x of it('r', ok)) { yield x; if (x === 1) continue l; } } out.push([...g()].join()); },
  callback() { [1, 2].forEach(() => { l: for (const q of [1, 2]) for (const x of it('s', ok)) continue l; }); },
};
const run = (k) => { try { cases[k](); out.push(k + ' ok'); } catch (e) { out.push(k + ' ' + (e instanceof TypeError ? 'TypeError' : e.message)); } };
for (const k in cases) run(k);
const cold = out.join('\n'); console.log(cold);
let same = 0;
for (let i = 0; i < 400; i++) { out.length = 0; for (const k in cases) run(k); if (out.join('\n') === cold) same++; }
console.log(same);
