# PHP on ZIPP

The v0.0.50 PHP plugin compiles PHP 8.x to ZIPP register bytecode.
Install the [matching native plugins](LANGUAGES.md#try-the-native-plugins)
or use the [browser playground](https://www.zipp.org/playground/).

## Running PHP

Check the plugin from your shell.

```sh
zipp --strict-plugins plugin info php
zipp php -r 'echo 6 * 7;'
```

The second command prints `42`. To try a template, save the following as
`app.php`.

```php
<p><?= 6 * 7 ?></p>
```

```sh
zipp php app.php
zipp run --lang=php app.php
zipp php --bc app.php
```

The first two commands render the template. The last prints the compiled
bytecode. The native plugin accepts files, inline code and, after v0.0.51,
`-` for a program on standard input. After v0.0.51 it also ends with PHP's
exit status: the number given to `exit()`, or 255 after a fatal error. Its
command parser treats `-S` and `--worker` as filenames. For browser-hosted
PHP applications, use the [PHP Wasm module](PROFILES.md#browser-downloads)
with the host's `PhpApp` interface.

**Fixed in v0.0.50 on Windows x86-64.** The v0.0.48 and v0.0.49 portable CLIs
both reject [`examples/php/demo.php`](../examples/php/demo.php) during
bytecode validation. The error reports `global_names.len() 53 exceeds
global_count 52`. The inline example and template above work on v0.0.49.
The [PHP emitter](../crates/zipp-vm/src/lang/php/frontend/emitter.rs)
now reserves a slot for each added global, fixing the demo.

## Architecture

| Path | Role |
| --- | --- |
| [`crates/zipp-vm/src/lang/php/parser`](../crates/zipp-vm/src/lang/php/parser) | `zipp-phpparse`: pure-Rust (`#![forbid(unsafe_code)]`, zero-dependency) dual-mode HTML + PHP 8.x lexer and recursive-descent/Pratt parser. |
| [`crates/zipp-vm/src/lang/php/frontend`](../crates/zipp-vm/src/lang/php/frontend) | Namespace/`use` resolver, scope analyzer, ZIPP register bytecode emitter, pure-JS native JIT companion (`fast_int.rs`), in-process OPcache, and persistent disk bytecode cache (`code_cache.rs`). |
| [`crates/zipp-vm/src/lang/php/runtime`](../crates/zipp-vm/src/lang/php/runtime) | PHP 8.x runtime (`__zipp_php`) written in JavaScript and compiled once into a cached `RuntimeSeed`: 64-bit `BigInt` ints (auto-promoting to `float` on overflow), binary-safe byte strings, sticky-`shared` CoW arrays, `PhpRef` references, plain-object (`Object.create(null)`) OOP instances, lazily materialized Reflection/SPL/DateTime/Intl classes, stdlib, and HTTP SAPI. |
| [`crates/zipp-vm/src/lang/php/vm`](../crates/zipp-vm/src/lang/php/vm) | Private VM natives (`__zipp_php_output`, `__zipp_php_include`, `__zipp_php_fs`, `__zipp_php_crypto`, `__zipp_php_env`, `__zipp_php_sapi`, `__zipp_php_map_kv`) bound by slot only in PHP programs. |
| [PHP plugin](../plugins/zipp-lang-php/src/lib.rs) | Native command parsing, compilation and bytecode handoff to the VM. |

## What Runs

- **Dual-mode HTML templates:** inline HTML outside `<?php ... ?>`, `<?= ... ?>`, alternative control-structure syntax (`if (...): ... endif;`, `foreach (...): ... endforeach;`), heredoc/nowdoc, string interpolation (`"$var"`, `"$arr[key]"`, `"{$expr}"`), and nested output buffering (`ob_start`..`ob_get_clean`).
- **PHP 8.x value & array semantics:** exact 64-bit signed `int` (unboxed in `Value` for `±2^46`, overflow to `float`), binary-safe byte strings (`strlen("café") === 5`, `mb_strlen("café") === 4`), ordered map `array` with O(1) in-place sticky-`shared` copy-on-write (including nested CoW path writes like `$a['x']['y'][] = $v`) and zero-copy `foreach`, `&$x` references and call-site-invisible pass-by-reference (`sort($arr)`, `preg_match($p, $s, $m)`), PHP 8.x comparison rules (`==`, `===`, `<=>`, `??`, `?->`), and PHP assignment precedence (`if ($a || $b = foo())`).
- **Modern PHP 8.1–8.4 language features:** namespaces & group `use`, functions, closures (`use ($a, &$b)`, `Closure::bind`, `Closure::fromCallable`), arrow functions (`fn($x) => ...`), named arguments, variadic/spread arguments, `func_get_args`/`func_num_args`/`func_get_arg`, first-class callables (`foo(...)`), `match`, destructuring (`[$a, $b] = $arr`), `goto` & labels (with `try`/`finally` unwind), generators (`yield`, `yield $k => $v`, `yield from`), classes/interfaces/traits (`insteadof`/`as`), constructor property promotion, `readonly` classes & anonymous classes, PHP 8.3 typed class constants & dynamic class constant fetch (`Cls::{$name}`), PHP 8.4 parenthesis-less `new Foo()->bar()` chaining, asymmetric visibility (`public private(set)`), property hooks (`get` / `set`), Unit & Backed `enum`s, late static binding (`static::`), magic methods, runtime type checks (`declare(strict_types=1)`), attributes (`#[...]`) with full Reflection (`ReflectionClass`, `ReflectionMethod`, `ReflectionFunction`, `ReflectionParameter`, `ReflectionNamedType`/`UnionType`/`IntersectionType`, `ReflectionProperty`, `ReflectionAttribute`), `try`/`catch (A|B $e)`/`finally`, dynamic `include`/`require`/`include_once`/`require_once` with OPcache, and `spl_autoload_register` (Composer PSR-4 / static classmaps).
- **Frameworks & Backend stdlib:** verified byte-for-byte against PHP 8.4.15 with Composer 2 (`vendor/autoload.php`) across real **Laravel 11** (`illuminate/*` + `symfony/*`, 2,512 vendor files), **Slim 4** (`slim/slim` + `slim/psr7` + `nikic/fast-route`, 178 vendor files), and **CakePHP 5** (`cakephp/cakephp` + `cakephp/chronos` + `laminas/laminas-diactoros` + `league/container`, 1,048 vendor files) — both in CLI and live HTTP/1.1 Worker Mode (`zipp php --worker -S`). Includes `$_SERVER`, `$_GET`, `$_POST`, `$_COOKIE`, `$_FILES`, `$_REQUEST`, `$_ENV`, `$_SESSION`, `php://input`, `php://temp`, `header()`, `http_response_code()`, `setcookie()`, `session_*()`, JSON, PCRE (possessive quantifiers, `(?-1)` subpattern recursion, `(*SKIP)(*F)`, `(?|...)` branch reset groups, and Unicode `\pL`/`\pN` over ZIPP's `zipp-regress`), pure-Rust GD image processing (`imagecreatetruecolor`, `imagepng`, `imagejpeg`, `imagewebp`, `imagegif`, etc.), pure-Rust OpenSSL AES (`AES-128/256-CBC/CTR/GCM`, with hardware AES-NI/VAES/AVX2 acceleration where available), `glob()`, `ctype_*`, `mb_*`, PHP 8.4 `array_find`/`array_any`/`array_all`, SPL (`ArrayObject`, `ArrayIterator`, `IteratorIterator`, `FilterIterator`, `CallbackFilterIterator`, `LimitIterator`, `AppendIterator`, `NoRewindIterator`, `CachingIterator`, `RecursiveArrayIterator`, `RecursiveIteratorIterator`, `SplObjectStorage`, `WeakMap`, `SplFileInfo`), lightweight `intl` (`Transliterator`, `Locale`, `MessageFormatter`), crypto (`hash`, `hash_hmac`, `md5`, `sha1`, `crc32`, OS-seeded CSPRNG `random_bytes`/`random_int`, `password_hash`/`password_verify`), DateTime (`DateTime`, `DateTimeImmutable`, `DateTimeZone`, `DateInterval`, `DatePeriod`), streams/filesystem (`fopen`, `fstat`, `get_resource_type`, `stream_get_meta_data`, `stream_get_contents`), `filter_var`, and `zipp_handle_requests()` for Worker Mode.

## Known Differences From PHP

- The runtime raises no warnings, notices or deprecations of its own. `trigger_error()` and error handlers work.
- Built-in functions convert their arguments; most do not check argument types or counts, also under `strict_types`.
- There are no reference counts: destructors and the `finally` of an unfinished generator run when the program ends, object ids are not reused, and an array element stays a reference after the other variable is gone.
- A trace has no arguments, leaves out built-in functions and stops after about ten calls.
- A typed property is not checked when it is written through a reference to it.
- A class constant is evaluated when it is read, so an invalid one is an error only then.
- Regular expressions run on ZIPP's own engine: a group inside a repeated group is empty again in each round, a back-reference to a group that did not match matches the empty string, and there is no backtrack limit.
- Not available: `bcmath`, `calendar`, `zlib`, `xml`, and the SPL data structures other than those above.

## Performance

The following measurements describe earlier builds. The HTTP figures
used an earlier CLI with Worker Mode enabled.

ZIPP lowers PHP hot paths directly onto ZIPP's existing register VM and native x86-64/AArch64 JIT without adding custom PHP VM opcodes:

- **Selective native JIT (`set_php_program` + `fast_int.rs`):** ZIPP keeps the PHP runtime and generic `BigInt` bodies on the zero-overhead interpreter (avoiding startup JIT churn on large frameworks) while compiling guarded JS-`Number` companion functions and pure-int OOP methods (`__php_fi_*`) natively through Tier-A (`±(2^30 - 1024)` self-recursion) and Tier-C (`±(2^52 - 1024)` loops, non-escaping local arrays with hoisted `Map.set`/`Map.get` captured method lanes + single-probe `map_set_fast`, ASCII string concat/`strlen`, and non-escaping local OOP objects). Any overflow or non-fast edge case transparently falls back to exact 64-bit `BigInt` PHP with 100% parity.
- **Persistent disk bytecode cache & lazy builtins (`code_cache.rs`):** CLI invocations share ZIPP's `code_cache` (`ZIPP_CACHE_DIR` / platform cache dir) to cache the compiled PHP runtime seed and a single-file per-entry OPcache pack (`ZPO2`) validated per included `.php` file against a hash of its text, with lazy blob decode and zero-clone in-place relocation. Inside one process, a file that is included again is taken from memory by its `(mtime_nanos, file_len)` alone once it is at least two seconds old, as PHP's `opcache.file_update_protection` does. Reflection, SPL, DateTime, and Intl builtin classes are materialized lazily on first access.
- **Fast OOP & arrays:** `Object.create(null)` instance properties (`obj.fp`) with inline bytecode `$this->prop` fast paths, monomorphic inline call sites for public direct methods, Rust-native `__zipp_php_map_kv` `foreach` snapshots, inline `BigInt` arithmetic/comparisons, direct bytecode intrinsics (`is_int`, `is_string`, `is_bool`, `is_float`, `is_null`, `is_array`, `strlen`, `count`), and (from v0.0.40) O(1) `array_pop` stacks (~65× faster, `614 ms → 9.5 ms`) and cached array cursor iteration (~180× faster, `2266 ms → 12.5 ms`).

On Windows x86-64 (`--release`, vs local native PHP 8.4.15, 100% byte-for-byte parity):
- **Compute, array & OOP microbench (`bench.php`, median of 5):** **3.0 ms** total vs PHP 8.4.15 **53.4 ms** (**17.8× faster** overall):
  - `sumLoop(100k)`: **0.4 ms** vs 2.5 ms (**6.3× faster**)
  - `fib(25)`: **0.6 ms** vs 39.8 ms (**66.3× faster**)
  - `arrayWork(10k)`: **1.3 ms** cold / **1.01 ms** warm vs 1.3–1.4 ms cold / 1.10 ms warm (**matches cold, 1.09× faster warm**)
  - `oopWork(50k)`: **0.7 ms** vs 9.7 ms (**13.9× faster**)
- **Cold CLI framework boot + multi-route dispatch (median of 7 fresh processes):**
  - `empty.php`: **13.5 ms** vs 45.5 ms (**3.37× faster**)
  - **Slim 4.15**: **39.7 ms** vs 59.9 ms (**1.51× faster**)
  - **CakePHP 5.4**: **67.0 ms** vs 96.2 ms (**1.44× faster**)
  - **Laravel 11.51**: **67.6 ms** vs 79.7 ms (**1.18× faster**)
- **Live HTTP/1.1 Worker Mode (`zipp php --worker -S` vs single-threaded `php -S`):**
  - **Slim 4.15**: **2.67 ms/req** (375 req/s sequential; **1,712 req/s** at 8× concurrency vs `php -S` 355 req/s)
  - **CakePHP 5.4**: **3.32 ms/req** (301 req/s sequential; **2,233 req/s** at 8× concurrency vs `php -S` 356 req/s)
  - **Laravel 11.51**: **5.65 ms/req** (177 req/s sequential; **1,409 req/s** at 8× concurrency vs `php -S` 298 req/s)

## Feature Flag & Sandbox Isolation

The CLI loads `zipp-lang-php` dynamically. Embedders select the `php` feature on `zipp-vm` or `zipp-wasm`. Under `safe-sandbox` and `wasm32`, native host filesystem and process environment access are compiled out and replaced by the caller-supplied virtual filesystem (`PhpProgramConfig::vfs`) and host-owned SQL bridges (`addAppBridge("sql", ...)` for `PDO`/`mysqli`). Try live PHP 8.x examples in the [browser playground](https://www.zipp.org/playground/) or full-stack **FormLogic** PHP 8 + SQLite 3 apps running inside **SoftN** browser containers at [zipp.org/container-demo/](https://www.zipp.org/container-demo/).

In the PHP WebAssembly engine, `random_bytes()` uses the host's
`globalThis.crypto.getRandomValues`. This lets applications generate distinct
record IDs even when every request starts in a fresh Wasm instance. If the
host cannot supply randomness, the call raises an error. Embedders should
provide Web Crypto in each worker that handles PHP requests.

## Validation

```sh
cargo test -p zipp-phpparse
cargo test -p zipp-vm --features php --test php_language --test php_semantics --test php_backend
cargo check --locked -p zipp-lang-php
```
