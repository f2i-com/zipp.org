const L = (...a) => { try { console.log(...a); } catch (e) { console.log(e.name); } };
class T { toString() { return 'mine'; } } class U extends T {} const sym = Symbol('q'); 
const vals = [1, -0, 1.5, NaN, 'str', '42px', '1e3', '', true, null, undefined, 10n, sym, [1, 'b'], { a: 1 }, new T(), new U(), { valueOf() { return 7; } }, { toString() { return '8'; } }, { toString: 5 }, { x: 9 }, [3], [], () => 1, function f() {}, new Date(0), /x/g, new Map([[1, 2]]), { toJSON() { return 'J'; } }, Object(5), Object('w')];
for (const s of ['s', 'd', 'i', 'f', 'c']) vals.forEach((v, i) => console.log(s, i, '|%' + s + '|', v));
vals.forEach((v, i) => console.log('%s|', v, 'rest', i)); 
for (const s of ['s', 'd', 'i', 'f', 'c']) vals.forEach((v, i) => L('%' + s + '|', v));
[1, 'x', null, undefined, true, { a: [1] }, [1, 'b'], { toJSON() { return 'J'; } }, sym, () => 1].forEach((v) => console.log('%j|', v));
[1, 'x', null, undefined, true, { a: [1] }, [1, 'b']].forEach((v) => console.log('%O|', v));
console.log('%%'); console.log('%% a', 1); console.log('100%', 1); console.log('%', 1); console.log('%s'); console.log('%s %s', 1); console.log('%x %s', 1, 2); console.log('%s%s', 'a', 'b', 'c', { d: 1 }); console.log('%s%%%s', 1, 2); console.log('%%%s', 1); console.log('a%cb%cc', 'color: red', '');
console.log(1, '%s', 2); console.log(['%s'], 2); console.log('%5d', 3); console.log('%d%', 3); console.log('é%s😀%s', 'ü', '\ud800'); console.info('%s i', 1);
for (const f of [() => console.log('%d', { valueOf() { throw new Error('v'); } }), () => console.log('%s', { toString() { throw new Error('t'); } }), () => console.log('%j', { toJSON() { throw new Error('j'); } }), () => console.log('%i', { toString() { throw new Error('i'); } })]) try { f(); console.log('none'); } catch (e) { console.log(e.message); }
const cyc = {}; cyc.c = cyc; try { console.log('%j', cyc); } catch (e) { console.log(e.name); }
