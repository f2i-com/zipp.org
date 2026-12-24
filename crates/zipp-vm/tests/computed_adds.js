'use strict';
const out = []; const log = (n, v) => out.push(n + ': ' + (typeof v === 'string' ? v : JSON.stringify(v)));
const hot = (n, f, reps = 3000) => { let r; for (let i = 0; i < reps; i++) r = f(i); log(n, r); };
const K = ['id', 'class', 'href', 'title', 'x-y', 'a']; const S = Symbol('s');
const put = (o, k, v) => { o[k] = v; return o; };
const tried = f => { try { return f(); } catch (e) { return e.name; } };
hot('one', i => put({}, K[i % 4], i & 7)); hot('two', i => put(put({}, K[i & 3], 1), K[(i + 1) & 3], 2));
hot('many', i => { const o = {}; for (const k of K) o[k] = k.length; return o; }); hot('again', i => { const o = {}; for (const k of K) { o[k] = 1; o[k] = 2; } return o; });
hot('sixty', i => { const o = {}; for (let j = 0; j < 60; j++) o['k' + j] = j; return Object.keys(o).length + o.k59; }, 400);
hot('grows a literal', i => put({ p: 1, q: 2 }, 'r', { z: i & 1 })); hot('sliced', i => { const s = 'id=1 class=2'; return put(put({}, s.slice(0, 2), 1), s.slice(5, 10), 2); });
hot('joined', i => put({}, 'da' + 'ta-' + (i & 3), i & 3)); hot('numbers', i => put(put(put({}, 'b', 1), '7', 2), 3, 3)); hot('symbol', i => put({ a: 1 }, S, 5)[S]);
hot('odd names', i => ['', '-1', '01', '1.5', '@@iterator', '@@#a', 'é', '日本', 'constructor', 'toString', 'length'].map(k => Object.keys(put({}, k, 1))[0] === k));
// `__proto__` sets the prototype, unless a literal's own.
hot('__proto__', i => { const o = put({}, '__proto__', { up: 1 }); return [Object.keys(o).length, o.up]; });
hot('own __proto__', i => { const o = { ['__proto__']: 1 }; return Object.keys(o).concat(o.__proto__); });
hot('both', i => [Object.keys({ ['__proto__']: 1 }).length, Object.keys(put({}, '__proto__', null)).length]);
hot('literal then store', i => [{ ['id']: 1 }, put({}, 'id', 2), { ['class']: 1 }, put({}, 'class', 2)]);
hot('literal symbol', i => { const o = { ['@@s']: 1, [S]: 2 }; return Object.keys(o).concat(o[S], put({}, '@@s', 3)[S] === undefined); });
// Objects that may not take the key.
const sealed = [Object.freeze({}), Object.seal({ a: 1 }), Object.preventExtensions({ b: 1 })];
hot('not extensible', i => sealed.map(o => tried(() => put(o, 'id', 1)))); hot('unchanged', i => sealed);
// Prototypes with a setter or a read-only property of the name.
let got = 0; const up = { set id(v) { got += v; }, get href() { return 9; } }; Object.defineProperty(up, 'class', { value: 5 });
hot('inherited setter', i => { const o = Object.create(up); o[K[0]] = 1; return Object.keys(o).length; }); log('stored', got);
hot('inherited getter', i => tried(() => put(Object.create(up), K[2], 1))); hot('inherited read-only', i => tried(() => put(Object.create(up), K[1], 1)));
hot('inherited other', i => Object.keys(put(Object.create(up), K[3], 1))); hot('no prototype', i => Object.keys(put(Object.create(null), K[i & 1], 1)));
// Object.prototype changes under a warm site.
const f = (i, k = K[i & 3]) => { const o = {}; o[k] = 1; return Object.keys(o).length; };
hot('clear', f); let hits = 0;
Object.defineProperty(Object.prototype, 'href', { configurable: true, set(v) { hits += v; } }); let n = 0; for (let i = 0; i < 400; i++) n += f(i); log('a setter there', [n, hits]);
delete Object.prototype.href; hot('gone again', f);
Object.defineProperty(Object.prototype, 'id', { configurable: true, writable: false, value: 1 }); hot('read-only there', i => tried(() => f(i, 'id'))); delete Object.prototype.id; hot('writable again', i => f(i, 'id'));
Object.prototype.title = 1; hot('plain data there', i => f(i, 'title')); delete Object.prototype.title;
// The receiver's prototype is set after the site is warm.
const g = o => { o[K[0]] = 1; return Object.keys(o).length; };
hot('warm', i => g({})); hot('then with a setter', i => { const o = {}; Object.setPrototypeOf(o, up); return g(o); }, 50); hot('and plain', i => g({}));
// Other receivers at the same site.
class A { constructor() { this.a = 1; } set href(v) { this.b = v; } } class B extends A {} function F() {} F.prototype.z = 1;
hot('instance', i => { const o = new A(); o[K[i & 1]] = 1; o[K[2]] = 4; return o; }); hot('subclass', i => { const o = new B(); o[K[i & 1]] = 1; o[K[2]] = 4; return o; });
hot('function', i => { const h = () => 1; h[K[0]] = 5; return h.id; }); hot('constructed', i => put(new F(), K[0], 1)); hot('array', i => put([1], K[0], 1).id);
hot('map', i => put(new Map(), K[0], 1).id); hot('class itself', i => { class Q {} Q[K[0]] = 1; return Q.id; }); hot('its prototype', i => { class Q {} Q.prototype[K[0]] = 1; return new Q().id; }, 300);
hot('proxy', i => { const l = []; put(new Proxy({}, { set(t, k, v) { l.push(k, v); return true; } }), K[0], 1); return l; }); hot('primitive', i => tried(() => put(5, K[0], 1)));
hot('attributes kept', i => { const o = {}; Object.defineProperty(o, 'h', { value: 1, configurable: true }); o[K[0]] = 1; return [Object.keys(o), Object.getOwnPropertyDescriptor(o, 'h').writable]; });
hot('after delete', i => { const o = { a: 1, b: 2 }; delete o.a; o[K[0]] = 1; o.a = 3; return o; });
hot('read back', i => { const o = {}; const k = K[i & 3]; o[k] = i & 7; const a = o[k]; o[k] = a + 1; return o[k]; }); hot('named read', i => { const o = {}; o[K[0]] = i & 7; o[K[1]] = 2; return o.id + o.class; });
const kept = []; for (let i = 0; i < 20000; i++) { const o = {}; o[K[i & 3]] = { i }; o[K[(i + 1) & 3]] = [i]; if (i % 1000 === 0) kept.push(o); } log('kept', kept.map(o => Object.values(o).map(v => v.i ?? v[0])));
globalThis[K[4]] = 3; log('global', globalThis['x-y']);
hot('for global', i => { globalThis['g' + (i & 3)] = i; return globalThis.g1; });
console.log(out.join('\n'));
