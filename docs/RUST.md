# Rust on ZIPP

The v0.0.50 Rust plugin compiles scripts and supported Cargo projects
to ZIPP register bytecode. Install the [matching native plugins](LANGUAGES.md#try-the-native-plugins)
before running these commands from the repository root.

## Running Rust

```sh
zipp rs examples/rust/hello.rs
zipp run --lang=rust examples/rust/hello.rs
zipp rs --test examples/rust/hello.rs
zipp rs --test examples/rust/issue_tracker
zipp rs --bc examples/rust/hello.rs
```

Use a file or project directory as the entry point. The first two commands
run the same program. The `--test` commands run the project's tests,
including async tests, and `--bc` prints register bytecode.

After v0.0.51, `zipp rs -` runs a program from standard input, and the
process ends with the program's exit status: the number given to
`std::process::exit`, 1 when `main` returns an error, and 101 after a panic
or a failed test.

For HTTP applications, let `main()` call `Router::serve`. The native Rust
plugin accepts `--test` and `--bc` before the path, and interprets `--serve`
as a filename. The [backend example](../examples/rust/backend_api/server.rs)
accepts the address as an argument after its filename.

```sh
zipp rs examples/rust/backend_api/server.rs 127.0.0.1:8080
```

### Choosing startup speed or a smaller native plugin

The [Rust benchmarks](../bench/rust/README.md) compare the published v0.0.50
and v0.0.49 plugins with optimized native Rust. Each program uses the
same source and runtime input on all engines.

The default build of `zipp-lang-rust` precompiles the bundled runtime
during the Cargo build. At startup the plugin compiles the user's Rust code,
inserts the entry point and sends ordinary ZBC to the host. This works even
with `ZIPP_CACHE_DIR` set to an empty string. The compiler used at build time
stays on the build host. The native plugin still shares the CLI's VM and JIT.

For a smaller plugin, disable the default
`precompile-runtime` feature. This keeps the v0.0.49 approach of compiling
the bundled runtime at first use and using its disk cache when enabled.
The feature applies only to the native plugin and leaves Wasm builds unchanged.

```sh
cargo build --locked --release -p zipp-lang-rust --no-default-features
```

## Full-Stack Example Application

[`examples/rust/issue_tracker`](../examples/rust/issue_tracker) is a complete multi-file Cargo Rust web application that runs directly on the ZIPP VM:

- **Cargo layout**: `Cargo.toml`, `src/lib.rs`, `src/main.rs`, `src/{config,error,auth,store}.rs`, `src/models/{mod,user,issue}.rs`, `src/routes/{mod,auth,issues}.rs`, and static frontend assets under `public/{index.html,style.css}`.
- **Features exercised end-to-end**:
  - `Cargo.toml` metadata (`env!("CARGO_PKG_NAME")`, `env!("CARGO_PKG_VERSION")`) and sibling `src/lib.rs` crate imports (`use issue_tracker::...;`) + `pub use` named/glob re-exports.
  - `async fn` HTTP route handlers returning `Result<Response, AppError>` with automatic `?` `From` conversion and custom `AppError::into_response()`.
  - `Router::nest`, `Router::serve_dir`, `Router::serve_file`, and request-ID / timing middleware.
  - Salted PBKDF-HMAC-SHA256 password hashing (`crypto::hash_password`/`verify_password`) and HS256 JWT authentication (`crypto::jwt_sign`/`jwt_verify` + `req.bearer_token()`).
  - `#[serde(rename_all = "camelCase")]`, `#[serde(rename_all = "snake_case")]`, `#[serde(skip_serializing)]`, `#[serde(skip_serializing_if = "Option::is_none")]`, and nested generic JSON persistence (`StoreSnapshot` with `Vec<UserRecord>` and `Vec<Issue>`).
  - In-place `&mut self` enum state machine transitions (`issue.status.transition_to(...)`).
  - `#[cfg(test)] mod tests` with both sync and `#[test] async fn` unit tests (`zipp rs --test examples/rust/issue_tracker`).

## Architecture

| Path | Role |
| --- | --- |
| [`crates/zipp-vm/src/lang/rust/parser`](../crates/zipp-vm/src/lang/rust/parser) | `zipp-rsparse`: pure-Rust (`#![forbid(unsafe_code)]`, zero-dependency) Rust 2021/2024 lexer, AST, and recursive-descent/Pratt parser. |
| [`crates/zipp-vm/src/lang/rust/frontend`](../crates/zipp-vm/src/lang/rust/frontend) | `Cargo.toml` + `src/lib.rs` discovery, multi-file `mod foo;` / `#[path = "..."]` loader, `use` & cross-module `pub use` (named & glob) resolver, `#[cfg(test)]` filtering, `macro_rules!` & built-in macro expander, local type inference (declared types, literals, fields, signatures, generics and standard library results), destructor placement, direct ZIPP register bytecode emitter, and persistent disk runtime cache. |
| [`crates/zipp-vm/src/lang/rust/runtime`](../crates/zipp-vm/src/lang/rust/runtime) | Rust runtime (`__zipp_rs`), compiled once into a memoized & disk-cached `RuntimeSeed`: structs, enums, tuples, `String`/`&str` (UTF-8 byte lengths), `char`, `&mut` ref cells (`*self = ...`), boxed closures (`Box<dyn Fn>`), `From`/`TryFrom`/`Into`/`TryInto`, `Vec`/slices, lazy `Iterator` adapters/consumers (including custom `impl Iterator`), `HashMap`/`BTreeMap` (with `Entry` API), `HashSet`/`BTreeSet`, `VecDeque`, `BinaryHeap`, `Option`, `Result`, `Arc`/`Mutex`/`RwLock`/`RefCell`/`Cell`/`OnceLock`/`Atomic*`, `BufReader`/`Cursor`, `Utc::now()`, `html::escape`, `serde_json` (with `#[serde(...)]` attributes & nested generics), `regex`, `crypto`, `zipp::kv`, and `http::Router`/`Request`/`Response`/`StatusCode`/`Client`. |
| [`crates/zipp-vm/src/lang/rust/vm`](../crates/zipp-vm/src/lang/rust/vm) | Private VM natives (`__zipp_rs_io`, `__zipp_rs_fs`, `__zipp_rs_env`, `__zipp_rs_time`, `__zipp_rs_net`, `__zipp_rs_crypto`, `__zipp_rs_proc`) bound by slot only in Rust programs and strictly gated under `safe-sandbox` / `wasm32`. |
| [Rust plugin](../plugins/zipp-lang-rust/src/lib.rs) | Native command parsing, compilation and bytecode handoff to the VM. |

## What Runs

- **Core Rust Language:** `fn`, `async fn` / `async { ... }` / `.await` (using ZIPP's native Promise/microtask engine + synchronous `block_on` bridge for async HTTP handlers and `#[test] async fn`), structs (named, tuple, unit, `..rest` update), enums (unit, tuple, struct variants, explicit discriminants), `impl` & `trait` (including default trait methods, `Self`, `&mut self` with `*self = ...` on locals, fields, and indices, custom `Iterator`, multi-impl `From`/`TryFrom`), `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]`, `#[serde(...)]` (`rename_all`, `rename`, `alias`, `skip`, `skip_serializing`, `skip_deserializing`, `skip_serializing_if`, `flatten`, `default`, `tag`, `content`, `untagged`, `transparent`, `deny_unknown_fields`), `#[cfg(test)]` / `#[cfg(not(test))]`, variable shadowing, `&mut` mutable references & `*` deref, closures (`|x| ...`, `move |x| ...`, mutable captures, `Box<dyn Fn>`), full pattern matching (`match`, guards, `|`, `@`, ranges `1..=5`, slices `[a, mid @ .., z]`, `if let` + let-chains `&&`, `while let`, `let ... else`), labeled loops & `break 'label val`, `?` try operator with automatic `From` error conversion, `as` numeric/char casts, multi-file `mod foo;`, `Cargo.toml` + `src/lib.rs`, and `use` / `pub use` re-exports.
- **Macros:** `println!`, `print!`, `eprintln!`, `eprint!`, `format!` (full Rust `std::fmt` specifiers + inline `{var}` capture), `write!`, `writeln!`, `vec!`, `assert!`, `assert_eq!`, `assert_ne!`, `debug_assert!*`, `panic!`, `todo!`, `unimplemented!`, `unreachable!`, `dbg!`, `matches!`, `json!`, `concat!`, `stringify!`, `include_str!`, `include_bytes!`, `env!` (including `CARGO_PKG_NAME`, `CARGO_PKG_VERSION`, `CARGO_MANIFEST_DIR`, `CARGO_CRATE_NAME`), `option_env!`, `file!`, `line!`, `module_path!`, `cfg!`, `tokio::join!`, `info!`/`warn!`/`error!`/`debug!`/`trace!`, `anyhow!`, `bail!`, `ensure!`, plus declarative `macro_rules!` (all fragment kinds, nested repetitions, recursion, hygienic local names, and calls in expression, statement, item, pattern and type position).
- **Backend & Scripting Stdlib:** `std::io` (`BufReader`, `Cursor`, `stdout`/`stderr`/`stdin`), `std::fs`, `std::path::Path`/`PathBuf`, `std::env`, `std::process::Command`/`exit`, `std::time::Instant`/`SystemTime`/`Duration`, `Utc::now()` (RFC-3339 / timestamps), `std::thread::sleep`, `std::net::TcpListener`/`TcpStream`, `std::sync::{Arc, Mutex, RwLock, OnceLock, LazyLock, atomic::*}`, `std::cell::{Cell, RefCell}`, `std::mem`, `std::cmp`, `std::iter`, `std::panic::catch_unwind`, `serde_json`, `regex::Regex`, `html::escape`, `crypto` (SHA-256, SHA-512, HMAC-SHA256, MD5, Base64/Base64URL, Hex, UUID v4, random bytes, PBKDF-HMAC-SHA256 password hashing, HS256 JWT sign/verify), `zipp::kv::Store`, and built-in `http::{Router, Request, Response, StatusCode, Client}` (`nest`, `merge`, `serve_dir`, `serve_file`, `layer`, `with_state`, `bearer_token`, `cookie`, `form`, `IntoResponse`).
- **Native JIT Acceleration & O(1) Collections:** User Rust functions (`__rs_fn_*`) and integer `for i in a..b` / `a..=b` loops lower directly to unboxed ZIPP register bytecode (`LoadInt`, `Add`, `Sub`, `Mul`, `Lt`, `Le`, `AddInt`, `Call`, `Return`) and compile natively on ZIPP's x86-64 Tier-A and Tier-C JITs while the JS runtime stays interpreted. From v0.0.40, `VecDeque`, `BTreeMap`, and `String::pop` use O(1) ring-buffer and cached-order operations (8.6× faster, `481 ms → 56 ms`).
- **Iterators and `Option` Without Objects:** `for` loops and iterator chains over ranges, slices, sets, maps and text (`v.iter().zip(&w).map(..).filter(..).sum()`) compile to plain loops with their closures in place, and `if let Some(x) = v.get(i)`, `while let Some(x) = stack.pop()` and `map.get(&k).copied().unwrap_or(0)` compile to a test and a jump. Other adapters use the runtime's lazy iterators.

## Numbers, Values and Exit Status

The frontend works out the type of every expression before it emits code, and
programs behave as they do with `cargo run` (a debug build):

- **Integers** keep the width of their type. `+`, `-`, `*`, `/`, `%`, negation
  and shifts panic on overflow with rustc's message, and so does an index that is
  out of bounds. `wrapping_*`, `checked_*`, `saturating_*`, `overflowing_*` and
  `rotate_*` follow the type, and `as` truncates, sign-extends and saturates as
  the Rust reference says. `i64`, `u64`, `i128` and `u128` are exact over
  their whole range. `cfg(debug_assertions)` is off, but `debug_assert!` runs.
- **Floats** are `f64`, or `f32` rounded after each operation. `/` is an integer
  division only when both sides are integers.
- **Copies** of structs, tuples and arrays are separate values. Slices and
  `&mut` borrows are views of the original storage.
- **Destructors** (`impl Drop`) run at the end of the scope in reverse order, on
  reassignment, `drop(x)`, `break`, `return` and `?`, with moved values left out.
  Temporaries follow the 2024 edition.
- **JSON:** `serde_json` writes what the crate writes: `5.0` for a float, the
  digits of an `f32`, exact 64-bit integers, and the keys of a `Value` in
  sorted order. `from_str` checks types, ranges and missing fields, and reports
  them with the crate's messages and positions. Hand-written `Deserialize`,
  `Serialize` and `Visitor` code runs as with the crate, and so do the functions
  that `with`, `serialize_with`, `deserialize_with` and `default` name.
- **Sockets** (`TcpStream`, `TcpListener`) close when the value that owns them
  is dropped, and `BufReader` reads them by line or by byte count.
- **Exit status:** the argument of `std::process::exit`, 1 when `main` returns
  `Err`, 101 after a panic or a failed `--test` run, and otherwise 0.

What differs from rustc:

- These are compile errors: `const` generic parameters used as values,
  `thread_local!`, other macros that are neither known nor defined in the
  program, patterns on a `Cow`, and names that cannot be resolved. So are the
  serde attributes `remote` and `getter`, `with` and its parts on an enum
  variant or a tuple field, and `with` for a module of another crate.
  `std::thread::spawn` panics at run time.
- Serde code can only read and write JSON: a program cannot implement
  `Deserializer` or `Serializer` itself, and `DeserializeSeed` and
  `deserialize_enum` panic.
- Library functions and methods that ZIPP does not have panic when the program
  reaches them. `std::num::Wrapping`, `ControlFlow`, `std::sync::mpsc` and
  `Read` on a byte slice are among them. So are methods of a blanket `impl`
  called on a number literal without a suffix (`5.name()`), `for` and `collect`
  over an enum that implements `Iterator`, and `write_char` on a program's own
  writer.
- Which `impl` of a generic trait a call means has to follow from the types of
  its arguments and result. Where several still fit, that is a compile error, or
  the runtime decides by the value of the argument.
- A panic does not run destructors on its way out, and one that
  `catch_unwind` catches prints nothing to standard error.
- Values that a library method discards itself (the rest of `take(n)`, for
  example) are not dropped. Values captured by a closure that runs once are
  dropped at the end of the scope that called it.
- A key that occurs twice in a JSON object is not an error; the last one counts.
  Keys that are whole numbers, such as `"10"`, are written in numeric order.
- `BTreeMap` and `BTreeSet` order keys by the type's own `Ord`, but two keys are
  the same key when they are equal in every field.
- `capacity()` is the length.
- `dyn Any` does not know which number type it holds. Asking for one panics.
- The borrow checker does not run. Check programs with `cargo check`.

## Feature Flag & Sandbox Isolation

The CLI loads `zipp-lang-rust` dynamically. Embedders select the `rust` feature on `zipp-vm` or `zipp-wasm`. Under `safe-sandbox` and `wasm32`, native host filesystem, process execution, and TCP networking are compiled out; callers can supply an in-memory binary-safe VFS via `RustProgramConfig::vfs` and host SQL bridges via `addAppBridge("sql", ...)`. Try live single- and multi-file Rust examples directly in the [browser playground](https://www.zipp.org/playground/).

## Validation

```sh
cargo test -p zipp-rsparse
cargo test -p zipp-vm --features rust --test rust_language --test rust_semantics --test rust_json --test rust_backend
cargo test --locked -p zipp-lang-rust
cargo check --locked -p zipp-lang-rust --no-default-features
```
