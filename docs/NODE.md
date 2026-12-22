# Running Node programs

The v0.0.50 CLI enables Node-compatible globals for JavaScript files.
It supports npm packages in `node_modules`, CommonJS and the core modules
listed below. TypeScript files also need the
[TypeScript plugin](LANGUAGES.md#try-the-native-plugins).

Save this as `paths.js` and run `zipp js paths.js`. It prints `file.txt`.

```js
const path = require("node:path");
console.log(path.basename("docs/file.txt"));
```

Set `ZIPP_NO_NODE=1` for a run with plain ECMAScript globals. Embedders,
WebAssembly engines, the sandboxed runner and the Test262 harness also use
plain globals unless their host supplies extra bindings.

The CLI streams output as the program runs. Each line
of `console.log` and each `process.stdout.write`, partial line and all, is
written when it happens (an embedder, which reads the run's output
afterwards, still gets it collected). `fs.readFileSync(0)` (or
`"/dev/stdin"`) reads standard input to its end. `process.stdin` is a
Readable over standard input and `process.stdout`/`process.stderr` are
Writables, so `readline.createInterface({ input: process.stdin })`,
`for await` over its lines, `rl.question` and `pipeline(process.stdin, …,
process.stdout)` work as in Node; as Node's stdio, a `pipeline` into
stdout leaves it open.

## Globals

`process` (`argv`, `env`, `platform`, `arch`, `cwd()`, `exit()`,
`exitCode`, `nextTick`, `hrtime`, `stdin`, `stdout`, `stderr`, `on('exit')`,
`versions`), `global`, `Buffer`, `atob`, `btoa`, `structuredClone`, the
WHATWG `URL` and `URLSearchParams` (`url_whatwg.js`: the URL Standard's
parser, serializer and setters, passing every case of the web-platform
tests' `urltestdata.json` and `setters_tests.json`), `queueMicrotask`, and
timers with ids, arguments and cancellation:
`setTimeout`/`clearTimeout`, `setInterval`/`clearInterval`,
`setImmediate`/`clearImmediate`. `process.nextTick` callbacks run before
promise jobs, as Node orders them. A script also has CommonJS's `require`,
`module`, `exports`, `__filename` and `__dirname`; an ES module does not.

`Event`, `CustomEvent`, `EventTarget`, `AbortController`, `AbortSignal`
(`abort`, `timeout`, `any`, `throwIfAborted`, `onabort`) and `DOMException`
(`web_events.js`, derived from Node's own, with its accessors, error codes
and dispatch order): listener options `once`, `capture`, `passive` and
`signal`, `handleEvent` objects, and a listener's throw reported on the next
tick as an uncaught exception while the other listeners still run.
`structuredClone` throws `DOMException`s, as Node's does, and moves the
`ArrayBuffer`s in its `transfer` list. As in Node, a
cleared timer and one that was `unref()`'d (a pending `AbortSignal.timeout`
among them) do not keep the process running.

The Node layer uses the built-ins as they were before the program started,
as Node's own code does: a program that replaces `Array.from`, `Map` or
`TextDecoder` does not change `Buffer`, `URL` or the core modules. Methods of
the built-in prototypes (`Array.prototype.push`) are still read where they
are used.

## Packages

A bare specifier (`zod`, `@scope/pkg/sub`) resolves as Node resolves it:
the nearest `node_modules/<name>` above the importing file, then its
`package.json`. `exports` (and `imports`) decides when the package has one:
subpaths, `*` patterns, and conditions in order (`node`, then `import` for an
`import` or `require` for a `require`, then `default`; `types` is never one).
Otherwise `main` or `index`, with CommonJS's extension and folder probing.
From v0.0.38, ES modules also expose `import.meta.resolve(specifier, parent?)`
using this same resolution algorithm, and `process.exitCode` propagates through
normal script, module, and TypeScript completion.

A file's format is Node's: `.mjs` and `.cjs` by name, `.js` by its
package's `"type"`, and with no `"type"`, by its text: a script if it parses
as one, else a module. The file on the command line goes by the same rule as
the files it loads. `.mts`, `.cts` and `.ts` follow `.mjs`, `.cjs` and
`.js`; imports and exports of types alone do not make a `.ts` file a module.

## CommonJS

The script on the command line has `require`, `module`, `exports`,
`__filename` and `__dirname`, but runs as a script and not inside the wrapper
function: its top-level `this` is `globalThis`, and what it declares with
`var` or `function` is a property of it. Files it loads do not see its
declarations in place of a global of the same name (`const Promise = ...`,
`var process = require("process")`), but do see its other names.

`require` loads a file inside Node's wrapper function, caches it by its
real path, and runs it once, so a cycle sees the other module's `exports` as
far as it had got. `require` of JSON parses it; `require` of an ES module
returns its namespace, or what it exports as `"module.exports"`;
`require.resolve`, `require.cache` and `require.main`
are there. An ES module importing a CommonJS module gets `module.exports`
as its default import (as Node, whatever `__esModule` says) and its
properties as named imports. Node finds those names by reading the source;
zipp takes the module's own enumerable properties after it ran, which can
be more names than Node's, never fewer of the ones a program can use.

## Core modules

Implemented, as `require('x')`, `require('node:x')` and `import`:
`path` (POSIX and Windows), `events` (`EventEmitter`, and `once`, `on`,
`getEventListeners`, `getMaxListeners`, `setMaxListeners` and
`addAbortListener`, over emitters and EventTargets alike, with `signal`s),
`util` (`format`, `inspect`, `inherits`, `promisify`, `callbackify`,
`deprecate`, `debuglog`, `isDeepStrictEqual`, `types`), `fs` (the
synchronous API, and its callback and promise forms: read, write, append,
stat, readdir, mkdir, rm, rename, copy, realpath; and Node's `ReadStream`
and `WriteStream`, with `createReadStream`/`createWriteStream`, over the
same file operations: a read stream takes the file whole when it opens and
hands it out in slices, `start`/`end`/`highWaterMark` as Node's; a write
stream truncates or appends as its flags say and appends each chunk),
`os`, `tty`, `url` (file URLs, legacy `parse`/`format`), `module`
(`createRequire`), `assert` and `assert/strict`, `buffer`, `crypto`
(`randomUUID`, `randomBytes`, `getRandomValues`, and `createHash` and
`createHmac` for md5, sha1 and sha256; the randomness is `Math.random`'s,
not a cryptographic source), `string_decoder` (Node's, ported from its
C++: a character split between writes, in UTF-8, UTF-16LE or base64, is
held back whole, with `lastChar`/`lastNeed`/`lastTotal`), `timers`,
`process`, `stream` and `stream/promises` (`builtins/stream.js`, derived
from Node's own: Readable, Writable, Duplex, Transform, PassThrough,
`pipeline`, `finished`, `Readable.from` and the iterator helpers, with
Node's event order and ticks; not there are `compose`, `duplexPair`, the
web-stream adapters, and `concurrency` for `map` and the others, which
take one item at a time), and `readline` and `readline/promises`
(`createInterface`, `line`/`close` events, `question`, async iteration,
`emitKeypressEvents`, the cursor helpers; a terminal reads lines as a pipe
does, leaving editing and echo to the terminal, with no raw-mode editing,
history or completion).

The other core modules (`http`, `net`, `child_process`, `zlib`,
`worker_threads`, …) can be required, as many packages do at their top, and
their members read and their classes extended; calling or constructing one
throws `ERR_ZIPP_UNSUPPORTED` naming it.

Not there yet: `fetch`, `fs` watchers, and `fs`'s descriptor API (`open`,
`read`, `close`; a stream's `fd` is a number of its own).
