// A program's own iterator that is itself an Array, a typed array, a Map or a Set.
{
const mk = (kind) => ({ [Symbol.iterator]() { const a = [10, 20, 30, 40, 50]; let i = 0; if (kind & 1) a.next = () => ({ done: i === 2, value: i++ }); if (kind & 2) a.return = () => { log.push('closed'); return {}; }; if (kind & 4) a.extra = 1; return a; } });
let log = [];
const f = (a, k) => { let s = ''; for (const x of a) { s += x + ','; if (x === k) break; } return s; };
const plain = [1, 2, 3, 4];
for (const kind of [1, 3, 5, 7]) { const g = new Function('a', 'k', "let s = ''; for (const x of a) { s += x + ','; if (x === k) break; } return s;"); let r; for (let i = 0; i < 400; i++) { log = []; r = g(i < 200 ? plain : mk(kind), i & 1 ? 1 : 77); } console.log(kind, r, log.join()); r = g(mk(kind), 0); console.log(r, log.join()); }
for (const kind of [1, 3, 5, 7]) { const g = new Function('a', 'k', "let s = ''; for (const x of a) { s += x + ','; if (x === k) break; } return s;"); let r; const it = mk(kind); for (let i = 0; i < 400; i++) { log = []; r = g(it, i & 1 ? 1 : 77); } console.log(kind, r, log.join()); }
const own = [1, 2, 3]; own.return = () => { log.push('never'); return {}; }; own.next = 5; log = []; { let r; for (let i = 0; i < 400; i++) r = f(own, 2); console.log(r, log.join()); }
for (const kind of [0, 2]) try { f(mk(kind), 1); } catch (e) { console.log(e.name); }
}
const log = [];
const mk = (base, n = 3) => ({ [Symbol.iterator]() { const a = base(); let i = 0; a.next = function (v) { log.push('n' + (this === a)); return { done: i === n, value: i++ }; }; a.return = function () { log.push('r' + (this === a)); return {}; }; a.throw = e => { log.push('t' + e); return { done: true, value: 'thrown' }; }; return a; } });
const bases = { array: () => [10, 20, 30, 40, 50], typed: () => new Uint8Array([9, 8, 7]), map: () => new Map([[1, 2], [3, 4]]), set: () => new Set([5, 6, 7, 8]) };
const uses = {
  forof: s => { let r = ''; for (const x of s) r += x; return r; }, breaks: s => { for (const x of s) if (x === 1) break; }, throws: s => { try { for (const x of s) throw 'e' + x; } catch (e) { return e; } },
  spread: s => [...s].join(), args: s => Math.max(...s), set: s => new Set(s).size, from: s => Array.from(s, x => x * 2).join(), typed: s => new Uint8Array(s).join(), pair: s => { const [a, b] = s; return a + ',' + b; }, rest: s => { const [a, ...b] = s; return a + ':' + b; }, none: s => { const [] = s; }, assign: s => { let a, b; [a, b] = s; return b; },
  deleg: s => { const g = (function* () { return yield* s; })(); const r = [g.next().value, g.next().value]; r.push(g.return(5).value); return r.join(); }, delegThrow: s => { const g = (function* () { return yield* s; })(); g.next(); return g.throw('x').value; }, helper: s => Iterator.from(s).map(x => x + 1).toArray().join(), entries: s => { try { return Object.fromEntries(s); } catch (e) { return e.name; } }, weak: s => { try { return new Map(s); } catch (e) { return e.name; } }, group: s => JSON.stringify(Object.groupBy(s, x => x & 1)),
};
for (const [bn, base] of Object.entries(bases)) for (const [un, use] of Object.entries(uses)) { log.length = 0; let r; try { r = use(mk(base)); } catch (e) { r = 'threw ' + (e?.name ?? e); } console.log(bn, un, String(r), log.join()); }
// No `next` of its own: not an iterator.
for (const [bn, base] of Object.entries(bases)) for (const un of ['forof', 'spread', 'pair', 'set']) { try { uses[un]({ [Symbol.iterator]: base }); console.log(bn, un, 'ran'); } catch (e) { console.log(bn, un, e.name); } }
// `return` that a walked iterable gains is nobody's.
for (const [bn, base] of Object.entries(bases)) for (let i = 0; i < 300; i++) { log.length = 0; const s = base(); for (const x of s) { s.return = () => { log.push('called'); return 1; }; break; } if (i === 299) console.log(bn, 'gained', log.join()); }
// Asynchronous loops.
(async () => {
  for (const [bn, base] of Object.entries(bases)) {
    log.length = 0; let r = ''; for await (const x of mk(base)) r += x; console.log(bn, 'await', r, log.join());
    log.length = 0; for await (const x of mk(base)) break; console.log(bn, 'await break', log.join());
    log.length = 0; const am = { [Symbol.asyncIterator]() { const a = base(); let i = 0; a.next = async () => ({ done: i === 3, value: i++ }); a.return = async () => { log.push('ar'); return {}; }; return a; } };
    r = ''; for await (const x of am) r += x; for await (const x of am) break; console.log(bn, 'async', r, log.join());
    log.length = 0; const g = (async function* () { return yield* mk(base); })(); r = [(await g.next()).value, (await g.next()).value, (await g.return(4)).value]; console.log(bn, 'async deleg', r.join(), log.join());
    log.length = 0; console.log(bn, 'all', (await Promise.all(mk(base))).join(), log.join());
  }
})();
