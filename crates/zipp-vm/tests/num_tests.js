// `Number.isInteger(x)`, `isNaN(x)` and their kin in compiled code.
const out = [];
const heat = (f, n = 3000) => { for (let i = 0; i < n; i++) f(i); };
const M = Number.MAX_SAFE_INTEGER;
const nums = [0, -0, 1, -1, 1.5, -1.5, .1, 2 ** 31, -(2 ** 31), 2 ** 31 - 1, 2 ** 32, 2 ** 52, 2 ** 52 + .5, M, -M, M + 1, -M - 1, 2 ** 60, 1e300, -1e300, 5e-324, 1 - 2 ** -53, 4503599627370495.5, Number.MAX_VALUE, Infinity, -Infinity, NaN, 0 / 0];
const others = ['', '1', 'x', ' 7 ', 'Infinity', true, false, null, undefined, [], [1], [1, 2], {}, () => 1, new Number(3), new Date(5), new Date(NaN), 10n, Symbol.iterator, { valueOf: () => 4 }, { valueOf() { throw new RangeError('no'); } }, 'a'.repeat(40)];
const all = [...nums, ...others];
const bit = b => b === true ? '1' : b === false ? '0' : '?' + String(b);
// Of a value of any kind, of a double, of an integer, as a condition.
const nan = x => Number.isNaN(x), fin = x => Number.isFinite(x), int = x => Number.isInteger(x), safe = x => Number.isSafeInteger(x);
const dbl = x => { const y = x * 1.5 / 1.5; return bit(Number.isNaN(y)) + bit(Number.isFinite(y)) + bit(Number.isInteger(y)) + bit(Number.isSafeInteger(y)) + bit(isNaN(y)) + bit(isFinite(y)); };
const i32 = x => { const y = x | 0; return bit(Number.isNaN(y)) + bit(Number.isFinite(y)) + bit(Number.isInteger(y)) + bit(Number.isSafeInteger(y)) + bit(isNaN(y)) + bit(isFinite(y)); };
const cond = x => (Number.isNaN(x) ? 1 : 0) + (Number.isFinite(x) ? 2 : 0) + (Number.isInteger(x) ? 4 : 0) + (!Number.isSafeInteger(x) ? 8 : 0);
const bool = x => { const b = x > 1; return bit(Number.isNaN(b)) + bit(Number.isInteger(b)) + bit(Number.isFinite(b)) + bit(isNaN(b)) + bit(isFinite(b)); };
const own = x => bit(nan(x)) + bit(fin(x)) + bit(int(x)) + bit(safe(x)) + cond(x);
heat(i => { own(all[i % all.length]); dbl(nums[i % nums.length]); i32(nums[i % nums.length]); bool(i % 3); });
out.push(all.map(own).join(' '), nums.map(dbl).join(' '), nums.map(i32).join(' '), [0, 1, 2].map(bool).join(' '));
// The global two convert what they are given.
const gnan = x => { try { return isNaN(x); } catch (e) { return e.name; } }, gfin = x => { try { return isFinite(x); } catch (e) { return e.name; } };
heat(i => { gnan(nums[i % nums.length]); gfin(nums[i % nums.length]); });
out.push(nums.map(x => bit(gnan(x)) + bit(gfin(x))).join(' '));
heat(i => { gnan(all[i % all.length]); gfin(all[i % all.length]); }, 1500);
out.push(all.map(x => bit(gnan(x)) + bit(gfin(x))).join(' '));
let turns = 0; const count = { valueOf() { turns++; return turns; } };
const plain = x => isNaN(x) || !isFinite(x); heat(i => plain(i / 2)); out.push([plain(count), plain('q'), plain('4'), turns].join());
// In a small function, in a loop, in a callback; other argument counts.
const isNum = v => typeof v === 'number' && !isNaN(v), clean = v => Number.isInteger(v) ? v : 0;
const sum = list => { let t = 0; for (const v of list) if (isNum(v) && Number.isFinite(v)) t += clean(v); return t; };
heat(i => sum(all), 200); out.push(sum(all), all.filter(x => Number.isInteger(x)).length, all.filter(Number.isInteger).length, nums.some(x => isNaN(x)));
const none = () => [Number.isInteger(), Number.isNaN(), isNaN(), isFinite(), Number.isInteger(1, 2), isNaN(1, NaN), Number.isNaN(...[NaN])].map(bit).join('');
heat(none); out.push(none());
let kept = 0; const typed = new Float64Array([1.5, NaN, 3, -Infinity, -0]); heat(i => { const v = typed[i % 5]; if (Number.isNaN(v)) kept++; if (Number.isInteger(v)) kept += 3; if (isFinite(v)) kept += 7; }); out.push(kept);
// Functions that change.
const report = tag => out.push(tag + ' ' + [1, 1.5, NaN, 'x'].map(x => own(x) + bit(gnan(x))).join(' '));
report('before');
const { isInteger, isNaN: nn } = Number, g = isNaN;
Number.isInteger = x => 'I' + String(x); report('isInteger'); heat(i => int(i)); report('hot'); Number.isInteger = isInteger; report('back');
Number.isNaN = isInteger; report('isNaN'); Number.isNaN = nn; globalThis.isNaN = () => 'G'; report('global'); heat(i => gnan(i)); report('hot'); globalThis.isNaN = g; report('back');
Object.defineProperty(Number, 'isFinite', { get() { return () => 'got'; }, configurable: true }); report('getter');
console.log(out.join('\n'));
