// embed-kit/strip-glue.mjs removes comments and whitespace from the bindings
// an engine module carries, and nothing else: each case below is a program
// that prints the same with them removed, and would not (or would not parse)
// if a separator the program needs went with them.
import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { stripGlue, surfaceOf } from "../../embed-kit/strip-glue.mjs";

const load = source => import(`data:text/javascript;base64,${Buffer.from(source).toString("base64")}`);

// [program, what it exports as `out`, the stripped text where it matters]
const cases = [
  ["/** doc */\nexport const out = 1; // tail\n", 1, "export const out=1;\n"],
  ["export const out = '// not a comment /* nor this */';\n", "// not a comment /* nor this */"],
  ["export const out = \"it's \\\"quoted\\\" \" + ' \\' ';\n", "it's \"quoted\"  ' "],
  ["export const out = `a  b // ${ [1, 2].map( x => `<${ x + 1 }>` ).join(' ,  ') }  \\` c`;\n", "a  b // <2> ,  <3>  ` c"],
  ["export const out = `${ { a: { b: 'x } y' } }.a.b }`;\n", "x } y"],
  // A regular expression keeps its spaces, quotes and slashes.
  ["export const out = /\\[object ([^\\]/ ']+)\\]/.exec('[object  Foo]') === null;\n", true],
  ["export const out = [ /a  b/g , / [/'] /u ].map( r => r.source ).join();\n", "a  b, [/'] "],
  ["export const out = ((8) / 2) / [ 2 ][0] / 2;\n", 1],
  // A line break that ends a statement stays; one inside an expression goes.
  ["let a = 1\nlet b = 2\n;[a, b] = [b, a]\nexport const out = a * 10 + b\n", 21],
  ["function f() {\n    return\n    1\n}\nexport const out = String(f());\n", "undefined"],
  ["const g = function () { return 4 }\nconst h = {\n    a: 1\n}\nexport const out = g() + h.a;\n", 5],
  ["let n = 1, m = 1;\nn\n++m\nexport const out = [n, m].join();\n", "1,2"],
  ["export const out = [1,\n    2,\n    3]\n    .length;\n", 3],
  // Operators and numbers that would join.
  ["let i = 1; const j = i + ++i; const k = i - -1;\nexport const out = [i, j, k].join();\n", "2,3,3"],
  ["export const out = 1 .toFixed( 1 ) + 1.5.toFixed(0) + 1e+3;\n", "1.021000"],
  ["const o = { in: 1 }; export const out = 'in' in o && typeof o . in === 'number' && ! ! o;\n", true],
  ["class A { static  #x = 2; static get  y ( ) { return A . #x } }\nexport const out = A.y;\n", 2],
  ["export const out = [ 1 /* one */ , /* two */ 2 ] . length /* ends */ ;\n", 2],
];
for (const [source, want, text] of cases) {
  const stripped = stripGlue(source);
  assert.equal((await load(source)).out, want, source);
  assert.equal((await load(stripped)).out, want, `${source} -> ${stripped}`);
  assert.ok(stripped.length <= source.length, stripped);
  assert.equal(stripGlue(stripped), stripped, "a second pass finds nothing to remove");
  if (text !== undefined) assert.equal(stripped, text);
}
// The same glue checked out with either line ending gives the same bytes,
// outside a template literal.
assert.equal(stripGlue("/** a */\r\nlet a = 1;\r\nlet b\r\nlet c;\r\n"), stripGlue("/** a */\nlet a = 1;\nlet b\nlet c;\n"));

// What cannot be read for certain is refused, not guessed at.
for (const source of ["if (a) { } /b/.exec(c)", "let a = 'x\n'", "let a = `x${1`", "/* open", "let r = /[/"]) {
  assert.throws(() => stripGlue(source), /glue line \d+/, source);
}

// A missing or changed member shows in the surface package.mjs compares.
const surface = async source => surfaceOf(await load(source));
const engine = "export class Engine { free() {} get disposed() { return true } static make(a) {} }\nexport { Engine as default };\n";
assert.deepEqual(await surface(engine), await surface(stripGlue(engine)));
for (const changed of [engine.replace("free()", "gone()"), engine.replace("make(a)", "make()"), engine.replace("get disposed", "disposed"), engine.replace("as default", "as main")]) {
  assert.notDeepEqual(await surface(engine), await surface(changed), changed);
}

// The package under test: its own glue, stripped, runs the engine.
const pkg = path.join(path.dirname(fileURLToPath(import.meta.url)), "pkg", "zipp_wasm.js");
if (fs.existsSync(pkg)) {
  const require = createRequire(import.meta.url);
  const Module = require("node:module");
  const source = fs.readFileSync(pkg, "utf8");
  const stripped = stripGlue(source);
  assert.ok(stripped.length < source.length / 2, `${source.length} -> ${stripped.length}`);
  const loaded = new Module(pkg);
  loaded.paths = [];
  loaded._compile(stripped, pkg);
  assert.deepEqual(surfaceOf(loaded.exports), surfaceOf(require(pkg)));
  const vm = new loaded.exports.Engine();
  vm.initScript("console.log([1, 2, 3].map(x => x * 2).join())");
  assert.deepEqual(vm.takeOutput(), ["2,4,6"]);
  vm.dispose();
  vm.free();
}
console.log(`ok glue stripping: ${cases.length} programs`);
