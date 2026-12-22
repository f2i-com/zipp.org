// Every static method and most constructors are replaced before anything of the
// Node layer is used; what it gives is still Node's (node_patched_globals.txt).
const log = console.log.bind(console);
const saved = { Object, Array, String, Number, Math, JSON, Reflect, Symbol, Promise, Date, Map, Set, WeakMap, WeakSet, WeakRef, ArrayBuffer, Uint8Array, DataView, Error, TypeError, RangeError, RegExp, TextDecoder, TextEncoder, BigInt, Boolean, Proxy };
const getOwnPropertyNames = Object.getOwnPropertyNames, getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
const undo = [];
const fail = (what) => function () { throw new saved.Error("used the program's " + what); };
for (const [holder, names] of [["Object"], ["Array"], ["String"], ["Number"], ["Math"], ["JSON"], ["Reflect"], ["Symbol"], ["Promise"], ["Date"], ["ArrayBuffer"], ["Uint8Array"], ["Error"]].map(([h]) => [h, getOwnPropertyNames(saved[h])]))
  for (const name of names) {
    const d = getOwnPropertyDescriptor(saved[holder], name);
    if (typeof d.value !== "function" || !d.writable || name === "constructor" || name === "prepareStackTrace" || name === "captureStackTrace") continue;
    undo.push([saved[holder], name, d.value]);
    saved[holder][name] = fail(holder + "." + name);
  }
undo.push([Uint8Array, "from", undefined]);
Uint8Array.from = fail("Uint8Array.from");
for (const name of ["Map", "Set", "WeakMap", "WeakSet", "WeakRef", "Uint8Array", "DataView", "ArrayBuffer", "TextDecoder", "TextEncoder", "RegExp", "Promise", "Proxy", "String", "Number", "Boolean", "Date", "Error", "TypeError", "RangeError", "Object", "Array", "Symbol", "Math", "JSON", "Reflect", "parseInt", "parseFloat", "encodeURI", "encodeURIComponent", "decodeURIComponent"]) {
  undo.push([globalThis, name, globalThis[name]]);
  globalThis[name] = fail(name);
}
const out = [];
const t = (name, f) => { try { out[out.length] = name + ": " + f(); } catch (e) { out[out.length] = name + " threw " + e.message; } };
t("atob", () => atob("YWJj"));
t("btoa", () => btoa("abc"));
t("buffer", () => Buffer.from("616263", "hex").toString() + Buffer.from("YWJj", "base64").toString("latin1") + Buffer.concat([Buffer.from("x"), Buffer.alloc(2, "y")]).toString("base64"));
t("buffer2", () => { const b = Buffer.from([1, 2, 3]); return b.readUInt16BE(1) + "," + b.indexOf(3) + "," + b.equals(Buffer.from(b)) + "," + b.slice(1).length + "," + b.toJSON().data.length; });
t("url", () => { const u = new URL("https://user@EXAMPLE.com:443/a/../b?x=1&y=\u00e9#z"); u.searchParams.append("k", "v w"); return u.href; });
t("params", () => new URLSearchParams("a=1&b=2&a=3").getAll("a").length);
t("idna", () => new URL("https://b\u00fccher.example/").host);
t("event", () => { const e = new EventTarget(); let n = 0; e.addEventListener("x", () => n++, { once: true }); e.dispatchEvent(new Event("x")); e.dispatchEvent(new Event("x")); return n; });
t("abort", () => { const c = new AbortController(); let r = ""; c.signal.addEventListener("abort", () => { r = c.signal.reason.name; }); c.abort(); return r; });
t("clone", () => { const c = structuredClone({ a: [1, { b: 2 }], u: new saved.Uint8Array([7]), m: new saved.Map([[1, new saved.Set([2])]]), e: new saved.RangeError("r") }); return c.a[1].b + c.u[0] + "," + c.m.get(1).has(2) + "," + c.e.message; });
t("path", () => require("path").posix.join("a", "..", "b", "c.txt"));
t("events", () => { const E = require("events"); const e = new E(); let s = ""; e.on("a", (x) => { s += x; }); e.once("a", (x) => { s += x + x; }); e.emit("a", "p"); e.emit("a", "q"); return s; });
t("util", () => { const u = require("util"); return u.format("%s-%d-%j", "a", 5, { z: 1 }) + u.isDeepStrictEqual({ a: [1] }, { a: [1] }) + u.types.isUint8Array(new saved.Uint8Array(1)); });
t("assert", () => { try { require("assert").strictEqual(1, 2); } catch (e) { return e.code; } });
t("crypto", () => require("crypto").createHash("sha256").update("abc").digest("hex").slice(0, 16) + require("crypto").createHash("md5").update("abc").digest("base64"));
t("fileurl", () => require("url").pathToFileURL("/a b").href.endsWith("/a%20b"));
t("os", () => typeof require("os").platform());
t("decoder", () => { const { StringDecoder } = require("string_decoder"); const d = new StringDecoder("utf8"); return d.write(Buffer.from([0xe2, 0x82])) + d.write(Buffer.from([0xac])); });
t("fs", () => require("fs").existsSync("/no/such/file") + "," + (() => { try { require("fs").readFileSync("/no/such/file"); } catch (e) { return e.code; } })());
t("process", () => typeof process.version + process.argv.length + typeof process.hrtime.bigint());
let order = "";
const { Readable, Transform, pipeline } = require("stream");
const up = new Transform({ transform(c, e, cb) { cb(null, c.toString().toUpperCase()); } });
let text = "";
up.on("data", (c) => { text += c; });
pipeline(Readable.from(["ab", "cd"]), up, (e) => { order += "piped" + (e ? e.message : "") + ";"; });
process.nextTick(() => { order += "tick;"; });
queueMicrotask(() => { order += "micro;"; });
setImmediate(() => { order += "immediate;"; });
setTimeout((a) => {
  for (let i = undo.length - 1; i >= 0; i--) { const [o, k, v] = undo[i]; if (v === undefined) delete o[k]; else o[k] = v; }
  log(out.join("\n"));
  log("timer " + a, text, order);
}, 60, "arg");
