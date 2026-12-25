// `s.startsWith("lit"[, at])` and `s.endsWith("lit")` in compiled code.
const out = [];
const log = (...a) => out.push(a.map(x => typeof x === 'string' ? x : String(x)).join(' '));
const heat = (f, n = 3000) => { for (let i = 0; i < n; i++) f(i); };
const base = 'abcdefghijklmnopqrstuvwxyz';

// One literal of every length up to one past the longest done in place.
const S = {
  l0: s => s.startsWith(''), l1: s => s.startsWith('a'), l2: s => s.startsWith('ab'), l3: s => s.startsWith('abc'),
  l4: s => s.startsWith('abcd'), l5: s => s.startsWith('abcde'), l6: s => s.startsWith('abcdef'), l7: s => s.startsWith('abcdefg'),
  l8: s => s.startsWith('abcdefgh'), l9: s => s.startsWith('abcdefghi'), l10: s => s.startsWith('abcdefghij'),
  l11: s => s.startsWith('abcdefghijk'), l12: s => s.startsWith('abcdefghijkl'), l13: s => s.startsWith('abcdefghijklm'),
  l14: s => s.startsWith('abcdefghijklmn'), l15: s => s.startsWith('abcdefghijklmno'), l16: s => s.startsWith('abcdefghijklmnop'),
  l17: s => s.startsWith('abcdefghijklmnopq'),
};
const E = {
  l0: s => s.endsWith(''), l1: s => s.endsWith('z'), l2: s => s.endsWith('yz'), l3: s => s.endsWith('xyz'), l4: s => s.endsWith('wxyz'),
  l5: s => s.endsWith('vwxyz'), l6: s => s.endsWith('uvwxyz'), l7: s => s.endsWith('tuvwxyz'), l8: s => s.endsWith('stuvwxyz'),
  l9: s => s.endsWith('rstuvwxyz'), l12: s => s.endsWith('opqrstuvwxyz'), l15: s => s.endsWith('lmnopqrstuvwxyz'),
  l16: s => s.endsWith('klmnopqrstuvwxyz'), l17: s => s.endsWith('jklmnopqrstuvwxyz'),
};
const P = {
  p1: (s, i) => s.startsWith('c', i), p2: (s, i) => s.startsWith('cd', i), p3: (s, i) => s.startsWith('cde', i), p5: (s, i) => s.startsWith('cdefg', i),
  p8: (s, i) => s.startsWith('cdefghij', i), p11: (s, i) => s.startsWith('cdefghijklm', i), p16: (s, i) => s.startsWith('cdefghijklmnopqr', i),
};
const bits = a => a.map(x => x === true ? '1' : x === false ? '0' : '?').join('');
const strs = [], ends = [];
for (let n = 0; n <= 26; n++) { strs.push(base.slice(0, n)); ends.push(base.slice(26 - n)); }
// The same texts with one character changed.
const off = [];
for (let k = 0; k < 18; k++) off.push(base.slice(0, k) + '!' + base.slice(k + 1), base.slice(0, k) + '!');
const offEnd = off.map(s => [...s].reverse().join('').replace(/[a-y]/g, c => c));
for (const k in S) heat(i => S[k](strs[i % 27]));
for (const k in E) heat(i => E[k](ends[i % 27]));
for (const k in P) heat(i => P[k](strs[i % 27], i % 5));
for (const k in S) log('S', k, bits(strs.map(s => S[k](s))), bits(off.map(s => S[k](s))));
for (const k in E) log('E', k, bits(ends.map(s => E[k](s))), bits(offEnd.map(s => E[k](s))));
const places = [0, 1, 2, 3, 5, 25, 26, 27, 1000, -1, -0, 2.0, 2.7, -3.5, NaN, Infinity, -Infinity, 2 ** 31, 2 ** 32 + 2, undefined, null, '2', true, [2], { valueOf: () => 2 }];
for (const k in P) log('P', k, places.map(at => bits(strs.map(s => P[k](s, at)))).join(' '));

// Texts that are not packed ASCII: wide characters, halves of a pair, ropes, slices.
const wide = ['é', 'aé', 'éa', 'abé', 'abcdefghé', '\u{1F600}ab', 'ab\u{1F600}', '\ud83dab', 'ab\ude00', '\0', 'a\0', '\0a', 'ab\0', '\x7f', '\x80'];
const ab = s => s.startsWith('ab'), abAt = (s, i) => s.startsWith('ab', i), endAb = s => s.endsWith('ab'), nul = s => s.startsWith('\0'), endNul = s => s.endsWith('\0'), eac = s => s.startsWith('é');
heat(i => { const s = strs[i % 27]; ab(s); abAt(s, i & 3); endAb(s); nul(s); endNul(s); eac(s); });
log('wide', bits(wide.map(ab)), bits(wide.map(s => abAt(s, 1))), bits(wide.map(s => abAt(s, 2))), bits(wide.map(endAb)), bits(wide.map(nul)), bits(wide.map(endNul)), bits(wide.map(eac)));
let ropes = '';
heat(i => { const s = 'a' + (i & 1 ? 'b' : 'c') + i + 'tail of a rope ' + i + 'ab'; ropes += i % 500 === 0 ? bits([ab(s), abAt(s, 1), endAb(s)]) : ''; });
log('ropes', ropes);
let sl = '';
heat(i => { const s = base.slice(i % 9, i % 9 + i % 20); if (i % 100 === 0) sl += bits([ab(s), S.l9(s), P.p5(s, 2), E.l2(s)]); });
log('slices', sl);

// In a condition, a chain, a loop over the text, with the position in a captured variable.
function kind(s) { if (s.startsWith('--')) return 'long'; if (s.startsWith('-')) return 'short'; if (!s.endsWith('.js') && !s.endsWith('.mjs')) return 'word'; return s.startsWith('.', 1) || s.startsWith('/') ? 'path' : 'file'; }
const args = ['--x', '-x', '', '-', '--', 'a.js', 'a.mjs', '/a.js', 'x.js', '.js', 'js', 'word', '..js'];
heat(i => kind(args[i % args.length]));
log('kind', args.map(kind).join());
function scan(text) {
  let at = 0, n = 0; const seen = [];
  const skip = k => { at += k; };
  while (at < text.length) {
    if (text.startsWith('/*', at)) { n++; skip(2); while (at < text.length && !text.startsWith('*/', at)) skip(1); skip(2); }
    else if (text.startsWith('||', at)) { seen.push(at); skip(2); }
    else skip(1);
  }
  return n + ':' + seen.join();
}
const text = 'a /* b || c */ || d /**/ || e /* open';
heat(() => scan(text), 600);
log('scan', scan(text), scan(''), scan('||'), scan('/*'), scan(text + '\u00e9||'));
const flags = ['-a', 'b', '--c', '-', '', 'd-'];
const list = () => [flags.filter(f => f.startsWith('-')).join('|'), flags.some(f => f.endsWith('-')), flags.every(f => f.startsWith('-')), flags.find(f => f.startsWith('--')), flags.findIndex(f => f.endsWith('d-')), flags.map(f => f.startsWith('-') ? 1 : 0).join('')].join();
heat(list, 800);
log('list', list());

// Values: kept, returned, negated, compared.
const keep = s => { const a = s.startsWith('x'), b = s.endsWith('x'); return [a, b, a === b, !a, a + 1, typeof b].join('/'); };
heat(i => keep(i & 1 ? 'x' + i : i + 'x'));
log('keep', keep('x'), keep('xy'), keep('yx'), keep('y'));

// What is no string, or has a method of its own.
const own = { startsWith: (...a) => 'own ' + a.join(), endsWith() { return this.v; }, v: 7 };
const mixed = v => { try { return String(v.startsWith('ab', 1)) + ' ' + String(v.endsWith('ab')); } catch (e) { return e.name; } };
heat(i => mixed(i % 3 ? 'xab' : 'ab' + i));
log('mixed', [own, 'xab', new String('xab'), null, undefined, 5, ['ab'], { startsWith: null }, own, 'aab'].map(mixed).join('; '));
const viaCall = v => { try { return [String.prototype.startsWith.call(v, 'ab'), String.prototype.endsWith.call(v, 'ab')].join(); } catch (e) { return e.name; } };
heat(i => viaCall('ab' + i));
log('call', ['ab', 5, null, own, ['ab']].map(viaCall).join('; '));

// The methods change while the code that uses them is compiled.
const first = s => s.startsWith('ab'), last = s => s.endsWith('yz'), split = (s, o) => s.startsWith('ab', o.at);
const all = tag => log(tag, [first('abc'), first('xbc'), last('xyz'), last('abc'), split('xab', { at: 1 }), ab('ab'), kind('--x'), list()].map(String).join(' '));
heat(i => { first(strs[i % 27]); last(ends[i % 27]); split(strs[i % 27], { at: i & 1 }); });
all('before');
const { startsWith, endsWith } = String.prototype;
String.prototype.extra = 1; all('another'); delete String.prototype.extra;
String.prototype.startsWith = function (a, b) { return 'S' + this + a + (b ?? ''); }; all('patched');
heat(i => { first(strs[i % 27]); split(strs[i % 27], { at: i & 1 }); }); all('patched, hot');
String.prototype.startsWith = startsWith; all('restored');
// The argument itself changes the method that was already read.
const during = s => s.startsWith('ab', (String.prototype.startsWith = () => 'late', 0));
log('during', during('abc'), first('abc')); String.prototype.startsWith = startsWith; log('during', during('xbc'), first('abc')); String.prototype.startsWith = startsWith;
Object.defineProperty(String.prototype, 'endsWith', { get() { return () => 'got'; }, configurable: true }); all('getter');
delete String.prototype.endsWith; log('deleted', (() => { try { return last('xyz'); } catch (e) { return e.name; } })());
Object.defineProperty(String.prototype, 'endsWith', { value: endsWith, writable: true, configurable: true }); all('back');
heat(i => { first(strs[i % 27]); last(ends[i % 27]); }); all('back, hot');
console.log(out.join('\n'));
