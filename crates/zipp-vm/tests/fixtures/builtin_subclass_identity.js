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
