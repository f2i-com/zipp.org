// `s.indexOf('p')` and `s.includes('p')` with a one-character literal.
const out = [];
const heat = (f, n = 3000) => { for (let i = 0; i < n; i++) f(i); };
const at = s => s.indexOf('p'), has = s => s.includes('p'), dot = s => s.indexOf('.') + 1, nul = s => s.indexOf('\0'), wide = s => s.indexOf('é'), none = s => s.indexOf(''), two = s => s.indexOf('pq');
const texts = ['', 'p', 'q', 'pp', '\0', '.p'];
for (let n = 1; n < 40; n++) texts.push('x'.repeat(n) + 'p', 'p' + 'x'.repeat(n), 'x'.repeat(n), 'x'.repeat(n) + '.' + 'pq'.repeat(n));
texts.push('é', 'ép', 'éép.', '\u{1F600}p', '\ud83dp', '漢字p.', '\xffp', 'x'.repeat(20) + 'ép', '\xe9', '\u0070\u0301');
const ask = s => [at(s), has(s), dot(s), nul(s), wide(s), none(s), two(s)].join();
heat(i => ask(texts[i % texts.length]));
out.push(texts.map(ask).join(' '));
// Ropes, numbers' texts, arrays, things that are no text, and other callees.
let t = 0; heat(i => { t = (t * 31 + at('k' + i + 'xxxxxxxxxxxxxxxxx' + 'p' + i) + dot(String(i / 8)) + at('w'.repeat(i % 50) + 'p')) | 0; }); out.push(t);
const any = v => { try { return v.indexOf('p') + '/' + v.includes('p'); } catch (e) { return e.name; } };
const things = ['ap', ['a', 'p'], [], [, 'p'], new String('xxp'), 5, null, undefined, {}, { indexOf: () => 'own', includes: x => x }, new Uint8Array(2)];
heat(i => any(things[i % things.length]));
out.push(things.map(any).join(' '));
// Methods that change.
const all = tag => out.push(tag + ' ' + ['ap', 'é.p', 'x'].map(ask).join(' ') + ' ' + any('xp') + ' ' + any(['p']));
all('before'); const { indexOf } = String.prototype;
String.prototype.indexOf = function (x) { return '<' + this + x + '>'; }; all('patched'); heat(i => at('ap')); all('patched, hot');
String.prototype.indexOf = indexOf; all('restored'); String.prototype.more = 1; all('another'); heat(i => at('ap')); all('another, hot');
String.prototype.indexOf = Array.prototype.indexOf; all('of Array'); String.prototype.indexOf = indexOf; all('back');
console.log(out.join('\n'));
