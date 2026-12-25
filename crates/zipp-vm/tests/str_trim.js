// `s.trim()` in compiled code: often the string itself.
const out = [];
const show = s => typeof s === 'string' ? s.length + JSON.stringify(s) : String(s);
const heat = (f, n = 3000) => { for (let i = 0; i < n; i++) f(i); };
const t = s => s.trim(), both = s => s.trim().toLowerCase(), eq = s => s.trim() === s, len = s => s.trim().length;
const base = 'abcdefghijklmnopqrstuvwxyz';
const texts = [''];
for (let n = 1; n <= 26; n++) { const s = base.slice(0, n); texts.push(s, ' ' + s, s + ' ', '\t' + s + '\n', '  ' + s + '  '); }
heat(i => { const s = texts[i % texts.length]; t(s); both(s); eq(s); len(s); });
out.push(texts.map(s => show(t(s)) + (eq(s) ? '=' : '') + len(s)).join(' '));
// Every character at either end, alone, and twice.
const codes = []; for (let c = 0; c < 256; c++) codes.push(c); codes.push(0x1680, 0x180e, 0x2000, 0x200a, 0x200b, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff, 0xfffd, 0xd83d, 0xde00);
for (const f of [c => c, c => c + 'x', c => 'x' + c, c => c + 'x' + c, c => c + c, c => c + 'abcdefg', c => 'abcdefg' + c, c => c + base, c => base + c, c => 'a' + c + 'b']) {
  const all = codes.map(c => f(String.fromCharCode(c)));
  heat(i => t(all[i % all.length]), 600);
  out.push(all.map(s => { const r = t(s); return r === s ? '.' : r === '' ? '0' : String(s.length - r.length); }).join(''));
}
out.push([' \u{1F600} ', '\u{1F600}', ' é', 'é ', '\ud83d ', ' \ude00'].map(s => show(t(s))).join(' '));
// Ropes, results that live on, a list in a callback.
let kept = [];
heat(i => { const s = (i & 1 ? ' ' : '') + 'key' + i + (i & 2 ? ' = value ' : '') + (i & 4 ? '\n' : ''); const r = t(s); if (i % 211 === 0) kept.push(r, both(' A' + r)); });
out.push(kept.map(show).join(' '));
const line = ' a, b ,c , ,d,\te\r\n';
const parts = () => line.split(',').map(x => x.trim()).filter(x => x).join('|');
heat(parts, 800);
out.push(parts(), line.split(',').map(x => x.trim().length).join());
// No strings, and a method that changes.
const any = v => { try { return show(v.trim()); } catch (e) { return e.name; } };
heat(i => any(i & 1 ? ' a' : 'b' + i));
out.push([new String(' x '), null, undefined, 5, [' a'], { trim: () => 'own' }, { trim() { return this; } }.trim, 'z '].map(any).join(' '));
const one = s => s.trim(); heat(i => one(i & 1 ? 'word' : ' word'));
const all = tag => out.push(tag + ' ' + [one('ab'), one(' ab'), t('ab '), any('ab ')].map(show).join(' '));
all('before'); const { trim } = String.prototype;
String.prototype.trim = function () { return '<' + this + '>'; }; all('patched'); heat(i => one('word')); all('patched, hot');
String.prototype.trim = trim; all('restored'); String.prototype.more = 1; all('another'); heat(i => one(' word')); all('another, hot');
Object.defineProperty(String.prototype, 'trim', { get() { return () => 'got'; }, configurable: true }); all('getter');
Object.defineProperty(String.prototype, 'trim', { value: trim, configurable: true, writable: true }); all('back');
console.log(out.join('\n'));
