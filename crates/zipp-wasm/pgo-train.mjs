// pgo-train.mjs <web package> <expected-output.json> <out.profraw>
//
// The training run of pgo-build.sh: the PGO corpus (bench/pgo-training) in the
// instrumented ZIPP Lite, each program in an engine of its own, then the
// module's counters written as a raw LLVM profile. A program that does not
// print exactly what the manifest says fails the run: the counters would be
// of something else.
//
// Two runs of one module write the same bytes. The corpus is deterministic
// and the engine takes nothing from the host but the clock and Math.random,
// which are fixed here.
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const [pkg, manifest, out] = process.argv.slice(2);
if (!out) throw new Error("usage: pgo-train.mjs <web package> <expected-output.json> <out.profraw>");

let now = 0;
Date.now = () => 1_700_000_000_000 + now++;
performance.now = () => now++;
Math.random = () => 0.5;

// The instrumentation keeps the address of every function it counts, so
// wasm-bindgen cannot drop the ones it only runs at build time, and the import
// they call stays, which the bindings do not supply. Nothing calls it now.
const { Instance } = WebAssembly;
WebAssembly.Instance = function (module, imports) {
  for (const { module: from, name } of WebAssembly.Module.imports(module)) {
    imports[from] ??= {};
    imports[from][name] ??= () => { throw new Error(`the training module called ${from}.${name}`); };
  }
  return new Instance(module, imports);
};
const glue = path.resolve(pkg, "zipp_wasm.mjs");
fs.copyFileSync(path.join(pkg, "zipp_wasm.js"), glue);
const zipp = await import(pathToFileURL(glue).href);
zipp.initSync({ module: fs.readFileSync(path.join(pkg, "zipp_wasm_bg.wasm")) });

const root = path.resolve(path.dirname(manifest), "../..");
const { cases } = JSON.parse(fs.readFileSync(manifest, "utf8"));
if (!cases.length) throw new Error(`${manifest} names no training inputs`);
for (const { path: input, stdout, stderr } of cases) {
  const engine = new zipp.Engine();
  engine.setInstructionBudget(2_000_000_000);
  engine.initScript(fs.readFileSync(path.join(root, input), "utf8"));
  // Timers and promise jobs the top level left behind.
  for (let i = 0; i < 50; i++) engine.pump();
  const printed = { stdout: "", stderr: "" };
  for (let lines; (lines = engine.takeConsole()).length > 0;) {
    for (const { stream, text } of lines) printed[stream] += `${text}\n`;
  }
  engine.dispose();
  engine.free();
  if (printed.stdout !== stdout || printed.stderr !== stderr) {
    throw new Error(`${input}: expected ${JSON.stringify({ stdout, stderr })}, got ${JSON.stringify(printed)}`);
  }
  console.log(`trained on ${input}`);
}
fs.writeFileSync(out, zipp.pgoCapture());
