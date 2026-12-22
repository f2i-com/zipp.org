//! `array.map(f)` whose method is read before the argument is evaluated
//! calls the method's driver directly once the function read is seen to be
//! the intrinsic (`Tier O`'s `captured_callback_lane`). The rules around it:
//! a prototype replaced by the argument or before the loop, own and
//! subclass methods, species, holes, callbacks that throw or grow the array.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##"'use strict';
var out = [];
function attempt(f) { try { return f(); } catch (e) { return e instanceof RangeError ? e.message : e.name; } }
const twice = (v, i, a) => v * 2 + i + a.length;
const big = (v) => v > 2;
const name = function (v) { return this === undefined ? v : this.t + v; };
const sum = (a, b) => a + b;
const bad = (v) => { if (v === 3) throw new RangeError('three ' + v); return v; };
const grow = (v, i, a) => { if (a.length < 6) a.push(9); return v; };
const heap = (v) => ({ v, t: [v, 'x' + v] });
const inner = (v) => [v, v + 1].map(twice).join('/');
class Sub extends Array { get extra() { return 1; } }
class Odd extends Array { static get [Symbol.species]() { return Array; } map(f) { return 'own ' + super.map(f); } }
function m(a, f) { return a.map((f, f)); }
function map1(a) { return a.map(twice); }
function mapT(a, t) { return a.map(name, t); }
function filter1(a) { return a.filter(big); }
function some1(a) { return a.some(big) + ',' + a.every(big) + ',' + a.find(big) + ',' + a.findIndex(big); }
function each1(a) { var n = ''; const add = (v, i) => { n += v + ':' + i + ' '; }; a.forEach(add); return n; }
function red1(a) { return a.reduce(sum); }
function red2(a) { return a.reduce(sum, 's'); }
function mapBad(a) { return a.map(bad); }
function mapGrow(a) { return a.map(grow).join() + '|' + a.join(); }
function mapHeap(a) { return a.map(heap).map((x) => x.t[1]).join(); }
function mapInner(a) { return a.map(inner).join(); }
function mapNone(a, f) { return a.map(f); }
function len(a) { return a.map(twice).length; }
function sort(a) { const r = a.map(twice); for (let i = 1; i < a.length; i++) { if (r[i] < r[i - 1]) r[i] = r[i - 1]; } return r; }
const replaced = (v) => 'r' + v;
function during(a, i) { var keep = Array.prototype.map; var r = a.map((i % 7 === 3 ? (Array.prototype.map = function () { return 'replaced'; }, twice) : twice)); var s = a.map(twice); Array.prototype.map = keep; return r + ';' + s; }
function own(a, i) { if (i % 5 === 2) a.map = function (f) { return 'mine ' + f(1, 2, 3); }; return a.map(twice); }
var lists = [[], [1], [1, 2, 3], [5, 4, 3, 2, 1], [1.5, -0, NaN], [1, , 3], ['a', 'b'], [3]];
function phase(label, f) {
  var seen = new Map();
  for (var i = 0; i < 1600; i++) {
    var k = i & 7, r = String(attempt(function () { return f(lists[k].slice(), i); }));
    if (!seen.has(k + r)) seen.set(k + r, k + '>' + r);
  }
  out.push(label + ': ' + [...seen.values()].join(' | '));
}
function run() {
  phase('map', map1); phase('map this', (a, i) => mapT(a, i & 8 ? { t: 'q' } : undefined)); phase('filter', filter1);
  phase('scans', some1); phase('forEach', each1); phase('reduce', red1); phase('reduce seed', red2);
  phase('throws', mapBad); phase('grows', mapGrow); phase('objects', mapHeap); phase('nested', mapInner);
  phase('not callable', (a, i) => mapNone(a, [undefined, null, 5, 'x', {}, twice][i % 6])); phase('length', len); phase('sort', sort);
  phase('subclass', (a) => { var s = Sub.from(a); var r = map1(s); return r + ',' + (r instanceof Sub) + ',' + r.extra; });
  phase('own map', (a) => map1(Odd.from(a)));
  phase('array-like', (a, i) => map1([{ map: replaced }, { length: 2, 0: 1, 1: 2 }, 'str', new Map([[1, 2]]), { map: (f) => f(4, 1, [1]) }][i % 5]));
  phase('arguments', (a) => (function () { return Array.prototype.map.call(arguments, twice); })(1, 2));
  phase('argument first', during); phase('own shadow', own);
}
run();
var keepMap = Array.prototype.map, keepSome = Array.prototype.some;
Array.prototype.map = function (f) { return 'P' + keepMap.call(this, f); };
out.push('-- replaced'); run();
Array.prototype.map = keepMap; Array.prototype[1] = 'hole';
out.push('-- index on the prototype'); run();
delete Array.prototype[1];
var ctor = Array.prototype.constructor; Array.prototype.constructor = { [Symbol.species]: function (n) { this.n = n; } };
out.push('-- species'); phase('map', (a) => JSON.stringify(map1(a))); phase('filter', (a) => JSON.stringify(filter1(a)));
Array.prototype.constructor = ctor; out.push('-- restored'); run();
console.log(out.join('\n'));
"##;

const EXPECTED: &str = r##"map: 0> | 1>3 | 2>5,8,11 | 3>15,14,13,12,11 | 4>6,4,NaN | 5>5,,11 | 6>NaN,NaN | 7>7
map this: 0> | 1>1 | 2>1,2,3 | 3>5,4,3,2,1 | 4>1.5,0,NaN | 5>1,,3 | 6>a,b | 7>3 | 1>q1 | 2>q1,q2,q3 | 3>q5,q4,q3,q2,q1 | 4>q1.5,q0,qNaN | 5>q1,,q3 | 6>qa,qb | 7>q3
filter: 0> | 1> | 2>3 | 3>5,4,3 | 4> | 5>3 | 6> | 7>3
scans: 0>false,true,undefined,-1 | 1>false,false,undefined,-1 | 2>true,false,3,2 | 3>true,false,5,0 | 4>false,false,undefined,-1 | 5>true,false,3,2 | 6>false,false,undefined,-1 | 7>true,true,3,0
forEach: 0> | 1>1:0  | 2>1:0 2:1 3:2  | 3>5:0 4:1 3:2 2:3 1:4  | 4>1.5:0 0:1 NaN:2  | 5>1:0 3:2  | 6>a:0 b:1  | 7>3:0 
reduce: 0>TypeError | 1>1 | 2>6 | 3>15 | 4>NaN | 5>4 | 6>ab | 7>3
reduce seed: 0>s | 1>s1 | 2>s123 | 3>s54321 | 4>s1.50NaN | 5>s13 | 6>sab | 7>s3
throws: 0> | 1>1 | 2>three 3 | 3>three 3 | 4>1.5,0,NaN | 5>three 3 | 6>a,b | 7>three 3
grows: 0>| | 1>1|1,9 | 2>1,2,3|1,2,3,9,9,9 | 3>5,4,3,2,1|5,4,3,2,1,9 | 4>1.5,0,NaN|1.5,0,NaN,9,9,9 | 5>1,,3|1,,3,9,9 | 6>a,b|a,b,9,9 | 7>3|3,9
objects: 0> | 1>x1 | 2>x1,x2,x3 | 3>x5,x4,x3,x2,x1 | 4>x1.5,x0,xNaN | 5>x1,,x3 | 6>xa,xb | 7>x3
nested: 0> | 1>4/7 | 2>4/7,6/9,8/11 | 3>12/15,10/13,8/11,6/9,4/7 | 4>5/8,2/5,NaN/NaN | 5>4/7,,8/11 | 6>NaN/NaN,NaN/NaN | 7>8/11
not callable: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>5,,11 | 6>TypeError | 7>TypeError | 3>15,14,13,12,11 | 5>TypeError | 1>3 | 7>7
length: 0>0 | 1>1 | 2>3 | 3>5 | 4>3 | 5>3 | 6>2 | 7>1
sort: 0> | 1>3 | 2>5,8,11 | 3>15,15,15,15,15 | 4>6,6,NaN | 5>5,,11 | 6>NaN,NaN | 7>7
subclass: 0>,true,1 | 1>3,true,1 | 2>5,8,11,true,1 | 3>15,14,13,12,11,true,1 | 4>6,4,NaN,true,1 | 5>5,NaN,11,true,1 | 6>NaN,NaN,true,1 | 7>7,true,1
own map: 0>own  | 1>own 3 | 2>own 5,8,11 | 3>own 15,14,13,12,11 | 4>own 6,4,NaN | 5>own 5,NaN,11 | 6>own NaN,NaN | 7>own 7
array-like: 0>r(v, i, a) => v * 2 + i + a.length | 1>TypeError | 2>TypeError | 3>TypeError | 4>10 | 5>r(v, i, a) => v * 2 + i + a.length | 6>TypeError | 7>TypeError | 0>TypeError | 1>10 | 2>r(v, i, a) => v * 2 + i + a.length | 4>TypeError | 5>TypeError | 6>10 | 7>r(v, i, a) => v * 2 + i + a.length | 3>10 | 4>r(v, i, a) => v * 2 + i + a.length | 0>10 | 1>r(v, i, a) => v * 2 + i + a.length | 5>10 | 6>r(v, i, a) => v * 2 + i + a.length | 2>10 | 3>r(v, i, a) => v * 2 + i + a.length | 7>10
arguments: 0>4,7 | 1>4,7 | 2>4,7 | 3>4,7 | 4>4,7 | 5>4,7 | 6>4,7 | 7>4,7
argument first: 0>; | 1>3;3 | 2>5,8,11;5,8,11 | 3>15,14,13,12,11;replaced | 4>6,4,NaN;6,4,NaN | 5>5,,11;5,,11 | 6>NaN,NaN;NaN,NaN | 7>7;7 | 2>5,8,11;replaced | 3>15,14,13,12,11;15,14,13,12,11 | 1>3;replaced | 0>;replaced | 7>7;replaced | 6>NaN,NaN;replaced | 5>5,,11;replaced | 4>6,4,NaN;replaced
own shadow: 0> | 1>3 | 2>mine NaN | 3>15,14,13,12,11 | 4>6,4,NaN | 5>5,,11 | 6>NaN,NaN | 7>mine NaN | 2>5,8,11 | 4>mine NaN | 7>7 | 1>mine NaN | 6>mine NaN | 3>mine NaN | 0>mine NaN | 5>mine NaN
-- replaced
map: 0>P | 1>P3 | 2>P5,8,11 | 3>P15,14,13,12,11 | 4>P6,4,NaN | 5>P5,,11 | 6>PNaN,NaN | 7>P7
map this: 0>P | 1>P1 | 2>P1,2,3 | 3>P5,4,3,2,1 | 4>P1.5,0,NaN | 5>P1,,3 | 6>Pa,b | 7>P3
filter: 0> | 1> | 2>3 | 3>5,4,3 | 4> | 5>3 | 6> | 7>3
scans: 0>false,true,undefined,-1 | 1>false,false,undefined,-1 | 2>true,false,3,2 | 3>true,false,5,0 | 4>false,false,undefined,-1 | 5>true,false,3,2 | 6>false,false,undefined,-1 | 7>true,true,3,0
forEach: 0> | 1>1:0  | 2>1:0 2:1 3:2  | 3>5:0 4:1 3:2 2:3 1:4  | 4>1.5:0 0:1 NaN:2  | 5>1:0 3:2  | 6>a:0 b:1  | 7>3:0 
reduce: 0>TypeError | 1>1 | 2>6 | 3>15 | 4>NaN | 5>4 | 6>ab | 7>3
reduce seed: 0>s | 1>s1 | 2>s123 | 3>s54321 | 4>s1.50NaN | 5>s13 | 6>sab | 7>s3
throws: 0>P | 1>P1 | 2>three 3 | 3>three 3 | 4>P1.5,0,NaN | 5>three 3 | 6>Pa,b | 7>three 3
grows: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>TypeError | 6>TypeError | 7>TypeError
objects: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>TypeError | 6>TypeError | 7>TypeError
nested: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>TypeError | 6>TypeError | 7>TypeError
not callable: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>P5,,11 | 6>TypeError | 7>TypeError | 3>P15,14,13,12,11 | 5>TypeError | 1>P3 | 7>P7
length: 0>1 | 1>2 | 2>7 | 3>15 | 4>8 | 5>6 | 6>8 | 7>2
sort: 0>P | 1>P3 | 2>TypeError | 3>TypeError | 4>TypeError | 5>TypeError | 6>TypeError | 7>P7
subclass: 0>P,false,undefined | 1>P3,false,undefined | 2>P5,8,11,false,undefined | 3>P15,14,13,12,11,false,undefined | 4>P6,4,NaN,false,undefined | 5>P5,NaN,11,false,undefined | 6>PNaN,NaN,false,undefined | 7>P7,false,undefined
own map: 0>own P | 1>own P3 | 2>own P5,8,11 | 3>own P15,14,13,12,11 | 4>own P6,4,NaN | 5>own P5,NaN,11 | 6>own PNaN,NaN | 7>own P7
array-like: 0>r(v, i, a) => v * 2 + i + a.length | 1>TypeError | 2>TypeError | 3>TypeError | 4>10 | 5>r(v, i, a) => v * 2 + i + a.length | 6>TypeError | 7>TypeError | 0>TypeError | 1>10 | 2>r(v, i, a) => v * 2 + i + a.length | 4>TypeError | 5>TypeError | 6>10 | 7>r(v, i, a) => v * 2 + i + a.length | 3>10 | 4>r(v, i, a) => v * 2 + i + a.length | 0>10 | 1>r(v, i, a) => v * 2 + i + a.length | 5>10 | 6>r(v, i, a) => v * 2 + i + a.length | 2>10 | 3>r(v, i, a) => v * 2 + i + a.length | 7>10
arguments: 0>P4,7 | 1>P4,7 | 2>P4,7 | 3>P4,7 | 4>P4,7 | 5>P4,7 | 6>P4,7 | 7>P4,7
argument first: 0>P;P | 1>P3;P3 | 2>P5,8,11;P5,8,11 | 3>P15,14,13,12,11;replaced | 4>P6,4,NaN;P6,4,NaN | 5>P5,,11;P5,,11 | 6>PNaN,NaN;PNaN,NaN | 7>P7;P7 | 2>P5,8,11;replaced | 3>P15,14,13,12,11;P15,14,13,12,11 | 1>P3;replaced | 0>P;replaced | 7>P7;replaced | 6>PNaN,NaN;replaced | 5>P5,,11;replaced | 4>P6,4,NaN;replaced
own shadow: 0>P | 1>P3 | 2>mine NaN | 3>P15,14,13,12,11 | 4>P6,4,NaN | 5>P5,,11 | 6>PNaN,NaN | 7>mine NaN | 2>P5,8,11 | 4>mine NaN | 7>P7 | 1>mine NaN | 6>mine NaN | 3>mine NaN | 0>mine NaN | 5>mine NaN
-- index on the prototype
map: 0> | 1>3 | 2>5,8,11 | 3>15,14,13,12,11 | 4>6,4,NaN | 5>5,NaN,11 | 6>NaN,NaN | 7>7
map this: 0> | 1>1 | 2>1,2,3 | 3>5,4,3,2,1 | 4>1.5,0,NaN | 5>1,hole,3 | 6>a,b | 7>3 | 1>q1 | 2>q1,q2,q3 | 3>q5,q4,q3,q2,q1 | 4>q1.5,q0,qNaN | 5>q1,qhole,q3 | 6>qa,qb | 7>q3
filter: 0> | 1> | 2>3 | 3>5,4,3 | 4> | 5>3 | 6> | 7>3
scans: 0>false,true,undefined,-1 | 1>false,false,undefined,-1 | 2>true,false,3,2 | 3>true,false,5,0 | 4>false,false,undefined,-1 | 5>true,false,3,2 | 6>false,false,undefined,-1 | 7>true,true,3,0
forEach: 0> | 1>1:0  | 2>1:0 2:1 3:2  | 3>5:0 4:1 3:2 2:3 1:4  | 4>1.5:0 0:1 NaN:2  | 5>1:0 hole:1 3:2  | 6>a:0 b:1  | 7>3:0 
reduce: 0>TypeError | 1>1 | 2>6 | 3>15 | 4>NaN | 5>1hole3 | 6>ab | 7>3
reduce seed: 0>s | 1>s1 | 2>s123 | 3>s54321 | 4>s1.50NaN | 5>s1hole3 | 6>sab | 7>s3
throws: 0> | 1>1 | 2>three 3 | 3>three 3 | 4>1.5,0,NaN | 5>three 3 | 6>a,b | 7>three 3
grows: 0>| | 1>1|1,9 | 2>1,2,3|1,2,3,9,9,9 | 3>5,4,3,2,1|5,4,3,2,1,9 | 4>1.5,0,NaN|1.5,0,NaN,9,9,9 | 5>1,hole,3|1,hole,3,9,9,9 | 6>a,b|a,b,9,9 | 7>3|3,9
objects: 0> | 1>x1 | 2>x1,x2,x3 | 3>x5,x4,x3,x2,x1 | 4>x1.5,x0,xNaN | 5>x1,xhole,x3 | 6>xa,xb | 7>x3
nested: 0> | 1>4/7 | 2>4/7,6/9,8/11 | 3>12/15,10/13,8/11,6/9,4/7 | 4>5/8,2/5,NaN/NaN | 5>4/7,NaN/NaN,8/11 | 6>NaN/NaN,NaN/NaN | 7>8/11
not callable: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>5,NaN,11 | 6>TypeError | 7>TypeError | 3>15,14,13,12,11 | 5>TypeError | 1>3 | 7>7
length: 0>0 | 1>1 | 2>3 | 3>5 | 4>3 | 5>3 | 6>2 | 7>1
sort: 0> | 1>3 | 2>5,8,11 | 3>15,15,15,15,15 | 4>6,6,NaN | 5>5,NaN,11 | 6>NaN,NaN | 7>7
subclass: 0>,true,1 | 1>3,true,1 | 2>5,8,11,true,1 | 3>15,14,13,12,11,true,1 | 4>6,4,NaN,true,1 | 5>5,NaN,11,true,1 | 6>NaN,NaN,true,1 | 7>7,true,1
own map: 0>own  | 1>own 3 | 2>own 5,8,11 | 3>own 15,14,13,12,11 | 4>own 6,4,NaN | 5>own 5,NaN,11 | 6>own NaN,NaN | 7>own 7
array-like: 0>r(v, i, a) => v * 2 + i + a.length | 1>TypeError | 2>TypeError | 3>TypeError | 4>10 | 5>r(v, i, a) => v * 2 + i + a.length | 6>TypeError | 7>TypeError | 0>TypeError | 1>10 | 2>r(v, i, a) => v * 2 + i + a.length | 4>TypeError | 5>TypeError | 6>10 | 7>r(v, i, a) => v * 2 + i + a.length | 3>10 | 4>r(v, i, a) => v * 2 + i + a.length | 0>10 | 1>r(v, i, a) => v * 2 + i + a.length | 5>10 | 6>r(v, i, a) => v * 2 + i + a.length | 2>10 | 3>r(v, i, a) => v * 2 + i + a.length | 7>10
arguments: 0>4,7 | 1>4,7 | 2>4,7 | 3>4,7 | 4>4,7 | 5>4,7 | 6>4,7 | 7>4,7
argument first: 0>; | 1>3;3 | 2>5,8,11;5,8,11 | 3>15,14,13,12,11;replaced | 4>6,4,NaN;6,4,NaN | 5>5,NaN,11;5,NaN,11 | 6>NaN,NaN;NaN,NaN | 7>7;7 | 2>5,8,11;replaced | 3>15,14,13,12,11;15,14,13,12,11 | 1>3;replaced | 0>;replaced | 7>7;replaced | 6>NaN,NaN;replaced | 5>5,NaN,11;replaced | 4>6,4,NaN;replaced
own shadow: 0> | 1>3 | 2>mine NaN | 3>15,14,13,12,11 | 4>6,4,NaN | 5>5,NaN,11 | 6>NaN,NaN | 7>mine NaN | 2>5,8,11 | 4>mine NaN | 7>7 | 1>mine NaN | 6>mine NaN | 3>mine NaN | 0>mine NaN | 5>mine NaN
-- species
map: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>TypeError | 6>TypeError | 7>TypeError
filter: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>TypeError | 6>TypeError | 7>TypeError
-- restored
map: 0> | 1>3 | 2>5,8,11 | 3>15,14,13,12,11 | 4>6,4,NaN | 5>5,,11 | 6>NaN,NaN | 7>7
map this: 0> | 1>1 | 2>1,2,3 | 3>5,4,3,2,1 | 4>1.5,0,NaN | 5>1,,3 | 6>a,b | 7>3 | 1>q1 | 2>q1,q2,q3 | 3>q5,q4,q3,q2,q1 | 4>q1.5,q0,qNaN | 5>q1,,q3 | 6>qa,qb | 7>q3
filter: 0> | 1> | 2>3 | 3>5,4,3 | 4> | 5>3 | 6> | 7>3
scans: 0>false,true,undefined,-1 | 1>false,false,undefined,-1 | 2>true,false,3,2 | 3>true,false,5,0 | 4>false,false,undefined,-1 | 5>true,false,3,2 | 6>false,false,undefined,-1 | 7>true,true,3,0
forEach: 0> | 1>1:0  | 2>1:0 2:1 3:2  | 3>5:0 4:1 3:2 2:3 1:4  | 4>1.5:0 0:1 NaN:2  | 5>1:0 3:2  | 6>a:0 b:1  | 7>3:0 
reduce: 0>TypeError | 1>1 | 2>6 | 3>15 | 4>NaN | 5>4 | 6>ab | 7>3
reduce seed: 0>s | 1>s1 | 2>s123 | 3>s54321 | 4>s1.50NaN | 5>s13 | 6>sab | 7>s3
throws: 0> | 1>1 | 2>three 3 | 3>three 3 | 4>1.5,0,NaN | 5>three 3 | 6>a,b | 7>three 3
grows: 0>| | 1>1|1,9 | 2>1,2,3|1,2,3,9,9,9 | 3>5,4,3,2,1|5,4,3,2,1,9 | 4>1.5,0,NaN|1.5,0,NaN,9,9,9 | 5>1,,3|1,,3,9,9 | 6>a,b|a,b,9,9 | 7>3|3,9
objects: 0> | 1>x1 | 2>x1,x2,x3 | 3>x5,x4,x3,x2,x1 | 4>x1.5,x0,xNaN | 5>x1,,x3 | 6>xa,xb | 7>x3
nested: 0> | 1>4/7 | 2>4/7,6/9,8/11 | 3>12/15,10/13,8/11,6/9,4/7 | 4>5/8,2/5,NaN/NaN | 5>4/7,,8/11 | 6>NaN/NaN,NaN/NaN | 7>8/11
not callable: 0>TypeError | 1>TypeError | 2>TypeError | 3>TypeError | 4>TypeError | 5>5,,11 | 6>TypeError | 7>TypeError | 3>15,14,13,12,11 | 5>TypeError | 1>3 | 7>7
length: 0>0 | 1>1 | 2>3 | 3>5 | 4>3 | 5>3 | 6>2 | 7>1
sort: 0> | 1>3 | 2>5,8,11 | 3>15,15,15,15,15 | 4>6,6,NaN | 5>5,,11 | 6>NaN,NaN | 7>7
subclass: 0>,true,1 | 1>3,true,1 | 2>5,8,11,true,1 | 3>15,14,13,12,11,true,1 | 4>6,4,NaN,true,1 | 5>5,NaN,11,true,1 | 6>NaN,NaN,true,1 | 7>7,true,1
own map: 0>own  | 1>own 3 | 2>own 5,8,11 | 3>own 15,14,13,12,11 | 4>own 6,4,NaN | 5>own 5,NaN,11 | 6>own NaN,NaN | 7>own 7
array-like: 0>r(v, i, a) => v * 2 + i + a.length | 1>TypeError | 2>TypeError | 3>TypeError | 4>10 | 5>r(v, i, a) => v * 2 + i + a.length | 6>TypeError | 7>TypeError | 0>TypeError | 1>10 | 2>r(v, i, a) => v * 2 + i + a.length | 4>TypeError | 5>TypeError | 6>10 | 7>r(v, i, a) => v * 2 + i + a.length | 3>10 | 4>r(v, i, a) => v * 2 + i + a.length | 0>10 | 1>r(v, i, a) => v * 2 + i + a.length | 5>10 | 6>r(v, i, a) => v * 2 + i + a.length | 2>10 | 3>r(v, i, a) => v * 2 + i + a.length | 7>10
arguments: 0>4,7 | 1>4,7 | 2>4,7 | 3>4,7 | 4>4,7 | 5>4,7 | 6>4,7 | 7>4,7
argument first: 0>; | 1>3;3 | 2>5,8,11;5,8,11 | 3>15,14,13,12,11;replaced | 4>6,4,NaN;6,4,NaN | 5>5,,11;5,,11 | 6>NaN,NaN;NaN,NaN | 7>7;7 | 2>5,8,11;replaced | 3>15,14,13,12,11;15,14,13,12,11 | 1>3;replaced | 0>;replaced | 7>7;replaced | 6>NaN,NaN;replaced | 5>5,,11;replaced | 4>6,4,NaN;replaced
own shadow: 0> | 1>3 | 2>mine NaN | 3>15,14,13,12,11 | 4>6,4,NaN | 5>5,,11 | 6>NaN,NaN | 7>mine NaN | 2>5,8,11 | 4>mine NaN | 7>7 | 1>mine NaN | 6>mine NaN | 3>mine NaN | 0>mine NaN | 5>mine NaN"##;

#[test]
fn array_callback_captured_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn array_callback_captured_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("general call", "ZIPP_NO_ARR_CALLBACK_CAPTURED", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["array_callback_captured_answer_as_node", "--exact", "--nocapture"])
            .env(key, value)
            .output()
            .expect("spawn child");
        assert!(
            out.status.success(),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
