// Intrinsic subclass payloads and user functions that share intrinsic prototypes.
(() => {
  class A extends Array { field = 'a'; }
  const a = new A(3); a[1] = 8;
  console.log('array:' + (a instanceof A) + ':' + Array.isArray(a) + ':' +
    a.length + ':' + (0 in a) + ':' + a[1] + ':' + a.field);
  for (const Base of [Boolean, Number, String, Date, RegExp]) {
    class Child extends Base { field = 'child'; }
    const x = new Child(Base === RegExp ? 'a+' : 17);
    const value = Base === Date ? x.getTime() : Base === RegExp ? x.test('aaa') : x.valueOf();
    console.log('boxed:' + Base.name + ':' + (Object.getPrototypeOf(x) === Child.prototype) + ':' + value + ':' + x.field);
  }
  for (const Base of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array,
    Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array]) {
    class Child extends Base { field = 'view'; }
    const big = Base === BigInt64Array || Base === BigUint64Array;
    const values = big ? [1n, 2n, 3n] : [1, 2, 3];
    const x = new Child(values);
    console.log('typed:' + Base.name + ':' + (x instanceof Child) + ':' + x.join(',') + ':' + x.field);
  }
  class T extends Uint8Array {}
  class D extends DataView { getUint8(i) { return super.getUint8(i) + 1; } }
  const buffer = new ArrayBuffer(8, {maxByteLength: 32});
  const tracking = new T(buffer, 2), fixed = new T(buffer, 2, 4);
  const view = new D(buffer, 2);
  const fixedView = new D(buffer, 2, 4);
  tracking[0] = 7;
  console.log('views:' + view.getUint8(0) + ':' + view.byteLength + ':' + tracking.length + ':' + fixed.length);
  buffer.resize(16);
  console.log('grown:' + view.byteLength + ':' + tracking.length + ':' + fixed.length);
  console.log('fixed-view:' + (fixedView instanceof D) + ':' + fixedView.byteLength + ':' + fixedView.getUint8(0));
  buffer.resize(3);
  console.log('shrunk:' + view.byteLength + ':' + tracking.length + ':' + fixed.length);
  class B extends ArrayBuffer {}
  const own = new B(4, {maxByteLength: 8}); own.resize(6);
  console.log('buffer:' + (own instanceof B) + ':' + own.byteLength + ':' + own.maxByteLength);
  const GF = Object.getPrototypeOf(function*(){}).constructor;
  class F extends Function {}
  class G extends GF {}
  const f = new F('x', 'return x + 2;');
  const g = new G('x', 'yield x + 3;');
  console.log('functions:' + (f instanceof F) + ':' + f(5) + ':' + (g instanceof G) + ':' + g(5).next().value);
  class Sum extends Function {
    field = 4;
    constructor() { super('a,b', 'return a+b'); }
  }
  const add = new Sum();
  console.log('function-identity:' + (add instanceof Sum) + ':' + (add.prototype.constructor === add)
    + ':' + (add !== new Sum()) + ':' + add.field + ':' + add(2, 3));
  let reads = 0, failures = 0;
  const target = new Proxy(function(){}, {
    get(obj, key) { if (key === 'prototype') reads++; return obj[key]; }
  });
  for (const args of [['a,a', '"use strict";'], ['if', ''], ['a/*', '*/'], ['x', 'return )']]) {
    try { Reflect.construct(F, args, target); }
    catch (e) { if (e.name === 'SyntaxError') failures++; }
  }
  console.log('function-syntax:' + failures + ':' + reads);
  const AF = Object.getPrototypeOf(async function(){}).constructor;
  const AGF = Object.getPrototypeOf(async function*(){}).constructor;
  class AsyncF extends AF {}
  class AsyncG extends AGF {}
  const af = new AsyncF('x', 'return x + 4;');
  const ag = new AsyncG('x', 'yield x + 5;');
  af(5).then(v => console.log('async:' + (af instanceof AsyncF) + ':' + v));
  ag(5).next().then(r => console.log('async-generator:' + (ag instanceof AsyncG) + ':' + r.value));
})();
(() => {
  class View extends DataView {}
  const buffer = new ArrayBuffer(1, {maxByteLength: 16});
  const view = new View(buffer, {valueOf() { buffer.resize(16); return 4; }});
  console.log('grown:' + view.byteLength);
  const order = [];
  const nt = new Proxy(function () {}, {
    get(target, key) { if (key === 'prototype') order.push('proto'); return target[key]; }
  });
  Reflect.construct(View, [buffer,
    {valueOf() { order.push('offset'); return 0; }},
    {valueOf() { order.push('length'); return 4; }}
  ], nt);
  console.log('view-order:' + order.join(','));
  try {
    new View(buffer, 0, {valueOf() { buffer.resize(1); return 4; }});
    console.log('shrink accepted');
  } catch (e) { console.log('shrink:' + e.name); }
})();
(() => {
  const b = new ArrayBuffer(4);
  function Target() {}
  function check(name, C, failFirst) {
    let reads = 0;
    const nt = new Proxy(Target, {
      get(t, k) {
        if (k === "prototype" && ++reads === 1 && failFirst) throw 123;
        return t[k];
      }
    });
    const obj = Reflect.construct(C, [], nt);
    const ok = Object.getPrototypeOf(obj) === Target.prototype;
    console.log("retry-" + name + ":" + reads + ":" + ok);
  }
  class RetryView extends DataView {
    constructor() {
      try { super(b, 0, { valueOf() { throw 123; } }); } catch {}
      super(b);
    }
  }
  class RetryGetter extends DataView {
    constructor() {
      try { super(b); } catch {}
      super(b);
    }
  }
  class Retarget extends Function {
    constructor() {
      try { super("return )"); } catch {}
      Object.setPrototypeOf(Retarget, DataView);
      super(b);
    }
  }
  function Parent() {}
  class RetryParent extends Parent {
    constructor() {
      try { super(); } catch {}
      super();
    }
  }
  check("coercion", RetryView, false);
  check("getter", RetryGetter, true);
  check("retarget", Retarget, false);
  check("ordinary", RetryParent, true);
})();
