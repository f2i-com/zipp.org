//! An `arguments` object's `length` is an ordinary property: deleted,
//! redefined, inherited or an accessor, it is what iteration, spread,
//! destructuring, `in` and every array method go by, and a smaller one
//! removes no element (`Vm::args_length_by_get`).
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##"// Every way to read an `arguments` object whose `length` is no longer the count it was made with.
function strictArgs() { "use strict"; return arguments; }
function sloppyArgs(a, b, c) { return arguments; }
const changes = {
  plain() {}, one(o) { o.length = 1; }, five(o) { o.length = 5; }, zero(o) { o.length = 0; }, text(o) { o.length = "2"; },
  gone(o) { delete o.length; }, getter(o) { Object.defineProperty(o, "length", { get() { return 2; } }); },
  redefined(o) { Object.defineProperty(o, "length", { value: 1, enumerable: true }); }, undef(o) { o.length = undefined; },
  inherited(o) { delete o.length; Object.setPrototypeOf(o, { __proto__: Object.prototype, length: 2, [Symbol.iterator]: Array.prototype[Symbol.iterator] }); },
};
const A = Array.prototype, show = (v) => JSON.stringify(v === undefined ? "undefined" : v);
const collect = (...a) => a;
const reads = {
  has: (o) => ["length" in o, Reflect.has(o, "length"), Object.hasOwn(o, "length"), o.hasOwnProperty("length")],
  read: (o) => [o.length, Reflect.get(o, "length")], names: (o) => Object.getOwnPropertyNames(o).join(), keys: (o) => Object.keys(o).join(),
  forOf: (o) => { const r = []; for (const v of o) r.push(v); return r; }, spread: (o) => [...o], tail: (o) => [0, ...o, 9], call: (o) => collect(...o),
  from: (o) => Array.from(o), fromMap: (o) => Array.from(o, (v) => v * 2), apply: (o) => collect.apply(null, o), reflect: (o) => Reflect.apply(collect, null, o),
  max: (o) => [Math.max(...o), Math.max.apply(null, o)], slice: (o) => A.slice.call(o), slice1: (o) => A.slice.call(o, 1), map: (o) => A.map.call(o, (v) => v + 1).length,
  each: (o) => { let n = 0; A.forEach.call(o, () => n++); return n; }, indexOf: (o) => [A.indexOf.call(o, 3), A.lastIndexOf.call(o, 3), A.includes.call(o, 3)],
  join: (o) => A.join.call(o), concat: (o) => [].concat(o).length, spreadable: (o) => { o[Symbol.isConcatSpreadable] = true; const r = [].concat(o); return r; },
  set: (o) => [...new Set(o)], destr: (o) => { const [a, ...r] = o; return [a, r]; }, some: (o) => [A.some.call(o, (v) => v === 3), A.every.call(o, (v) => v < 3)],
  reduce: (o) => A.reduce.call(o, (a, b) => a + b, 0), filter: (o) => A.filter.call(o, () => true), find: (o) => [A.find.call(o, (v) => v === 3), A.findLastIndex.call(o, () => true)],
  pop: (o) => [A.pop.call(o), o.length], push: (o) => [A.push.call(o, 7), o.length, o[0]], shift: (o) => [A.shift.call(o), o.length, o[0]], unshift: (o) => [A.unshift.call(o, 7), o.length, o[0]],
  reverse: (o) => { A.reverse.call(o); return [o[0], o[1], o[2]]; }, fill: (o) => { A.fill.call(o, 0); return [o[0], o[1], o[2]]; }, sort: (o) => { A.sort.call(o, (a, b) => b - a); return [o[0], o[1], o[2]]; },
  splice: (o) => [A.splice.call(o, 0, 1), o.length, o[0]], entries: (o) => [...A.entries.call(o)], at: (o) => A.at.call(o, -1), flat: (o) => A.flat.call(o), json: (o) => JSON.stringify(o),
  typed: (o) => [...new Uint8Array(o)], bound: (o) => Function.prototype.apply.call(collect, null, o), iterNext: (o) => { const it = o[Symbol.iterator](); it.next(); return it.next(); },
  withF: (o) => A.with.call(o, 0, 5), sorted: (o) => A.toSorted.call(o), reversed: (o) => A.toReversed.call(o), copyWithin: (o) => { A.copyWithin.call(o, 0, 1); return [o[0], o[1], o[2]]; },
  gen: (o) => { function* g() { yield* o; } return [...g()]; }, fromEntries: (o) => A.entries.call(o).next(), str: (o) => String.fromCharCode.apply(null, o).length, assign: (o) => ({ ...o }), proxy: (o) => { const p = new Proxy(o, {}); return ["length" in p, A.slice.call(p)]; },
};
for (const c in changes) for (const r in reads) {
  let last, steady = true;
  for (let i = 0; i < 60; i++) {
    const out = [];
    for (const make of [strictArgs, sloppyArgs]) {
      const o = make(1, 2, 3); changes[c](o);
      try { out.push(show(reads[r](o))); } catch (e) { out.push(e.name); }
    }
    const now = out.join(" | "); if (i && now !== last) steady = false; last = now;
  }
  console.log(c, r, last, steady ? "" : "UNSTEADY");
}
"##;

const EXPECTED: &str = r##"plain has [true,true,true,true] | [true,true,true,true] 
plain read [3,3] | [3,3] 
plain names "0,1,2,length,callee" | "0,1,2,length,callee" 
plain keys "0,1,2" | "0,1,2" 
plain forOf [1,2,3] | [1,2,3] 
plain spread [1,2,3] | [1,2,3] 
plain tail [0,1,2,3,9] | [0,1,2,3,9] 
plain call [1,2,3] | [1,2,3] 
plain from [1,2,3] | [1,2,3] 
plain fromMap [2,4,6] | [2,4,6] 
plain apply [1,2,3] | [1,2,3] 
plain reflect [1,2,3] | [1,2,3] 
plain max [3,3] | [3,3] 
plain slice [1,2,3] | [1,2,3] 
plain slice1 [2,3] | [2,3] 
plain map 3 | 3 
plain each 3 | 3 
plain indexOf [2,2,true] | [2,2,true] 
plain join "1,2,3" | "1,2,3" 
plain concat 1 | 1 
plain spreadable [1,2,3] | [1,2,3] 
plain set [1,2,3] | [1,2,3] 
plain destr [1,[2,3]] | [1,[2,3]] 
plain some [true,false] | [true,false] 
plain reduce 6 | 6 
plain filter [1,2,3] | [1,2,3] 
plain find [3,2] | [3,2] 
plain pop [3,2] | [3,2] 
plain push [4,4,1] | [4,4,1] 
plain shift [1,2,2] | [1,2,2] 
plain unshift [4,4,7] | [4,4,7] 
plain reverse [3,2,1] | [3,2,1] 
plain fill [0,0,0] | [0,0,0] 
plain sort [3,2,1] | [3,2,1] 
plain splice [[1],2,2] | [[1],2,2] 
plain entries [[0,1],[1,2],[2,3]] | [[0,1],[1,2],[2,3]] 
plain at 3 | 3 
plain flat [1,2,3] | [1,2,3] 
plain json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
plain typed [1,2,3] | [1,2,3] 
plain bound [1,2,3] | [1,2,3] 
plain iterNext {"value":2,"done":false} | {"value":2,"done":false} 
plain withF [5,2,3] | [5,2,3] 
plain sorted [1,2,3] | [1,2,3] 
plain reversed [3,2,1] | [3,2,1] 
plain copyWithin [2,3,3] | [2,3,3] 
plain gen [1,2,3] | [1,2,3] 
plain fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
plain str 3 | 3 
plain assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
plain proxy [true,[1,2,3]] | [true,[1,2,3]] 
one has [true,true,true,true] | [true,true,true,true] 
one read [1,1] | [1,1] 
one names "0,1,2,length,callee" | "0,1,2,length,callee" 
one keys "0,1,2" | "0,1,2" 
one forOf [1] | [1] 
one spread [1] | [1] 
one tail [0,1,9] | [0,1,9] 
one call [1] | [1] 
one from [1] | [1] 
one fromMap [2] | [2] 
one apply [1] | [1] 
one reflect [1] | [1] 
one max [1,1] | [1,1] 
one slice [1] | [1] 
one slice1 [] | [] 
one map 1 | 1 
one each 1 | 1 
one indexOf [-1,-1,false] | [-1,-1,false] 
one join "1" | "1" 
one concat 1 | 1 
one spreadable [1] | [1] 
one set [1] | [1] 
one destr [1,[]] | [1,[]] 
one some [false,true] | [false,true] 
one reduce 1 | 1 
one filter [1] | [1] 
one find [null,0] | [null,0] 
one pop [1,0] | [1,0] 
one push [2,2,1] | [2,2,1] 
one shift [1,0,null] | [1,0,null] 
one unshift [2,2,7] | [2,2,7] 
one reverse [1,2,3] | [1,2,3] 
one fill [0,2,3] | [0,2,3] 
one sort [1,2,3] | [1,2,3] 
one splice [[1],0,null] | [[1],0,null] 
one entries [[0,1]] | [[0,1]] 
one at 1 | 1 
one flat [1] | [1] 
one json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
one typed [1] | [1] 
one bound [1] | [1] 
one iterNext {"done":true} | {"done":true} 
one withF [5] | [5] 
one sorted [1] | [1] 
one reversed [1] | [1] 
one copyWithin [1,2,3] | [1,2,3] 
one gen [1] | [1] 
one fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
one str 1 | 1 
one assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
one proxy [true,[1]] | [true,[1]] 
five has [true,true,true,true] | [true,true,true,true] 
five read [5,5] | [5,5] 
five names "0,1,2,length,callee" | "0,1,2,length,callee" 
five keys "0,1,2" | "0,1,2" 
five forOf [1,2,3,null,null] | [1,2,3,null,null] 
five spread [1,2,3,null,null] | [1,2,3,null,null] 
five tail [0,1,2,3,null,null,9] | [0,1,2,3,null,null,9] 
five call [1,2,3,null,null] | [1,2,3,null,null] 
five from [1,2,3,null,null] | [1,2,3,null,null] 
five fromMap [2,4,6,null,null] | [2,4,6,null,null] 
five apply [1,2,3,null,null] | [1,2,3,null,null] 
five reflect [1,2,3,null,null] | [1,2,3,null,null] 
five max [null,null] | [null,null] 
five slice [1,2,3,null,null] | [1,2,3,null,null] 
five slice1 [2,3,null,null] | [2,3,null,null] 
five map 5 | 5 
five each 3 | 3 
five indexOf [2,2,true] | [2,2,true] 
five join "1,2,3,," | "1,2,3,," 
five concat 1 | 1 
five spreadable [1,2,3,null,null] | [1,2,3,null,null] 
five set [1,2,3,null] | [1,2,3,null] 
five destr [1,[2,3,null,null]] | [1,[2,3,null,null]] 
five some [true,false] | [true,false] 
five reduce 6 | 6 
five filter [1,2,3] | [1,2,3] 
five find [3,4] | [3,4] 
five pop [null,4] | [null,4] 
five push [6,6,1] | [6,6,1] 
five shift [1,4,2] | [1,4,2] 
five unshift [6,6,7] | [6,6,7] 
five reverse [null,null,3] | [null,null,3] 
five fill [0,0,0] | [0,0,0] 
five sort [3,2,1] | [3,2,1] 
five splice [[1],4,2] | [[1],4,2] 
five entries [[0,1],[1,2],[2,3],[3,null],[4,null]] | [[0,1],[1,2],[2,3],[3,null],[4,null]] 
five at "undefined" | "undefined" 
five flat [1,2,3] | [1,2,3] 
five json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
five typed [1,2,3,0,0] | [1,2,3,0,0] 
five bound [1,2,3,null,null] | [1,2,3,null,null] 
five iterNext {"value":2,"done":false} | {"value":2,"done":false} 
five withF [5,2,3,null,null] | [5,2,3,null,null] 
five sorted [1,2,3,null,null] | [1,2,3,null,null] 
five reversed [null,null,3,2,1] | [null,null,3,2,1] 
five copyWithin [2,3,null] | [2,3,null] 
five gen [1,2,3,null,null] | [1,2,3,null,null] 
five fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
five str 5 | 5 
five assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
five proxy [true,[1,2,3,null,null]] | [true,[1,2,3,null,null]] 
zero has [true,true,true,true] | [true,true,true,true] 
zero read [0,0] | [0,0] 
zero names "0,1,2,length,callee" | "0,1,2,length,callee" 
zero keys "0,1,2" | "0,1,2" 
zero forOf [] | [] 
zero spread [] | [] 
zero tail [0,9] | [0,9] 
zero call [] | [] 
zero from [] | [] 
zero fromMap [] | [] 
zero apply [] | [] 
zero reflect [] | [] 
zero max [null,null] | [null,null] 
zero slice [] | [] 
zero slice1 [] | [] 
zero map 0 | 0 
zero each 0 | 0 
zero indexOf [-1,-1,false] | [-1,-1,false] 
zero join "" | "" 
zero concat 1 | 1 
zero spreadable [] | [] 
zero set [] | [] 
zero destr [null,[]] | [null,[]] 
zero some [false,true] | [false,true] 
zero reduce 0 | 0 
zero filter [] | [] 
zero find [null,-1] | [null,-1] 
zero pop [null,0] | [null,0] 
zero push [1,1,7] | [1,1,7] 
zero shift [null,0,1] | [null,0,1] 
zero unshift [1,1,7] | [1,1,7] 
zero reverse [1,2,3] | [1,2,3] 
zero fill [1,2,3] | [1,2,3] 
zero sort [1,2,3] | [1,2,3] 
zero splice [[],0,1] | [[],0,1] 
zero entries [] | [] 
zero at "undefined" | "undefined" 
zero flat [] | [] 
zero json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
zero typed [] | [] 
zero bound [] | [] 
zero iterNext {"done":true} | {"done":true} 
zero withF RangeError | RangeError 
zero sorted [] | [] 
zero reversed [] | [] 
zero copyWithin [1,2,3] | [1,2,3] 
zero gen [] | [] 
zero fromEntries {"done":true} | {"done":true} 
zero str 0 | 0 
zero assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
zero proxy [true,[]] | [true,[]] 
text has [true,true,true,true] | [true,true,true,true] 
text read ["2","2"] | ["2","2"] 
text names "0,1,2,length,callee" | "0,1,2,length,callee" 
text keys "0,1,2" | "0,1,2" 
text forOf [1,2] | [1,2] 
text spread [1,2] | [1,2] 
text tail [0,1,2,9] | [0,1,2,9] 
text call [1,2] | [1,2] 
text from [1,2] | [1,2] 
text fromMap [2,4] | [2,4] 
text apply [1,2] | [1,2] 
text reflect [1,2] | [1,2] 
text max [2,2] | [2,2] 
text slice [1,2] | [1,2] 
text slice1 [2] | [2] 
text map 2 | 2 
text each 2 | 2 
text indexOf [-1,-1,false] | [-1,-1,false] 
text join "1,2" | "1,2" 
text concat 1 | 1 
text spreadable [1,2] | [1,2] 
text set [1,2] | [1,2] 
text destr [1,[2]] | [1,[2]] 
text some [false,true] | [false,true] 
text reduce 3 | 3 
text filter [1,2] | [1,2] 
text find [null,1] | [null,1] 
text pop [2,1] | [2,1] 
text push [3,3,1] | [3,3,1] 
text shift [1,1,2] | [1,1,2] 
text unshift [3,3,7] | [3,3,7] 
text reverse [2,1,3] | [2,1,3] 
text fill [0,0,3] | [0,0,3] 
text sort [2,1,3] | [2,1,3] 
text splice [[1],1,2] | [[1],1,2] 
text entries [[0,1],[1,2]] | [[0,1],[1,2]] 
text at 2 | 2 
text flat [1,2] | [1,2] 
text json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
text typed [1,2] | [1,2] 
text bound [1,2] | [1,2] 
text iterNext {"value":2,"done":false} | {"value":2,"done":false} 
text withF [5,2] | [5,2] 
text sorted [1,2] | [1,2] 
text reversed [2,1] | [2,1] 
text copyWithin [2,2,3] | [2,2,3] 
text gen [1,2] | [1,2] 
text fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
text str 2 | 2 
text assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
text proxy [true,[1,2]] | [true,[1,2]] 
gone has [false,false,false,false] | [false,false,false,false] 
gone read [null,null] | [null,null] 
gone names "0,1,2,callee" | "0,1,2,callee" 
gone keys "0,1,2" | "0,1,2" 
gone forOf [] | [] 
gone spread [] | [] 
gone tail [0,9] | [0,9] 
gone call [] | [] 
gone from [] | [] 
gone fromMap [] | [] 
gone apply [] | [] 
gone reflect [] | [] 
gone max [null,null] | [null,null] 
gone slice [] | [] 
gone slice1 [] | [] 
gone map 0 | 0 
gone each 0 | 0 
gone indexOf [-1,-1,false] | [-1,-1,false] 
gone join "" | "" 
gone concat 1 | 1 
gone spreadable [] | [] 
gone set [] | [] 
gone destr [null,[]] | [null,[]] 
gone some [false,true] | [false,true] 
gone reduce 0 | 0 
gone filter [] | [] 
gone find [null,-1] | [null,-1] 
gone pop [null,0] | [null,0] 
gone push [1,1,7] | [1,1,7] 
gone shift [null,0,1] | [null,0,1] 
gone unshift [1,1,7] | [1,1,7] 
gone reverse [1,2,3] | [1,2,3] 
gone fill [1,2,3] | [1,2,3] 
gone sort [1,2,3] | [1,2,3] 
gone splice [[],0,1] | [[],0,1] 
gone entries [] | [] 
gone at "undefined" | "undefined" 
gone flat [] | [] 
gone json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
gone typed [] | [] 
gone bound [] | [] 
gone iterNext {"done":true} | {"done":true} 
gone withF RangeError | RangeError 
gone sorted [] | [] 
gone reversed [] | [] 
gone copyWithin [1,2,3] | [1,2,3] 
gone gen [] | [] 
gone fromEntries {"done":true} | {"done":true} 
gone str 0 | 0 
gone assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
gone proxy [false,[]] | [false,[]] 
getter has [true,true,true,true] | [true,true,true,true] 
getter read [2,2] | [2,2] 
getter names "0,1,2,length,callee" | "0,1,2,length,callee" 
getter keys "0,1,2" | "0,1,2" 
getter forOf [1,2] | [1,2] 
getter spread [1,2] | [1,2] 
getter tail [0,1,2,9] | [0,1,2,9] 
getter call [1,2] | [1,2] 
getter from [1,2] | [1,2] 
getter fromMap [2,4] | [2,4] 
getter apply [1,2] | [1,2] 
getter reflect [1,2] | [1,2] 
getter max [2,2] | [2,2] 
getter slice [1,2] | [1,2] 
getter slice1 [2] | [2] 
getter map 2 | 2 
getter each 2 | 2 
getter indexOf [-1,-1,false] | [-1,-1,false] 
getter join "1,2" | "1,2" 
getter concat 1 | 1 
getter spreadable [1,2] | [1,2] 
getter set [1,2] | [1,2] 
getter destr [1,[2]] | [1,[2]] 
getter some [false,true] | [false,true] 
getter reduce 3 | 3 
getter filter [1,2] | [1,2] 
getter find [null,1] | [null,1] 
getter pop TypeError | TypeError 
getter push TypeError | TypeError 
getter shift TypeError | TypeError 
getter unshift TypeError | TypeError 
getter reverse [2,1,3] | [2,1,3] 
getter fill [0,0,3] | [0,0,3] 
getter sort [2,1,3] | [2,1,3] 
getter splice TypeError | TypeError 
getter entries [[0,1],[1,2]] | [[0,1],[1,2]] 
getter at 2 | 2 
getter flat [1,2] | [1,2] 
getter json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
getter typed [1,2] | [1,2] 
getter bound [1,2] | [1,2] 
getter iterNext {"value":2,"done":false} | {"value":2,"done":false} 
getter withF [5,2] | [5,2] 
getter sorted [1,2] | [1,2] 
getter reversed [2,1] | [2,1] 
getter copyWithin [2,2,3] | [2,2,3] 
getter gen [1,2] | [1,2] 
getter fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
getter str 2 | 2 
getter assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
getter proxy [true,[1,2]] | [true,[1,2]] 
redefined has [true,true,true,true] | [true,true,true,true] 
redefined read [1,1] | [1,1] 
redefined names "0,1,2,length,callee" | "0,1,2,length,callee" 
redefined keys "0,1,2,length" | "0,1,2,length" 
redefined forOf [1] | [1] 
redefined spread [1] | [1] 
redefined tail [0,1,9] | [0,1,9] 
redefined call [1] | [1] 
redefined from [1] | [1] 
redefined fromMap [2] | [2] 
redefined apply [1] | [1] 
redefined reflect [1] | [1] 
redefined max [1,1] | [1,1] 
redefined slice [1] | [1] 
redefined slice1 [] | [] 
redefined map 1 | 1 
redefined each 1 | 1 
redefined indexOf [-1,-1,false] | [-1,-1,false] 
redefined join "1" | "1" 
redefined concat 1 | 1 
redefined spreadable [1] | [1] 
redefined set [1] | [1] 
redefined destr [1,[]] | [1,[]] 
redefined some [false,true] | [false,true] 
redefined reduce 1 | 1 
redefined filter [1] | [1] 
redefined find [null,0] | [null,0] 
redefined pop [1,0] | [1,0] 
redefined push [2,2,1] | [2,2,1] 
redefined shift [1,0,null] | [1,0,null] 
redefined unshift [2,2,7] | [2,2,7] 
redefined reverse [1,2,3] | [1,2,3] 
redefined fill [0,2,3] | [0,2,3] 
redefined sort [1,2,3] | [1,2,3] 
redefined splice [[1],0,null] | [[1],0,null] 
redefined entries [[0,1]] | [[0,1]] 
redefined at 1 | 1 
redefined flat [1] | [1] 
redefined json "{\"0\":1,\"1\":2,\"2\":3,\"length\":1}" | "{\"0\":1,\"1\":2,\"2\":3,\"length\":1}" 
redefined typed [1] | [1] 
redefined bound [1] | [1] 
redefined iterNext {"done":true} | {"done":true} 
redefined withF [5] | [5] 
redefined sorted [1] | [1] 
redefined reversed [1] | [1] 
redefined copyWithin [1,2,3] | [1,2,3] 
redefined gen [1] | [1] 
redefined fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
redefined str 1 | 1 
redefined assign {"0":1,"1":2,"2":3,"length":1} | {"0":1,"1":2,"2":3,"length":1} 
redefined proxy [true,[1]] | [true,[1]] 
undef has [true,true,true,true] | [true,true,true,true] 
undef read [null,null] | [null,null] 
undef names "0,1,2,length,callee" | "0,1,2,length,callee" 
undef keys "0,1,2" | "0,1,2" 
undef forOf [] | [] 
undef spread [] | [] 
undef tail [0,9] | [0,9] 
undef call [] | [] 
undef from [] | [] 
undef fromMap [] | [] 
undef apply [] | [] 
undef reflect [] | [] 
undef max [null,null] | [null,null] 
undef slice [] | [] 
undef slice1 [] | [] 
undef map 0 | 0 
undef each 0 | 0 
undef indexOf [-1,-1,false] | [-1,-1,false] 
undef join "" | "" 
undef concat 1 | 1 
undef spreadable [] | [] 
undef set [] | [] 
undef destr [null,[]] | [null,[]] 
undef some [false,true] | [false,true] 
undef reduce 0 | 0 
undef filter [] | [] 
undef find [null,-1] | [null,-1] 
undef pop [null,0] | [null,0] 
undef push [1,1,7] | [1,1,7] 
undef shift [null,0,1] | [null,0,1] 
undef unshift [1,1,7] | [1,1,7] 
undef reverse [1,2,3] | [1,2,3] 
undef fill [1,2,3] | [1,2,3] 
undef sort [1,2,3] | [1,2,3] 
undef splice [[],0,1] | [[],0,1] 
undef entries [] | [] 
undef at "undefined" | "undefined" 
undef flat [] | [] 
undef json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
undef typed [] | [] 
undef bound [] | [] 
undef iterNext {"done":true} | {"done":true} 
undef withF RangeError | RangeError 
undef sorted [] | [] 
undef reversed [] | [] 
undef copyWithin [1,2,3] | [1,2,3] 
undef gen [] | [] 
undef fromEntries {"done":true} | {"done":true} 
undef str 0 | 0 
undef assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
undef proxy [true,[]] | [true,[]] 
inherited has [true,true,false,false] | [true,true,false,false] 
inherited read [2,2] | [2,2] 
inherited names "0,1,2,callee" | "0,1,2,callee" 
inherited keys "0,1,2" | "0,1,2" 
inherited forOf [1,2] | [1,2] 
inherited spread [1,2] | [1,2] 
inherited tail [0,1,2,9] | [0,1,2,9] 
inherited call [1,2] | [1,2] 
inherited from [1,2] | [1,2] 
inherited fromMap [2,4] | [2,4] 
inherited apply [1,2] | [1,2] 
inherited reflect [1,2] | [1,2] 
inherited max [2,2] | [2,2] 
inherited slice [1,2] | [1,2] 
inherited slice1 [2] | [2] 
inherited map 2 | 2 
inherited each 2 | 2 
inherited indexOf [-1,-1,false] | [-1,-1,false] 
inherited join "1,2" | "1,2" 
inherited concat 1 | 1 
inherited spreadable [1,2] | [1,2] 
inherited set [1,2] | [1,2] 
inherited destr [1,[2]] | [1,[2]] 
inherited some [false,true] | [false,true] 
inherited reduce 3 | 3 
inherited filter [1,2] | [1,2] 
inherited find [null,1] | [null,1] 
inherited pop [2,1] | [2,1] 
inherited push [3,3,1] | [3,3,1] 
inherited shift [1,1,2] | [1,1,2] 
inherited unshift [3,3,7] | [3,3,7] 
inherited reverse [2,1,3] | [2,1,3] 
inherited fill [0,0,3] | [0,0,3] 
inherited sort [2,1,3] | [2,1,3] 
inherited splice [[1],1,2] | [[1],1,2] 
inherited entries [[0,1],[1,2]] | [[0,1],[1,2]] 
inherited at 2 | 2 
inherited flat [1,2] | [1,2] 
inherited json "{\"0\":1,\"1\":2,\"2\":3}" | "{\"0\":1,\"1\":2,\"2\":3}" 
inherited typed [1,2] | [1,2] 
inherited bound [1,2] | [1,2] 
inherited iterNext {"value":2,"done":false} | {"value":2,"done":false} 
inherited withF [5,2] | [5,2] 
inherited sorted [1,2] | [1,2] 
inherited reversed [2,1] | [2,1] 
inherited copyWithin [2,2,3] | [2,2,3] 
inherited gen [1,2] | [1,2] 
inherited fromEntries {"value":[0,1],"done":false} | {"value":[0,1],"done":false} 
inherited str 2 | 2 
inherited assign {"0":1,"1":2,"2":3} | {"0":1,"1":2,"2":3} 
inherited proxy [true,[1,2]] | [true,[1,2]] "##;

#[test]
fn arguments_length_changed_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn arguments_length_changed_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("general entry", "ZIPP_NO_ARGS_COUNT_ENTRY", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["arguments_length_changed_answer_as_node", "--exact", "--nocapture"])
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
