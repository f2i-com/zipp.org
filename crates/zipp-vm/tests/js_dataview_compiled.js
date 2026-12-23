// Numeric DataView accessors in compiled loops, against a reference made of
// byte arithmetic that no lane touches.
'use strict';
const out = [];
// Rounds that make a site hot. The run that collects at every turn compiles
// at the first one, and is given fewer (`SHORT`).
const HOT = typeof SHORT === 'undefined' ? 3000 : 40;
const check = (name, ok) => { if (!ok) out.push(name); };
const G = ['Int8', 'Uint8', 'Int16', 'Uint16', 'Int32', 'Uint32', 'Float32', 'Float64'];
const SIZE = { Int8: 1, Uint8: 1, Int16: 2, Uint16: 2, Int32: 4, Uint32: 4, Float32: 4, Float64: 8 };
const same = (a, b) => Object.is(a, b) || (a !== a && b !== b);

// The reference: bytes in, value out, by the names' definitions.
const f32 = new Float32Array(1), f64 = new Float64Array(1);
const f32b = new Uint8Array(f32.buffer), f64b = new Uint8Array(f64.buffer);
function refGet(bytes, kind, pos, le) {
  const n = SIZE[kind], b = [];
  for (let i = 0; i < n; i++) b.push(bytes[pos + (le ? i : n - 1 - i)]);
  if (kind === 'Float32') { for (let i = 0; i < 4; i++) f32b[i] = b[i]; return f32[0]; }
  if (kind === 'Float64') { for (let i = 0; i < 8; i++) f64b[i] = b[i]; return f64[0]; }
  let v = 0;
  for (let i = n - 1; i >= 0; i--) v = v * 256 + b[i];
  if (kind[0] === 'I' && v >= 2 ** (8 * n - 1)) v -= 2 ** (8 * n);
  return v;
}
function refSet(bytes, kind, pos, x, le) {
  const n = SIZE[kind];
  let b = [];
  if (kind === 'Float32') { f32[0] = x; b = [...f32b]; }
  else if (kind === 'Float64') { f64[0] = x; b = [...f64b]; }
  else {
    let m = Number.isFinite(x) ? Math.trunc(x) % 2 ** (8 * n) : 0;
    if (m < 0) m += 2 ** (8 * n);
    for (let i = 0; i < n; i++) { b.push(m % 256); m = Math.floor(m / 256); }
  }
  for (let i = 0; i < n; i++) bytes[pos + (le ? i : n - 1 - i)] = b[i];
}

let seed = 12345;
const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648);
const src = new Uint8Array(80);
for (let i = 0; i < src.length; i++) src[i] = rnd() >> 9;
const buf = src.buffer;

// Every getter with each form of the byte-order argument: absent, constant,
// variable, and values that are only truthy or falsy.
for (const kind of G) {
  const forms = {
    absent: Function('v', 'n', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(i)); return a;`),
    yes: Function('v', 'n', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(i, true)); return a;`),
    no: Function('v', 'n', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(i, false)); return a;`),
    undef: Function('v', 'n', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(i, undefined)); return a;`),
    dyn: Function('v', 'n', 'le', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(i, le)); return a;`),
    alt: Function('v', 'n', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(i, (i & 1) === 1)); return a;`),
    split: Function('v', 'n', 'o', `let a = []; for (let i = 0; i < n; i++) a.push(v.get${kind}(o.at + i, o.le)); return a;`),
  };
  for (const [off, len] of [[0, 80], [3, 61]]) {
    const view = new DataView(buf, off, len), bytes = new Uint8Array(buf, off, len);
    const n = len - SIZE[kind] + 1;
    const want = le => { const a = []; for (let i = 0; i < n; i++) a.push(refGet(bytes, kind, i, typeof le === 'function' ? le(i) : le)); return a; };
    const eq = (a, b) => a.length === b.length && a.every((x, i) => same(x, b[i]));
    for (let r = 0; r < HOT / 50; r++) {
      check(`get${kind} absent`, eq(forms.absent(view, n), want(false)));
      check(`get${kind} true`, eq(forms.yes(view, n), want(true)));
      check(`get${kind} false`, eq(forms.no(view, n), want(false)));
      check(`get${kind} undefined`, eq(forms.undef(view, n), want(false)));
      check(`get${kind} alternating`, eq(forms.alt(view, n), want(i => (i & 1) === 1)));
      check(`get${kind} split`, eq(forms.split(view, n, { at: 0, le: r & 1 }), want((r & 1) === 1)));
      for (const le of [true, false, 1, 0, '', 'x', null, {}, NaN]) check(`get${kind} dyn ${String(le)}`, eq(forms.dyn(view, n, le), want(!!le)));
    }
  }
}

// Every setter, with values that wrap, round, and are not finite.
const VALUES = [0, 1, -1, 127, 128, 255, 256, -129, 32767, 32768, 65535, 65537, 2147483647, 2147483648, 4294967295,
  4294967296 + 7, -2147483649, 1.5, -1.5, 0.1, 1e10, -1e10, 1e300, -0, NaN, Infinity, -Infinity, 16777217, 2 ** 53, 2 ** 63, 2 ** 70];
for (const kind of G) {
  const set = Function('v', 'xs', 'le', `for (let i = 0; i < xs.length; i++) v.set${kind}(i + 1, xs[i], le);`);
  const setBE = Function('v', 'xs', `for (let i = 0; i < xs.length; i++) v.set${kind}(i + 1, xs[i]);`);
  const setSplit = Function('v', 'xs', 'o', `for (let i = 0; i < xs.length; i++) v.set${kind}(o.at + i, o.xs[i], o.le);`);
  const got = new Uint8Array(64), ref = new Uint8Array(64), view = new DataView(got.buffer, 8, 48);
  const small = VALUES.filter(x => Number.isInteger(x) && Math.abs(x) < 2 ** 31);
  for (let r = 0; r < 80; r++) {
    const xs = r < 50 ? small : VALUES, le = (r & 1) === 1;
    got.fill(r); ref.fill(r);
    set(view, xs, le);
    for (let i = 0; i < xs.length; i++) refSet(ref, kind, 8 + i + 1, xs[i], le);
    check(`set${kind} ${le}`, got.every((b, i) => b === ref[i]));
    setBE(view, xs);
    for (let i = 0; i < xs.length; i++) refSet(ref, kind, 8 + i + 1, xs[i], false);
    check(`set${kind} default`, got.every((b, i) => b === ref[i]));
    setSplit(view, xs, { at: 1, xs, le });
    for (let i = 0; i < xs.length; i++) refSet(ref, kind, 8 + i + 1, xs[i], le);
    check(`set${kind} split`, got.every((b, i) => b === ref[i]));
  }
}

// Positions: out of bounds throws at the access and not before it, leaving
// the bytes written so far; odd positions convert.
function fill(v, n, at) { let i = at; for (; i < n; i++) v.setUint16(i, 0x0102); return i; }
function sum(v, n, k) { let s = 0; for (let i = 0; i < n; i++) s += v.getUint8(i * k); return s; }
{
  const b = new ArrayBuffer(16), v = new DataView(b), u = new Uint8Array(b);
  for (let r = 0; r < HOT; r++) fill(v, 15, 0);
  u.fill(0);
  let e; try { fill(v, 17, 10); } catch (x) { e = x; }
  check('oob set', e instanceof RangeError && u[14] === 1 && u[15] === 2 && u[9] === 0);
  for (let i = 0; i < 16; i++) u[i] = i;
  for (let r = 0; r < HOT; r++) sum(v, 16, 1);
  e = 0; try { sum(v, 17, 1); } catch (x) { e = x; }
  check('oob get', e instanceof RangeError);
  e = 0; try { sum(v, 2, -1); } catch (x) { e = x; }
  check('negative', e instanceof RangeError);
  check('fraction', sum(v, 4, 1.5) === 0 + 1 + 3 + 4);
  e = 0; try { sum(v, 2, 2 ** 32); } catch (x) { e = x; }
  check('huge', e instanceof RangeError);
  e = 0; try { sum(v, 2, NaN); } catch (x) { e = x; }
  check('NaN', e === 0 && sum(v, 3, NaN) === 0);
}

// What proves the accessor and the view: a view's own method, a subclass, a
// replaced prototype method, detaching, resizing, another object altogether.
function read(v, n) { let s = 0; for (let i = 0; i < n; i++) s += v.getInt16(i, true); return s; }
{
  const mk = () => { const u = new Uint8Array(32); for (let i = 0; i < 32; i++) u[i] = i; return u.buffer; };
  const v = new DataView(mk()), want = read(v, 30);
  for (let r = 0; r < HOT; r++) read(v, 30);
  check('warm', read(v, 30) === want);
  const own = new DataView(mk()); own.getInt16 = () => 5;
  check('own method', read(own, 30) === 150);
  check('duck', read({ getInt16: i => i }, 30) === 435);
  class Sub extends DataView {} class Sub2 extends DataView { getInt16() { return 2; } }
  check('subclass', read(new Sub(mk()), 30) === want && read(new Sub2(mk()), 30) === 60);
  check('null proto', (() => { const o = new DataView(mk()); Object.setPrototypeOf(o, null); try { read(o, 1); } catch (e) { return e instanceof TypeError; } })());
  const { transfer } = ArrayBuffer.prototype;
  if (transfer) {
    const b = mk(), d = new DataView(b);
    check('before detach', read(d, 30) === want);
    b.transfer();
    let e; try { read(d, 1); } catch (x) { e = x; }
    check('detached', e instanceof TypeError);
  }
  if (ArrayBuffer.prototype.resize) {
    const b = new ArrayBuffer(32, { maxByteLength: 64 });
    new Uint8Array(b).set(new Uint8Array(mk()));
    const track = new DataView(b), fixed = new DataView(b, 0, 32);
    check('resizable', read(track, 30) === want && read(fixed, 30) === want);
    b.resize(16);
    let e; try { read(track, 30); } catch (x) { e = x; }
    check('shrunk tracking', e instanceof RangeError);
    e = 0; try { read(fixed, 1); } catch (x) { e = x; }
    check('shrunk fixed', e instanceof TypeError);
    b.resize(64);
    check('grown', read(fixed, 14) === read(v, 14));
  }
  const boot = DataView.prototype.getInt16;
  DataView.prototype.getInt16 = function (i) { return -i; };
  check('replaced', read(v, 30) === -435);
  DataView.prototype.getInt16 = boot;
  check('restored', read(v, 30) === want);
}

// The accessor and the view are read before the arguments run.
{
  const b = new ArrayBuffer(8), v = new DataView(b);
  const args = { get at() { return 0; }, x: 1 };
  function put(v, o, n) { for (let i = 0; i < n; i++) v.setUint8(o.at + i, o.x); }
  for (let r = 0; r < HOT; r++) put(v, args, 8);
  const boot = DataView.prototype.setUint8;
  let calls = 0;
  const evil = { get at() { DataView.prototype.setUint8 = () => { calls++; }; return 0; }, x: 9 };
  put(v, evil, 2);
  check('method read first', new Uint8Array(b)[0] === 9 && calls === 1);
  DataView.prototype.setUint8 = boot;
  const b2 = new ArrayBuffer(8, { maxByteLength: 8 }), v2 = new DataView(b2);
  put(v2, { get at() { b2.resize(8); return 1; }, x: 3 }, 1);
  check('resized by an argument', new Uint8Array(b2)[1] === 3);
}

// Many views, collections between accesses, and a view kept only by the loop.
{
  function churn(n) {
    let s = 0;
    for (let i = 0; i < n; i++) {
      const v = new DataView(new ArrayBuffer(16));
      v.setUint32(4, i, true); v.setFloat64(8, i / 2);
      s += v.getUint32(4, true) + v.getFloat64(8);
    }
    return s;
  }
  const nc = HOT * 20;
  check('churn', churn(nc) === nc * (nc - 1) / 2 * 1.5);
  function many(vs, n) { let s = 0; for (let i = 0; i < n; i++) { const v = vs[i % vs.length]; v.setInt32(0, i); s += v.getInt32(0) - vs[(i + 1) % vs.length].getInt32(4); } return s; }
  const vs = Array.from({ length: 9 }, () => new DataView(new ArrayBuffer(8)));
  check('many', many(vs, nc) === nc * (nc - 1) / 2);
  function hold(n) { const v = new DataView(new Uint8Array(1000).fill(3).buffer); let s = 0, junk; for (let i = 0; i < n; i++) { s += v.getUint8(i % 1000); if (i % 64 === 0) junk = new Array(50).fill(i); } return s + (junk.length - 50); }
  check('held', hold(HOT * 100) === HOT * 300);
}

// A Uint32 with its top bit set, in arithmetic and as a position.
{
  const b = new ArrayBuffer(64), v = new DataView(b);
  function words(v, n) { let s = 0; for (let i = 0; i < n; i++) s = s + v.getUint32(i * 4) ; return s; }
  for (let r = 0; r < HOT; r++) words(v, 16);
  v.setUint32(8, 0xfffffff0);
  check('u32', words(v, 16) === 0xfffffff0 && (v.getUint32(8) | 0) === -16);
  function chain(v, n) { let p = 0; for (let i = 0; i < n; i++) p = v.getUint32(p); return p; }
  for (let i = 0; i < 15; i++) v.setUint32(i * 4, (i * 4 + 4) % 60);
  for (let r = 0; r < HOT; r++) chain(v, 15);
  check('chain', chain(v, 16) === 4);
  v.setUint32(20, 0x80000000);
  let e; try { chain(v, 15); } catch (x) { e = x; }
  check('chain out', e instanceof RangeError);
}

console.log(out.length === 0 ? 'ok' : 'FAILED: ' + [...new Set(out)].join(', '));
