# Languages

## Try the native plugins

Download the [v0.0.50 CLI and plugin archive](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.50)
for the **same platform and architecture**. Copy the inner `plugins/` directory
beside the executable, keeping `plugins.sha256` inside it. Run
`zipp --strict-plugins plugin list` to check discovery, then try these
commands from the repository root.

| Language | Command | What to look for |
| --- | --- | --- |
| JavaScript | `zipp js examples/hello.js` | Prints `hello, world` with the core engine |
| TypeScript | `zipp ts examples/ts/demo.ts` | TypeScript enums, scores and a sum |
| [Python](python/RUNNING.md) | `zipp py examples/python/fibonacci.py` | Prints `832040` |
| [PHP](PHP.md) | `zipp php -r 'echo 6 * 7;'` | Prints `42` |
| [Rust](RUST.md) | `zipp rs --test examples/rust/hello.rs` | Runs the Fibonacci test |
| Lua | `zipp lua examples/lua/demo.lua` | Prints Fibonacci and table results |

Use `zipp plugin dirs` to inspect search paths and `zipp plugin info python`
to inspect one plugin. Global flags such as `--strict-plugins` precede the
command. For browser embedding, choose a [Wasm engine](PROFILES.md#browser-downloads)
that includes the language you need.

## Shared bytecode

Zipp is one modular engine for several languages. The core is language-neutral
in structure and JavaScript's in meaning: one shared register bytecode
(`crates/zipp-bytecode`), one VM, one heap and collector, one set of native
tiers. A language frontend compiles its source to that bytecode, plus whatever
runtime or VM hooks it adds where its semantics differ from JavaScript's.
**JavaScript** is built into the core `zipp` binary; **TypeScript/TSX**,
**Python 3.13**, **PHP 8.x**, **Rust**, and **Lua 5.4** ship as modular C-ABI v2
dynamic plugins (`plugins/zipp-lang-*`) on native builds and compile statically
into targeted WebAssembly variants (`crates/zipp-wasm`). See
[`PLUGIN_ABI_STABILITY.md`](PLUGIN_ABI_STABILITY.md) for the dynamic plugin ABI.

## Layout

```text
crates/
  zipp-bytecode/            shared register bytecode (`Instr`, `FuncProto`, `.zbc` codec)
  zipp-plugin-api/          C-ABI v2 dynamic plugin loader, host vtable, SHA-256 verifier
  zipp-regress/             ECMAScript regex engine (UTF-16, bounded backtracking, x86-64 JIT)
  zipp-vm/src/
    lib.rs, embed.rs        the public API
    bytecode.rs             VM-side wrappers over `zipp-bytecode`
    value.rs heap.rs shape.rs the value representation, objects, hidden classes
    vm/                     the interpreter, the GC, the inline caches, builtins
    codegen/                the native tiers (x86-64; a64.rs translates them for ARM64)
    lang/
      mod.rs                the `Language` trait and built-in language dispatch
      js/                   JavaScript: parse/ (jsx.rs: JSX), compile/, node/,
                            front.rs, mod.rs
      ts/                   TypeScript: types.rs, expr.rs, decl.rs, class.rs,
                            lower.rs, legacy.rs, elide.rs, config.rs, mod.rs
      python/               Python 3.13: parser/ (`zipp-pyparse`), frontend/,
                            runtime/, lib/, vm/, jit/, mod.rs
      php/                  PHP 8.x: parser/ (`zipp-phpparse`), frontend/,
                            runtime/, vm/, mod.rs (pure-Rust GD & OpenSSL AES)
      rust/                 Rust: parser/ (`zipp-rsparse`), frontend/,
                            runtime/, vm/, mod.rs
plugins/
  zipp-lang-lua/            Lua 5.4 frontend dynamic plugin (compiles to JavaScript)
  zipp-lang-ts/             TypeScript / TSX / JSX dynamic plugin
  zipp-lang-python/         Python 3.13 dynamic plugin
  zipp-lang-php/            PHP 8.x dynamic plugin
  zipp-lang-rust/           Rust dynamic plugin
  zipp-plugin-node/         Node.js runtime helpers dynamic plugin
  zipp-plugin-gpu/          Native WebGPU (`wgpu`) dynamic plugin (+ `zipp-plugin-gpu-core`)
```

In native CLI builds (`zipp-cli`), the executable includes the JavaScript VM
and discovers language and runtime plugins from `plugins/` beside the binary (with optional SHA-256
verification via `--strict-plugins` / `plugins.sha256`). In WebAssembly builds
(`crates/zipp-wasm`), each variant selects its frontends via Cargo features.

The module tree inside `crates/zipp-vm/src/` is older than the folders: each
in-tree language keeps the module names the core uses (`crate::compile` is
JavaScript's compiler, `crate::vm::py_ops` is Python's instruction semantics),
declared with a `#[path]` into `lang/`. A new standalone language needs no
change to `zipp-vm` at all: **Lua 5.4** (`plugins/zipp-lang-lua`) is a compiler
to JavaScript, which the core compiles to bytecode, and a runtime.

## The base and what a language overrides

The base language is JavaScript. Every instruction of `Instr` outside a
language's own section means what ECMAScript says: `Add` is `+` with its
coercions, `GetProp` is [[Get]] with the prototype chain, `Call` is
[[Call]]. A language uses a base instruction wherever its semantics agree
and emits its own where they differ. That is the override: Python's
frontend emits `Move`, `LoadInt`, `Jump`, `Call`, `Return` and the handler
instructions as they are, and `PyArith`, `PyCompare`, `PyGetAttr`,
`PySetAttr`, `PyGetItem`, `PyGlobal`, `PyCallEntry` and the rest of
`Instr::Py*` where Python's arithmetic, comparison, attribute, item and
global semantics are not JavaScript's.

A language's instructions are executed in its own folder:

- **Semantics.** The main loop sends each of them out of line to the
  language's executor (`Vm::py_step` and `Vm::py_step_ext` in
  `lang/python/vm/`), which holds the instruction's full meaning. An instruction may also have a fast path
  inline in the main loop (an integer `PyArith`, say) that answers the
  common case and falls through to the executor for the rest; the fast path
  must agree with it exactly.
- **Runtime.** Whatever the instructions do not encode lives in the
  language's runtime. Python's is written in JavaScript (`runtime/*.js`) and
  compiled by the JavaScript frontend, so the object model, the builtins and
  the standard library run on the same VM as the program.
- **Native tier.** A language may teach the JIT its instructions
  (`lang/python/jit/`); one it does not teach is simply not compiled, and
  the function runs in the interpreter.

Instructions that only the interpreter sees, the superinstruction copy
(`bytecode::fuse_for_interpreter`) and the lite loop's encoding
(`vm/lite.rs`), are built at run time from what a frontend emitted and
need nothing from a language.

## Adding a language

1. **Its folder.** `lang/<name>/mod.rs` implements `Language` (names, file
   extensions, shebang commands, `compile`, `compile_to_text`) and declares
   the frontend. Add a `LanguageId` variant and the entry in `languages()`;
   detection, `--lang` and `zipp run` then know it.
2. **Its frontend** compiles source to a `Program` of `FuncProto`s using the
   base instructions, and runs on a `ScriptState` like any script.
3. **Its instructions**, only where the base ones mean something else: new
   `Instr` variants in a section of their own, appended after the existing
   sections (an instruction's position is its encoding in the bytecode
   codec and the code cache, so existing ones never move), one main-loop
   arm sending them to the language's executor in `lang/<name>/vm/`, and an
   entry in each exhaustive table the build checks (`remap.rs`,
   `plan_region`'s `instr_uses`; `tests/instr_uses_exhaustive.rs` fails
   until they are there).
4. **Its runtime**, in the language's folder, written in any language the
   engine already runs.
5. **A feature**, if it should be optional: everything but the table entry
   behind it, so a build without the language still recognises its files
   and says why it cannot run them (Python's `python` feature does this).

## Rules every language keeps

- The bytecode a frontend emits must not depend on whether the JIT is on: a
  metered run charges the same steps either way (see
  `tests/str_append_index.rs`). Interpreter-only rewrites belong in the
  superinstruction copy, which a recorder and the meter-only build turn off.
- An inline fast path never runs guest code. Whatever may (a dunder
  method, a getter) goes to the executor or the runtime, and through the
  VM's ordinary call protocol, which owns re-entrancy, the recursion limit
  and the GC's safe points.

## Lua

`zipp lua script.lua args...` runs a script; `-e code` runs code from the
command line, `-` reads the script from standard input, `-v` prints the
version and `--js` shows the JavaScript that a chunk becomes. The
[reference manual](https://www.lua.org/manual/5.4/) describes the language.
The programs in `plugins/zipp-lang-lua/tests/cases` go through it by section.

Integers have 64 bits and wrap around, and are distinct from floats; tables
keep the elements from 1 on in an array; strings are bytes; functions return
any number of values; metatables, `goto`, `<const>`, `<close>`, coroutines,
`load` and the standard library are there, with the messages and positions
of the reference implementation.

What is **not supported** raises an error that says so:

| | |
| --- | --- |
| `string.dump`, and `load` of a precompiled chunk | Functions have no binary form. `load` returns `nil` and the message. |
| C modules: `package.loadlib`, `package.cpath` | `require` finds only Lua files, through `package.path` and `package.preload`. |
| `io.popen`, `os.execute` with a command | `os.execute()` answers `false`: there is no shell. |
| `debug` functions other than `traceback`, `getinfo`, `getmetatable`, `setmetatable`, `gethook` and `setcstacklimit` | `getinfo` knows the fields `short_src`, `source`, `what`, `currentline` and `func`; `setmetatable` takes only a table or `nil` as the metatable, of a table. |
| `coroutine.yield` from a metamethod, or from a function that the library calls (`table.sort`, `string.gsub`, `load`) | "attempt to yield across a C-call boundary". `pcall`, `xpcall`, iterators and `__close` can yield. |
| Two `goto`s that cross, neither inside the other, around a `<close>` variable | A compile error. |

What **differs** without an error:

- `__gc` metamethods are not called and `__mode` does not make a table weak.
  `collectgarbage` accepts its options and does nothing; `"count"` is a fixed
  number.
- The handler of `xpcall` runs after the stack is unwound, and
  `debug.traceback` gives its message without the list of calls.
- `error` with a level above 2 adds no position, nor does a stack overflow.
- A malformed string pattern is an error even where the match would not get as
  far as its malformed part.
- `table.sort` does not report an order function that contradicts itself.
- `next` with a number that is not a key of the table may give `nil`, not an
  error.
- NaN is always printed as `nan`, and an error in a library function names
  that function, not the variable that it was called through.
- The limits of 200 local variables and 255 upvalues in a function do not
  apply.
- A chain of tail calls ends in a stack overflow after a million of them; in a
  coroutine each takes stack.

## TypeScript

TypeScript is the one language that needs nothing past the parser. It is a
dialect of JavaScript's grammar: the JavaScript parser reads a `.ts`, `.mts`
or `.cts` file with `ParseOptions::typescript` on and calls into `lang/ts`
at each place the grammars part, and the tree that comes out is the one the
same program written in JavaScript gives.

The engine's own front end (`static-typescript`, the TypeScript WebAssembly
module) compiles that tree as it is. The plugin prints it as JavaScript
(`emit_js.rs`) with an inline source map, and the engine compiles the text:
the command registers the plugin as the compiler of `.ts`, `.mts`, `.cts`,
`.tsx` and `.jsx` files, so an entry file, a module's import and a
`require` all go through it, and stack traces and syntax errors name lines
and columns of the source.

- **Types are read and dropped** (`types.rs`): a recursive descent over
  tsc's type grammar that checks what it reads and builds nothing.
  Annotations, type parameters and arguments, `as`, `satisfies`, `!`,
  `interface`, `type`, `declare`, overload signatures and abstract members
  leave no trace.
- **Constructs with a run-time meaning are lowered** (`lower.rs`) to the
  tree of the JavaScript tsc emits: `enum` (constant-folded, reverse-mapped;
  a `const enum`'s members are inlined where read), `namespace`, constructor
  parameter properties, `import x = …` and `export = …`.
- **Imports used only as types are elided** (`elide.rs`), as tsc elides
  them; a `.ts` module's `export { T } from` of a name its dependency does
  not export (a type) is left out rather than a link error.
- **`tsconfig.json` decides class fields** (`config.rs`): with
  `useDefineForClassFields` (or a target of ES2022 or later) fields are
  defined on the instance; otherwise, and with no config, they are assigned
  in the constructor, which is tsc's default.
- **`experimentalDecorators` are tsc's legacy decorators** (`legacy.rs`):
  with the option on, a decorated class lowers to the calls tsc emits
  (`__decorate`, `__param`, a decorated class's references inside its body
  read the decorated class), and with `emitDecoratorMetadata` the
  `design:type`, `design:paramtypes` and `design:returntype` entries follow,
  types serialized as tsc serializes them. Without the option decorators are
  the standard ones.
- **Modules resolve the way TypeScript names them**: `./x` finds `./x.ts`,
  `./x.tsx` or `./x/index.ts`, and `./x.js` finds `./x.ts` or `./x.tsx`.
- **JSX** (`.tsx`, and `.jsx` read the same way without types) is read by
  the JavaScript parser (`lang/js/parse/jsx.rs`) and lowered as it is read,
  to the calls tsc emits for the project's `jsx` setting: React's automatic
  runtime (`_jsx`/`_jsxs` imported from `<jsxImportSource>/jsx-runtime`,
  `react-jsxdev`'s `jsxDEV`) or the classic `React.createElement` through
  `jsxFactory` and `jsxFragmentFactory`, with a file's `@jsx`, `@jsxFrag`,
  `@jsxImportSource` and `@jsxRuntime` pragmas over the config. With no
  `jsx` set, or `preserve` (which leaves lowering to a bundler, Next.js's
  with the automatic runtime), it is the automatic runtime. Text is trimmed
  and character references decoded as tsc does; a tag's type arguments
  (`<Select<Opt> />`) are dropped, and in a `.tsx` file `<T>` starts an
  element, so a generic arrow is written `<T,>(x) => x` as tsc requires.

The ambiguous prefixes (`(a): T => …` against `(a)`, `f<T>(x)` against
`f < T > (x)`, `<T>x` against `<T>(x) => …`) are settled as tsc settles
them, with the parser's snapshot as the fallback point. `zipp ts file.ts`
(or `zipp file.ts`, `zipp app.tsx`, `zipp app.jsx`) runs a file; `zipp
ts-sweep <paths>` parses a corpus and groups the failures.
