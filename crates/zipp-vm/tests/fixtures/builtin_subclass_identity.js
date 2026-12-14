(() => {
  for (const Base of [Array, Boolean, Number, String, Date, RegExp, Map, Set, Promise]) {
    const shared = {tag: Base.name};
    let calls = 0, target;
    function Parent() { calls++; target = new.target; return shared; }
    Parent.prototype = Base.prototype;
    class Child extends Parent { field = 42; }
    const result = new Child();
    console.log('user:' + Base.name + ':' + (result === shared) + ':' +
      calls + ':' + (target === Child) + ':' + shared.field);
  }
})();
(() => {
  try {
    for (const Base of [Number, RegExp, Map]) {
      Proxy.prototype = Base.prototype;
      class Wrapped extends Proxy { field = 42; }
      const target = {value: 6};
      const wrapped = new Wrapped(target, {get: (obj, key) => obj[key] + 1});
      console.log('proxy:' + Base.name + ':' + wrapped.value + ':' + target.field);
    }
  } finally {
    delete Proxy.prototype;
  }
})();
(() => {
  class Derived extends RegExp { self = this; }
  class Explicit extends Derived { constructor(...args) { super(...args); } }
  for (const C of [Derived, Explicit]) {
    const re = new C('\ud800', 'g');
    const copy = new C(re);
    console.log('source:' + [re.source.charCodeAt(0), copy.source.charCodeAt(0),
      re === re.self, re instanceof C, re.test('\ud800'), re.lastIndex, copy.lastIndex].join(','));
  }
  const log = [];
  const pattern = /old/;
  Object.defineProperty(pattern, Symbol.match, {get() { log.push('match'); return true; }});
  const target = new Proxy(function(){}, {get(t, k) {
    if (k === 'prototype') {
      log.push('prototype');
      pattern.compile('new');
      return Derived.prototype;
    }
    return t[k];
  }});
  const flags = {toString() { log.push('flags'); return 'i'; }};
  const re = Reflect.construct(Derived, [pattern, flags], target);
  console.log('snapshot:' + [log.join('/'), re.source, re.test('OLD'), re === re.self].join(','));
})();
(() => {
  class D extends RegExp {}
  const log = [];
  const pattern = {
    get [Symbol.match]() { log.push('match'); return true; },
    get source() {
      log.push('source');
      return {toString() { log.push('string'); return '\ud800'; }};
    },
    get flags() {
      log.push('flags');
      return {toString() { log.push('mode'); return 'g'; }};
    }
  };
  const nt = new Proxy(function(){}, {get(t, k) {
    if (k !== 'prototype') return t[k];
    log.push('prototype');
    return D.prototype;
  }});
  const re = Reflect.construct(D, [pattern], nt);
  console.log('like:' + [log.join('/'), re.source.charCodeAt(0), re.flags, re.test('\ud800')].join(','));
  log.length = 0;
  Reflect.construct(RegExp, [pattern, 'i'], nt);
  console.log('explicit:' + log.join('/'));
  log.length = 0;
  Object.defineProperty(pattern, 'flags', {get() { throw 'flags'; }});
  try { Reflect.construct(D, [pattern], nt); } catch (e) { log.push(e); }
  console.log('abrupt:' + log.join('/'));
})();
(() => {
  const re = /old/g;
  const pattern = {
    get [Symbol.match]() { throw 'unexpected @@match'; },
    get source() { throw 'unexpected source'; },
    get flags() { throw 'unexpected flags'; },
    toString() { return 'abc'; }
  };
  re.lastIndex = 3;
  console.log('compile:' + [re.compile(pattern, 'i') === re, re.lastIndex,
    re.source, re.flags, re.test('ABC')].join(','));
  const real = new RegExp('\ud800', 'g');
  Object.defineProperty(real, Symbol.match, {get() { throw 'unexpected @@match'; }});
  re.compile(real);
  let error;
  try { re.compile(real, 'i'); } catch (e) { error = e.name; }
  console.log('slots:' + [re.source.charCodeAt(0), re.flags, re.test('\ud800'), error].join(','));
})();
