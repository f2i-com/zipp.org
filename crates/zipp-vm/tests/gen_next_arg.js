// `g.next(<expression>)`: the method is read apart from its call whenever the
// argument may run code, so both halves have a way of their own in compiled
// code. What the read finds, and when, stays observable.
function* echo() { let got = 'start'; while (true) got = yield got; }
function* few(n) { let s = 0; for (let i = 0; i < n; i++) s += (yield s) | 0; return s; }
const id = x => x;

function drive(g, n) { let r = g.next(id(0)), t = 0; for (let i = 0; i < n && !r.done; i++) { t = (t + (r.value | 0)) | 0; r = g.next(r.value & 7); } return t + ':' + r.done + ':' + r.value; }
let last; for (let i = 0; i < 3000; i++) last = drive(few(6), 10);
console.log(last);
{ const g = echo(); g.next(); let s = ''; for (let i = 0; i < 2000; i++) s = g.next(id(i) + 1).value; console.log(s); }

// A result object is fresh each time, with its own properties in order.
{ const g = echo(); const a = g.next(id(1)), b = g.next(id(2)); console.log(a !== b, JSON.stringify([a, b]), Object.keys(b).join(), Object.getPrototypeOf(b) === Object.prototype); }

// Finished, and finished by return and throw.
const step = (g, x) => { try { const r = g.next(id(x)); return `${r.value}/${r.done}`; } catch (e) { return `${e.name}: ${e.message}`; } };
for (let i = 0; i < 500; i++) step(echo(), i);
{ const g = few(1); console.log(step(g, 1), step(g, 5), step(g, 6), step(g, 7)); }
{ const g = few(9); step(g, 1); g.return(4); console.log(step(g, 5)); }
{ const g = few(9); step(g, 1); try { g.throw(new RangeError('out')); } catch (e) { console.log(e.message); } console.log(step(g, 5)); }

// Throws from the body, handled in it and not.
function* thrower() { try { yield 1; throw new Error('inner ' + (yield 2)); } catch (e) { yield e.message; } finally { yield 'fin'; } throw new TypeError('body end'); }
{ const g = thrower(); const out = []; for (let i = 0; i < 7; i++) out.push(step(g, 'v' + i)); console.log(out.join(' | ')); }

// A generator that steps itself is already running.
{ let g; function* self() { try { g.next(id(1)); } catch (e) { yield e.constructor.name; } yield step(g, 2).split(':')[0]; } g = self(); console.log(step(g), step(g)); }

// yield* passes the sent value on; its results come through as they are.
{ const inner = { [Symbol.iterator]() { return this; }, next(v) { return { value: 'in ' + v, done: v === 'stop', extra: 1 }; } };
  function* outer() { return 'got ' + (yield* inner); }
  const g = outer(); console.log(step(g, 'a'), step(g, 'b')); const r = g.next(id('c')); console.log(r.extra, step(g, 'stop'), step(g, 'x')); }

// The method is read before the argument runs, and called with it after.
{ const log = [], g = echo(); g.next();
  const real = Object.getPrototypeOf(echo.prototype).next;
  const r = g.next((Object.defineProperty(g, 'next', { value: v => ({ value: 'own ' + v }), configurable: true }), 'late'));
  console.log(r.value, step(g, 'then')); delete g.next; console.log(step(g, 'again'));
  Object.defineProperty(echo.prototype, 'next', { get() { log.push('get'); return real; }, configurable: true });
  console.log(step(g, 'via getter'), log.join()); delete echo.prototype.next; }

// An own method, a replaced one, and an inherited one, at a warm site.
{ const g = echo(); g.next(); g.next = v => ({ value: 'mine ' + v, done: 0 }); console.log(step(g, 1)); }
{ const P = Object.getPrototypeOf(echo.prototype), real = P.next; const G = Object.getPrototypeOf(P), d = Object.getOwnPropertyDescriptor(G, 'next') || Object.getOwnPropertyDescriptor(P, 'next'), home = Object.hasOwn(P, 'next') ? P : G;
  const g = echo(); g.next(); home.next = function (v) { return { value: 'patched ' + real.call(this, v).value, done: false }; };
  console.log(step(g, 1), step(echo(), 1)); Object.defineProperty(home, 'next', d); console.log(step(g, 2)); delete home.next; console.log(step(g, 3).split(':')[0]); Object.defineProperty(home, 'next', d); console.log(step(g, 4)); }
{ const g = echo(); g.next(); Object.setPrototypeOf(g, { next: v => ({ value: 'other ' + v, done: false }) }); console.log(step(g, 1)); Object.setPrototypeOf(g, null); console.log(step(g, 1).split(':')[0]); Object.setPrototypeOf(g, echo.prototype); console.log(step(g, 5)); }

// The intrinsic, called on what is not a generator, and through a variable.
{ const { next } = echo.prototype.__proto__; const call = (f, o, v) => { try { return f.call(o, id(v)).value; } catch (e) { return e.constructor.name; } };
  const g = echo(); g.next(); console.log(call(next, g, 'viacall'), call(next, {}, 1), call(next, [][Symbol.iterator](), 1), call(next, null, 1));
  const fake = { next }; let r; try { r = fake.next(id(1)); } catch (e) { r = e.constructor.name; } console.log(r); }

// Values kept across collections.
{ const g = echo(); g.next(); const keep = []; for (let i = 0; i < 3000; i++) { const r = g.next({ i: id(i) }); if (i % 500 === 0) keep.push(r); } console.log(keep.map(r => r.value.i).join()); }

// An async generator's next answers a Promise.
(async () => { async function* a() { let got; for (;;) got = yield got; } const g = a(); await g.next(id(0)); let s = 0; for (let i = 0; i < 50; i++) s += (await g.next(id(i))).value; console.log(s, g.next(id(1)) instanceof Promise); })();
