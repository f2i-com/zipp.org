#!/usr/bin/env bash
# tools/release/smoke-native.sh <arch> <command...>
#
# The release smoke test for one native CLI, run as `<command...> js|py
# <file>`: a command rather than a path, so an emulated binary runs as
# `qemu-arm -L <sysroot> zipp` (CI's armv7 job, and the local Docker runs).
# JavaScript through a JIT tier and the recursion limit, then Python. The
# expected line is what `node` prints for the script. On x86_64, and on aarch64
# with `jit-a64` (ZIPP_CLI_FEATURES), the JIT log must also show a compiled
# function: a bare `console.log` never leaves the
# interpreter, so without it the Win64 ABI, the unwind/stack-probe
# interaction with the 256 MiB main thread and code publication would go
# untested in the gate that ships them. armv7 has no JIT, so there the output
# alone is checked.
set -euo pipefail
arch=$1
shift
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat > "$work/smoke.js" <<'SMOKE'
let total = 0;
for (let i = 0; i < 200000; i++) total = (total + i * 3) % 1000003;
function depth(n) { return n === 0 ? 0 : depth(n - 1) + 1; }
let guarded = "no-range-error";
try { depth(1e7); } catch (e) { guarded = e.constructor.name; }
function sum(n) { let t = 0; for (let i = 0; i < n; i++) t = (t + i * 7) | 0; return t; }
let s = 0;
for (let k = 0; k < 200; k++) s = (s + sum(1000)) | 0;
console.log(`zipp-release-smoke ${total} ${depth(100)} ${guarded} ${s}`);
SMOKE
cat > "$work/smoke.py" <<'SMOKE'
print("zipp-release-smoke", sum(x * x for x in range(4)), [k for k in {"b": 1, "a": 2}])
SMOKE
expected="zipp-release-smoke 520003 100 RangeError 699300000"
# `cd` keeps a Windows path out of bash's argument translation.
cd "$work"
actual="$(ZIPP_JIT_THRESHOLD=1 "$@" js smoke.js | tr -d '\r')"
if [[ "$actual" != "$expected" ]]; then
  echo "smoke output: $actual (expected: $expected)" >&2
  exit 1
fi
if [[ "$arch" == x86_64 || ( "$arch" == aarch64 && ${ZIPP_CLI_FEATURES:-} == *jit-a64* ) ]]; then
  # Captured, not piped: `| grep -q` closes the pipe at its first match, and
  # the engine's next log write then hits EPIPE, where the print macros
  # panic.
  jitlog="$(ZIPP_JIT_THRESHOLD=1 ZIPP_JITLOG=1 "$@" js smoke.js 2>&1)"
  grep -q 'compiled' <<<"$jitlog"
fi
# WebAssembly, with the JIT on and off: Wasmtime runs it in a CLI built with
# `wasm-jit` (ZIPP_CLI_FEATURES, as release-build.yml sets it) while the JIT
# is on, wasmi otherwise, as the runtime line of the JIT log says.
cat > "$work/wasm.js" <<'SMOKE'
const head = [0, 97, 115, 109, 1, 0, 0, 0];
const count = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([...head, 1, 6, 1, 96, 1, 127, 1, 127,
  3, 2, 1, 0, 7, 9, 1, 5, 99, 111, 117, 110, 116, 0, 0, 10, 26, 1, 24, 0, 2, 64, 3, 64, 32, 0, 69, 13, 1, 32, 0,
  65, 1, 107, 33, 0, 12, 0, 11, 11, 65, 7, 11]))).exports.count;
const memory = new WebAssembly.Memory({ initial: 2 });
new Uint8Array(memory.buffer)[70000] = 9;
console.log(`zipp-wasm-smoke ${count(1000000)} ${new Uint8Array(memory.buffer)[70000]} ${memory.buffer.byteLength}`);
SMOKE
for jit in on off; do
  if [[ $jit == off ]]; then nojit=(env ZIPP_NOJIT=1); else nojit=(env); fi
  wasm="$("${nojit[@]}" ZIPP_JITLOG=1 "$@" js wasm.js 2>&1 | tr -d '\r')"
  if ! grep -qx 'zipp-wasm-smoke 7 9 131072' <<<"$wasm"; then
    echo "wasm smoke output (JIT $jit): $wasm" >&2
    exit 1
  fi
  runtime=wasmi
  if [[ $jit == on && ${ZIPP_CLI_FEATURES:-} == *wasm-jit* ]]; then runtime=wasmtime; fi
  if ! grep -q "^\[wasm\] runtime $runtime" <<<"$wasm"; then
    echo "wasm smoke (JIT $jit) did not run on $runtime: $wasm" >&2
    exit 1
  fi
done
# The interpreter's loop runner (x86_64 only): every handler hands off to the
# next with a jump, so a chain of them takes no native stack. A build in which
# a hand-off stayed a call (a profile-guided build's indirect-call promotion
# stitched handlers together and called the rest) still runs correctly, the
# runner noticing at each back-edge, but slowly; the trace names such an entry.
if [[ "$arch" == x86_64 ]]; then
  cat > "$work/runner.js" <<'SMOKE'
var g = 0;
function inner(n) { var s = 0; for (var i = 0; i < n; i++) s = (s + i * 3) | 0; return s; }
class Box { constructor() { this.v = 1; } step(x) { var t = this.v; for (var i = 0; i < x; i++) t = (t + i) | 0; this.v = t & 1023; return t; } }
function mk(k) { var c = 0; return function (a) { c = (c + a + k) | 0; return c; }; }
var m = new Map(), b = new Box(), f = mk(3), o = { x: 1, y: 2 }, a = [1, 2, 3, 4], str = "", s = 0;
for (var i = 0; i < 200000; i++) {
  g = (g + (i & 7)) | 0;
  o.x = o.y + (i & 1);
  a[i & 3] = a[(i + 1) & 3] + 1;
  m.set(i & 255, (m.get(i & 255) | 0) + 1);
  if ((i & 1023) === 0) str = "k" + i + ":" + o.x;
  s = (s + inner(i & 7) + b.step(i & 3) + f(i & 15) + str.length + a.length) | 0;
}
console.log("zipp-runner-smoke", g, s, m.size, o.x, b.v);
SMOKE
  runner="$(ZIPP_NOJIT=1 ZIPP_LOOP_RUNNER_TRACE=1 "$@" js runner.js 2>&1 | tr -d '\r')"
  if ! grep -qx 'zipp-runner-smoke 700000 -347573808 256 3 321' <<<"$runner"; then
    echo "runner smoke output: $(grep -v '^\[loop\]' <<<"$runner")" >&2
    exit 1
  fi
  if grep -q 'grew the native stack' <<<"$runner"; then
    echo "a loop-runner handler hands off with a call, not a jump:" >&2
    grep -m 5 'grew the native stack' <<<"$runner" >&2
    exit 1
  fi
fi
python="$("$@" --strict-plugins py smoke.py | tr -d '\r')"
if [[ "$python" != "zipp-release-smoke 14 ['b', 'a']" ]]; then
  echo "python smoke output: $python" >&2
  exit 1
fi
plugins_list="$("$@" --strict-plugins plugin list | tr -d '\r')"
if ! grep -q 'python' <<<"$plugins_list"; then
  echo "strict plugin list missing python: $plugins_list" >&2
  exit 1
fi
cat > "$work/smoke.lua" <<'SMOKE'
print("lua-ok", 6 * 7)
SMOKE
cat > "$work/smoke.ts" <<'SMOKE'
const x: number = 42; console.log(`ts-ok ${x}`);
SMOKE
cat > "$work/smoke.php" <<'SMOKE'
<?php echo "php-ok " . (6 * 7) . "\n";
SMOKE
cat > "$work/smoke.rs" <<'SMOKE'
fn main() { println!("rs-ok {}", 6 * 7); }
SMOKE
[[ "$("$@" --strict-plugins lua smoke.lua | tr -d '\r')" == $'lua-ok\t42' ]] || { echo "lua smoke failed" >&2; exit 1; }
[[ "$("$@" --strict-plugins ts smoke.ts | tr -d '\r')" == "ts-ok 42" ]] || { echo "ts smoke failed" >&2; exit 1; }
[[ "$("$@" --strict-plugins php smoke.php | tr -d '\r')" == "php-ok 42" ]] || { echo "php smoke failed" >&2; exit 1; }
[[ "$("$@" --strict-plugins rs smoke.rs | tr -d '\r')" == "rs-ok 42" ]] || { echo "rs smoke failed" >&2; exit 1; }
echo "smoke ok ($arch): $actual"
