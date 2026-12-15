# Execution profiles

## Choose the right execution profile

| Input | Use | Boundary |
|---|---|---|
| Trusted programs and benchmarks | `zipp js` / `zipp mjs` (plus dynamic C-ABI v2 plugins for `ts`, `py`, `php`, `rs`, `lua`, `gpu`) | Maximum-throughput native CLI with JITs enabled. Pass `--strict-plugins` (or `ZIPP_PLUGIN_STRICT=1`) to enforce `plugins.sha256` digests, or `--no-plugins` to disable all dynamic plugins. |
| Arbitrary browser-hosted code | [`zipp-wasm`](../crates/zipp-wasm/README.md) in a dedicated Worker | Interpreter-only `safe-sandbox` build; no dynamic plugins; terminate and replace the Worker at the wall deadline and between tenants. |
| Supervised scripts in the ordinary CLI | `zipp sandbox` | Runs the script with resource supervision. The executable still includes the native JIT code. |
| Hardened native execution | [`zipp-sandbox`](../crates/zipp-sandbox/README.md) | Separately resolved, no-JIT, no-plugin, unsafe-forbidden engine with instruction, heap, output, import, and wall-time limits. |

Build the hardened native runner separately so Cargo cannot unify its safety
features with the ordinary JIT workspace:

```sh
cargo build --locked --release --manifest-path crates/zipp-sandbox/Cargo.toml
./crates/zipp-sandbox/target/release/zipp-sandbox script.js
```

Imports are denied unless the host supplies one canonical root. The native
runner is language/process/resource containment, not a kernel sandbox; use a
restricted account, container, or OS sandbox when the threat model requires
one. See [`SECURITY.md`](../SECURITY.md) for the full deployment checklist.

## Browser downloads

Download the [v0.0.50 embed kit](https://github.com/f2i-com/zipp.org/releases/download/v0.0.50/zipp-0.0.50-wasm-embed-kit.zip)
and one [engine from the same release](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.50).
The archive contains the loader, host SDK, examples and `modules.json`.
That manifest lists the exact size and SHA-256 digest for each file.

| Use case | File | v0.0.50 bytes | v0.0.50 Brotli bytes |
| --- | --- | ---: | ---: |
| JavaScript without `Intl` or `Temporal` | `zipp-0.0.50-javascript-lite.wasm` | 2,582,881 | 786,531 |
| JavaScript including `Intl` and `Temporal` | `zipp-0.0.50-javascript.wasm` | 4,302,764 | 1,243,383 |
| JavaScript and TypeScript | `zipp-0.0.50-javascript-typescript.wasm` | 4,653,429 | 1,325,017 |
| JavaScript and Python with torch | `zipp-0.0.50-javascript-python.wasm` | 9,081,690 | 2,220,801 |
| JavaScript and Python with optional torch | `zipp-0.0.50-javascript-python-base.wasm` | 7,059,718 | 1,844,503 |
| [Torch package](../crates/zipp-wasm/README.md#adding-torch-to-python) for the Python base engine | `zipp-0.0.50-torch-package.wasm` | 2,163,109 | 403,436 |
| JavaScript and PHP | `zipp-0.0.50-javascript-php.wasm` | 5,801,940 | 1,564,636 |
| JavaScript and Rust | `zipp-0.0.50-javascript-rust.wasm` | 5,305,232 | 1,449,082 |

The [release comparison](../bench/comparison/0.0.50.md#webassembly-downloads) shows the change in each download since v0.0.49. The playground loads extracted modules with separate JavaScript glue, so its file sizes differ.

### Try Lite

Place `zipp.mjs` from the kit and the Lite module beside your page. Run
this code from a module script over HTTP. The guest encodes just the three
bytes in the view, even though its backing buffer contains five bytes.

```js
import { loadZipp } from "./zipp.mjs";

const zipp = await loadZipp("./zipp-0.0.50-javascript-lite.wasm");
const sandbox = await zipp.createSandbox();
try {
  const result = await sandbox.run(`
    const data = new Uint8Array([0, 65, 66, 67, 255]);
    console.log(data.subarray(1, 4).toBase64());
  `);
  console.log(result.output[0]); // QUJD
} finally {
  await sandbox.close();
}
```

For compressed delivery, serve the corresponding `.wasm.br` bytes at the
Wasm URL with `Content-Type: application/wasm` and `Content-Encoding: br`.
The browser decompresses the response. The
[embed kit guide](../crates/zipp-wasm/embed-kit/README.md) covers hosting,
permissions and sandbox lifetime.

## Semantics switches

<details>
<summary><strong>Call evaluation order and diagnostic switches</strong></summary>

Every shipping profile evaluates a method call's reference before its
arguments, as EvaluateCall requires: `receiver.m(input.value)` runs the
getter on `m` before the getter on `value`, an argument's coercion cannot
replace the method already fetched, and when both sides throw the method's
exception is the one seen. The fused `CallMethod` lowering — the op the method
inline caches, intrinsic arms and inlining key on — is used only for
arguments that provably cannot observe the order (literals, register-resident
locals, arithmetic over literals, array/object/closure literals of such
parts); every other argument shape takes the captured `GetProp` +
`CallWithThis` path. That path is not the slow one: the interpreter serves
a captured boot intrinsic (`arr.push(i % 13)`, `s.charCodeAt(a[i])`,
`m.get(k + 1)`) through the same inline and name-dispatched builtin lanes as
the fused form once the captured value is proven identical to the live
prototype intrinsic, and answers the read itself from the same proof; a
captured value that differs — an own shadow, an override installed before or
by the arguments, a subclass method — is invoked exactly as captured. Two
environment variables exist for diagnostics and benchmarking, read once per
process:

| Variable | Effect |
|---|---|
| `ZIPP_RELAXED_CALL_ORDER=1` | Re-admits the pre-audit "primitive-operand" class (global, cell and property reads and arithmetic over them) to the fused lowering. Faster on some rows; observably wrong for a getter or proxy trap on either side of the call. Never a shipping profile. |
| `ZIPP_STRICT_CALL_ORDER=1` | Forces the default, and wins when both are set. |

`crates/zipp-vm/tests/call_order_default.rs` runs the audit's probes under the
default, the interpreter, forced JIT, GC stress and both switches in clean
child processes.

</details>
