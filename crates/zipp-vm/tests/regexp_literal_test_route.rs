//! `/re/.test(s)` in compiled code runs on the literal's cached stand-in
//! (`regexp_lit_test_direct`). The rules around it: flags, the legacy
//! statics, ropes and non-ASCII subjects, arguments that are not strings,
//! and `exec` or `test` replaced before, between and by the argument.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##"'use strict';
var out = [];
function attempt(f) { try { return f(); } catch (e) { return e.name; } }
const word = (s) => /^[A-Z]+$/.test(s);
const both = (s) => (/\d/.test(s) ? 'd' : '') + (/[a-c](x)?/.test(s) ? 'c' + RegExp.$1 : '') + (/é|ü/.test(s) ? 'e' : '');
const flags = (s) => /b/g.test(s) + ',' + /b/y.test(s) + ',' + /B/i.test(s) + ',' + /./u.test(s) + ',' + /./s.test(s) + ',' + /^b/m.test(s) + ',' + /(?<n>b)/d.test(s);
const again = (s) => { var n = 0; for (var i = 0; i < 3; i++) if (/b/g.test(s)) n++; return n; };
const last = (s) => { /(b)(.)?/.test(s); return [RegExp.$1, RegExp.$2, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext, RegExp.input].join('~'); };
const order = (s) => { var log = ''; var r = /b/.test((log += 'arg', s)); return log + r; };
const rope = (s, i) => /9b?$/.test(s + '-' + i);
const slash = (s) => /\//.test(s) || /^(?:a|b)+?$/.test(s);
const values = ['abc', 'ABC', '', 'b', 'x9 é', 'line\nb', 'ü\u{1F600}b', 'a/b', 12, null, undefined, true, { toString() { return 'bobj'; } }, ['b', 1], Symbol('b'), '\ud800b', 'aaaab'.repeat(20), 'B'.repeat(300)];
function phase(label, f) {
  var seen = [];
  for (var i = 0; i < 1800; i++) {
    var k = i % values.length, r = k + '>' + String(attempt(function () { return f(values[k], i); }));
    if (!seen.includes(r) && seen.length < 60) seen.push(r);
  }
  out.push(label + ': ' + JSON.stringify(seen.join(' | ')));
}
function run() {
  phase('word', word); phase('both', both); phase('flags', flags); phase('again', again); phase('last', last); phase('order', order);
  phase('rope', (s, i) => typeof s === 'string' ? rope(s, i % 20) : 'skip'); phase('slash', slash);
}
run();
var P = RegExp.prototype, exec = P.exec, test = P.test, objects = new Set();
P.exec = function (s) { objects.add(this); return this.lastIndex === 0 && this.source.length === 1 ? exec.call(this, s) : null; };
out.push('-- exec replaced'); run(); out.push('fresh objects ' + (objects.size > 1000));
P.exec = exec; out.push('-- exec back'); run();
P.test = function (s) { return 'T' + this.source; };
out.push('-- test replaced'); run(); P.test = test;
Object.defineProperty(P, 'exec', { configurable: true, get: function () { return function () { return { index: 0 }; }; } });
out.push('-- exec a getter'); phase('word', word); phase('order', order);
Object.defineProperty(P, 'exec', { configurable: true, writable: true, enumerable: false, value: exec });
out.push('-- back'); run();
P.flags2 = 1; out.push('-- property added'); run(); delete P.flags2;
var swap = 0; const mid = (s) => /b/.test((swap++ % 9 === 4 ? (P.test = () => 'late', s) : s));
phase('test replaced by the argument', (s) => { var r = mid(s); P.test = test; return r; });
const midExec = (s) => /b/.test((swap++ % 9 === 4 ? (P.exec = () => null, s) : s));
phase('exec replaced by the argument', (s) => { var r = midExec(s); P.exec = exec; return r; });
console.log(out.join('\n'));
"##;

const EXPECTED: &str = r##"word: "0>false | 1>true | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>false | 17>true"
both: "0>c | 1> | 2> | 3>c | 4>de | 5>c | 6>ce | 7>c | 8>d | 9> | 10> | 11> | 12>c | 13>dc | 14>TypeError | 15>c | 16>c | 17>"
flags: "0>true,false,true,true,true,false,true | 1>false,false,true,true,true,false,false | 2>false,false,false,false,false,false,false | 3>true,true,true,true,true,true,true | 4>false,false,false,true,true,false,false | 5>true,false,true,true,true,true,true | 6>true,false,true,true,true,false,true | 7>true,false,true,true,true,false,true | 8>false,false,false,true,true,false,false | 9>false,false,false,true,true,false,false | 10>false,false,false,true,true,false,false | 11>false,false,false,true,true,false,false | 12>true,true,true,true,true,true,true | 13>true,true,true,true,true,true,true | 14>TypeError | 15>true,false,true,true,true,false,true | 16>true,false,true,true,true,false,true | 17>false,false,true,true,true,false,false"
again: "0>3 | 1>0 | 2>0 | 3>3 | 4>0 | 5>3 | 6>3 | 7>3 | 8>0 | 9>0 | 10>0 | 11>0 | 12>3 | 13>3 | 14>TypeError | 15>3 | 16>3 | 17>0"
last: "0>b~c~bc~a~~abc | 1>b~c~bc~a~~abc | 2>b~c~bc~a~~abc | 3>b~~b~~~b | 4>b~~b~~~b | 5>b~~b~line\n~~line\nb | 6>b~~b~ü😀~~ü😀b | 7>b~~b~a/~~a/b | 8>b~~b~a/~~a/b | 9>b~~b~a/~~a/b | 10>b~~b~a/~~a/b | 11>b~~b~a/~~a/b | 12>b~o~bo~~bj~bobj | 13>b~,~b,~~1~b,1 | 14>TypeError | 15>b~~b~\ud800~~\ud800b | 16>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 17>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab"
order: "0>argtrue | 1>argfalse | 2>argfalse | 3>argtrue | 4>argfalse | 5>argtrue | 6>argtrue | 7>argtrue | 8>argfalse | 9>argfalse | 10>argfalse | 11>argfalse | 12>argtrue | 13>argtrue | 14>TypeError | 15>argtrue | 16>argtrue | 17>argfalse"
rope: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>skip | 9>skip | 10>skip | 11>skip | 12>skip | 13>skip | 14>skip | 15>false | 16>false | 17>false | 1>true | 3>true | 5>true | 15>true | 7>true | 17>true"
slash: "0>false | 1>false | 2>false | 3>true | 4>false | 5>false | 6>false | 7>true | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>true | 17>false"
-- exec replaced
word: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>false | 17>false"
both: "0> | 1> | 2> | 3> | 4> | 5> | 6> | 7> | 8> | 9> | 10> | 11> | 12> | 13> | 14>TypeError | 15> | 16> | 17>"
flags: "0>true,false,true,true,true,false,false | 1>false,false,true,true,true,false,false | 2>false,false,false,false,false,false,false | 3>true,true,true,true,true,false,false | 4>false,false,false,true,true,false,false | 5>true,false,true,true,true,false,false | 6>true,false,true,true,true,false,false | 7>true,false,true,true,true,false,false | 8>false,false,false,true,true,false,false | 9>false,false,false,true,true,false,false | 10>false,false,false,true,true,false,false | 11>false,false,false,true,true,false,false | 12>true,true,true,true,true,false,false | 13>true,true,true,true,true,false,false | 14>TypeError | 15>true,false,true,true,true,false,false | 16>true,false,true,true,true,false,false | 17>false,false,true,true,true,false,false"
again: "0>3 | 1>0 | 2>0 | 3>3 | 4>0 | 5>3 | 6>3 | 7>3 | 8>0 | 9>0 | 10>0 | 11>0 | 12>3 | 13>3 | 14>TypeError | 15>3 | 16>3 | 17>0"
last: "0>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 1>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 2>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 3>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 4>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 5>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 6>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 7>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 8>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 9>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 10>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 11>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 12>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 13>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 14>TypeError | 15>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 16>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 17>~~b~aaaa~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab"
order: "0>argtrue | 1>argfalse | 2>argfalse | 3>argtrue | 4>argfalse | 5>argtrue | 6>argtrue | 7>argtrue | 8>argfalse | 9>argfalse | 10>argfalse | 11>argfalse | 12>argtrue | 13>argtrue | 14>TypeError | 15>argtrue | 16>argtrue | 17>argfalse"
rope: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>skip | 9>skip | 10>skip | 11>skip | 12>skip | 13>skip | 14>skip | 15>false | 16>false | 17>false"
slash: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>false | 17>false"
fresh objects true
-- exec back
word: "0>false | 1>true | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>false | 17>true"
both: "0>c | 1> | 2> | 3>c | 4>de | 5>c | 6>ce | 7>c | 8>d | 9> | 10> | 11> | 12>c | 13>dc | 14>TypeError | 15>c | 16>c | 17>"
flags: "0>true,false,true,true,true,false,true | 1>false,false,true,true,true,false,false | 2>false,false,false,false,false,false,false | 3>true,true,true,true,true,true,true | 4>false,false,false,true,true,false,false | 5>true,false,true,true,true,true,true | 6>true,false,true,true,true,false,true | 7>true,false,true,true,true,false,true | 8>false,false,false,true,true,false,false | 9>false,false,false,true,true,false,false | 10>false,false,false,true,true,false,false | 11>false,false,false,true,true,false,false | 12>true,true,true,true,true,true,true | 13>true,true,true,true,true,true,true | 14>TypeError | 15>true,false,true,true,true,false,true | 16>true,false,true,true,true,false,true | 17>false,false,true,true,true,false,false"
again: "0>3 | 1>0 | 2>0 | 3>3 | 4>0 | 5>3 | 6>3 | 7>3 | 8>0 | 9>0 | 10>0 | 11>0 | 12>3 | 13>3 | 14>TypeError | 15>3 | 16>3 | 17>0"
last: "0>b~c~bc~a~~abc | 1>b~c~bc~a~~abc | 2>b~c~bc~a~~abc | 3>b~~b~~~b | 4>b~~b~~~b | 5>b~~b~line\n~~line\nb | 6>b~~b~ü😀~~ü😀b | 7>b~~b~a/~~a/b | 8>b~~b~a/~~a/b | 9>b~~b~a/~~a/b | 10>b~~b~a/~~a/b | 11>b~~b~a/~~a/b | 12>b~o~bo~~bj~bobj | 13>b~,~b,~~1~b,1 | 14>TypeError | 15>b~~b~\ud800~~\ud800b | 16>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 17>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab"
order: "0>argtrue | 1>argfalse | 2>argfalse | 3>argtrue | 4>argfalse | 5>argtrue | 6>argtrue | 7>argtrue | 8>argfalse | 9>argfalse | 10>argfalse | 11>argfalse | 12>argtrue | 13>argtrue | 14>TypeError | 15>argtrue | 16>argtrue | 17>argfalse"
rope: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>skip | 9>skip | 10>skip | 11>skip | 12>skip | 13>skip | 14>skip | 15>false | 16>false | 17>false | 1>true | 3>true | 5>true | 15>true | 7>true | 17>true"
slash: "0>false | 1>false | 2>false | 3>true | 4>false | 5>false | 6>false | 7>true | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>true | 17>false"
-- test replaced
word: "0>T^[A-Z]+$ | 1>T^[A-Z]+$ | 2>T^[A-Z]+$ | 3>T^[A-Z]+$ | 4>T^[A-Z]+$ | 5>T^[A-Z]+$ | 6>T^[A-Z]+$ | 7>T^[A-Z]+$ | 8>T^[A-Z]+$ | 9>T^[A-Z]+$ | 10>T^[A-Z]+$ | 11>T^[A-Z]+$ | 12>T^[A-Z]+$ | 13>T^[A-Z]+$ | 14>T^[A-Z]+$ | 15>T^[A-Z]+$ | 16>T^[A-Z]+$ | 17>T^[A-Z]+$"
both: "0>dce | 1>dce | 2>dce | 3>dce | 4>dce | 5>dce | 6>dce | 7>dce | 8>dce | 9>dce | 10>dce | 11>dce | 12>dce | 13>dce | 14>dce | 15>dce | 16>dce | 17>dce"
flags: "0>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 1>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 2>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 3>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 4>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 5>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 6>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 7>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 8>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 9>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 10>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 11>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 12>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 13>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 14>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 15>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 16>Tb,Tb,TB,T.,T.,T^b,T(?<n>b) | 17>Tb,Tb,TB,T.,T.,T^b,T(?<n>b)"
again: "0>3 | 1>3 | 2>3 | 3>3 | 4>3 | 5>3 | 6>3 | 7>3 | 8>3 | 9>3 | 10>3 | 11>3 | 12>3 | 13>3 | 14>3 | 15>3 | 16>3 | 17>3"
last: "0>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 1>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 2>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 3>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 4>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 5>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 6>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 7>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 8>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 9>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 10>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 11>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 12>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 13>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 14>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 15>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 16>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 17>~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~~~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab"
order: "0>argTb | 1>argTb | 2>argTb | 3>argTb | 4>argTb | 5>argTb | 6>argTb | 7>argTb | 8>argTb | 9>argTb | 10>argTb | 11>argTb | 12>argTb | 13>argTb | 14>argTb | 15>argTb | 16>argTb | 17>argTb"
rope: "0>T9b?$ | 1>T9b?$ | 2>T9b?$ | 3>T9b?$ | 4>T9b?$ | 5>T9b?$ | 6>T9b?$ | 7>T9b?$ | 8>skip | 9>skip | 10>skip | 11>skip | 12>skip | 13>skip | 14>skip | 15>T9b?$ | 16>T9b?$ | 17>T9b?$"
slash: "0>T\\/ | 1>T\\/ | 2>T\\/ | 3>T\\/ | 4>T\\/ | 5>T\\/ | 6>T\\/ | 7>T\\/ | 8>T\\/ | 9>T\\/ | 10>T\\/ | 11>T\\/ | 12>T\\/ | 13>T\\/ | 14>T\\/ | 15>T\\/ | 16>T\\/ | 17>T\\/"
-- exec a getter
word: "0>true | 1>true | 2>true | 3>true | 4>true | 5>true | 6>true | 7>true | 8>true | 9>true | 10>true | 11>true | 12>true | 13>true | 14>TypeError | 15>true | 16>true | 17>true"
order: "0>argtrue | 1>argtrue | 2>argtrue | 3>argtrue | 4>argtrue | 5>argtrue | 6>argtrue | 7>argtrue | 8>argtrue | 9>argtrue | 10>argtrue | 11>argtrue | 12>argtrue | 13>argtrue | 14>TypeError | 15>argtrue | 16>argtrue | 17>argtrue"
-- back
word: "0>false | 1>true | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>false | 17>true"
both: "0>c | 1> | 2> | 3>c | 4>de | 5>c | 6>ce | 7>c | 8>d | 9> | 10> | 11> | 12>c | 13>dc | 14>TypeError | 15>c | 16>c | 17>"
flags: "0>true,false,true,true,true,false,true | 1>false,false,true,true,true,false,false | 2>false,false,false,false,false,false,false | 3>true,true,true,true,true,true,true | 4>false,false,false,true,true,false,false | 5>true,false,true,true,true,true,true | 6>true,false,true,true,true,false,true | 7>true,false,true,true,true,false,true | 8>false,false,false,true,true,false,false | 9>false,false,false,true,true,false,false | 10>false,false,false,true,true,false,false | 11>false,false,false,true,true,false,false | 12>true,true,true,true,true,true,true | 13>true,true,true,true,true,true,true | 14>TypeError | 15>true,false,true,true,true,false,true | 16>true,false,true,true,true,false,true | 17>false,false,true,true,true,false,false"
again: "0>3 | 1>0 | 2>0 | 3>3 | 4>0 | 5>3 | 6>3 | 7>3 | 8>0 | 9>0 | 10>0 | 11>0 | 12>3 | 13>3 | 14>TypeError | 15>3 | 16>3 | 17>0"
last: "0>b~c~bc~a~~abc | 1>b~c~bc~a~~abc | 2>b~c~bc~a~~abc | 3>b~~b~~~b | 4>b~~b~~~b | 5>b~~b~line\n~~line\nb | 6>b~~b~ü😀~~ü😀b | 7>b~~b~a/~~a/b | 8>b~~b~a/~~a/b | 9>b~~b~a/~~a/b | 10>b~~b~a/~~a/b | 11>b~~b~a/~~a/b | 12>b~o~bo~~bj~bobj | 13>b~,~b,~~1~b,1 | 14>TypeError | 15>b~~b~\ud800~~\ud800b | 16>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 17>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab"
order: "0>argtrue | 1>argfalse | 2>argfalse | 3>argtrue | 4>argfalse | 5>argtrue | 6>argtrue | 7>argtrue | 8>argfalse | 9>argfalse | 10>argfalse | 11>argfalse | 12>argtrue | 13>argtrue | 14>TypeError | 15>argtrue | 16>argtrue | 17>argfalse"
rope: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>skip | 9>skip | 10>skip | 11>skip | 12>skip | 13>skip | 14>skip | 15>false | 16>false | 17>false | 1>true | 3>true | 5>true | 15>true | 7>true | 17>true"
slash: "0>false | 1>false | 2>false | 3>true | 4>false | 5>false | 6>false | 7>true | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>true | 17>false"
-- property added
word: "0>false | 1>true | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>false | 17>true"
both: "0>c | 1> | 2> | 3>c | 4>de | 5>c | 6>ce | 7>c | 8>d | 9> | 10> | 11> | 12>c | 13>dc | 14>TypeError | 15>c | 16>c | 17>"
flags: "0>true,false,true,true,true,false,true | 1>false,false,true,true,true,false,false | 2>false,false,false,false,false,false,false | 3>true,true,true,true,true,true,true | 4>false,false,false,true,true,false,false | 5>true,false,true,true,true,true,true | 6>true,false,true,true,true,false,true | 7>true,false,true,true,true,false,true | 8>false,false,false,true,true,false,false | 9>false,false,false,true,true,false,false | 10>false,false,false,true,true,false,false | 11>false,false,false,true,true,false,false | 12>true,true,true,true,true,true,true | 13>true,true,true,true,true,true,true | 14>TypeError | 15>true,false,true,true,true,false,true | 16>true,false,true,true,true,false,true | 17>false,false,true,true,true,false,false"
again: "0>3 | 1>0 | 2>0 | 3>3 | 4>0 | 5>3 | 6>3 | 7>3 | 8>0 | 9>0 | 10>0 | 11>0 | 12>3 | 13>3 | 14>TypeError | 15>3 | 16>3 | 17>0"
last: "0>b~c~bc~a~~abc | 1>b~c~bc~a~~abc | 2>b~c~bc~a~~abc | 3>b~~b~~~b | 4>b~~b~~~b | 5>b~~b~line\n~~line\nb | 6>b~~b~ü😀~~ü😀b | 7>b~~b~a/~~a/b | 8>b~~b~a/~~a/b | 9>b~~b~a/~~a/b | 10>b~~b~a/~~a/b | 11>b~~b~a/~~a/b | 12>b~o~bo~~bj~bobj | 13>b~,~b,~~1~b,1 | 14>TypeError | 15>b~~b~\ud800~~\ud800b | 16>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab | 17>b~a~ba~aaaa~aaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab~aaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaabaaaab"
order: "0>argtrue | 1>argfalse | 2>argfalse | 3>argtrue | 4>argfalse | 5>argtrue | 6>argtrue | 7>argtrue | 8>argfalse | 9>argfalse | 10>argfalse | 11>argfalse | 12>argtrue | 13>argtrue | 14>TypeError | 15>argtrue | 16>argtrue | 17>argfalse"
rope: "0>false | 1>false | 2>false | 3>false | 4>false | 5>false | 6>false | 7>false | 8>skip | 9>skip | 10>skip | 11>skip | 12>skip | 13>skip | 14>skip | 15>false | 16>false | 17>false | 1>true | 3>true | 5>true | 15>true | 7>true | 17>true"
slash: "0>false | 1>false | 2>false | 3>true | 4>false | 5>false | 6>false | 7>true | 8>false | 9>false | 10>false | 11>false | 12>false | 13>false | 14>TypeError | 15>false | 16>true | 17>false"
test replaced by the argument: "0>true | 1>false | 2>false | 3>true | 4>false | 5>true | 6>true | 7>true | 8>false | 9>false | 10>false | 11>false | 12>true | 13>true | 14>TypeError | 15>true | 16>true | 17>false"
exec replaced by the argument: "0>true | 1>false | 2>false | 3>true | 4>false | 5>true | 6>true | 7>true | 8>false | 9>false | 10>false | 11>false | 12>true | 13>false | 14>TypeError | 15>true | 16>true | 17>false""##;

#[test]
fn regexp_literal_test_route_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn regexp_literal_test_route_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("lookup by key", "ZIPP_NO_RX_LIT_TEST_VEHICLE", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["regexp_literal_test_route_answer_as_node", "--exact", "--nocapture"])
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
