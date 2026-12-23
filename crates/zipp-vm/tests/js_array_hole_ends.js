// `shift` and `pop` of arrays whose first or last slot is a hole: moved
// directly when no prototype has an index, step by step when one does.
const show = (a) => { let r = a.length + '['; for (let i = 0; i < a.length; i++) r += (i in a ? Object.hasOwn(a, i) ? String(a[i]) : '^' + a[i] : '_') + ','; return r + ']'; };
const fails = [];
const eq = (got, want, what) => { if (got !== want) fails.push(what + ': ' + got + ' not ' + want); };
const holey = () => { const a = [, 1, , 2.5, 'x', ,]; a.length = 7; return a; };
function drain(a, f) { let s = ''; while (a.length) s += f(a) + show(a) + ';'; return s + f(a) + a.length; }
const shiftOne = (a) => a.shift(), popOne = (a) => a.pop();
const SHIFTS = 'undefined6[1,_,2.5,x,_,_,];15[_,2.5,x,_,_,];undefined4[2.5,x,_,_,];2.53[x,_,_,];x2[_,_,];undefined1[_,];undefined0[];undefined0';
const POPS = 'undefined6[_,1,_,2.5,x,_,];undefined5[_,1,_,2.5,x,];x4[_,1,_,2.5,];2.53[_,1,_,];undefined2[_,1,];11[_,];undefined0[];undefined0';
const N = typeof SHORT === 'number' ? 30 : 3000;
function plain() {
  for (let i = 0; i < N; i++) {
    const s = drain(holey(), shiftOne), p = drain(holey(), popOne);
    if (s !== SHIFTS || p !== POPS) { eq(s, SHIFTS, 'shift ' + i); eq(p, POPS, 'pop ' + i); return; }
  }
}
plain();
// A queue read between its shifts, in one compiled loop.
function queue(n) {
  const a = []; let t = 0, u = 0;
  for (let i = 0; i < n; i++) {
    a[i % 5 + a.length] = i;
    const v = a.shift();
    if (v === undefined) u++; else t += v;
    if (0 in a) t += a[0] & 1;
    if (a.length > 40) a.length = 20;
  }
  return t + '/' + u + '/' + a.length;
}
eq(queue(5000), queueSteps(5000), 'queue');
// The same with the steps of the specification written out.
function queueSteps(n) {
  const a = []; let t = 0, u = 0;
  for (let i = 0; i < n; i++) {
    a[i % 5 + a.length] = i;
    const v = a[0], len = a.length;
    for (let k = 1; k < len; k++) if (k in a) a[k - 1] = a[k]; else delete a[k - 1];
    delete a[len - 1]; a.length = len - 1;
    if (v === undefined) u++; else t += v;
    if (0 in a) t += a[0] & 1;
    if (a.length > 40) a.length = 20;
  }
  return t + '/' + u + '/' + a.length;
}
// Arrays that must keep the steps.
{
  const a = [, 1, 2]; const log = [];
  Object.defineProperty(a, 1, { get() { log.push('get'); return 7; }, set(v) { log.push('set ' + v); }, configurable: true });
  eq(shiftOne(a) + show(a) + log, 'undefined2[7,7,]get,set 2,get', 'accessor');
  const f = Object.freeze([, 1]); let e = ''; try { shiftOne(f); } catch (x) { e = x.name; }
  eq(e + show(f), 'TypeError2[_,1,]', 'frozen');
  const s = Object.seal([, 1]); e = ''; try { shiftOne(s); } catch (x) { e = x.name; }
  eq(e + show(s), 'TypeError2[_,1,]', 'sealed');
  const p = [, 1, , 3]; Object.setPrototypeOf(p, { __proto__: Array.prototype, 0: 'p0', 2: 'p2' });
  eq(shiftOne(p) + show(p), 'p03[1,p2,3,]', 'own prototype');
  const q = [1, ,]; Object.setPrototypeOf(q, { __proto__: Array.prototype, 1: 'q1' });
  eq(popOne(q) + show(q), 'q11[1,]', 'own prototype pop');
  class Q extends Array {} const k = new Q(3); k[1] = 5;
  eq(shiftOne(k) + show(k) + (k instanceof Q), 'undefined2[5,_,]true', 'subclass');
}
// An index on Array.prototype reaches every hole from now on.
Array.prototype[0] = 'A0';
{
  const a = [, 1, , 3];
  eq(shiftOne(a), 'A0', 'inherited');
  eq(show(a), '3[1,_,3,]', 'inherited moves');
  const b = [1, ,]; b.length = 1; delete b[0];
  eq(popOne(b) + b.length, 'A00', 'inherited pop');
}
delete Array.prototype[0];
eq(drain(holey(), shiftOne), SHIFTS, 'after');
eq(drain(holey(), popOne), POPS, 'after pop');
console.log(fails.length ? fails.slice(0, 5).join('\n') : 'ok');
