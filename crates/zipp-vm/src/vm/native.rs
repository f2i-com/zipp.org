pub const OBJ_DEFINE_PROPERTY: u16 = 1;
pub const OBJ_DEFINE_PROPERTIES: u16 = 2;
pub const OBJ_GET_OWN_DESC: u16 = 3;
pub const OBJ_GET_OWN_NAMES: u16 = 4;
pub const OBJ_GET_PROTO: u16 = 5;
pub const OBJ_KEYS: u16 = 6;
pub const OBJ_VALUES: u16 = 7;
pub const OBJ_ENTRIES: u16 = 8;
pub const OBJ_ASSIGN: u16 = 9;
pub const OBJ_CREATE: u16 = 10;
pub const PROTO_HAS_OWN: u16 = 11;
pub const PROTO_PROP_ENUM: u16 = 12;
pub const PROTO_IS_PROTO_OF: u16 = 13;
pub const PROTO_VALUE_OF: u16 = 14;
pub const PROTO_TO_STRING: u16 = 15;
pub const FN_CALL: u16 = 16;
pub const FN_APPLY: u16 = 17;
pub const FN_BIND: u16 = 18;
pub const ARR_IS_ARRAY: u16 = 19;
pub const ARR_FROM: u16 = 20;
pub const ARR_OF: u16 = 21;
pub const ARR_JOIN: u16 = 22;
pub const ARR_PUSH: u16 = 23;
// Promise static methods as first-class values (`Promise.resolve`, …).
pub const PROMISE_RESOLVE: u16 = 24;
pub const PROMISE_REJECT: u16 = 25;
pub const PROMISE_ALL: u16 = 26;
pub const PROMISE_ALLSETTLED: u16 = 27;
pub const PROMISE_RACE: u16 = 28;
pub const PROMISE_ANY: u16 = 29;
// More Object statics (as first-class values).
pub const OBJ_IS: u16 = 30;
pub const OBJ_HAS_OWN: u16 = 31;
pub const OBJ_FROM_ENTRIES: u16 = 32;
pub const OBJ_SET_PROTO_OF: u16 = 33;
pub const OBJ_GET_OWN_SYMBOLS: u16 = 34;
pub const OBJ_GET_OWN_DESCS: u16 = 35;
// Integrity traits.
pub const OBJ_FREEZE: u16 = 36;
pub const OBJ_IS_FROZEN: u16 = 37;
pub const OBJ_SEAL: u16 = 38;
pub const OBJ_IS_SEALED: u16 = 39;
pub const OBJ_PREVENT_EXT: u16 = 40;
pub const OBJ_IS_EXT: u16 = 41;
// ES2024 grouping + promise capability.
pub const OBJ_GROUP_BY: u16 = 42;
pub const MAP_GROUP_BY: u16 = 43;
pub const PROMISE_WITH_RESOLVERS: u16 = 44;
pub const PROMISE_TRY: u16 = 628;
pub const REGEXP_COMPILE: u16 = 629;
pub const REGEXP_ESCAPE: u16 = 630;
// RegExp.prototype accessor getters (defined on the prototype, not instances).
pub const REGEXP_GET_SOURCE: u16 = 631;
pub const REGEXP_GET_FLAGS: u16 = 632;
pub const REGEXP_GET_GLOBAL: u16 = 633;
pub const REGEXP_GET_IGNORECASE: u16 = 634;
pub const REGEXP_GET_MULTILINE: u16 = 635;
pub const REGEXP_GET_DOTALL: u16 = 636;
pub const REGEXP_GET_UNICODE: u16 = 637;
pub const REGEXP_GET_UNICODESETS: u16 = 638;
pub const REGEXP_GET_STICKY: u16 = 639;
pub const REGEXP_GET_HASINDICES: u16 = 640;
pub const REGEXP_SYM_MATCHALL: u16 = 641;
pub const REGEXP_SYM_SEARCH: u16 = 642;
pub const REGEXP_SYM_MATCH: u16 = 643;
pub const REGEXP_SYM_SPLIT: u16 = 644;
pub const REGEXP_SYM_REPLACE: u16 = 645;
pub const TA_FROM: u16 = 646;
pub const TA_OF: u16 = 647;
// %TypedArray%.prototype accessor getters (buffer/byteLength/byteOffset/length +
// the @@toStringTag), defined on the prototype, not the instance.
pub const TA_GET_BUFFER: u16 = 648;
pub const TA_GET_BYTELENGTH: u16 = 649;
pub const TA_GET_BYTEOFFSET: u16 = 650;
pub const TA_GET_LENGTH: u16 = 651;
pub const TA_GET_TOSTRINGTAG: u16 = 652;
/// `get [Symbol.species]()` — returns the receiver constructor (`this`). Shared
/// by Array/TypedArray/Map/Set/Promise/RegExp/ArrayBuffer.
pub const SPECIES_GET: u16 = 653;
/// `Function.prototype.toString` — returns the function's stored source text, or
/// the `function name() { [native code] }` form for natives/bound functions.
pub const FN_TO_STRING: u16 = 654;
/// `Symbol.prototype[Symbol.toPrimitive]` — returns the Symbol primitive.
pub const SYMBOL_TO_PRIMITIVE: u16 = 655;
/// `get Symbol.prototype.description` — the symbol's description (or undefined).
pub const SYMBOL_DESCRIPTION_GET: u16 = 656;
/// `String.prototype[Symbol.iterator]` — a String Iterator over code points.
pub const STR_ITERATOR: u16 = 657;
/// `JSON.rawJSON(text)` — wrap validated JSON text so `stringify` emits it raw.
pub const JSON_RAW_JSON: u16 = 658;
/// `JSON.isRawJSON(value)` — true for a `JSON.rawJSON` result object.
pub const JSON_IS_RAW_JSON: u16 = 659;
// Reflect namespace statics.
pub const REFLECT_APPLY: u16 = 45;
pub const REFLECT_CONSTRUCT: u16 = 46;
pub const REFLECT_GET: u16 = 47;
pub const REFLECT_SET: u16 = 48;
pub const REFLECT_HAS: u16 = 49;
pub const REFLECT_DELETE: u16 = 50;
pub const REFLECT_OWN_KEYS: u16 = 51;
pub const REFLECT_GET_PROTO: u16 = 52;
pub const REFLECT_SET_PROTO: u16 = 53;
pub const REFLECT_DEFINE: u16 = 54;
pub const REFLECT_GET_OWN_DESC: u16 = 55;
pub const REFLECT_IS_EXT: u16 = 56;
pub const REFLECT_PREVENT_EXT: u16 = 57;
// JSON namespace methods as first-class values.
pub const JSON_PARSE: u16 = 58;
pub const JSON_STRINGIFY: u16 = 59;
pub const MATH_RANDOM: u16 = 60;
// WeakMap/WeakSet methods (290+, clear of PROTO 64-190 and MATH 256-289).
pub const WM_GET: u16 = 290;
pub const WM_SET: u16 = 291;
pub const WM_HAS: u16 = 292;
pub const WM_DELETE: u16 = 293;
// WeakMap ES2025 upsert. NB: 311-314 are NOT free — they are already owned by
// STR_FROM_CHAR_CODE/STR_FROM_CODE_POINT/STR_RAW/DATE_NOW (line 232+), so these
// use genuinely-unused ids above the current max (857).
pub const WM_GET_OR_INSERT: u16 = 858;
pub const WM_GET_OR_INSERT_COMPUTED: u16 = 859;
/// `get Set.prototype.size` / `get Map.prototype.size` — brand-checked accessor
/// getters (so `getOwnPropertyDescriptor(Set.prototype,"size").get` is a real fn).
pub const SET_SIZE_GET: u16 = 860;
pub const MAP_SIZE_GET: u16 = 861;
/// The GetCapabilitiesExecutor for NewPromiseCapability: captures (resolve,
/// reject) into `vm.cap_capture`; throws if called a second time.
pub const CAP_EXECUTOR: u16 = 862;
/// The four global URI codec functions (percent-encode/decode per the Encode/
/// Decode abstract operations).
pub const GLOBAL_ENCODE_URI: u16 = 863;
pub const GLOBAL_ENCODE_URI_COMPONENT: u16 = 864;
pub const GLOBAL_DECODE_URI: u16 = 865;
pub const GLOBAL_DECODE_URI_COMPONENT: u16 = 866;
/// `Function.prototype[Symbol.hasInstance]` — OrdinaryHasInstance as a method.
pub const FN_HAS_INSTANCE: u16 = 867;
/// %ThrowTypeError% — the shared get/set accessor of `Function.prototype`'s
/// restricted `caller`/`arguments` properties; always throws a TypeError.
pub const FN_THROW_TYPE_ERROR: u16 = 868;
/// `Promise.prototype.finally`'s internal anonymous functions. THEN/CATCH are
/// the ThenFinally/CatchFinally wrappers (bound to `[onFinally, C]`): they call
/// onFinally, resolve C with its result, then chain a thunk that passes the
/// original value through / re-throws the original reason. VALUE_THUNK/THROWER
/// are those bound thunks (bound to `[value]` / `[reason]`).
pub const FINALLY_THEN: u16 = 869;
pub const FINALLY_CATCH: u16 = 870;
pub const FINALLY_VALUE_THUNK: u16 = 871;
pub const FINALLY_THROWER: u16 = 872;
pub const WS_ADD: u16 = 294;
pub const WS_HAS: u16 = 295;
pub const WS_DELETE: u16 = 296;
pub const WR_DEREF: u16 = 297;
// `TextEncoder.prototype` / `TextDecoder.prototype` (vm/text_codec.rs).
pub const TE_ENCODE: u16 = 2000;
pub const TE_ENCODE_INTO: u16 = 2001;
pub const TE_ENCODING_GET: u16 = 2002;
pub const TD_DECODE: u16 = 2003;
pub const TD_ENCODING_GET: u16 = 2004;
pub const TD_FATAL_GET: u16 = 2005;
pub const TD_IGNORE_BOM_GET: u16 = 2006;
/// The host functions of Node's globals (`lang/js/node`), handed to its
/// bootstrap only: never globals of their own.
#[cfg(feature = "node")]
pub const NODE_HOST_WRITE: u16 = 2100;
#[cfg(feature = "node")]
pub const NODE_HOST_ENV: u16 = 2101;
#[cfg(feature = "node")]
pub const NODE_HOST_ARGV: u16 = 2102;
#[cfg(feature = "node")]
pub const NODE_HOST_CWD: u16 = 2103;
#[cfg(feature = "node")]
pub const NODE_HOST_EXIT: u16 = 2104;
#[cfg(feature = "node")]
pub const NODE_HOST_HRTIME: u16 = 2105;
#[cfg(feature = "node")]
pub const NODE_HOST_ISATTY: u16 = 2106;
#[cfg(feature = "node")]
pub const NODE_HOST_ON_EXIT: u16 = 2107;
#[cfg(feature = "node")]
pub const NODE_HOST_ON_TICKS: u16 = 2108;
#[cfg(feature = "node")]
pub const NODE_HOST_REQUEST_TICKS: u16 = 2109;
#[cfg(feature = "node")]
pub const NODE_HOST_LOAD: u16 = 2110;
#[cfg(feature = "node")]
pub const NODE_HOST_READ_FILE: u16 = 2111;
#[cfg(feature = "node")]
pub const NODE_HOST_RESOLVE: u16 = 2112;
#[cfg(feature = "node")]
pub const NODE_HOST_COMPILE_CJS: u16 = 2113;
#[cfg(feature = "node")]
pub const NODE_HOST_IMPORT_ESM: u16 = 2114;
#[cfg(feature = "node")]
pub const NODE_HOST_FORMAT: u16 = 2115;
#[cfg(feature = "node")]
pub const NODE_HOST_FS: u16 = 2116;
#[cfg(feature = "node")]
pub const NODE_HOST_CJS: u16 = 2117;
#[cfg(feature = "node")]
pub const NODE_HOST_INSPECT: u16 = 2118;
#[cfg(feature = "node")]
pub const NODE_HOST_READ_STDIN: u16 = 2119;
#[cfg(feature = "node")]
pub const NODE_HOST_TIMER: u16 = 2120;
#[cfg(feature = "node")]
pub const NODE_HOST_CLONE_FAST: u16 = 2125;
#[cfg(feature = "node")]
pub const NODE_HOST_CLONE_OP: u16 = 2126;
#[cfg(feature = "node")]
pub const NODE_HOST_BYTES: u16 = 2127;
#[cfg(feature = "node")]
pub const NODE_HOST_TEXT: u16 = 2128;
#[cfg(feature = "node")]
pub const NODE_HOST_ATOB: u16 = 2129;
#[cfg(feature = "node")]
pub const NODE_HOST_BTOA: u16 = 2130;
/// `WebAssembly`'s runtime (vm/webassembly): the layer's one native,
/// `op(name, ...args)`.
#[cfg(feature = "webassembly")]
pub const WASM_HOST_OP: u16 = 2121;
/// A `WebAssembly` member's lazy accessor (a `NativeClosure` over its name).
#[cfg(feature = "webassembly")]
pub const WASM_LAZY_GET: u16 = 2122;
/// Its setter: an assignment before the first read.
#[cfg(feature = "webassembly")]
pub const WASM_LAZY_SET: u16 = 2123;
/// `import.meta.resolve(specifier[, parent])` (a `NativeClosure` over the
/// module's namespace heap index).
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub const IMPORT_META_RESOLVE: u16 = 2124;
pub const FR_REGISTER: u16 = 298;
pub const FR_UNREGISTER: u16 = 299;
// Built-in iterator methods.
pub const ITER_NEXT: u16 = 300;
pub const ITER_SELF: u16 = 301; // `[Symbol.iterator]()` → returns the iterator
                                // ES2025 Iterator Helpers (%Iterator.prototype%).
pub const ITER_MAP: u16 = 600;
pub const ITER_FILTER: u16 = 601;
pub const ITER_TAKE: u16 = 602;
pub const ITER_DROP: u16 = 603;
pub const ITER_FLATMAP: u16 = 604;
pub const ITER_REDUCE: u16 = 605;
pub const ITER_TOARRAY: u16 = 606;
pub const ITER_FOREACH: u16 = 607;
pub const ITER_SOME: u16 = 608;
pub const ITER_EVERY: u16 = 609;
pub const ITER_FIND: u16 = 610;
pub const ITER_HELPER_NEXT: u16 = 611;
pub const ITER_HELPER_RETURN: u16 = 612;
pub const ITER_FROM: u16 = 613;
pub const ITER_TAG_GET: u16 = 614;
pub const ITER_TAG_SET: u16 = 615;
pub const ITER_CTOR_GET: u16 = 616;
pub const ITER_CTOR_SET: u16 = 617;
/// `Iterator.concat(...iterables)` — concatenate iterables into one Iterator
/// Helper (eager @@iterator validation, lazy per-iterable opening).
pub const ITER_CONCAT: u16 = 618;
/// `Iterator.zip(iterables, options)` — zip an iterable of iterables into an
/// iterator of arrays (shortest/longest/strict modes + longest padding).
pub const ITER_ZIP: u16 = 619;
/// `Iterator.zipKeyed(iterables, options)` — like zip but `iterables` is an
/// object of named iterables and the result yields keyed objects.
pub const ITER_ZIPKEYED: u16 = 682;
/// `%Iterator.prototype% [ @@dispose ]()` — calls the iterator's `return` (if any)
/// and returns undefined (explicit resource management).
pub const ITER_DISPOSE: u16 = 683;
/// `Iterator.prototype.join(separator)`.
pub const ITER_JOIN: u16 = 684;
/// `Iterator.prototype.chunks(chunkSize)` (iterator chunking).
pub const ITER_CHUNKS: u16 = 685;
/// `Iterator.prototype.windows(windowSize[, undersized])` (iterator chunking).
pub const ITER_WINDOWS: u16 = 686;
/// `Iterator.prototype.includes(searchElement[, skippedElements])`.
pub const ITER_INCLUDES: u16 = 687;
// The test262 `$262` host object.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const DOLLAR262_DETACH: u16 = 620;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const DOLLAR262_GC: u16 = 621;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const DOLLAR262_CREATE_REALM: u16 = 873;
pub const MATH_SUM_PRECISE: u16 = 874;
pub const MATH_F16ROUND: u16 = 875;
pub const PROMISE_ALLKEYED: u16 = 876;
pub const PROMISE_ALLSETTLEDKEYED: u16 = 877;
// Annex B legacy string escapes (B.2.1).
pub const GLOBAL_ESCAPE: u16 = 878;
pub const GLOBAL_UNESCAPE: u16 = 879;
// Uint8Array base64/hex proposal — hex subset.
pub const U8_TO_HEX: u16 = 880;
pub const U8_SET_FROM_HEX: u16 = 881;
pub const U8_FROM_HEX: u16 = 882;
// Uint8Array base64/hex proposal — base64 encode + decode.
pub const U8_TO_BASE64: u16 = 883;
pub const U8_SET_FROM_BASE64: u16 = 884;
pub const U8_FROM_BASE64: u16 = 885;
// Error.prototype.stack accessor (get/set).
pub const ERROR_STACK_GET: u16 = 886;
pub const ERROR_STACK_SET: u16 = 887;
// RegExp legacy static accessors (RegExp.input/$_/lastMatch/$1.. — shared
// get/set with a %RegExp%-constructor brand check).
pub const REGEXP_LEGACY_GET: u16 = 888;
pub const REGEXP_LEGACY_SET: u16 = 889;
// Error.isError(arg) (ES2024): true iff arg has the [[ErrorData]] internal slot.
pub const ERROR_IS_ERROR: u16 = 890;
// Array.fromAsync(asyncItems, mapfn?, thisArg?) (ES2024): a native stub that
// delegates to a lazily-compiled JS polyfill (reuses for-await-of + await).
pub const ARR_FROM_ASYNC: u16 = 891;
// %AsyncIteratorPrototype%[@@asyncDispose] (ES2024): calls this.return() and
// awaits it, resolving to undefined; delegates to a lazily-compiled JS polyfill.
pub const ASYNC_ITER_DISPOSE: u16 = 892;
// AsyncDisposableStack.prototype.use/adopt/defer/move — same behaviour as the
// sync DisposableStack ops but with an ASYNC brand check (the receiver must be an
// AsyncDisposableStack), so a sync stack passed to an async method (or vice
// versa) throws a TypeError.
pub const ASYNC_DISPOSABLE_USE: u16 = 893;
pub const ASYNC_DISPOSABLE_ADOPT: u16 = 894;
pub const ASYNC_DISPOSABLE_DEFER: u16 = 895;
pub const ASYNC_DISPOSABLE_MOVE: u16 = 896;
/// Internal async-module plumbing (never user-visible): a Bound carrying the
/// deferred module's capability-promise index as `this` — fulfil/reject
/// reactions on the module's pending DEPENDENCY promises.
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub const MODULE_DEP_OK: u16 = 897;
#[cfg(not(feature = "wasm-no-fs-loader"))]
pub const MODULE_DEP_FAIL: u16 = 898;
/// `$262.agent.monotonicNow()` / `$262.agent.setTimeout(fn, ms)` — the
/// single-agent slice of the test262 agent API (no worker agents).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_MONOTONIC_NOW: u16 = 899;
pub const AGENT_SET_TIMEOUT: u16 = 900;
/// `$262.evalScript(src)` — run `src` as a SCRIPT in the current realm
/// (GlobalDeclarationInstantiation: vars/functions AND top-level lexicals
/// become persistent realm bindings, unlike indirect eval's discarded
/// lexical environment).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const DOLLAR262_EVAL_SCRIPT: u16 = 901;
/// Async-from-Sync unwrap reaction: called with the awaited element value,
/// `this` = the bound `done` flag; returns the `{value, done}` iter result.
pub const UNWRAP_ITER_RESULT: u16 = 902;
/// `$262.agent.getReport()` — pop the oldest worker-agent report string
/// (null when the queue is empty) — and `$262.agent.sleep(ms)`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_GET_REPORT: u16 = 903;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_SLEEP: u16 = 904;
/// `AsyncDisposableStack.disposeAsync` continuations (`this` = the capability
/// promise heap index as a number): STEP resumes the disposal loop after a
/// disposer's Await settles; STEP_REJECT folds the rejection reason into the
/// error chain first.
pub const DISPOSE_ASYNC_STEP: u16 = 905;
pub const DISPOSE_ASYNC_STEP_REJECT: u16 = 906;
/// Host `print(...)`.
pub const GLOBAL_PRINT: u16 = 907;
/// The `$262.agent` worker-thread slice (vm/agents.rs): `start(src)` spawns a
/// concurrent agent (blocks until running); `broadcast(sab[, id])` blocks
/// until every agent retrieved the SAB; worker-side `receiveBroadcast(cb)` /
/// `report(x)` / `leaving()`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_START: u16 = 908;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_BROADCAST: u16 = 909;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_RECEIVE_BROADCAST: u16 = 910;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_REPORT: u16 = 911;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const AGENT_LEAVING: u16 = 912;
/// Async-from-Sync close-on-rejection reaction (bound to `[syncIterator]`;
/// called with the rejection reason): IteratorClose(syncIterator,
/// ThrowCompletion(reason)) — close errors are swallowed and the ORIGINAL
/// reason re-throws, so the capability promise rejects with it.
pub const AFS_CLOSE_REJECT: u16 = 913;
/// `get %AbstractModuleSource%.prototype[@@toStringTag]`: returns the
/// receiver's [[ModuleSourceClassName]] if it has the slot, else undefined
/// (never throws). No ModuleSource exotics exist yet (source-phase imports
/// are not wired), so it currently always returns undefined.
pub const ABSTRACT_MODULE_SOURCE_TAG_GET: u16 = 914;
/// PromiseReactionJob for an EXOTIC capability (NewPromiseCapability whose
/// constructor produced a non-native-Promise object): runs the handler and
/// settles through the capability's CAPTURED resolve/reject JS functions in the
/// same job. Bound args: [handler, capResolve, capReject, isRejectReaction];
/// the reaction's settled value/reason arrives as the trailing call argument.
pub const CAP_REACTION: u16 = 915;
/// Internal dynamic-import plumbing (never user-visible): a Bound carrying the
/// import() promise as `this` and [specifier, type?] as args — performs a
/// dynamic import that was DEFERRED to a microtask because a static module
/// link DFS was in flight (the DFS evaluation order must not be preempted).
#[cfg_attr(feature = "wasm-no-fs-loader", allow(dead_code))]
pub const MODULE_DYN_IMPORT: u16 = 916;
/// Annex B "Runtime Errors for Function Call Assignment Targets" helper: the
/// parse-retry rewrite in lib.rs turns a sloppy-mode call target (`f() = 1`,
/// `f()++`, `for (f() in x)` …) into `((f()), __zipp_annexb_ref_error__())[0]`;
/// this native always throws the deferred ReferenceError. Resolvable only
/// under the reserved name below — registered in `builtin_globals` but hidden
/// from globalThis reflection (own-keys listing skips it; see props.rs).
pub const ANNEXB_REF_ERROR: u16 = 917;
pub const ANNEXB_REF_ERROR_NAME: &str = "__zipp_annexb_ref_error__";
/// Embedder trampoline: `__zippHostCall(kind, ...args)` hands a string `kind`
/// and its stringified arguments to the host closure installed via
/// [`crate::embed::ScriptState::set_host_call`], and returns the host's string
/// reply. This is the ONLY channel from JS into embedder-supplied Rust; the
/// engine itself never installs a host, so in a plain `zipp js` run the global
/// is absent and calling it is a ReferenceError like any other undeclared name.
/// Numbered well clear of the allocated range so it does not collide with
/// natives added by ongoing engine work.
pub const HOST_CALL: u16 = 950;
pub const HOST_CALL_NAME: &str = "__zippHostCall";

// PHP frontend private natives (`Program::php_natives`). Bound by slot ONLY in
// programs built by `lang::php`, so JavaScript programs never see them.
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_OUTPUT: u16 = 2200;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_OUTPUT_NAME: &str = "__zipp_php_output";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_INCLUDE: u16 = 2201;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_INCLUDE_NAME: &str = "__zipp_php_include";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_FS: u16 = 2202;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_FS_NAME: &str = "__zipp_php_fs";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_CRYPTO: u16 = 2203;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_CRYPTO_NAME: &str = "__zipp_php_crypto";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ENV: u16 = 2204;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ENV_NAME: &str = "__zipp_php_env";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_SAPI: u16 = 2205;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_SAPI_NAME: &str = "__zipp_php_sapi";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_MAP_KV: u16 = 2206;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_MAP_KV_NAME: &str = "__zipp_php_map_kv";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_SQL: u16 = 2207;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_SQL_NAME: &str = "__zipp_php_sql";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_GD: u16 = 2208;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_GD_NAME: &str = "__zipp_php_gd";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_FAST_INIT: u16 = 2209;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_FAST_INIT_NAME: &str = "__zipp_php_fast_init";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ARR_LIT: u16 = 2210;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ARR_LIT_NAME: &str = "__zipp_php_arr_lit";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ARR_MAP_LIT: u16 = 2211;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ARR_MAP_LIT_NAME: &str = "__zipp_php_arr_map_lit";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_UNPACK: u16 = 2212;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_UNPACK_NAME: &str = "__zipp_php_unpack";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_JSON_ENCODE: u16 = 2213;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_JSON_ENCODE_NAME: &str = "__zipp_php_json_encode";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_JSON_DECODE: u16 = 2214;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_JSON_DECODE_NAME: &str = "__zipp_php_json_decode";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_STR_REPLACE: u16 = 2215;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_STR_REPLACE_NAME: &str = "__zipp_php_str_replace";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_PREG_MATCH: u16 = 2216;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_PREG_MATCH_NAME: &str = "__zipp_php_preg_match";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_OPENSSL_ENC: u16 = 2217;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_OPENSSL_ENC_NAME: &str = "__zipp_php_openssl_enc";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_OPENSSL_DEC: u16 = 2218;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_OPENSSL_DEC_NAME: &str = "__zipp_php_openssl_dec";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_STRLEN: u16 = 2219;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_STRLEN_NAME: &str = "__zipp_php_strlen";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_COUNT: u16 = 2220;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_COUNT_NAME: &str = "__zipp_php_count";
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ARR_GET: u16 = 2221;
#[cfg_attr(not(feature = "php"), allow(dead_code))]
pub const PHP_ARR_GET_NAME: &str = "__zipp_php_arr_get";

// Rust frontend private natives (`Program::rust_natives`). Bound by slot ONLY in
// programs built by `lang::rust`, so JavaScript/Python/PHP programs never see them.
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_IO: u16 = 2300;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_IO_NAME: &str = "__zipp_rs_io";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_FS: u16 = 2301;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_FS_NAME: &str = "__zipp_rs_fs";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_ENV: u16 = 2302;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_ENV_NAME: &str = "__zipp_rs_env";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_TIME: u16 = 2303;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_TIME_NAME: &str = "__zipp_rs_time";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_NET: u16 = 2304;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_NET_NAME: &str = "__zipp_rs_net";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_CRYPTO: u16 = 2305;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_CRYPTO_NAME: &str = "__zipp_rs_crypto";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_PROC: u16 = 2306;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_PROC_NAME: &str = "__zipp_rs_proc";
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_SQLITE: u16 = 2307;
#[cfg_attr(not(feature = "rust"), allow(dead_code))]
pub const RS_SQLITE_NAME: &str = "__zipp_rs_sqlite";
/// The Python runtime's native tensor loops (`vm::py_tensor`), bound to the
/// reserved global below only in a program the Python frontend built
/// (`Program::python_natives`): an ordinary JavaScript program never sees it.
/// Numbered well clear of the allocated range, like `HOST_CALL`.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_TENSOR: u16 = 1950;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_TENSOR_NAME: &str = "__zipp_py_native";
/// The Python runtime's compile-on-import (`vm::py_lazy`): a library
/// module's code object, compiled when it is first imported. Bound like
/// [`PY_TENSOR`], only in a Python program. Numbered apart from the
/// sequence below, which other work extends.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_COMPILE: u16 = 1990;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_COMPILE_NAME: &str = "__zipp_py_compile";
/// The Python runtime's first read of a file the host gave the program
/// (`vm::py_lazy`): its bytes, by the file's index in `PyLazy::files`.
/// Bound like [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_VFS_READ: u16 = 1991;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_VFS_READ_NAME: &str = "__zipp_py_vfs_read";
/// Named native bridge call for installed Python packages
/// (`__zipp_py_pkg_call(pkg, op, ...args)`): dispatches to a bridge registered
/// with `python_packages::set_package_bridge(pkg, ...)` or falls back to the
/// VM's sandboxed host hook under `app.<pkg>.<op>`. Bound like [`PY_TENSOR`],
/// only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_PKG_CALL: u16 = 1992;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_PKG_CALL_NAME: &str = "__zipp_py_pkg_call";
/// The Python runtime's string query (`vm::py_ops`): whether a string holds
/// any UTF-16 surrogate unit, answered from the heap string's ASCII flag
/// when it can be. Bound like [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_STR: u16 = 1951;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_STR_NAME: &str = "__zipp_py_str";
/// The Python runtime's ordering of plain values (`vm::py_ops`): compare two
/// keys, or sort an array of keys stably, when every key is an int, float,
/// str, bool or None (or a tuple's items of those); otherwise `undefined`,
/// and the runtime compares through its general protocol. Bound like
/// [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_ORD: u16 = 1952;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_ORD_NAME: &str = "__zipp_py_ord";
/// The Python runtime's generator step (`vm::py_gen`): a generator record's
/// `next` member, called as `g.next()`. Bound like [`PY_TENSOR`], only in a
/// Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_GEN: u16 = 1953;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_GEN_NAME: &str = "__zipp_py_gen";
/// The Python runtime's `json` fast paths (`vm::py_json`). Bound like
/// [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_JSON: u16 = 1954;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_JSON_NAME: &str = "__zipp_py_json";
/// The Python runtime's `str % values` fast path (`vm::py_str`). Bound like
/// [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_PCT: u16 = 1955;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_PCT_NAME: &str = "__zipp_py_pct";
/// The Python runtime's native str-method entries (`vm::py_str`). Bound
/// like [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_STRM: u16 = 1956;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_STRM_NAME: &str = "__zipp_py_strm";
/// The Python runtime's native iterator step (`vm::py_str`). Bound like
/// [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_ITER: u16 = 1958;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_ITER_NAME: &str = "__zipp_py_iter";
/// The Python runtime's exception record (`makeExc`, `vm::py_ops`). Bound
/// like [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_EXC: u16 = 1959;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_EXC_NAME: &str = "__zipp_py_exc";
/// The Python runtime's membership test (`x in c`, `vm::py_in`). Bound like
/// [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_IN: u16 = 1960;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_IN_NAME: &str = "__zipp_py_in";
/// The Python runtime's `super().name` method lookup fast path (`smfind`,
/// `vm::py_attr`). Bound like [`PY_TENSOR`], only in a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_SMFIND: u16 = 1961;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_SMFIND_NAME: &str = "__zipp_py_smfind";
/// The Python runtime's dict and set storage (`vm::py_table`). Bound like
/// [`PY_TENSOR`], only in a Python program. Numbered apart from the
/// sequence above, which other work extends.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_TABLE: u16 = 1970;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_TABLE_NAME: &str = "__zipp_py_table";
/// The Python runtime's registration with the engine (`vm::py_rt`): called
/// once, with the runtime's helper object. Bound like [`PY_TENSOR`], only in
/// a Python program.
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_BIND: u16 = 1975;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_BIND_NAME: &str = "__zipp_py_bind";
/// The Python runtime's native DEFLATE/zlib/gzip + checksums (`vm::py_zlib`).
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_ZLIB: u16 = 1976;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_ZLIB_NAME: &str = "__zipp_py_zlib";
/// Native fast-path UTF-8/ASCII/Latin-1 bytes->str decoding (`vm::py_str`).
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_BYTES_DECODE: u16 = 1977;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_BYTES_DECODE_NAME: &str = "__zipp_py_decode";
/// Native fast-path `re.Pattern.findall` (`vm::py_str`).
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_RE_FINDALL: u16 = 1978;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_RE_FINDALL_NAME: &str = "__zipp_py_re_findall";
/// Native raw/untruncated Python stdout/stderr write & flush (`vm::py_str`).
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_WRITE: u16 = 1979;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_WRITE_NAME: &str = "__zipp_py_write";
/// Native fast-path `textwrap.wrap` / `TextWrapper.wrap` (`vm::py_str`).
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_TEXTWRAP: u16 = 1980;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_TEXTWRAP_NAME: &str = "__zipp_py_textwrap";
/// Native fast-path PEP 380 `yield from` step (`R.yfstep`, `vm::py_gen`).
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_YFSTEP: u16 = 1981;
#[cfg_attr(not(feature = "python"), allow(dead_code))]
pub const PY_YFSTEP_NAME: &str = "__zipp_py_yfstep";

// ── decorator context closures (proposal-decorators) ────────────────────────
// Each is a `HeapObj::NativeClosure`, not a bare `Native`: they close over the
// class value, the element key and the element's kind, which a stateless native
// id cannot carry. See `Vm::call_native_closure`.
/// `context.addInitializer(fn)` — state: [class, which(0=inst/1=static/2=class)].
pub const DEC_ADD_INITIALIZER: u16 = 940;
/// `context.access.get(target)` — state: [class, key, isPrivate, isStatic].
pub const DEC_ACCESS_GET: u16 = 941;
/// `context.access.set(target, value)` — same state as DEC_ACCESS_GET.
pub const DEC_ACCESS_SET: u16 = 942;
/// `context.access.has(target)` — same state as DEC_ACCESS_GET.
pub const DEC_ACCESS_HAS: u16 = 943;
/// Host console namespace methods.
pub const CONSOLE_LOG: u16 = 944;
pub const CONSOLE_INFO: u16 = 945;
pub const CONSOLE_WARN: u16 = 946;
pub const CONSOLE_ERROR: u16 = 947;
pub const CONSOLE_DEBUG: u16 = 948;
/// `performance.now()`: fractional ms since the VM started, on the engine's
/// monotonic clock (the one an embedder can virtualise).
pub const PERFORMANCE_NOW: u16 = 949;
// Object.prototype Annex-B accessor helpers + __proto__.
pub const OBJPROTO_DEFINE_GETTER: u16 = 622;
pub const OBJPROTO_DEFINE_SETTER: u16 = 623;
pub const OBJPROTO_LOOKUP_GETTER: u16 = 624;
pub const OBJPROTO_LOOKUP_SETTER: u16 = 625;
pub const OBJPROTO_PROTO_GET: u16 = 626;
pub const OBJPROTO_PROTO_SET: u16 = 627;
pub const PROTO_TO_LOCALE_STRING: u16 = 302; // Object.prototype.toLocaleString
                                             // Number static methods as first-class values (the CALL form is a StaticFn).
pub const NUM_IS_INTEGER: u16 = 303;
pub const NUM_IS_NAN: u16 = 304;
pub const NUM_IS_FINITE: u16 = 305;
pub const NUM_IS_SAFE_INTEGER: u16 = 306;
// Global functions as first-class values (the CALL form is a GlobalFn).
pub const GLOBAL_PARSE_INT: u16 = 307;
pub const GLOBAL_PARSE_FLOAT: u16 = 308;
pub const GLOBAL_IS_NAN: u16 = 309;
pub const GLOBAL_IS_FINITE: u16 = 310;
/// `eval` — the global function. Reference identity matters (`this === eval`,
/// passed as a thisArg) and calling it parses+runs a code string (indirect eval,
/// global scope). Picked clear of every BASE range (max ~767).
pub const GLOBAL_EVAL: u16 = 800;
/// `SharedArrayBuffer.prototype.grow(newLength)` — like ArrayBuffer.resize but
/// only grows (a growable SAB).
pub const SAB_GROW: u16 = 810;
/// `SharedArrayBuffer.prototype` accessor getters, indexed off this base by
/// `SAB_GETTERS`. Each validates a shared-buffer receiver then reads the value
/// from the instance (`get_member`).
pub const SAB_GETTER_BASE: u16 = 811;
pub const SAB_GETTERS: &[&str] = &["byteLength", "maxByteLength", "growable"];
/// `SharedArrayBuffer.prototype.slice` — a DISTINCT function object from
/// ArrayBuffer.prototype.slice (each brand-checks its own receiver kind).
pub const SAB_SLICE: u16 = 814;
/// `Atomics.*` methods, indexed off this base by `ATOMICS_METHODS` (name, length).
pub const ATOMICS_BASE: u16 = 820;
pub const ATOMICS_METHODS: &[(&str, u8)] = &[
    ("add", 3),
    ("and", 3),
    ("or", 3),
    ("xor", 3),
    ("sub", 3),
    ("exchange", 3),
    ("compareExchange", 4),
    ("load", 2),
    ("store", 3),
    ("isLockFree", 1),
    ("wait", 4),
    ("waitAsync", 4),
    ("notify", 3),
    ("pause", 0),
];
/// `DisposableStack.prototype` methods + the `disposed` accessor getter.
pub const DISPOSABLE_USE: u16 = 840;
pub const DISPOSABLE_ADOPT: u16 = 841;
pub const DISPOSABLE_DEFER: u16 = 842;
pub const DISPOSABLE_DISPOSE: u16 = 843;
pub const DISPOSABLE_MOVE: u16 = 844;
pub const DISPOSABLE_DISPOSED_GET: u16 = 845;
/// `AsyncDisposableStack.prototype.disposeAsync` — runs disposers, returns a Promise.
pub const DISPOSABLE_DISPOSE_ASYNC: u16 = 846;
/// `%GeneratorPrototype%` next/return/throw (dispatch to `generator_method`).
pub const GEN_NEXT: u16 = 850;
pub const GEN_RETURN: u16 = 851;
pub const GEN_THROW: u16 = 852;
/// `%AsyncGeneratorPrototype%` next/return/throw (dispatch to async_generator_method).
pub const ASYNCGEN_NEXT: u16 = 853;
pub const ASYNCGEN_RETURN: u16 = 854;
pub const ASYNCGEN_THROW: u16 = 855;
/// `ShadowRealm.prototype.evaluate` / `.importValue`.
pub const SHADOWREALM_EVALUATE: u16 = 856;
pub const SHADOWREALM_IMPORTVALUE: u16 = 857;
// String static methods.
pub const STR_FROM_CHAR_CODE: u16 = 311;
pub const STR_FROM_CODE_POINT: u16 = 312;
pub const STR_RAW: u16 = 313;
// Date static methods as first-class values (the call form uses Now/DateParse/DateUTC).
pub const DATE_NOW: u16 = 314;
pub const DATE_PARSE: u16 = 315;
pub const DATE_UTC: u16 = 316;
/// `Error.prototype.toString` — `name`/`message` → "name: message".
pub const ERROR_TO_STRING: u16 = 317;
/// Canonical native error names, indexed by error kind (parallels compile.rs
/// `error_kind_index` and the VM's `error_protos`/`error_ctors`).
pub const ERROR_NAMES: [&str; 8] = [
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    "EvalError",
    "URIError",
    "AggregateError",
];
/// TypedArray element kinds, indexed by `kind`: (ctor name, element byte size,
/// is_bigint, is_float). Uint8Clamped (index 2) clamps on write. Float16Array
/// is LAST (index 11): several BigInt fast paths test `kind >= 9`, so the
/// BigInt kinds must keep indices 9/10.
pub const TA_KINDS: &[(&str, usize, bool, bool)] = &[
    ("Int8Array", 1, false, false),
    ("Uint8Array", 1, false, false),
    ("Uint8ClampedArray", 1, false, false),
    ("Int16Array", 2, false, false),
    ("Uint16Array", 2, false, false),
    ("Int32Array", 4, false, false),
    ("Uint32Array", 4, false, false),
    ("Float32Array", 4, false, true),
    ("Float64Array", 8, false, true),
    ("BigInt64Array", 8, true, false),
    ("BigUint64Array", 8, true, false),
    ("Float16Array", 2, false, true),
];
/// `%TypedArray%.prototype` method names, registered as Natives at
/// `TA_METHOD_BASE + index` so the value form (`TypedArray.prototype.map`,
/// `.call(...)`, `typeof`) works; the method-call form dispatches directly.
pub const TA_PROTO_METHODS: &[&str] = &[
    "at",
    "join",
    "toString",
    "indexOf",
    "lastIndexOf",
    "includes",
    "forEach",
    "map",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "every",
    "some",
    "reduce",
    "reduceRight",
    "fill",
    "reverse",
    "slice",
    "subarray",
    "sort",
    "copyWithin",
    "set",
    "keys",
    "values",
    "entries",
    "@@iterator",
    "toReversed",
    "toSorted",
    "with",
    // NB: append-only — ids are TA_METHOD_BASE + index, and DV_METHOD_BASE (372)
    // follows this list; keep new entries before that boundary.
    "toLocaleString",
];
pub const TA_METHOD_BASE: u16 = 340;
/// `DataView.prototype` get/set method names (registered at DV_METHOD_BASE+i).
pub const DV_PROTO_METHODS: &[&str] = &[
    "getInt8",
    "getUint8",
    "getInt16",
    "getUint16",
    "getInt32",
    "getUint32",
    "getFloat32",
    "getFloat64",
    "getBigInt64",
    "getBigUint64",
    "setInt8",
    "setUint8",
    "setInt16",
    "setUint16",
    "setInt32",
    "setUint32",
    "setFloat32",
    "setFloat64",
    "setBigInt64",
    "setBigUint64",
    // append-only — keep below DV_METHOD_BASE + count < ARRAYBUFFER_SLICE (396).
    "getFloat16",
    "setFloat16",
];
pub const DV_METHOD_BASE: u16 = 372;
pub const ARRAYBUFFER_SLICE: u16 = 396;
pub const ARRAYBUFFER_RESIZE: u16 = 399;
pub const ARRAYBUFFER_ISVIEW: u16 = 760;
/// Accessor getters for ArrayBuffer / TypedArray / DataView instance properties,
/// registered as real accessor properties on the protos (so getOwnPropertyDescriptor
/// finds a `get` and a brand-checked invocation works). `kind`: 0 = ArrayBuffer,
/// 1 = TypedArray (on %TypedArray%.prototype), 2 = DataView.
pub const BUFFER_GETTER_BASE: u16 = 761;
pub const BUFFER_GETTERS: &[(&str, u8)] = &[
    ("byteLength", 0),
    ("maxByteLength", 0),
    ("resizable", 0),
    ("detached", 0),
    ("byteLength", 2),
    ("byteOffset", 2),
    ("immutable", 0),
    ("buffer", 2),
];
/// `ArrayBuffer.prototype.transferToImmutable` / `sliceToImmutable` (ES2026).
pub const ARRAYBUFFER_TRANSFER_IMMUTABLE: u16 = 815;
pub const ARRAYBUFFER_SLICE_IMMUTABLE: u16 = 816;
/// `ArrayBuffer.prototype.transfer` (preserves resizability) / `transferToFixedLength`.
pub const ARRAYBUFFER_TRANSFER: u16 = 817;
pub const ARRAYBUFFER_TRANSFER_FIXED: u16 = 818;
pub const PROXY_REVOCABLE: u16 = 397;
pub const PROXY_REVOKE: u16 = 398;
/// Temporal.Duration.prototype instance methods (dispatched by name via
/// `temporal_method`), at TEMPORAL_M_BASE + index.
pub const TEMPORAL_DURATION_METHODS: &[&str] = &[
    "with", "negated", "abs", "toString", "toJSON", "valueOf", "add", "subtract", "round", "total",
];
pub const TEMPORAL_M_BASE: u16 = 400;
pub const TEMPORAL_DURATION_FROM: u16 = 410;
pub const TEMPORAL_DURATION_COMPARE: u16 = 411;
/// Temporal.PlainDate.prototype methods at PD_M_BASE + index.
///
/// The June-2024 proposal removals (`getISOFields`, `getCalendar`,
/// `withPlainDate`, the `epochSeconds`/`epochMicroseconds` accessors, …) are
/// absent from these tables — dropping the NAME is what un-exposes the method;
/// the implementation arms are left in place and simply unreachable.
pub const PLAINDATE_METHODS: &[&str] = &[
    "with",
    "add",
    "subtract",
    "until",
    "since",
    "equals",
    "toString",
    "toJSON",
    "valueOf",
    "toPlainDateTime",
    "toZonedDateTime",
    "withCalendar",
    "toPlainYearMonth",
    "toPlainMonthDay",
];
pub const PD_M_BASE: u16 = 420;
pub const PLAINDATE_FROM: u16 = 448;
pub const PLAINDATE_COMPARE: u16 = 449;
/// Temporal.PlainTime.prototype methods at PT_M_BASE + index.
pub const PLAINTIME_METHODS: &[&str] = &[
    "with", "add", "subtract", "until", "since", "round", "equals", "toString", "toJSON", "valueOf",
];
pub const PT_M_BASE: u16 = 450;
pub const PLAINTIME_FROM: u16 = 470;
pub const PLAINTIME_COMPARE: u16 = 471;
/// Temporal.PlainDateTime.prototype methods at PDT_M_BASE + index.
pub const PLAINDATETIME_METHODS: &[&str] = &[
    "with",
    "add",
    "subtract",
    "until",
    "since",
    "round",
    "equals",
    "toString",
    "toJSON",
    "valueOf",
    "toPlainDate",
    "toPlainTime",
    "toZonedDateTime",
    "withCalendar",
];
pub const PDT_M_BASE: u16 = 472;
pub const PLAINDATETIME_FROM: u16 = 490;
pub const PLAINDATETIME_COMPARE: u16 = 491;
/// Temporal.Instant.prototype methods at INST_M_BASE + index.
pub const INSTANT_METHODS: &[&str] = &[
    "add",
    "subtract",
    "until",
    "since",
    "round",
    "equals",
    "toString",
    "toJSON",
    "valueOf",
    "toZonedDateTimeISO",
];
pub const INST_M_BASE: u16 = 492;
pub const INST_FROM: u16 = 505;
pub const INST_FROM_EPOCH_MS: u16 = 506;
pub const INST_FROM_EPOCH_NS: u16 = 507;
pub const INST_FROM_EPOCH_SEC: u16 = 508;
pub const INST_FROM_EPOCH_US: u16 = 509;
pub const INST_COMPARE: u16 = 510;
/// Temporal.PlainYearMonth.prototype methods at PYM_M_BASE + index.
pub const PLAINYEARMONTH_METHODS: &[&str] = &[
    "with",
    "add",
    "subtract",
    "until",
    "since",
    "equals",
    "toString",
    "toJSON",
    "valueOf",
    "toPlainDate",
];
pub const PYM_M_BASE: u16 = 512;
pub const PLAINYEARMONTH_FROM: u16 = 524;
pub const PLAINYEARMONTH_COMPARE: u16 = 525;
/// Temporal.PlainMonthDay.prototype methods at PMD_M_BASE + index.
pub const PLAINMONTHDAY_METHODS: &[&str] = &[
    "with",
    "equals",
    "toString",
    "toJSON",
    "valueOf",
    "toPlainDate",
];
pub const PMD_M_BASE: u16 = 528;
pub const PLAINMONTHDAY_FROM: u16 = 536;
/// Temporal.ZonedDateTime.prototype methods at ZDT_M_BASE + index. Instance is
/// HeapObj::Temporal kind 7, fields [epochNs hi, epochNs lo, offsetNanoseconds];
/// the time-zone id is the heap string in `zdt_tz[idx]`.
pub const ZONEDDATETIME_METHODS: &[&str] = &[
    "with",
    "withPlainTime",
    "withTimeZone",
    "withCalendar",
    "add",
    "subtract",
    "until",
    "since",
    "round",
    "equals",
    "toString",
    "toJSON",
    "toLocaleString",
    "valueOf",
    "startOfDay",
    "toInstant",
    "toPlainDate",
    "toPlainTime",
    "toPlainDateTime",
];
pub const ZDT_M_BASE: u16 = 660;
pub const ZDT_FROM: u16 = 680;
pub const ZDT_COMPARE: u16 = 681;
/// Temporal.Now namespace methods.
pub const NOW_INSTANT: u16 = 540;
pub const NOW_PLAINDATETIME_ISO: u16 = 541;
pub const NOW_PLAINDATE_ISO: u16 = 542;
pub const NOW_PLAINTIME_ISO: u16 = 543;
pub const NOW_TIMEZONE_ID: u16 = 544;
pub const NOW_ZONEDDATETIME_ISO: u16 = 545;
/// Shared Temporal.<Type>.prototype.toLocaleString (routes to the receiver's
/// toString — no Intl formatting — with a brand check). One id for all types.
pub const TEMPORAL_TO_LOCALE_STRING: u16 = 546;
/// Temporal.ZonedDateTime.prototype.getTimeZoneTransition (standalone id — the
/// ZDT_M_BASE block is full). Offset/UTC zones have no transitions -> null.
pub const ZDT_GET_TZ_TRANSITION: u16 = 547;
/// Temporal.PlainDateTime.prototype.withPlainTime (standalone id — the PDT_M_BASE
/// block is full). Keeps the date, replaces the time (default midnight).
pub const PDT_WITH_PLAIN_TIME: u16 = 548;
/// `Date.prototype[Symbol.toPrimitive]` — OrdinaryToPrimitive with hint "string"
/// for "string"/"default" and "number" for "number"; any other hint is a TypeError.
pub const DATE_TO_PRIMITIVE: u16 = 549;
/// `Date.prototype.toJSON(key)` — generic: ToObject(this), ToPrimitive(number),
/// `null` for a non-finite time value, else Invoke(O, "toISOString"). Not
/// Date-branded (works on any object with a callable `toISOString`).
pub const DATE_TO_JSON: u16 = 550;
/// Intl namespace + per-service method native ids.
pub const INTL_GET_CANONICAL_LOCALES: u16 = 560;
pub const INTL_SUPPORTED_VALUES_OF: u16 = 561;
pub const INTL_RESOLVED_OPTIONS: u16 = 562;
pub const INTL_SUPPORTED_LOCALES_OF: u16 = 563;
pub const INTL_DTF_SUPPORTED_LOCALES_OF: u16 = 951;
pub const INTL_NF_FORMAT: u16 = 564;
pub const INTL_NF_FORMAT_TO_PARTS: u16 = 565;
pub const INTL_DTF_FORMAT: u16 = 566;
pub const INTL_DTF_FORMAT_TO_PARTS: u16 = 567;
pub const INTL_COLLATOR_COMPARE: u16 = 568;
pub const INTL_PLURAL_SELECT: u16 = 569;
pub const INTL_LIST_FORMAT: u16 = 570;
pub const INTL_LIST_FORMAT_TO_PARTS: u16 = 571;
pub const INTL_RTF_FORMAT: u16 = 572;
pub const INTL_RTF_FORMAT_TO_PARTS: u16 = 573;
pub const INTL_DISPLAYNAMES_OF: u16 = 574;
pub const INTL_LOCALE_TOSTRING: u16 = 575;
pub const INTL_LOCALE_MAXIMIZE: u16 = 576;
pub const INTL_LOCALE_MINIMIZE: u16 = 577;
pub const INTL_SEGMENTER_SEGMENT: u16 = 578;
pub const INTL_DURATION_FORMAT: u16 = 579;
pub const INTL_PLURAL_SELECT_RANGE: u16 = 580;
/// Intl.Locale prototype getters at INTL_LOCALE_GET_BASE + index of LOCALE_ACCESSORS.
pub const INTL_LOCALE_GET_BASE: u16 = 581;
pub const LOCALE_ACCESSORS: &[&str] = &[
    "language",
    "script",
    "region",
    "baseName",
    "calendar",
    "caseFirst",
    "collation",
    "hourCycle",
    "numeric",
    "numberingSystem",
];
/// The SetFunctionName ("get <prop>") form of each LOCALE_ACCESSORS entry — an
/// accessor's own `name` is the prefixed string, and `static_name_length` must
/// hand back a `&'static str`, so the pairs are spelled out rather than formatted.
pub const LOCALE_ACCESSOR_GET_NAMES: &[&str] = &[
    "get language",
    "get script",
    "get region",
    "get baseName",
    "get calendar",
    "get caseFirst",
    "get collation",
    "get hourCycle",
    "get numeric",
    "get numberingSystem",
];
/// `format`/`compare` bound-function getters (spec: these are accessors that
/// return a function bound to the instance).
pub const INTL_NF_FORMAT_GET: u16 = 592;
pub const INTL_DTF_FORMAT_GET: u16 = 593;
pub const INTL_COLLATOR_COMPARE_GET: u16 = 594;
/// The range-formatting halves of NumberFormat/DateTimeFormat, and the parts
/// forms that were missing entirely. Numbered above the allocated block (595..)
/// so the existing Intl ids keep their values.
pub const INTL_NF_FORMAT_RANGE: u16 = 918;
pub const INTL_NF_FORMAT_RANGE_TO_PARTS: u16 = 919;
pub const INTL_DTF_FORMAT_RANGE: u16 = 920;
pub const INTL_DTF_FORMAT_RANGE_TO_PARTS: u16 = 921;
pub const INTL_DURATION_FORMAT_TO_PARTS: u16 = 922;
/// `Intl.Locale.prototype.variants` / `.firstDayOfWeek` — two accessors added to
/// Intl.Locale after LOCALE_ACCESSORS' 581..591 block was already boxed in by
/// INTL_NF_FORMAT_GET at 592, so they get their own ids.
pub const INTL_LOCALE_GET_VARIANTS: u16 = 923;
pub const INTL_LOCALE_GET_FIRSTDAY: u16 = 924;
/// The Intl.Locale-info methods, at INTL_LOCALE_INFO_BASE + index of
/// LOCALE_INFO_METHODS.
pub const INTL_LOCALE_INFO_BASE: u16 = 925;
pub const LOCALE_INFO_METHODS: &[&str] = &[
    "getCalendars",
    "getCollations",
    "getHourCycles",
    "getNumberingSystems",
    "getTimeZones",
    "getTextInfo",
    "getWeekInfo",
];
/// `%Segments.prototype%.containing` and the two iterator ids behind
/// `%Segments.prototype%[@@iterator]`.
pub const INTL_SEGMENTS_CONTAINING: u16 = 933;
pub const INTL_SEGMENTS_ITERATOR: u16 = 934;
pub const INTL_SEGMENT_ITER_NEXT: u16 = 935;
/// `BigInt.prototype.toLocaleString` (ECMA-402 adds it as an OWN method of
/// BigInt.prototype; without it the Object.prototype one answered, ignoring
/// both the locale and the options).
pub const BIGINT_TO_LOCALE_STRING: u16 = 936;
/// `resolvedOptions`, one id per Intl service kind (`INTL_RESOLVED_OPTIONS_BASE
/// + kind`). Each service's method is its OWN function with its OWN brand check
/// — `Intl.DisplayNames.prototype.resolvedOptions.call(new Intl.DateTimeFormat)`
/// is a TypeError, which a single shared native (matching any `[[Initialized*]]`
/// slot) could not express
/// (DisplayNames/prototype/resolvedOptions/this-object-lacks-internal-throws.js).
/// Ten slots cover kinds 0..9; `INTL_LOCALE` (7) has no resolvedOptions and its
/// slot is simply never wired up.
pub const INTL_RESOLVED_OPTIONS_BASE: u16 = 952;
/// Intl service kinds (index into VM.intl_ctors / intl_protos).
pub const INTL_NUMBERFORMAT: u8 = 0;
pub const INTL_DATETIMEFORMAT: u8 = 1;
pub const INTL_COLLATOR: u8 = 2;
pub const INTL_PLURALRULES: u8 = 3;
pub const INTL_LISTFORMAT: u8 = 4;
pub const INTL_RELATIVETIMEFORMAT: u8 = 5;
pub const INTL_SEGMENTER: u8 = 6;
pub const INTL_LOCALE: u8 = 7;
pub const INTL_DISPLAYNAMES: u8 = 8;
pub const INTL_DURATIONFORMAT: u8 = 9;
/// The two Segmenter helper objects. They have no constructor (their protos are
/// %Segments.prototype% / %SegmentIterator.prototype%, reachable only through
/// `Intl.Segmenter.prototype.segment`), but they ARE branded — `containing`
/// and `next` do a RequireInternalSlot — so they take kinds like the services.
pub const INTL_SEGMENTS: u8 = 10;
pub const INTL_SEGMENT_ITERATOR: u8 = 11;
/// Number of `intl_protos` / `intl_ctors` slots.
pub const INTL_KINDS: usize = 12;
/// Field names of a Temporal.Duration, in slot order.
pub const DURATION_FIELDS: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];

/// Duration fields in the spec's alphabetical read order, paired with their index
/// into the `[y,mo,w,d,h,mi,s,ms,us,ns]` field array (ToTemporalDuration and
/// Duration.prototype.with read property-bag fields alphabetically).
pub const DURATION_FIELDS_ALPHA: [(usize, &str); 10] = [
    (3, "days"),
    (4, "hours"),
    (8, "microseconds"),
    (7, "milliseconds"),
    (5, "minutes"),
    (1, "months"),
    (9, "nanoseconds"),
    (6, "seconds"),
    (2, "weeks"),
    (0, "years"),
];
/// Temporal prototype field getters. Each unique field name has a getter native
/// at TEMPORAL_GETTER_BASE + its index in TEMPORAL_GETTER_FIELDS; the handler
/// brand-checks `this` is a Temporal instance and reads the field. These are
/// registered as accessor properties on the relevant prototypes by setup so
/// that `Object.getOwnPropertyDescriptor(Type.prototype, field).get` is a real
/// function (the value still resolves via the fast get_member path).
pub const TEMPORAL_GETTER_BASE: u16 = 700;
pub const TEMPORAL_GETTER_FIELDS: &[&str] = &[
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
    "sign",
    "blank",
    "year",
    "month",
    "day",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "daysInWeek",
    "daysInMonth",
    "daysInYear",
    "monthsInYear",
    "inLeapYear",
    "monthCode",
    "calendarId",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
    "epochMilliseconds",
    "epochNanoseconds",
    "epochSeconds",
    "epochMicroseconds",
    "era",
    "eraYear",
    "timeZoneId",
    "offset",
    "offsetNanoseconds",
    "hoursInDay",
    "yearOfWeek",
];
pub const TEMP_G_ZONEDDATETIME: &[&str] = &[
    "calendarId",
    "timeZoneId",
    "year",
    "month",
    "monthCode",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
    "epochMilliseconds",
    "epochNanoseconds",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "yearOfWeek",
    "hoursInDay",
    "daysInWeek",
    "daysInMonth",
    "daysInYear",
    "monthsInYear",
    "inLeapYear",
    "offset",
    "offsetNanoseconds",
    "era",
    "eraYear",
];
// Per-prototype getter sets (match the get_member field computations).
pub const TEMP_G_DURATION: &[&str] = &[
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
    "sign",
    "blank",
];
pub const TEMP_G_PLAINDATE: &[&str] = &[
    "year",
    "month",
    "day",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "yearOfWeek",
    "daysInMonth",
    "daysInYear",
    "daysInWeek",
    "monthsInYear",
    "inLeapYear",
    "monthCode",
    "calendarId",
    "era",
    "eraYear",
];
pub const TEMP_G_PLAINTIME: &[&str] = &[
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];
pub const TEMP_G_PLAINDATETIME: &[&str] = &[
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "yearOfWeek",
    "daysInMonth",
    "daysInYear",
    "daysInWeek",
    "monthsInYear",
    "inLeapYear",
    "monthCode",
    "calendarId",
    "era",
    "eraYear",
];
pub const TEMP_G_INSTANT: &[&str] = &["epochMilliseconds", "epochNanoseconds"];
pub const TEMP_G_PLAINYEARMONTH: &[&str] = &[
    "year",
    "month",
    "monthCode",
    "daysInMonth",
    "daysInYear",
    "monthsInYear",
    "inLeapYear",
    "era",
    "eraYear",
    "calendarId",
];
pub const TEMP_G_PLAINMONTHDAY: &[&str] = &["monthCode", "day", "calendarId"];
// RegExp.prototype methods.
pub const REGEXP_TEST: u16 = 326;
pub const REGEXP_EXEC: u16 = 327;
pub const REGEXP_TO_STRING: u16 = 328;
// BigInt: statics + BigInt.prototype methods.
pub const BIGINT_AS_INTN: u16 = 322;
pub const BIGINT_AS_UINTN: u16 = 323;
pub const BIGINT_TO_STRING: u16 = 324;
pub const BIGINT_VALUE_OF: u16 = 325;
// Symbol: the static methods + Symbol.prototype methods as first-class values.
pub const SYMBOL_FOR: u16 = 318;
pub const SYMBOL_KEY_FOR: u16 = 319;
pub const SYMBOL_TO_STRING: u16 = 320; // Symbol.prototype.toString
pub const SYMBOL_VALUE_OF: u16 = 321; // Symbol.prototype.valueOf
/// The well-known symbols, as `(JS property name on `Symbol`, internal prop_key)`.
/// The prop_key is the string the symbol uses as an object key — `@@iterator`
/// etc. match the engine's existing iterator convention so iteration is unchanged.
pub const WELL_KNOWN_SYMBOLS: &[(&str, &str)] = &[
    ("iterator", "@@iterator"),
    ("asyncIterator", "@@asyncIterator"),
    ("toPrimitive", "@@toPrimitive"),
    ("toStringTag", "@@toStringTag"),
    ("hasInstance", "@@hasInstance"),
    ("isConcatSpreadable", "@@isConcatSpreadable"),
    ("species", "@@species"),
    ("match", "@@match"),
    ("matchAll", "@@matchAll"),
    ("replace", "@@replace"),
    ("search", "@@search"),
    ("split", "@@split"),
    ("unscopables", "@@unscopables"),
    ("dispose", "@@dispose"),
    ("asyncDispose", "@@asyncDispose"),
    // decorator-metadata: `C[Symbol.metadata]` is where a decorated class's
    // shared metadata object is published, and `context.metadata` is what the
    // decorators write into it.
    ("metadata", "@@metadata"),
];
// Math methods as first-class values: id = MATH_METHOD_BASE + index into
// MATH_METHODS, each carrying its MathFn + spec `length`. Base is well above the
// PROTO_METHODS id range (64 + ~127) to avoid collision.
pub const MATH_METHOD_BASE: u16 = 256;
pub const MATH_METHODS: &[(&str, crate::bytecode::MathFn, u8)] = {
    use crate::bytecode::MathFn as F;
    &[
        ("abs", F::Abs, 1),
        ("floor", F::Floor, 1),
        ("ceil", F::Ceil, 1),
        ("round", F::Round, 1),
        ("trunc", F::Trunc, 1),
        ("sign", F::Sign, 1),
        ("sqrt", F::Sqrt, 1),
        ("cbrt", F::Cbrt, 1),
        ("exp", F::Exp, 1),
        ("log", F::Log, 1),
        ("log2", F::Log2, 1),
        ("log10", F::Log10, 1),
        ("expm1", F::Expm1, 1),
        ("log1p", F::Log1p, 1),
        ("sin", F::Sin, 1),
        ("cos", F::Cos, 1),
        ("tan", F::Tan, 1),
        ("asin", F::Asin, 1),
        ("acos", F::Acos, 1),
        ("atan", F::Atan, 1),
        ("sinh", F::Sinh, 1),
        ("cosh", F::Cosh, 1),
        ("tanh", F::Tanh, 1),
        ("asinh", F::Asinh, 1),
        ("acosh", F::Acosh, 1),
        ("atanh", F::Atanh, 1),
        ("clz32", F::Clz32, 1),
        ("fround", F::Fround, 1),
        ("pow", F::Pow, 2),
        ("atan2", F::Atan2, 2),
        ("imul", F::Imul, 2),
        ("min", F::Min, 2),
        ("max", F::Max, 2),
        ("hypot", F::Hypot, 2),
    ]
};

pub fn math_method(id: u16) -> Option<(&'static str, crate::bytecode::MathFn, u8)> {
    id.checked_sub(MATH_METHOD_BASE)
        .and_then(|i| MATH_METHODS.get(i as usize).copied())
}

/// First native id for a prototype method (`Array.prototype.map` etc.). Method
/// `PROTO_METHODS[i]` has native id `PROTO_METHOD_BASE + i`, so these are
/// first-class callable VALUES (`Array.prototype.map.call(arr, fn)`).
pub const PROTO_METHOD_BASE: u16 = 64;

/// Prototype methods exposed as values, paired with their receiver kind
/// (0 = Array.prototype, 1 = String.prototype). Only methods that
/// `array_method`/`string_method` actually implement are listed, so a `.call`
/// through the value behaves identically to a direct `arr.method()` call.
pub const PROTO_METHODS: &[(&str, u8, u8)] = &[
    // (name, kind, spec `length`). join/push already on arr_proto via ARR_*.
    // Array.prototype.
    ("at", 0, 1),
    ("concat", 0, 1),
    ("every", 0, 1),
    ("fill", 0, 1),
    ("filter", 0, 1),
    ("find", 0, 1),
    ("findIndex", 0, 1),
    ("findLast", 0, 1),
    ("findLastIndex", 0, 1),
    ("flat", 0, 0),
    ("flatMap", 0, 1),
    ("forEach", 0, 1),
    ("includes", 0, 1),
    ("indexOf", 0, 1),
    ("lastIndexOf", 0, 1),
    ("map", 0, 1),
    ("pop", 0, 0),
    ("reduce", 0, 1),
    ("reduceRight", 0, 1),
    ("reverse", 0, 0),
    ("shift", 0, 0),
    ("slice", 0, 2),
    ("some", 0, 1),
    ("sort", 0, 1),
    ("splice", 0, 2),
    ("toReversed", 0, 0),
    ("toSorted", 0, 1),
    ("toSpliced", 0, 2),
    ("toString", 0, 0),
    ("with", 0, 2),
    ("copyWithin", 0, 2),
    ("entries", 0, 0),
    ("keys", 0, 0),
    ("values", 0, 0),
    ("toLocaleString", 0, 0),
    ("unshift", 0, 1),
    // String.prototype.
    ("at", 1, 1),
    ("charAt", 1, 1),
    ("charCodeAt", 1, 1),
    ("codePointAt", 1, 1),
    ("endsWith", 1, 1),
    ("includes", 1, 1),
    ("indexOf", 1, 1),
    ("padEnd", 1, 1),
    ("padStart", 1, 1),
    ("repeat", 1, 1),
    ("replace", 1, 2),
    ("replaceAll", 1, 2),
    ("slice", 1, 2),
    ("split", 1, 2),
    ("startsWith", 1, 1),
    ("substring", 1, 2),
    ("toLowerCase", 1, 0),
    ("toUpperCase", 1, 0),
    ("trim", 1, 0),
    ("trimEnd", 1, 0),
    ("trimStart", 1, 0),
    ("concat", 1, 1),
    ("substr", 1, 2),
    ("localeCompare", 1, 1),
    ("normalize", 1, 0),
    ("isWellFormed", 1, 0),
    ("toWellFormed", 1, 0),
    ("valueOf", 1, 0),
    ("toString", 1, 0),
    ("lastIndexOf", 1, 1),
    ("toLocaleLowerCase", 1, 0),
    ("toLocaleUpperCase", 1, 0),
    ("match", 1, 1),
    ("matchAll", 1, 1),
    ("search", 1, 1),
    // Annex B HTML wrapper methods.
    ("anchor", 1, 1),
    ("big", 1, 0),
    ("blink", 1, 0),
    ("bold", 1, 0),
    ("fixed", 1, 0),
    ("fontcolor", 1, 1),
    ("fontsize", 1, 1),
    ("italics", 1, 0),
    ("link", 1, 1),
    ("small", 1, 0),
    ("strike", 1, 0),
    ("sub", 1, 0),
    ("sup", 1, 0),
    // Number.prototype (kind 2 → number_method, receiver is a number value).
    ("toFixed", 2, 1),
    ("toString", 2, 1),
    ("valueOf", 2, 0),
    ("toLocaleString", 2, 0),
    ("toExponential", 2, 1),
    ("toPrecision", 2, 1),
    // Set.prototype (kind 3 → set_method on the Set receiver).
    ("add", 3, 1),
    ("clear", 3, 0),
    ("delete", 3, 1),
    ("entries", 3, 0),
    ("forEach", 3, 1),
    ("has", 3, 1),
    ("keys", 3, 0),
    ("values", 3, 0),
    ("union", 3, 1),
    ("intersection", 3, 1),
    ("difference", 3, 1),
    ("symmetricDifference", 3, 1),
    ("isSubsetOf", 3, 1),
    ("isSupersetOf", 3, 1),
    ("isDisjointFrom", 3, 1),
    // Map.prototype (kind 4 → map_method on the Map receiver).
    ("clear", 4, 0),
    ("delete", 4, 1),
    ("entries", 4, 0),
    ("forEach", 4, 1),
    ("get", 4, 1),
    ("has", 4, 1),
    ("keys", 4, 0),
    ("set", 4, 2),
    ("values", 4, 0),
    // Boolean.prototype (kind 5 → boolean_method on the boolean value).
    ("toString", 5, 0),
    ("valueOf", 5, 0),
    // Promise.prototype (kind 7 → promise_method on the Promise receiver).
    ("then", 7, 2),
    ("catch", 7, 1),
    ("finally", 7, 1),
    // Date.prototype (kind 6 → date_method on the Date receiver). Getters length 0;
    // setters per spec (setHours=4, setMinutes/setFullYear=3, setMonth/setSeconds=2, …).
    ("getDate", 6, 0),
    ("getDay", 6, 0),
    ("getFullYear", 6, 0),
    ("getHours", 6, 0),
    ("getMilliseconds", 6, 0),
    ("getMinutes", 6, 0),
    ("getMonth", 6, 0),
    ("getSeconds", 6, 0),
    ("getTime", 6, 0),
    ("getTimezoneOffset", 6, 0),
    ("getUTCDate", 6, 0),
    ("getUTCDay", 6, 0),
    ("getUTCFullYear", 6, 0),
    ("getUTCHours", 6, 0),
    ("getUTCMilliseconds", 6, 0),
    ("getUTCMinutes", 6, 0),
    ("getUTCMonth", 6, 0),
    ("getUTCSeconds", 6, 0),
    ("setDate", 6, 1),
    ("setFullYear", 6, 3),
    ("setHours", 6, 4),
    ("setMilliseconds", 6, 1),
    ("setMinutes", 6, 3),
    ("setMonth", 6, 2),
    ("setSeconds", 6, 2),
    ("setTime", 6, 1),
    ("setUTCDate", 6, 1),
    ("setUTCFullYear", 6, 3),
    ("setUTCHours", 6, 4),
    ("setUTCMilliseconds", 6, 1),
    ("setUTCMinutes", 6, 3),
    ("setUTCMonth", 6, 2),
    ("setUTCSeconds", 6, 2),
    ("toDateString", 6, 0),
    ("toISOString", 6, 0),
    ("toJSON", 6, 1),
    ("toLocaleDateString", 6, 0),
    ("toLocaleString", 6, 0),
    ("toLocaleTimeString", 6, 0),
    ("toString", 6, 0),
    ("toTimeString", 6, 0),
    ("toUTCString", 6, 0),
    ("toGMTString", 6, 0),
    ("getYear", 6, 0),
    ("setYear", 6, 1),
    ("valueOf", 6, 0),
    // Map.prototype upsert proposal (kind 4) — appended here (not in the Map
    // block) so existing entries keep their native ids.
    ("getOrInsert", 4, 2),
    ("getOrInsertComputed", 4, 2),
    // Date.prototype.toTemporalInstant (kind 6) — appended (keeps existing ids).
    ("toTemporalInstant", 6, 0),
    // Annex B String.prototype.trimLeft / trimRight (kind 1) — legacy aliases of
    // trimStart / trimEnd; appended (keeps existing ids). setup.rs overwrites
    // their proto slots with the trimStart/trimEnd VALUES so they are the SAME
    // function object (===, name "trimStart"/"trimEnd").
    ("trimLeft", 1, 0),
    ("trimRight", 1, 0),
];

/// `(name, kind)` for a prototype-method native id, if it is one.
pub fn proto_method(id: u16) -> Option<(&'static str, u8, u8)> {
    id.checked_sub(PROTO_METHOD_BASE)
        .and_then(|i| PROTO_METHODS.get(i as usize).copied())
}

/// Compile-time byte equality helper for `const fn` table lookups.
const fn const_str_eq(a: &str, b: &str) -> bool {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    if ab.len() != bb.len() {
        return false;
    }
    let mut i = 0;
    while i < ab.len() {
        if ab[i] != bb[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Compile-time lookup of a positional `PROTO_METHODS` native id by `(kind, name)`.
const fn const_proto_method_id(want_kind: u8, want_name: &str) -> u16 {
    let mut i = 0;
    while i < PROTO_METHODS.len() {
        let (name, kind, _) = PROTO_METHODS[i];
        if kind == want_kind && const_str_eq(name, want_name) {
            return PROTO_METHOD_BASE + i as u16;
        }
        i += 1;
    }
    panic!("prototype method missing from PROTO_METHODS")
}

const STR_MATCHALL_ID: u16 = const_proto_method_id(1, "matchAll");
const STR_REPLACE_ID: u16 = const_proto_method_id(1, "replace");
const PROMISE_THEN_ID: u16 = const_proto_method_id(7, "then");
const PROMISE_CATCH_ID: u16 = const_proto_method_id(7, "catch");
const PROMISE_FINALLY_ID: u16 = const_proto_method_id(7, "finally");
const ARRAY_VALUES_ID: u16 = const_proto_method_id(0, "values");
/// `Array.prototype.slice`.
pub const ARRAY_SLICE: u16 = const_proto_method_id(0, "slice");
/// The collection methods `Vm::native_quick` answers.
#[cfg(jit_native)]
pub const SET_ADD: u16 = const_proto_method_id(3, "add");
#[cfg(jit_native)]
pub const SET_HAS: u16 = const_proto_method_id(3, "has");
#[cfg(jit_native)]
pub const MAP_GET: u16 = const_proto_method_id(4, "get");
#[cfg(jit_native)]
pub const MAP_HAS: u16 = const_proto_method_id(4, "has");
#[cfg(jit_native)]
pub const MAP_SET: u16 = const_proto_method_id(4, "set");

/// Native id of the two String prototype methods served by the guarded
/// RegExp-string direct-call lane. Resolved at compile time from
/// [`PROTO_METHODS`] so inserting a row never drifts and no runtime `OnceLock`
/// is emitted.
pub fn string_regexp_proto_method_id(name: &str) -> Option<u16> {
    match name {
        "matchAll" => Some(STR_MATCHALL_ID),
        "replace" => Some(STR_REPLACE_ID),
        _ => None,
    }
}

/// The native id of `Promise.prototype.<name>` for the three methods
/// `dispatch_builtin_method_inner` claims (kind 7), or `None` for any other
/// name. Resolved at compile time from [`PROTO_METHODS`].
pub fn promise_proto_method_id(name: &str) -> Option<u16> {
    match name {
        "then" => Some(PROMISE_THEN_ID),
        "catch" => Some(PROMISE_CATCH_ID),
        "finally" => Some(PROMISE_FINALLY_ID),
        _ => None,
    }
}

/// The native id of `Array.prototype.values`, which is also
/// `Array.prototype[@@iterator]` (one function object).
pub const fn array_values_method_id() -> u16 {
    ARRAY_VALUES_ID
}

/// Sorted `(native_id, name, length)` table backing [`static_name_length`].
/// Replacing a 360-arm sparse `match` with binary search over a sorted static
/// slice eliminates ~6 KB of nested branch instructions in WASM builds and
/// drops `wasm-lite` / non-`node` entries completely.
const STATIC_NAMES: &[(u16, &str, u8)] = &[
(OBJ_DEFINE_PROPERTY, "defineProperty", 3),
    (OBJ_DEFINE_PROPERTIES, "defineProperties", 2),
    (OBJ_GET_OWN_DESC, "getOwnPropertyDescriptor", 2),
    (OBJ_GET_OWN_NAMES, "getOwnPropertyNames", 1),
    (OBJ_GET_PROTO, "getPrototypeOf", 1),
    (OBJ_KEYS, "keys", 1),
    (OBJ_VALUES, "values", 1),
    (OBJ_ENTRIES, "entries", 1),
    (OBJ_ASSIGN, "assign", 2),
    (OBJ_CREATE, "create", 2),
    (PROTO_HAS_OWN, "hasOwnProperty", 1),
    (PROTO_PROP_ENUM, "propertyIsEnumerable", 1),
    (PROTO_IS_PROTO_OF, "isPrototypeOf", 1),
    (PROTO_VALUE_OF, "valueOf", 0),
    (PROTO_TO_STRING, "toString", 0),
    (FN_CALL, "call", 1),
    (FN_APPLY, "apply", 2),
    (FN_BIND, "bind", 1),
    (ARR_IS_ARRAY, "isArray", 1),
    (ARR_FROM, "from", 1),
    (ARR_OF, "of", 0),
    (ARR_JOIN, "join", 1),
    (ARR_PUSH, "push", 1),
    (PROMISE_RESOLVE, "resolve", 1),
    (PROMISE_REJECT, "reject", 1),
    (PROMISE_ALL, "all", 1),
    (PROMISE_ALLSETTLED, "allSettled", 1),
    (PROMISE_RACE, "race", 1),
    (PROMISE_ANY, "any", 1),
    (OBJ_IS, "is", 2),
    (OBJ_HAS_OWN, "hasOwn", 2),
    (OBJ_FROM_ENTRIES, "fromEntries", 1),
    (OBJ_SET_PROTO_OF, "setPrototypeOf", 2),
    (OBJ_GET_OWN_SYMBOLS, "getOwnPropertySymbols", 1),
    (OBJ_GET_OWN_DESCS, "getOwnPropertyDescriptors", 1),
    (OBJ_FREEZE, "freeze", 1),
    (OBJ_IS_FROZEN, "isFrozen", 1),
    (OBJ_SEAL, "seal", 1),
    (OBJ_IS_SEALED, "isSealed", 1),
    (OBJ_PREVENT_EXT, "preventExtensions", 1),
    (OBJ_IS_EXT, "isExtensible", 1),
    (OBJ_GROUP_BY, "groupBy", 2),
    (MAP_GROUP_BY, "groupBy", 2),
    (PROMISE_WITH_RESOLVERS, "withResolvers", 0),
    (REFLECT_APPLY, "apply", 3),
    (REFLECT_CONSTRUCT, "construct", 2),
    (REFLECT_GET, "get", 2),
    (REFLECT_SET, "set", 3),
    (REFLECT_HAS, "has", 2),
    (REFLECT_DELETE, "deleteProperty", 2),
    (REFLECT_OWN_KEYS, "ownKeys", 1),
    (REFLECT_GET_PROTO, "getPrototypeOf", 1),
    (REFLECT_SET_PROTO, "setPrototypeOf", 2),
    (REFLECT_DEFINE, "defineProperty", 3),
    (REFLECT_GET_OWN_DESC, "getOwnPropertyDescriptor", 2),
    (REFLECT_IS_EXT, "isExtensible", 1),
    (REFLECT_PREVENT_EXT, "preventExtensions", 1),
    (JSON_PARSE, "parse", 2),
    (JSON_STRINGIFY, "stringify", 3),
    (MATH_RANDOM, "random", 0),
    (WM_GET, "get", 1),
    (WM_SET, "set", 2),
    (WM_HAS, "has", 1),
    (WM_DELETE, "delete", 1),
    (WS_ADD, "add", 1),
    (WS_HAS, "has", 1),
    (WS_DELETE, "delete", 1),
    (WR_DEREF, "deref", 0),
    (FR_REGISTER, "register", 2),
    (FR_UNREGISTER, "unregister", 1),
    (ITER_NEXT, "next", 0),
    (ITER_SELF, "[Symbol.iterator]", 0),
    (PROTO_TO_LOCALE_STRING, "toLocaleString", 0),
    (NUM_IS_INTEGER, "isInteger", 1),
    (NUM_IS_NAN, "isNaN", 1),
    (NUM_IS_FINITE, "isFinite", 1),
    (NUM_IS_SAFE_INTEGER, "isSafeInteger", 1),
    (GLOBAL_PARSE_INT, "parseInt", 2),
    (GLOBAL_PARSE_FLOAT, "parseFloat", 1),
    (GLOBAL_IS_NAN, "isNaN", 1),
    (GLOBAL_IS_FINITE, "isFinite", 1),
    (STR_FROM_CHAR_CODE, "fromCharCode", 1),
    (STR_FROM_CODE_POINT, "fromCodePoint", 1),
    (STR_RAW, "raw", 1),
    (DATE_NOW, "now", 0),
    (DATE_PARSE, "parse", 1),
    (DATE_UTC, "UTC", 7),
    (ERROR_TO_STRING, "toString", 0),
    (SYMBOL_FOR, "for", 1),
    (SYMBOL_KEY_FOR, "keyFor", 1),
    (SYMBOL_TO_STRING, "toString", 0),
    (SYMBOL_VALUE_OF, "valueOf", 0),
    (BIGINT_AS_INTN, "asIntN", 2),
    (BIGINT_AS_UINTN, "asUintN", 2),
    (BIGINT_TO_STRING, "toString", 0),
    (BIGINT_VALUE_OF, "valueOf", 0),
    (REGEXP_TEST, "test", 1),
    (REGEXP_EXEC, "exec", 1),
    (REGEXP_TO_STRING, "toString", 0),
    (ARRAYBUFFER_SLICE, "slice", 2),
    (PROXY_REVOCABLE, "revocable", 2),
    (ARRAYBUFFER_RESIZE, "resize", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (TEMPORAL_DURATION_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (TEMPORAL_DURATION_COMPARE, "compare", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINDATE_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINDATE_COMPARE, "compare", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINTIME_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINTIME_COMPARE, "compare", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINDATETIME_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINDATETIME_COMPARE, "compare", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INST_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INST_FROM_EPOCH_MS, "fromEpochMilliseconds", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INST_FROM_EPOCH_NS, "fromEpochNanoseconds", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INST_FROM_EPOCH_SEC, "fromEpochSeconds", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INST_FROM_EPOCH_US, "fromEpochMicroseconds", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INST_COMPARE, "compare", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINYEARMONTH_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINYEARMONTH_COMPARE, "compare", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (PLAINMONTHDAY_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (NOW_INSTANT, "instant", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (NOW_PLAINDATETIME_ISO, "plainDateTimeISO", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (NOW_PLAINDATE_ISO, "plainDateISO", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (NOW_PLAINTIME_ISO, "plainTimeISO", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (NOW_TIMEZONE_ID, "timeZoneId", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (NOW_ZONEDDATETIME_ISO, "zonedDateTimeISO", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (TEMPORAL_TO_LOCALE_STRING, "toLocaleString", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (ZDT_GET_TZ_TRANSITION, "getTimeZoneTransition", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (PDT_WITH_PLAIN_TIME, "withPlainTime", 0),
    (DATE_TO_PRIMITIVE, "[Symbol.toPrimitive]", 1),
    (DATE_TO_JSON, "toJSON", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_GET_CANONICAL_LOCALES, "getCanonicalLocales", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_SUPPORTED_VALUES_OF, "supportedValuesOf", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_RESOLVED_OPTIONS, "resolvedOptions", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_SUPPORTED_LOCALES_OF, "supportedLocalesOf", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_NF_FORMAT, "", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_NF_FORMAT_TO_PARTS, "formatToParts", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DTF_FORMAT, "", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DTF_FORMAT_TO_PARTS, "formatToParts", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_COLLATOR_COMPARE, "", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_PLURAL_SELECT, "select", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LIST_FORMAT, "format", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LIST_FORMAT_TO_PARTS, "formatToParts", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_RTF_FORMAT, "format", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_RTF_FORMAT_TO_PARTS, "formatToParts", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DISPLAYNAMES_OF, "of", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LOCALE_TOSTRING, "toString", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LOCALE_MAXIMIZE, "maximize", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LOCALE_MINIMIZE, "minimize", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_SEGMENTER_SEGMENT, "segment", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DURATION_FORMAT, "format", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_PLURAL_SELECT_RANGE, "selectRange", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_NF_FORMAT_GET, "get format", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DTF_FORMAT_GET, "get format", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_COLLATOR_COMPARE_GET, "get compare", 0),
    (ITER_MAP, "map", 1),
    (ITER_FILTER, "filter", 1),
    (ITER_TAKE, "take", 1),
    (ITER_DROP, "drop", 1),
    (ITER_FLATMAP, "flatMap", 1),
    (ITER_REDUCE, "reduce", 1),
    (ITER_TOARRAY, "toArray", 0),
    (ITER_FOREACH, "forEach", 1),
    (ITER_SOME, "some", 1),
    (ITER_EVERY, "every", 1),
    (ITER_FIND, "find", 1),
    (ITER_HELPER_NEXT, "next", 0),
    (ITER_HELPER_RETURN, "return", 0),
    (ITER_FROM, "from", 1),
    (ITER_CONCAT, "concat", 0),
    (ITER_ZIP, "zip", 1),
    (OBJPROTO_DEFINE_GETTER, "__defineGetter__", 2),
    (OBJPROTO_DEFINE_SETTER, "__defineSetter__", 2),
    (OBJPROTO_LOOKUP_GETTER, "__lookupGetter__", 1),
    (OBJPROTO_LOOKUP_SETTER, "__lookupSetter__", 1),
    (OBJPROTO_PROTO_GET, "get __proto__", 0),
    (OBJPROTO_PROTO_SET, "set __proto__", 1),
    (PROMISE_TRY, "try", 1),
    (REGEXP_COMPILE, "compile", 2),
    (REGEXP_ESCAPE, "escape", 1),
    (REGEXP_GET_SOURCE, "get source", 0),
    (REGEXP_GET_FLAGS, "get flags", 0),
    (REGEXP_GET_GLOBAL, "get global", 0),
    (REGEXP_GET_IGNORECASE, "get ignoreCase", 0),
    (REGEXP_GET_MULTILINE, "get multiline", 0),
    (REGEXP_GET_DOTALL, "get dotAll", 0),
    (REGEXP_GET_UNICODE, "get unicode", 0),
    (REGEXP_GET_UNICODESETS, "get unicodeSets", 0),
    (REGEXP_GET_STICKY, "get sticky", 0),
    (REGEXP_GET_HASINDICES, "get hasIndices", 0),
    (REGEXP_SYM_MATCHALL, "[Symbol.matchAll]", 1),
    (REGEXP_SYM_SEARCH, "[Symbol.search]", 1),
    (REGEXP_SYM_MATCH, "[Symbol.match]", 1),
    (REGEXP_SYM_SPLIT, "[Symbol.split]", 2),
    (REGEXP_SYM_REPLACE, "[Symbol.replace]", 2),
    (TA_FROM, "from", 1),
    (TA_OF, "of", 0),
    (TA_GET_BUFFER, "get buffer", 0),
    (TA_GET_BYTELENGTH, "get byteLength", 0),
    (TA_GET_BYTEOFFSET, "get byteOffset", 0),
    (TA_GET_LENGTH, "get length", 0),
    (TA_GET_TOSTRINGTAG, "get [Symbol.toStringTag]", 0),
    (SPECIES_GET, "get [Symbol.species]", 0),
    (FN_TO_STRING, "toString", 0),
    (SYMBOL_TO_PRIMITIVE, "[Symbol.toPrimitive]", 1),
    (SYMBOL_DESCRIPTION_GET, "get description", 0),
    (STR_ITERATOR, "[Symbol.iterator]", 0),
    (JSON_RAW_JSON, "rawJSON", 1),
    (JSON_IS_RAW_JSON, "isRawJSON", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (ZDT_FROM, "from", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (ZDT_COMPARE, "compare", 2),
    (ITER_ZIPKEYED, "zipKeyed", 1),
    (ITER_DISPOSE, "[Symbol.dispose]", 0),
    (ITER_JOIN, "join", 1),
    (ITER_CHUNKS, "chunks", 1),
    (ITER_WINDOWS, "windows", 1),
    (ITER_INCLUDES, "includes", 1),
    (ARRAYBUFFER_ISVIEW, "isView", 1),
    (GLOBAL_EVAL, "eval", 1),
    (SAB_GROW, "grow", 1),
    (SAB_SLICE, "slice", 2),
    (ARRAYBUFFER_TRANSFER_IMMUTABLE, "transferToImmutable", 0),
    (ARRAYBUFFER_SLICE_IMMUTABLE, "sliceToImmutable", 2),
    (ARRAYBUFFER_TRANSFER, "transfer", 0),
    (ARRAYBUFFER_TRANSFER_FIXED, "transferToFixedLength", 0),
    (DISPOSABLE_USE, "use", 1),
    (DISPOSABLE_ADOPT, "adopt", 2),
    (DISPOSABLE_DEFER, "defer", 1),
    (DISPOSABLE_DISPOSE, "dispose", 0),
    (DISPOSABLE_MOVE, "move", 0),
    (DISPOSABLE_DISPOSED_GET, "get disposed", 0),
    (DISPOSABLE_DISPOSE_ASYNC, "disposeAsync", 0),
    (GEN_NEXT, "next", 1),
    (GEN_RETURN, "return", 1),
    (GEN_THROW, "throw", 1),
    (ASYNCGEN_NEXT, "next", 1),
    (ASYNCGEN_RETURN, "return", 1),
    (ASYNCGEN_THROW, "throw", 1),
    (SHADOWREALM_EVALUATE, "evaluate", 1),
    (SHADOWREALM_IMPORTVALUE, "importValue", 2),
    (WM_GET_OR_INSERT, "getOrInsert", 2),
    (WM_GET_OR_INSERT_COMPUTED, "getOrInsertComputed", 2),
    (SET_SIZE_GET, "get size", 0),
    (MAP_SIZE_GET, "get size", 0),
    (CAP_EXECUTOR, "", 2),
    (GLOBAL_ENCODE_URI, "encodeURI", 1),
    (GLOBAL_ENCODE_URI_COMPONENT, "encodeURIComponent", 1),
    (GLOBAL_DECODE_URI, "decodeURI", 1),
    (GLOBAL_DECODE_URI_COMPONENT, "decodeURIComponent", 1),
    (FN_HAS_INSTANCE, "[Symbol.hasInstance]", 1),
    (FN_THROW_TYPE_ERROR, "", 0),
    (FINALLY_THEN, "", 3),
    (FINALLY_CATCH, "", 3),
    (FINALLY_VALUE_THUNK, "", 0),
    (FINALLY_THROWER, "", 0),
    (MATH_SUM_PRECISE, "sumPrecise", 1),
    (MATH_F16ROUND, "f16round", 1),
    (PROMISE_ALLKEYED, "allKeyed", 1),
    (PROMISE_ALLSETTLEDKEYED, "allSettledKeyed", 1),
    (GLOBAL_ESCAPE, "escape", 1),
    (GLOBAL_UNESCAPE, "unescape", 1),
    (U8_TO_HEX, "toHex", 0),
    (U8_SET_FROM_HEX, "setFromHex", 1),
    (U8_FROM_HEX, "fromHex", 1),
    (U8_TO_BASE64, "toBase64", 0),
    (U8_SET_FROM_BASE64, "setFromBase64", 1),
    (U8_FROM_BASE64, "fromBase64", 1),
    (ERROR_STACK_GET, "get stack", 0),
    (ERROR_STACK_SET, "set stack", 1),
    (REGEXP_LEGACY_GET, "get", 0),
    (REGEXP_LEGACY_SET, "set", 1),
    (ERROR_IS_ERROR, "isError", 1),
    (ARR_FROM_ASYNC, "fromAsync", 1),
    (ASYNC_ITER_DISPOSE, "[Symbol.asyncDispose]", 0),
    (ASYNC_DISPOSABLE_USE, "use", 1),
    (ASYNC_DISPOSABLE_ADOPT, "adopt", 2),
    (ASYNC_DISPOSABLE_DEFER, "defer", 1),
    (ASYNC_DISPOSABLE_MOVE, "move", 0),
    (GLOBAL_PRINT, "print", 1),
    (ANNEXB_REF_ERROR, "", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_NF_FORMAT_RANGE, "formatRange", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_NF_FORMAT_RANGE_TO_PARTS, "formatRangeToParts", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DTF_FORMAT_RANGE, "formatRange", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DTF_FORMAT_RANGE_TO_PARTS, "formatRangeToParts", 2),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DURATION_FORMAT_TO_PARTS, "formatToParts", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LOCALE_GET_VARIANTS, "get variants", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_LOCALE_GET_FIRSTDAY, "get firstDayOfWeek", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_SEGMENTS_CONTAINING, "containing", 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_SEGMENTS_ITERATOR, "[Symbol.iterator]", 0),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_SEGMENT_ITER_NEXT, "next", 0),
    (BIGINT_TO_LOCALE_STRING, "toLocaleString", 0),
    (CONSOLE_LOG, "log", 0),
    (CONSOLE_INFO, "info", 0),
    (CONSOLE_WARN, "warn", 0),
    (CONSOLE_ERROR, "error", 0),
    (CONSOLE_DEBUG, "debug", 0),
    (PERFORMANCE_NOW, "now", 0),
    (HOST_CALL, HOST_CALL_NAME, 1),
    #[cfg(not(feature = "wasm-lite"))]
    (INTL_DTF_SUPPORTED_LOCALES_OF, "supportedLocalesOf", 1),
    #[cfg(feature = "python")]
    (PY_TENSOR, "", 0),
    #[cfg(feature = "python")]
    (PY_STR, "", 1),
    #[cfg(feature = "python")]
    (PY_ORD, "", 2),
    #[cfg(feature = "python")]
    (PY_GEN, "next", 0),
    #[cfg(feature = "python")]
    (PY_JSON, "", 2),
    #[cfg(feature = "python")]
    (PY_PCT, "", 3),
    #[cfg(feature = "python")]
    (PY_STRM, "", 1),
    #[cfg(feature = "python")]
    (PY_ITER, "next", 0),
    #[cfg(feature = "python")]
    (PY_EXC, "", 3),
    #[cfg(feature = "python")]
    (PY_IN, "", 2),
    #[cfg(feature = "python")]
    (PY_SMFIND, "", 3),
    #[cfg(feature = "python")]
    (PY_TABLE, "", 3),
    #[cfg(feature = "python")]
    (PY_BIND, "", 3),
    #[cfg(feature = "python")]
    (PY_ZLIB, "", 2),
    #[cfg(feature = "python")]
    (PY_BYTES_DECODE, "", 3),
    #[cfg(feature = "python")]
    (PY_RE_FINDALL, "", 4),
    #[cfg(feature = "python")]
    (PY_WRITE, "", 3),
    #[cfg(feature = "python")]
    (PY_TEXTWRAP, "", 8),
    #[cfg(feature = "python")]
    (PY_YFSTEP, "", 3),
    #[cfg(feature = "python")]
    (PY_COMPILE, "", 1),
    #[cfg(feature = "python")]
    (PY_VFS_READ, "", 1),
    #[cfg(feature = "python")]
    (PY_PKG_CALL, "", 2),
    (TE_ENCODE, "encode", 0),
    (TE_ENCODE_INTO, "encodeInto", 2),
    (TE_ENCODING_GET, "get encoding", 0),
    (TD_DECODE, "decode", 0),
    (TD_ENCODING_GET, "get encoding", 0),
    (TD_FATAL_GET, "get fatal", 0),
    (TD_IGNORE_BOM_GET, "get ignoreBOM", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_WRITE, "write", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_ENV, "env", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_ARGV, "argv", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_CWD, "cwd", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_EXIT, "exit", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_HRTIME, "hrtime", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_ISATTY, "isatty", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_ON_EXIT, "onExit", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_ON_TICKS, "onTicks", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_REQUEST_TICKS, "requestTicks", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_LOAD, "load", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_READ_FILE, "readFile", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_RESOLVE, "resolve", 3),
    #[cfg(feature = "node")]
    (NODE_HOST_COMPILE_CJS, "compileCjs", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_IMPORT_ESM, "importEsm", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_FORMAT, "format", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_FS, "fs", 4),
    #[cfg(feature = "node")]
    (NODE_HOST_CJS, "cjs", 0),
    #[cfg(feature = "node")]
    (NODE_HOST_INSPECT, "inspect", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_READ_STDIN, "readStdin", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_TIMER, "timer", 2),
    #[cfg(feature = "webassembly")]
    (WASM_HOST_OP, "op", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_CLONE_FAST, "cloneFast", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_CLONE_OP, "cloneOp", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_BYTES, "bytes", 2),
    #[cfg(feature = "node")]
    (NODE_HOST_TEXT, "text", 4),
    #[cfg(feature = "node")]
    (NODE_HOST_ATOB, "atob", 1),
    #[cfg(feature = "node")]
    (NODE_HOST_BTOA, "btoa", 1),
    #[cfg(feature = "php")]
    (PHP_OUTPUT, "", 1),
    #[cfg(feature = "php")]
    (PHP_INCLUDE, "", 3),
    #[cfg(feature = "php")]
    (PHP_FS, "", 4),
    #[cfg(feature = "php")]
    (PHP_CRYPTO, "", 4),
    #[cfg(feature = "php")]
    (PHP_ENV, "", 0),
    #[cfg(feature = "php")]
    (PHP_SAPI, "", 2),
    #[cfg(feature = "php")]
    (PHP_MAP_KV, "", 1),
    #[cfg(feature = "php")]
    (PHP_SQL, "", 4),
    #[cfg(feature = "php")]
    (PHP_GD, "", 4),
    #[cfg(feature = "php")]
    (PHP_FAST_INIT, "", 2),
    #[cfg(feature = "php")]
    (PHP_ARR_LIT, "", 1),
    #[cfg(feature = "php")]
    (PHP_ARR_MAP_LIT, "", 2),
    #[cfg(feature = "php")]
    (PHP_UNPACK, "", 3),
    #[cfg(feature = "php")]
    (PHP_JSON_ENCODE, "", 2),
    #[cfg(feature = "php")]
    (PHP_JSON_DECODE, "", 4),
    #[cfg(feature = "php")]
    (PHP_STR_REPLACE, "", 4),
    #[cfg(feature = "php")]
    (PHP_PREG_MATCH, "", 5),
    #[cfg(feature = "php")]
    (PHP_OPENSSL_ENC, "", 8),
    #[cfg(feature = "php")]
    (PHP_OPENSSL_DEC, "", 7),
    #[cfg(feature = "php")]
    (PHP_STRLEN, "", 1),
    #[cfg(feature = "php")]
    (PHP_COUNT, "", 1),
    #[cfg(feature = "php")]
    (PHP_ARR_GET, "", 2),
    #[cfg(feature = "rust")]
    (RS_IO, "", 2),
    #[cfg(feature = "rust")]
    (RS_FS, "", 4),
    #[cfg(feature = "rust")]
    (RS_ENV, "", 3),
    #[cfg(feature = "rust")]
    (RS_TIME, "", 2),
    #[cfg(feature = "rust")]
    (RS_NET, "", 4),
    #[cfg(feature = "rust")]
    (RS_CRYPTO, "", 3),
    #[cfg(feature = "rust")]
    (RS_PROC, "", 2),
    #[cfg(feature = "rust")]
    (RS_SQLITE, "", 4),
];

const _: () = {
    let mut i = 1;
    while i < STATIC_NAMES.len() {
        assert!(
            STATIC_NAMES[i - 1].0 < STATIC_NAMES[i].0,
            "STATIC_NAMES must be strictly sorted by native id"
        );
        i += 1;
    }
};

/// The spec `name` and `length` of a static/namespace native (Object.*,
/// Reflect.*, Function.prototype.call, …) so it exposes real own `name`/
/// `length` properties like any function. (Proto methods use `proto_method`.)
pub fn static_name_length(id: u16) -> Option<(&'static str, u8)> {
    // Atomics.* methods.
    if (ATOMICS_BASE..ATOMICS_BASE + ATOMICS_METHODS.len() as u16).contains(&id) {
        let (name, len) = ATOMICS_METHODS[(id - ATOMICS_BASE) as usize];
        return Some((name, len));
    }
    // %TypedArray%.prototype method natives.
    if (TA_METHOD_BASE..TA_METHOD_BASE + TA_PROTO_METHODS.len() as u16).contains(&id) {
        let m = TA_PROTO_METHODS[(id - TA_METHOD_BASE) as usize];
        let len: u8 = match m {
            "reverse" | "keys" | "values" | "entries" | "toString" | "@@iterator"
            | "toReversed" | "toLocaleString" => 0,
            "slice" | "subarray" | "copyWithin" | "with" => 2,
            _ => 1,
        };
        let name = if m == "@@iterator" {
            "[Symbol.iterator]"
        } else {
            m
        };
        return Some((name, len));
    }
    // DataView.prototype get*/set* natives (get* length 1, set* length 2).
    if (DV_METHOD_BASE..DV_METHOD_BASE + DV_PROTO_METHODS.len() as u16).contains(&id) {
        let m = DV_PROTO_METHODS[(id - DV_METHOD_BASE) as usize];
        return Some((m, if m.starts_with("set") { 2 } else { 1 }));
    }
    #[cfg(not(feature = "wasm-lite"))]
    {
        // Intl.Locale.prototype subtag getters — accessor functions named "get <prop>".
        if (INTL_LOCALE_GET_BASE..INTL_LOCALE_GET_BASE + LOCALE_ACCESSORS.len() as u16)
            .contains(&id)
        {
            return Some((
                LOCALE_ACCESSOR_GET_NAMES[(id - INTL_LOCALE_GET_BASE) as usize],
                0,
            ));
        }
        // Intl.Locale-info methods: ordinary built-ins named after themselves.
        if (INTL_LOCALE_INFO_BASE..INTL_LOCALE_INFO_BASE + LOCALE_INFO_METHODS.len() as u16)
            .contains(&id)
        {
            return Some((
                LOCALE_INFO_METHODS[(id - INTL_LOCALE_INFO_BASE) as usize],
                0,
            ));
        }
        if id >= INTL_RESOLVED_OPTIONS_BASE && id < INTL_RESOLVED_OPTIONS_BASE + 10 {
            return Some(("resolvedOptions", 0));
        }
        // Temporal.<Type>.prototype method natives: name + length as own properties.
        for (base, methods) in [
            (TEMPORAL_M_BASE, TEMPORAL_DURATION_METHODS),
            (PD_M_BASE, PLAINDATE_METHODS),
            (PT_M_BASE, PLAINTIME_METHODS),
            (PDT_M_BASE, PLAINDATETIME_METHODS),
            (INST_M_BASE, INSTANT_METHODS),
            (PYM_M_BASE, PLAINYEARMONTH_METHODS),
            (PMD_M_BASE, PLAINMONTHDAY_METHODS),
            (ZDT_M_BASE, ZONEDDATETIME_METHODS),
        ] {
            if (base..base + methods.len() as u16).contains(&id) {
                let m = methods[(id - base) as usize];
                let len: u8 = if m == "toPlainDate" && (base == PYM_M_BASE || base == PMD_M_BASE) {
                    1
                } else {
                    match m {
                        "with" | "add" | "subtract" | "until" | "since" | "round" | "equals"
                        | "total" | "withTimeZone" | "withCalendar" | "withPlainDate"
                        | "toZonedDateTime" | "toZonedDateTimeISO" => 1,
                        _ => 0,
                    }
                };
                return Some((m, len));
            }
        }
    }
    let pos = STATIC_NAMES.binary_search_by_key(&id, |e| e.0).ok()?;
    let (_, name, len) = STATIC_NAMES[pos];
    Some((name, len))
}

#[cfg(test)]
mod native_id_tests {
    use super::*;

    /// Two natives with one id are one function, whichever arm of
    /// `call_native` comes first. The ids are read from this file's own text,
    /// so a new constant is checked without being listed here; a new `_BASE`
    /// needs its length added.
    #[test]
    fn native_ids_and_id_ranges_are_distinct() {
        let ranges: [(&str, usize); 19] = [
            ("PROTO_METHOD_BASE", PROTO_METHODS.len()),
            ("MATH_METHOD_BASE", MATH_METHODS.len()),
            ("TA_METHOD_BASE", TA_PROTO_METHODS.len()),
            ("DV_METHOD_BASE", DV_PROTO_METHODS.len()),
            ("TEMPORAL_M_BASE", TEMPORAL_DURATION_METHODS.len()),
            ("PD_M_BASE", PLAINDATE_METHODS.len()),
            ("PT_M_BASE", PLAINTIME_METHODS.len()),
            ("PDT_M_BASE", PLAINDATETIME_METHODS.len()),
            ("INST_M_BASE", INSTANT_METHODS.len()),
            ("PYM_M_BASE", PLAINYEARMONTH_METHODS.len()),
            ("PMD_M_BASE", PLAINMONTHDAY_METHODS.len()),
            ("ZDT_M_BASE", ZONEDDATETIME_METHODS.len()),
            ("TEMPORAL_GETTER_BASE", TEMPORAL_GETTER_FIELDS.len()),
            ("BUFFER_GETTER_BASE", BUFFER_GETTERS.len()),
            ("SAB_GETTER_BASE", SAB_GETTERS.len()),
            ("ATOMICS_BASE", ATOMICS_METHODS.len()),
            ("INTL_LOCALE_GET_BASE", LOCALE_ACCESSORS.len()),
            ("INTL_LOCALE_INFO_BASE", LOCALE_INFO_METHODS.len()),
            ("INTL_RESOLVED_OPTIONS_BASE", 10),
        ];
        let mut owner = std::collections::BTreeMap::new();
        let mut bases = 0;
        for line in include_str!("native.rs").lines() {
            let Some((name, value)) = line
                .strip_prefix("pub const ")
                .and_then(|rest| rest.split_once(": u16 = "))
            else {
                continue;
            };
            let (value, _comment) = value.split_once(';').expect(name);
            // Another name for one id of `PROTO_METHOD_BASE`'s range, which the
            // table itself gives (a name it lacks does not compile).
            if value.starts_with("const_proto_method_id(") {
                continue;
            }
            let first: u16 = value.parse().expect(name);
            let len = if name.ends_with("_BASE") {
                bases += 1;
                ranges.iter().find(|(base, _)| *base == name).expect(name).1
            } else {
                1
            };
            for id in first..first + len as u16 {
                if let Some(other) = owner.insert(id, name) {
                    panic!("native id {id} belongs to both {other} and {name}");
                }
            }
        }
        assert_eq!(bases, ranges.len());
        assert!(owner.len() > 500, "only {} ids found", owner.len());
    }
}
