// Functions made for a call that is compiled into their maker, with reads that
// take every other way: the function must be there when a frame is given up.
const line = (...a) => console.log(a.map(x => typeof x === 'function' ? 'fn ' + x.length : JSON.stringify(x)).join(' '));
let seen = [], reads = 0;
const shapes = [i => ({ type: 1, k: i }), i => ({ k: i, type: 1 }), i => ({ a: 0, type: 2, k: i }), i => ({ a: 0, b: 0, type: 1, k: i }), i => ({ get type() { reads++; return 1; }, k: i }),
  i => new Proxy({ type: 1, k: i }, { get(t, p) { reads++; return t[p]; } }), i => Object.create({ type: 1, k: i }), i => ({ k: i }), i => Object.assign(Object.create(null), { type: 1, k: i }), i => 5, i => 'str', i => [1, 2]];

function plain(a) { return a.filter(t => t.type === 1).length; }
function captures(a, want) { return a.filter(t => t.type === want).map(t => t.k + want); }
function cell(a) { let n = 0; const r = a.some(t => t.k > n); n++; return [r, a.map(t => t.k + n), n]; }
function self(a) { return a.map(t => [this === undefined, this?.z, t.k]); }
function kept(a) { const f = t => t.k; seen.push(f); const r = a.map(f); return [r, seen.pop() === f, f({ k: 9 })]; }
function local(o, p) { const g = q => q.type + p; return g(o) + g(o); }
function twoOf(o, p) { const g = q => q.k + p, h = q => g(q) * 2; return h(o) + g(o); }
function inLoop(a) { let s = ''; for (let i = 0; i < a.length; i++) { const g = q => q.type + i; s += g(a[i]) + ','; } return s; }
function loopCell(a) { let s = 0; for (let i = 0; i < a.length; i++) { let c = i; const g = q => (q.k | 0) + c; s += g(a[i]); c += 2; s += g(a[i]); } return s; }
function thrown(a) { try { return a.map(t => t.k.deep.er); } catch (e) { return e.name; } }
function nested(a) { return a.map(t => a.filter(u => u.type === t.type).length); }
class C { constructor() { this.z = 3; } m(a) { return a.map(t => t.k + this.z); } }
const c = new C(), S = { plain, captures: a => captures(a, 1), cell, self: a => self.call({ z: 4 }, a), selfNone: a => self(a), kept, local: a => a.map(o => local(o, 2)), twoOf: a => a.map(o => twoOf(o, 1)), inLoop, loopCell, thrown, nested, method: a => c.m(a) };
const base = () => [shapes[0](1), shapes[0](2), shapes[0](3)];
for (const name in S) for (let i = 0; i < 1500; i++) S[name](base());
for (let round = 0; round < 3; round++) for (const name in S) for (let k = 0; k < shapes.length; k++) for (let at = 0; at < 3; at++) {
  const a = base(); a[at] = shapes[k](7); reads = 0; let r; try { r = S[name](a); } catch (e) { r = e.name; } line(round, name, k, at, r, reads);
}
for (const name in S) for (let i = 0; i < 1500; i++) S[name]([shapes[i % 4](1), shapes[(i >> 2) % 7](2)]);
for (const name in S) for (let k = 0; k < shapes.length; k++) { reads = 0; let r; try { r = S[name]([shapes[k](1), shapes[0](2)]); } catch (e) { r = e.name; } line('mixed', name, k, r, reads); }
