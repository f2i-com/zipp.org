// every kind of child function capturing a value bound several levels out together with a mutated local
const out = [];
const t = (n, f) => { let r; try { r = f(); } catch (e) { r = 'ERR ' + e; } out.push(n + ' ' + JSON.stringify(r)); };
t('arrow', () => { const f = n => () => () => { let i = 0; return () => () => [i++, n]; }; return f(4)()()()(); });
t('fn', () => { function f(n) { return function () { return function () { var i = 0; return function () { return function () { return [i++, n]; }; }; }; }; } return f(4)()()()(); });
t('method', () => { const f = n => () => () => { let i = 0; return { m() { return [i++, n]; }, get g() { return [i++, n]; }, a: () => [i++, n] }; }; const o = f(4)()(); return [o.m(), o.g, o.a()]; });
t('class', () => { const f = n => () => () => { let i = 0; return class { x = [i++, n]; static s = [i++, n]; m() { return [i++, n]; } get g() { return [i++, n]; } static { this.q = [i++, n]; } constructor() { this.c = [i++, n]; } }; }; const C = f(4)()(); const o = new C; return [C.s, C.q, o.x, o.c, o.m(), o.g]; });
t('gen', () => { const f = n => () => () => { let i = 0; return function* () { yield i++; yield n; }; }; return [...f(4)()()()]; });
t('async', () => { const f = n => () => () => { let i = 0; return async () => { i++; return n; }; }; f(4)()()(); return 1; });
t('deep', () => { const f = (a, b) => () => () => () => { let i = 0; return () => () => () => () => [i++, a, b]; }; return f(4, 5)()()()()()()(); });
t('mid', () => { const f = n => () => { const m = n + 1; return () => () => { let i = 0; return () => () => [i++, n, m]; }; }; return f(4)()()()()(); });
t('order', () => { const f = n => () => () => { let i = 0; return () => () => [n, i++]; }; return f(4)()()()(); });
t('decl', () => { const f = n => () => () => { let i = 0; function g() { return h(); } function h() { return [i++, n]; } return g; }; return f(4)()()(); });
t('eval', () => { const f = n => () => () => { let i = 0; return () => () => [i++, n, eval('n+i')]; }; return f(4)()()()(); });
t('param default', () => { const f = n => () => () => { let i = 0; return (q = () => [i++, n]) => q(); }; return f(4)()()(); });
t('loop', () => { const f = n => () => () => { const r = []; for (let i = 0; i < 3; i++) r.push(() => () => [i, n]); return r; }; return f(4)()().map(x => x()()); });
t('catch', () => { const f = n => () => () => { let i = 0; try { throw 7; } catch (e) { return () => () => [i++, n, e]; } }; return f(4)()()()(); });
t('siblings', () => { const f = n => () => () => { let i = 0; const g = () => n; const h = () => () => [i++, n, g()]; return h; }; return f(4)()()()(); });
t('object init', () => { const f = n => () => () => { let i = 0; return { a: { b() { return () => [i++, n]; } } }; }; return f(4)()().a.b()(); });
t('tagged', () => { const f = n => () => () => { let i = 0; return () => { with_ = 1; return () => [++i, n]; }; }; var with_; return f(4)()()()(); });
t('dec', () => { const f = (n, k) => () => () => () => { let i = 0; i++; return () => { const z = 1; return () => () => [i, n, k, z]; }; }; return f(1, 2)()()()()()(); });
for (const l of out) console.log(l);
(() => {
function G(o, k, f) { Object.defineProperty(o, k, { get: f.bind(null), configurable: true }); return o; }
function iter(n, mk) { var o = {}; G(o, 'x', function () { return function () { var i = 0; var it = {}; G(it, 'next', function () { return function () { return i < n ? mk(i++) : 0; }; }); return it; }; }); return o; }
console.log(iter(4, x=>x+5).x().next());
})();
(() => {
function G(f) { return f; }
function iter(n, mk) { return G(function () { return function () { var i = 0; var it = G(function () { return function () { return i < n ? mk(i++) : 0; }; }); return it; }; }); }
console.log(iter(4, x=>x+5)()()()());
})();
(() => {
function iter(n) { return function () { return function () { var i = 0; return function () { return function () { return i++ < n; }; }; }; }; }
console.log(iter(4)()()()());
})();
(() => {
const f = n => () => () => { let i = 0; return () => () => i++ < n; };
console.log(f(4)()()()());
})();
