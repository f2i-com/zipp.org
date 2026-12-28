// Text with half a surrogate pair through built-ins that build new text.
const L = 'a\ud83db', H = '\ude00x', out = [];
const say = (name, ...v) => out.push(name + ' ' + v.map(x => typeof x === 'string' ? JSON.stringify(x) : String(x)).join(' '));
for (const k of ['anchor', 'big', 'blink', 'bold', 'fixed', 'fontcolor', 'fontsize', 'italics', 'link', 'small', 'strike', 'sub', 'sup']) say(k, L[k](H), 'x'[k]('"' + L + '"'));
say('unescape', unescape(L), unescape('%uD83D'), unescape('%uD83D%uDE00'), unescape('%41' + H), unescape('%uD83' + L), unescape('%'), unescape('\ud83d%uDE00'));
say('escape', escape(L), escape(H), unescape(escape(L + H)) === L + H);
const named = { [L]() {}, get [L]() { return 1; } }, plain = { [L]: function () {} }[L];
say('bound', plain.name, plain.bind().name, plain.bind().bind().name);
const redefined = function () {}; Object.defineProperty(redefined, 'name', { value: H });
say('redefined', redefined.bind().name);
say('getter', Object.getOwnPropertyDescriptor(named, L).get.name);
const tagged = { [Symbol.toStringTag]: L };
say('tag', String(tagged), Object.prototype.toString.call(tagged), `${tagged}`, tagged + H, Object.prototype.toString.call(Object.assign([], { [Symbol.toStringTag]: H })));
class T { get [Symbol.toStringTag]() { return H; } }
say('class tag', String(new T()), Array.prototype.toString.call({ join: 1, [Symbol.toStringTag]: L }));
for (const f of [() => { 'use strict'; Object.defineProperty({}, L, { value: 1 })[L] = 2; }, () => new Proxy({}, { ownKeys: () => [L, L] })[Symbol.iterator] ?? Reflect.ownKeys(new Proxy({}, { ownKeys: () => [L, L] })), () => { 'use strict'; Object.freeze({ [L]: 1 })[L] = 2; }]) {
  let m = 'no error'; try { f(); } catch (e) { m = e.constructor.name + ' ' + /d83d|FFFD\w|@@/i.test(e.message); }
  say('message', m);
}
console.log(out.join('\n'));
