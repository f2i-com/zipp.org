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
