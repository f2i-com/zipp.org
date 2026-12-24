// How a generator is closed: `break`, `return` and a throw out of a `for-of`,
// destructuring that stops early, and `return()` itself, with and without a
// `finally` in the way.
const log = [];
const out = (...a) => log.push(a.map(x => typeof x === 'string' ? x : JSON.stringify(x)).join(' '));
let closed = 0, order = [];

function* plain(n) { for (let i = 0; i < n; i++) yield i; }
function* fin(n) { try { for (let i = 0; i < n; i++) yield i; } finally { closed++; } }
function* finYields(n) { try { yield* plain(n); } finally { yield 'cleanup'; closed += 10; } }
function* finReturns(n) { try { yield* plain(n); } finally { return 'other'; } }
function* finThrows(n) { try { yield* plain(n); } finally { throw new Error('from finally'); } }
function* caught(n) { try { yield* plain(n); } catch (e) { order.push('caught'); yield 'never'; } }
function* delegates(n) { const r = yield* fin(n); order.push('after', r); yield 'after'; }
function* twice(n) { try { try { yield* plain(n); } finally { order.push('in'); } } finally { order.push('out'); } }
function* usesArgs(a, b) { yield a; b = 7; yield arguments[1]; yield arguments.length; }
function* params({ x, y = x * 2 }, ...rest) { yield x; yield y; yield* rest; }
function* reads() { const got = yield 1; order.push(got); yield got; }

function step(k) {
  order = [];
  // break, return and throw out of a loop
  let s = 0;
  for (const v of plain(10)) { if (v === 3) break; s += v; }
  for (const v of fin(10)) { if (v === 3) break; s += v; }
  for (const v of twice(10)) { if (v === 2) break; s += v; }
  for (const v of delegates(10)) { if (v === 2) break; s += v; }
  for (const v of caught(10)) { if (v === 2) break; s += v; }
  const early = (g) => { for (const v of g) if (v === 2) return v * 10; return -1; };
  s += early(plain(9)) + early(fin(9)) + early(delegates(5)) + early(plain(1));
  try { for (const v of fin(5)) if (v === 1) throw new Error('mine'); } catch (e) { order.push(e.message); }
  try { for (const v of finThrows(5)) if (v === 1) throw new Error('mine'); } catch (e) { order.push(e.message); }
  try { for (const v of finThrows(5)) if (v === 1) break; } catch (e) { order.push(e.message); }
  outer: for (const a of plain(4)) { for (const b of fin(4)) { if (b === 1) continue outer; if (a === 2) break outer; s += a + b; } }
  // destructuring takes what it needs
  const [a, , b] = plain(20), [c, ...d] = plain(5), [e = 9] = plain(0), [] = fin(3);
  let f, g; [f, g] = twice(5); [[f], g = 4] = [[f + 1]];
  s += a + b + c + d.length + e + f + g;
  // return() at the start, in the middle, at the end and again
  const it = plain(3);
  const r0 = it.return(5), r1 = it.next(), r2 = it.return(6);
  const jt = fin(3); jt.next();
  const r3 = jt.return(7), r4 = jt.next(), r5 = jt.return();
  const kt = finYields(3); kt.next();
  const r6 = kt.return(8), r7 = kt.next(), r8 = kt.next();
  const lt = finReturns(3); lt.next();
  const r9 = lt.return(9);
  const mt = delegates(3); mt.next(); mt.next();
  const r10 = mt.return(10), r11 = mt.next();
  const nt = finThrows(3); nt.next();
  let r12; try { nt.return(1); } catch (x) { r12 = x.message; }
  const r13 = nt.next();
  const ot = plain(2); ot.next(); ot.next(); ot.next();
  const r14 = ot.return('late');
  // the parameters and `arguments` of a generator closed half way
  const pt = usesArgs(1, 2); pt.next(); pt.next();
  const r15 = pt.return(3), r16 = [...usesArgs(k & 3, 2, 3)];
  const [p, q, r] = params({ x: k & 7 }, 5, 6);
  const rt = reads(); rt.next();
  const r17 = rt.next('sent'), r18 = rt.return('bye'), r19 = rt.next('lost');
  return [s, p, q, r, r0, r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11, r12, r13, r14, r15, r16, r17, r18, r19, order];
}
let first, last;
for (let k = 0; k < 400; k++) { const v = step(k); if (k === 0) first = v; last = v; }
out(first); out(last); out('closed', closed);

// a generator that is running cannot be closed; one that closes itself
{
  let self, msg = [];
  function* runs() { try { self.return(1); } catch (e) { msg.push(e.constructor.name); } yield 1; try { self.next(); } catch (e) { msg.push(e.constructor.name); } }
  self = runs(); for (const v of self) msg.push(v);
  out(msg);
}
// `return` of an iterator that is not a generator, or not the built-in one
{
  const seen = [];
  const own = plain(5); own.return = function (v) { seen.push('own', v === undefined); return {}; };
  for (const v of own) if (v === 1) break;
  function* special(n) { yield* plain(n); }
  special.prototype.return = function (v) { seen.push('proto'); return Object.getPrototypeOf(plain.prototype).return.call(this, v); };
  for (let i = 0; i < 30; i++) for (const v of special(5)) if (v === 1) break;
  const [h] = special(3);
  const bad = plain(5); bad.return = () => 1;
  try { for (const v of bad) break; } catch (e) { seen.push(e.constructor.name); }
  const none = plain(5); none.return = undefined; for (const v of none) break; seen.push(none.next().value);
  out(seen.length, seen.slice(0, 4), seen.slice(-3), h);
}
{
  const G = Object.getPrototypeOf(plain.prototype), orig = G.return;
  let calls = 0;
  const loop = () => { let s = 0; for (let i = 0; i < 50; i++) for (const v of plain(4)) { if (v === 2) break; s += v; } return s; };
  const a = loop();
  G.return = function (v) { calls++; return orig.call(this, v); };
  const b = loop(), [x] = plain(3);
  G.return = orig;
  const c = loop();
  const next = G.next; let steps = 0;
  G.next = function (v) { steps++; return next.call(this, v); };
  const d = loop(), [y, z] = plain(3);
  G.next = next;
  out(a, b, c, d, calls, steps, x, y, z);
}
// what a closed generator held can be collected, and it stays closed
{
  const kept = [];
  for (let i = 0; i < 3000; i++) { const g = plain(5); g.next(); g.return(i); if (i % 500 === 0) kept.push(g); let junk = [i, { i }, `${i}`]; }
  out(kept.map(g => g.next()), kept.map(g => g.return(1)));
}
// iterators of the program's own in the same loops
{
  class Ring {
    constructor(n) { this.n = n; }
    [Symbol.iterator]() { let i = 0; const n = this.n; return { next: () => i < n ? { value: i++, done: false } : { value: undefined, done: true }, return() { closed++; return {}; } }; }
  }
  const sources = [k => plain(k), k => new Ring(k), k => [...plain(k)], k => new Set(plain(k)), k => new Map([...plain(k)].map(x => [x, x])), k => 'abcdef'.slice(0, k), k => fin(k)];
  closed = 0; let t = 0;
  for (let i = 0; i < 2100; i++) for (const v of sources[i % 7](5)) { t += typeof v === 'number' ? v : v.length; if (v === 2) break; }
  out(t, closed);
  const drain = (src) => { let n = 0; for (const v of src) { if (v === 3) break; n += Number(v) || 1; } return n; };
  const all = []; for (let i = 0; i < 700; i++) all[i % 7] = drain(sources[i % 7](6));
  out(all, closed);
}
console.log(log.join('\n'));
