// Buffer, atob and btoa against Node's, whose output is node_buffer.txt.
const web = (n, f) => { try { console.log(n, JSON.stringify(f())); } catch (e) { console.log(n, e.name, e.code, e.message, e instanceof DOMException); } };
for (const s of ["YWJj", "YWI=", "YWI", "YQ==", "YQ=", "Y===", "Y", "YW=j", "YWJj=", "YWJj====", "=", "====", "", " Y\tW\nJ\fj\r", "Y\u000bWJj", "YW-_", "YW+/", "YW\u00e9j", "YW\u0100j", "YR==", "YW Jj Z A = =", "YWJjZ"]) web("atob " + JSON.stringify(s), () => atob(s));
web("atob none", () => atob());
web("atob others", () => [atob(null), atob(12), atob({ toString: () => "YWJj" })]);
web("btoa none", () => btoa());
web("btoa", () => [btoa(""), btoa("a"), btoa("\u00ff\u0080"), btoa(undefined), btoa(12)]);
web("btoa wide", () => btoa("a\u0100"));
for (const s of ["YWJj", "YW=Jj", "YW JjZ", "YQ==YQ==", "Y", "-_+/", "Y!W#J$j", "=YWJj", "\u0159WJj", "YWJ\ud800"]) console.log("base64", JSON.stringify(s), Buffer.from(s, "base64").toString("hex"), Buffer.from(s, "base64url").length, Buffer.byteLength(s, "base64"));
for (const s of ["6162", "616", "61zz62", "0x61", "A\u0141", "FFfe"]) console.log("hex", JSON.stringify(s), Buffer.from(s, "hex").toString("hex"), Buffer.byteLength(s, "hex"));
const show = (n, f) => { let r; try { r = f(); r = Buffer.isBuffer(r) ? "<" + r.toString("hex") + ">" : typeof r === "string" ? JSON.stringify(r) : String(r); } catch (e) { r = "threw " + e.name + " " + e.code; } console.log(n, r); };
show("u16", () => Buffer.from(new Uint16Array([5000, 1, 256])));
show("f64", () => Buffer.from(new Float64Array([1.7, -1, 300])));
show("dv", () => Buffer.from(new DataView(new ArrayBuffer(3))));
show("clamped", () => Buffer.from(new Uint8ClampedArray([300, 2])));
show("ab", () => { const a = new ArrayBuffer(4); const b = Buffer.from(a, 1, 2); b[0] = 7; return new Uint8Array(a) + "/" + b.length; });
show("ab nan", () => Buffer.from(new ArrayBuffer(4), "x").length);
show("ab range", () => Buffer.from(new ArrayBuffer(4), 5));
show("ab len", () => Buffer.from(new ArrayBuffer(4), 1, 9));
show("num", () => Buffer.from(5));
show("null", () => Buffer.from(null));
show("arraylike", () => Buffer.from({ length: 2, 0: 1, 1: "300" }));
show("json", () => Buffer.from(JSON.parse(JSON.stringify(Buffer.from("hi")))));
show("String obj", () => Buffer.from(new String("hey")));
show("prim", () => Buffer.from({ [Symbol.toPrimitive]() { return "tp"; } }));
show("badenc", () => Buffer.from("x", "nope"));
show("nullenc", () => Buffer.from("x", null));
show("emptyenc", () => Buffer.from("x", ""));
show("write1", () => { const b = Buffer.alloc(4); return b.write("a\u00e9\u20ac") + "/" + b.toString("hex"); });
show("write2", () => { const b = Buffer.alloc(3); return b.write("abc", 1) + "/" + b.toString("hex"); });
show("write3", () => { const b = Buffer.alloc(5); return b.write("abc", 0, "utf16le") + "/" + b.toString("hex"); });
show("write4", () => { const b = Buffer.alloc(5); return b.write("YWJjZGVmZw", 1, 3, "base64") + "/" + b.toString("hex"); });
show("write5", () => { const b = Buffer.alloc(3); return b.write("\u{1F600}") + "/" + b.toString("hex"); });
show("write oob", () => Buffer.alloc(3).write("a", 4));
show("write num", () => Buffer.alloc(3).write(5));
show("fill1", () => Buffer.alloc(5, "abc")); show("fill2", () => Buffer.alloc(5, "YWI=", "base64")); show("fill3", () => Buffer.alloc(5, 257)); show("fill4", () => Buffer.alloc(4, ""));
show("fill5", () => Buffer.alloc(4).fill("zz", "hex")); show("fill6", () => Buffer.alloc(4).fill(Buffer.from([1, 2]))); show("fill7", () => Buffer.alloc(4).fill("\u00e9"));
show("alloc -1", () => Buffer.alloc(-1)); show("alloc str", () => Buffer.alloc("5"));
show("concat", () => Buffer.concat([Buffer.from("ab"), new Uint8Array([1, 2])], 3)); show("concat pad", () => Buffer.concat([Buffer.from("ab")], 4)); show("concat empty", () => Buffer.concat([])); show("concat bad", () => Buffer.concat("x"));
show("toString", () => Buffer.from("hello").toString("latin1", 1, 3)); show("toString neg", () => Buffer.from("hello").toString("utf8", -3, 2)); show("toString nan", () => Buffer.from("hello").toString("utf8", "1", "3")); show("toString end", () => Buffer.from("hello").toString(undefined, 1)); show("toString big", () => Buffer.from("hello").toString("utf8", 0, 99)); show("toString bad", () => Buffer.from("x").toString("nope")); show("toString bad empty", () => Buffer.alloc(0).toString("nope"));
show("bl", () => [Buffer.byteLength(new ArrayBuffer(3)), Buffer.byteLength(new Uint16Array(3)), Buffer.byteLength("h\u00e9"), Buffer.byteLength("x", "nope"), Buffer.byteLength("YQ==", "base64"), Buffer.byteLength("\ud800")]); show("bl num", () => Buffer.byteLength(5));
show("isEnc", () => ["utf8", "UTF-8", "ucs2", "", "nope", null, 5, "binary"].map((e) => Buffer.isEncoding(e)));
show("idx", () => { const b = Buffer.from("abcabc"); return [b.indexOf("c"), b.indexOf("c", 3), b.indexOf("c", -1), b.indexOf(""), b.indexOf("", 9), b.indexOf(99), b.indexOf(Buffer.from("bc"), 2), b.lastIndexOf("abc"), b.lastIndexOf("c", -2), b.indexOf("Yg==", 0, "base64"), b.includes("cab"), b.indexOf("z"), b.indexOf(99.9), b.indexOf(355), b.lastIndexOf(""), b.lastIndexOf("a", 0)]; });
show("cmp", () => { const a = Buffer.from("abc"), b = Buffer.from("abd"); return [a.compare(b), b.compare(a), a.compare(a), Buffer.compare(a, b), a.equals(b), a.equals(new Uint8Array([97, 98, 99])), a.compare(b, 0, 2, 0, 2)]; });
show("copy", () => { const a = Buffer.from("abcdef"), b = Buffer.alloc(4); return [a.copy(b, 1, 2), b.toString("hex"), a.copy(b, 0, 5), a.copy(b, 9), a.copy(a, 2), a.toString()]; });
show("slice", () => { const a = Buffer.from("abcdef"); const s = a.slice(-3, -1); s[0] = 65; return [s, a, a.subarray(2).length, a.slice(4, 2).length, Buffer.isBuffer(a.subarray(1))]; });
show("rw", () => { const b = Buffer.alloc(16); b.writeUInt32LE(0xdeadbeef, 0); b.writeInt16BE(-2, 4); b.writeDoubleLE(1.5, 8); return [b.toString("hex"), b.readUInt32BE(0), b.readInt16BE(4), b.readDoubleLE(8), b.readInt8(5), b.readUInt8(5), b.readFloatBE(8), b.readBigUInt64LE(8)]; });
show("rwoob", () => Buffer.alloc(2).readUInt32LE(0)); show("rwval", () => Buffer.alloc(2).writeUInt8(300, 0)); show("uintle", () => { const b = Buffer.alloc(6); return [b.writeUIntBE(0x123456, 0, 3), b.writeIntLE(-5, 3, 3), b.toString("hex"), b.readUIntBE(0, 3), b.readIntLE(3, 3)]; });
show("swap", () => [Buffer.from([1, 2, 3, 4]).swap16().toString("hex"), Buffer.from([1, 2, 3, 4]).swap32().toString("hex"), Buffer.from([1, 2, 3, 4, 5, 6, 7, 8]).swap64().toString("hex")]); show("swap bad", () => Buffer.alloc(3).swap16());
show("iter", () => [[...Buffer.from("ab").entries()].join("|"), [...Buffer.from("ab")].join(), Buffer.of(1, 2, 300).toString("hex")]);
show("inspect", () => require("util").inspect(Buffer.from("abc"))); show("json2", () => JSON.stringify(Buffer.from("ab"))); show("ctor", () => new Buffer("ab").toString() + Buffer("ab").toString() + Buffer(2).length);
show("isUtf8", () => { const b = require("buffer"); return [b.isUtf8(Buffer.from([0xc3])), b.isUtf8(Buffer.from("\u00e9")), b.isAscii(Buffer.from([200])), b.isAscii(Buffer.from("a"))]; });
const msg = (n, f) => { try { console.log(n, String(f())); } catch (e) { console.log(n, e.name, e.code, e.message, String(e)); } };
const b8 = Buffer.alloc(8), b2 = Buffer.alloc(2);
msg("m1", () => b2.readUInt32LE(0)); msg("m2", () => b8.readUInt32LE(5)); msg("m3", () => b8.readUInt32LE(-1)); msg("m4", () => b8.readUInt32LE(1.5)); msg("m5", () => b8.readUInt32LE("1")); msg("m6", () => b8.readDoubleLE(1)); msg("m7", () => b8.readUIntBE(0, 7)); msg("m8", () => b8.readUIntBE(0)); msg("m9", () => b8.readUIntBE(undefined, 3)); msg("m10", () => b8.readIntLE(6, 3));
msg("w1", () => b8.writeUInt8(256)); msg("w2", () => b8.writeInt8(-129)); msg("w3", () => b8.writeUInt16LE(70000)); msg("w4", () => b8.writeUInt32LE(2 ** 32)); msg("w5", () => b8.writeInt32BE(2 ** 31)); msg("w6", () => b8.writeUIntLE(2 ** 40, 0, 5)); msg("w7", () => b8.writeIntBE(-(2 ** 47) - 1, 0, 6)); msg("w8", () => b8.writeBigInt64LE(2n ** 63n)); msg("w9", () => b8.writeBigUInt64BE(-1n)); msg("w10", () => b8.writeUInt32LE("abc")); msg("w11", () => b8.writeUIntBE(-1, 0, 3)); msg("w12", () => b8.writeUInt16BE(1, 7)); msg("w13", () => b8.writeDoubleBE(1, 3)); msg("w14", () => b8.writeInt16LE(1.9) + b8.toString("hex")); msg("w15", () => b8.writeIntLE(-1.5, 0, 3) + b8.toString("hex")); msg("w16", () => b8.writeBigInt64LE(-5n) + b8.toString("hex") + b8.readBigInt64LE() + b8.readBigUint64LE()); msg("w17", () => b8.writeUInt8(1, 9)); msg("w18", () => b8.writeUInt32BE(1, "0"));
msg("e1", () => Buffer.from(5)); msg("e2", () => Buffer.from({})); msg("e3", () => Buffer.from(() => 1)); msg("e4", () => Buffer.from(Symbol("a"))); msg("e5", () => Buffer.from(undefined)); msg("e6", () => Buffer.from(5n)); msg("e7", () => Buffer.from(Object.create(null))); msg("e8", () => Buffer.alloc(-1)); msg("e9", () => Buffer.alloc("5")); msg("e10", () => Buffer.alloc(2 ** 60)); msg("e11", () => Buffer.alloc(NaN)); msg("e12", () => Buffer.concat("x")); msg("e13", () => Buffer.concat([1])); msg("e14", () => Buffer.concat([], -1)); msg("e15", () => b8.write(5)); msg("e16", () => b8.write("a", 9)); msg("e17", () => b8.write("a", 0, 9)); msg("e18", () => b8.write("a", "zz")); msg("e19", () => b8.fill("a", 9)); msg("e20", () => b8.fill("a", 0, 9)); msg("e21", () => b8.fill("a", "nope")); msg("e22", () => b8.fill("zz", "hex")); msg("e23", () => b8.fill("a", 0, 8, 5)); msg("e24", () => b8.equals("x")); msg("e25", () => b8.compare("x")); msg("e26", () => b8.compare(b8, 0, 9)); msg("e27", () => b8.indexOf({})); msg("e28", () => b8.indexOf("a", 0, "nope")); msg("e29", () => b8.copy("x")); msg("e30", () => b8.copy(b8, -1)); msg("e31", () => b8.copy(b8, 0, 9)); msg("e32", () => b8.copy(b8, 0, 0, -1)); msg("e33", () => Buffer.byteLength(5)); msg("e34", () => Buffer.compare("a", b8)); msg("e35", () => Buffer.from("a", "nope")); msg("e36", () => b8.toString("nope")); msg("e37", () => b8.toString(null)); msg("e38", () => Buffer.alloc(3).swap32()); msg("e39", () => Buffer.from(new ArrayBuffer(2), 3)); msg("e40", () => Buffer.from(new ArrayBuffer(2), 0, 3)); msg("e41", () => new Buffer(5, "hex"));
msg("s1", () => { const b = Buffer.from("abcdef"); return [b.slice(1.7), b.slice("2", "4"), b.slice(-2), b.slice(NaN), b.slice(9), b.slice(0, -9), b.slice(undefined, null), b.subarray(2, 4).buffer === b.buffer, b.map((x) => x + 1), b.filter((x) => x > 99), b.map((x) => x) instanceof Buffer].join("|"); });
msg("s2", () => { class My extends Buffer {} const m = new My(3); return [m instanceof My, m instanceof Buffer, m.length, Object.keys(m).length, Buffer.name, Buffer.length, Object.getPrototypeOf(Buffer) === Uint8Array, Buffer.prototype.constructor === Buffer, Object.prototype.toString.call(m), Buffer.isBuffer(new Uint8Array(1)), Buffer[Symbol.species].name].join(); });
msg("s3", () => { const b = Buffer.from("aXbXcX"); return [b.lastIndexOf("X"), b.lastIndexOf("X", 4), b.lastIndexOf("X", -2), b.lastIndexOf("X", -9), b.lastIndexOf("Xc"), b.lastIndexOf("zz"), b.lastIndexOf("X", NaN), b.lastIndexOf("X", undefined), b.lastIndexOf("X", null), b.lastIndexOf("X", {}), b.indexOf("X", 2.9), b.indexOf("X", "utf8"), b.indexOf("5858", 0, "hex"), b.indexOf(new Uint8Array(0), 3), b.lastIndexOf(new Uint8Array(0), -7), b.indexOf(88, -1), b.indexOf("aXbXcXd")].join(); });
msg("s4", () => { const b = Buffer.from("\u0100a\u0001b\u6101", "utf16le"); return [b.toString("hex"), b.indexOf("a", 0, "ucs2"), b.indexOf("\u6100", 0, "ucs2"), b.lastIndexOf("a", undefined, "ucs2"), b.indexOf("b", 3, "ucs2"), b.lastIndexOf("a", 3, "ucs2"), b.indexOf(97, 0, "ucs2")].join(); });
msg("s5", () => { const a = Buffer.alloc(10, "abc"); a.fill("xyz", 3, 8); const d = Buffer.alloc(9); d.fill("\u00e9", 1, 6, "latin1"); const e = Buffer.alloc(7); e.fill("\u20ac", 1); const f = Buffer.alloc(5, true), g = Buffer.alloc(3).fill(null), h = Buffer.alloc(3, 1.9), i = Buffer.alloc(3).fill(-1), j = Buffer.alloc(6).fill(new Uint16Array([258])); return [a, d.toString("hex"), e.toString("hex"), ...[f, g, h, i, j].map((x) => x.toString("hex"))].join(); });
msg("s6", () => { const b = Buffer.alloc(6); return [b.write("\u20ac\u20ac\u20ac"), b.write("ab\u20ac", 3), b.write("ab", 1, 1), b.write("abcd", 2, "hex"), b.write("q", undefined, 1), b.toString("hex"), b.utf8Write("zz", 1, 1), b.latin1Slice(0, 3), b.hexSlice(), b.base64Slice(1)].join(); });
msg("s7", () => { const s = []; const b = Buffer.from("abc"); for (const k in b) s.push(k); return s.slice(0, 3).join() + s.includes("readUInt8") + s.includes("parent") + s.includes("constructor"); });
msg("s8", () => [Buffer.copyBytesFrom(new Uint16Array([1, 2, 3]), 1).toString("hex"), Buffer.copyBytesFrom(new Uint16Array([1, 2, 3]), 0, 1).toString("hex"), Buffer.from({ type: "Buffer", data: [1, 2] }).length, Buffer.from(new Date(0).toISOString()).length, Buffer.from({ length: "3" }).length, Buffer.from({ length: -1 }).length, Buffer.from([1.9, -1, "7", null, NaN]).toString("hex")].join());
msg("s9", () => { const { INSPECT_MAX_BYTES } = require("buffer"); const u = require("util"); return [u.inspect(Buffer.alloc(0)), u.inspect(Buffer.alloc(51)).slice(-20), u.inspect(Buffer.alloc(53)).slice(-20)].join("|"); });
msg("s10", () => { const b = Buffer.alloc(40); let o = 0; o = b.writeUIntLE(0x123456789a, o, 5); o = b.writeUIntBE(0x123456789abc, o, 6); o = b.writeIntLE(-0x123456789a, o, 5); o = b.writeIntBE(-2, o, 6); o = b.writeFloatBE(1.1, o); o = b.writeFloatLE(-1.1, o); return [o, b.toString("hex"), b.readUIntLE(0, 5), b.readUIntBE(5, 6), b.readIntLE(11, 5), b.readIntBE(16, 6), b.readFloatBE(22), b.readFloatLE(26), b.readIntLE(0, 4), b.readIntBE(5, 4)].join(); });
// Every encoding both ways, atob and btoa, on made-up strings and bytes: one
// hash of all results.
let seed = 12345; const rnd = (n) => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0) % n;
const A = "YWJjZGVm+/-_ \n!=.\u00e9\u0100\u0141\u013d\ud800\udc00\u{1F600}", T = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
let h = 0; const mix = (v) => { const s = String(v); for (let i = 0; i < s.length; i++) h = (Math.imul(h, 31) + s.charCodeAt(i)) >>> 0; };
const encs = ["utf8", "hex", "base64", "base64url", "latin1", "ascii", "utf16le", "ucs2", "binary", "UTF-8", "Base64"];
for (let n = 0; n < 1000; n++) {
  let s = ""; const L = rnd(n % 50 === 0 ? 3000 : 30); for (let i = 0; i < L; i++) s += rnd(4) ? T[rnd(62)] : A[rnd(A.length)];
  if (n % 3 === 0) { s = ""; for (let i = 0; i < L; i++) s += "0123456789abcdefABCDEF"[rnd(22)]; if (rnd(3) === 0) s += "zz12"; }
  const enc = encs[rnd(encs.length)];
  const b = Buffer.from(s, enc); mix(b.length); for (let i = 0; i < b.length; i++) mix(b[i]);
  if (!/utf-?8/i.test(enc)) mix(Buffer.byteLength(s, enc)); else mix(Buffer.byteLength(s));
  const raw = Buffer.alloc(L); for (let i = 0; i < L; i++) raw[i] = rnd(256);
  const from = rnd(L + 1), to = rnd(L + 2);
  mix(raw.toString(enc)); mix(raw.toString(enc, from, to));
  try { mix(atob(s)); } catch (e) { mix(e.name + e.code + e.message); }
  try { mix(btoa(s)); } catch (e) { mix(e.name + e.code + e.message); }
}
console.log(h);

// btoa and atob in compiled code: strings as they are, everything else by ToString.
{
  const line = (f) => { try { return String(f()); } catch (e) { return e.name; } };
  const bt = (s) => btoa(s), at = (s) => atob(s); for (let i = 0; i < 2000; i++) at(bt('s' + i));
  for (const s of ['', 'a', 'ab', 'abc', 'hello world', '\xff\x00\xfe', 5, null, undefined, true, ['x'], { toString: () => 'ts' }]) console.log(line(() => bt(s)), line(() => at(bt(s)) === String(s))); 
  console.log(line(() => btoa()), line(() => atob()), line(() => bt('日')), line(() => at('a')), line(() => at('a*b=')), line(() => at(' YQ = = ')), line(() => bt(Symbol())), btoa.length, atob.length, line(() => btoa('a', 1)), line(() => btoa('ro'.repeat(9) + 'pe')));
}
