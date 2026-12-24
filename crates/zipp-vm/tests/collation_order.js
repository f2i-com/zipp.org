// `localeCompare` and `Intl.Collator` in the root collation's order: ASCII
// whole, and what is not a letter of the rest of Unicode around it.
const show = x => x > ' ' && x < '\x7f' ? x : '\\x' + x.charCodeAt(0).toString(16);
const ascii = Array.from({ length: 128 }, (_, i) => String.fromCharCode(i));
const sorted = [...ascii].sort((a, b) => a.localeCompare(b) || (a < b ? -1 : 1));
console.log(sorted.map((x, i) => (i === 0 ? '' : sorted[i - 1].localeCompare(x) === 0 ? '=' : ' ') + show(x)).join(''));

const words = ['a-b', 'a_b', 'a b', 'ab', 'aB', 'Ab', 'AB', 'a.b', 'a/b', 'a+b', 'a1', 'a10', 'a2', 'A1', '1a', '$a', '{a', '~a', '_a', '-a', '@a/b', '@a-b', 'éa', 'ea', 'eb', 'Éa', 'Ea', 'zebra', 'Zebra', 'ñ', 'n', 'o', '“a”', '…', '€5', '', 'a\0b', 'co-op', 'coop', 'CO-OP', 'résumé', 'resume', 'Resume', 'Résumé', 'α', 'β', 'я', 'а', '中', '😀', 'a😀', 'a中'];
const by = f => [...words].sort((a, b) => f(a, b) || (a < b ? -1 : a > b ? 1 : 0)).map(x => x.replace('\0', '\\0')).join(' ');
console.log(by((a, b) => a.localeCompare(b)));
const plain = new Intl.Collator();
console.log(by(plain.compare) === by((a, b) => a.localeCompare(b)), by((a, b) => a.localeCompare(b, 'en')) === by(plain.compare), by((a, b) => a.localeCompare(b, undefined, {})) === by(plain.compare));
for (const o of [{ sensitivity: 'base' }, { sensitivity: 'accent' }, { sensitivity: 'case' }, { caseFirst: 'upper' }, { ignorePunctuation: true }, { numeric: true }, { numeric: true, ignorePunctuation: true, sensitivity: 'base' }]) {
  const c = new Intl.Collator('en', o);
  console.log(JSON.stringify(o), by(c.compare));
  console.log([['a', 'A'], ['aB', 'Ab'], ['e', 'é'], ['E', 'é'], ['a\0', 'a'], ['a+b', 'ab'], ['a-b', 'ab'], ['a$', 'a'], ['x9', 'x10'], ['x09', 'x9'], ['a-2', 'a_10'], ['', '\0'], ['', '-']].map(([a, b]) => c.compare(a, b)).join(' '));
}

// Every pair both ways, and transitive through a sort of made-up names.
let seed = 7; const rnd = n => (seed = Math.imul(seed, 1103515245) + 12345 >>> 0, (seed >>> 8) % n);
const names = Array.from({ length: 400 }, () => Array.from({ length: rnd(6) }, () => 'aAbBzZ09_-. $é\0'[rnd(15)]).join(''));
let bad = 0, sum = 0;
for (const a of names) for (const b of names) { const x = a.localeCompare(b); sum = (Math.imul(sum, 31) + x) | 0; if (x !== -b.localeCompare(a) || x !== plain.compare(a, b)) bad++; }
console.log(bad, sum);
names.sort((a, b) => a.localeCompare(b)); for (let i = 0; i < names.length; i++) for (let j = i + 1; j < names.length; j += 7) if (names[i].localeCompare(names[j]) > 0) bad++;
console.log(bad);

// What is converted, and when; a replaced method seen by a compiled site.
const cmp = (a, b) => a.localeCompare(b); for (let i = 0; i < 3000; i++) cmp('x' + (i & 7), 'x3');
console.log(cmp('1', 1), cmp('undefined'), cmp('null', null), cmp('x,y', ['x', 'y']), cmp('b', { toString: () => 'a' }));
for (const f of [() => cmp('a', Symbol()), () => cmp('a', { toString() { throw new RangeError('mine'); } }), () => cmp(null, 'a'), () => 'a'.localeCompare('b', 'not a tag!'), () => 'a'.localeCompare('b', 'en', { sensitivity: 'none' })]) try { console.log(f()); } catch (e) { console.log(e.name); }
const real = String.prototype.localeCompare; String.prototype.localeCompare = () => 42; console.log(cmp('a', 'b')); String.prototype.localeCompare = real; console.log(cmp('a', 'b'));
const long = 'q'.repeat(5000); console.log(cmp(long, long + 'a'), cmp(long + 'B', long + 'b'), cmp(long, long));
