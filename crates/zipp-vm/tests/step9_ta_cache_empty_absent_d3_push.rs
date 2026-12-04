//! Step 9 optimizations:
//! - 9A: Zero-FFI `Vm::ta_read_cache` (128-slot `#[repr(C)]`) probed directly
//!   by `<stub:keyed_get>`, `<stub:ta_fill_cache>`, `emit_ta_pin_snapshot_cached`,
//!   `emit_refetch_ta`, and `emit_refetch_ta_partition` (`ZIPP_NO_TA_READ_CACHE_JIT`)
//! - 9B: Admit `shape::EMPTY` (`{}`) to `keyed_slot_memo`, `shape_prop_memo`, and
//!   `SHAPE_PAIR_ABSENT_SLOT` absent-property caches (`ZIPP_NO_EMPTY_SHAPE_ABSENT`)
//! - 9C: `CommitTailMut` D3 admission of 1-arg captured `Array.prototype.push`
//!   (`ZIPP_NO_D3_CAPTURED_PUSH`)
//!
//! Expected outputs are Node 24's exact lines across default, eager JIT,
//! no-JIT, no-Tier-O, no-D3, deopt-every-3, nursery-verify, GC-stress, and
//! every individual off-switch.

const PROGRAM: &str = r##"
// 1. 9A: All 9 numeric TypedArray kinds (incl. -0, NaN, Uint32 > 2^31-1, OOB,
//    negative keys, non-zero byteOffset, 0-length), D3 ta_fill CRC32 loop,
//    non-ta_fill keyed_get TA reads, multi-layer region pins (>30 views),
//    region_mem post-call refetch, detach/transfer/resize/SAB/immutable/BigInt.
function testTaKindsAndFill() {
  const buf = new ArrayBuffer(128);
  const i8 = new Int8Array(buf, 8, 8);
  const u8 = new Uint8Array(buf, 8, 8);
  const u8c = new Uint8ClampedArray(buf, 8, 8);
  const i16 = new Int16Array(buf, 8, 8);
  const u16 = new Uint16Array(buf, 8, 8);
  const i32 = new Int32Array(buf, 8, 8);
  const u32 = new Uint32Array(buf, 8, 8);
  const f32 = new Float32Array(buf, 16, 8);
  const f64 = new Float64Array(buf, 64, 8);
  for (let i = 0; i < 8; i++) {
    i8[i] = (i - 4) * 30;
    f32[i] = i === 0 ? -0 : i === 1 ? NaN : (i - 3) * 1.5;
    f64[i] = i === 0 ? -0 : i === 1 ? NaN : (i - 3) * 2.25;
  }
  u32[0] = 0xffffffff;
  u32[1] = 0x80000001;
  u32[2] = 42;
  const zeroLen = new Uint8Array(buf, 16, 0);

  // Polymorphic TA read helper (hits <stub:keyed_get> try_int_ta & <stub:ta_fill_cache>)
  function readElem(ta, idx) {
    return ta[idx];
  }
  let acc = 0;
  let negZeroCount = 0;
  let nanCount = 0;
  let undefCount = 0;
  const all = [i8, u8, u8c, i16, u16, i32, u32, f32, f64, zeroLen];
  for (let rep = 0; rep < 300; rep++) {
    for (let k = 0; k < all.length; k++) {
      const ta = all[k];
      for (let j = 0; j < 10; j++) {
        const v = readElem(ta, j);
        if (v === undefined) {
          undefCount++;
        } else if (Number.isNaN(v)) {
          nanCount++;
        } else {
          if (Object.is(v, -0)) negZeroCount++;
          acc += v;
        }
      }
      if (readElem(ta, -1) === undefined) undefCount++;
    }
  }

  // Tight D3 CRC32-style Uint32Array loop (exercises <stub:ta_fill_cache>)
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    table[i] = c >>> 0;
  }
  const bytes = new Uint8Array(64);
  for (let i = 0; i < 64; i++) bytes[i] = (i * 17 + 3) & 255;
  function crcUpdate(crc, data, tbl) {
    let c = crc ^ 0xffffffff;
    for (let i = 0; i < data.length; i++) {
      c = tbl[(c ^ data[i]) & 0xff] ^ (c >>> 8);
    }
    return (c ^ 0xffffffff) >>> 0;
  }
  let crc = 0;
  for (let r = 0; r < 200; r++) crc = crcUpdate(crc, bytes, table);

  // Multi-layer region calls alternating across 36 Float32Arrays (thrashing 1-entry TaPinCache)
  // AND region_mem loop with a JS call inside the loop (exercises emit_refetch_ta).
  const layers = [];
  for (let l = 0; l < 36; l++) {
    const w = new Float32Array(16);
    for (let i = 0; i < 16; i++) w[i] = ((l + 1) * (i + 1)) * 0.125;
    layers.push(w);
  }
  const out = new Float32Array(16);
  function affine(x, w, dst) {
    let s = 0;
    for (let i = 0; i < 16; i++) {
      const v = x[i] * w[i];
      dst[i] = v;
      s += v;
    }
    return s;
  }
  function noop(x) { return x; }
  function regionWithCall(a, b) {
    let s = 0;
    for (let i = 0; i < 16; i++) {
      s += a[i] + noop(b[i]);
    }
    return s;
  }
  let nnSum = 0;
  for (let r = 0; r < 40; r++) {
    for (let l = 0; l < 36; l++) {
      nnSum += affine(layers[l], layers[(l + 7) % 36], out);
      if ((l & 3) === 0) nnSum += regionWithCall(layers[l], out);
    }
  }

  // OOB TA index must ignore Object.prototype[999]
  Object.prototype[999] = "evil";
  let oobProtoOk = 0;
  for (let r = 0; r < 100; r++) {
    if (readElem(u32, 999) === undefined) oobProtoOk++;
  }
  delete Object.prototype[999];

  // Detach via transfer() invalidates ta_read_cache + stack ta_record + region pin
  const dBuf = new ArrayBuffer(16);
  const dView = new Int32Array(dBuf);
  dView[0] = 111;
  dView[1] = 222;
  let beforeDetach = 0;
  for (let r = 0; r < 100; r++) beforeDetach += readElem(dView, 0) + readElem(dView, 1);
  const moved = dBuf.transfer();
  const afterDetach = String(readElem(dView, 0)) + "," + String(readElem(dView, 1)) + "," + new Int32Array(moved)[1];

  // Resizable ArrayBuffer shrink & grow (must never serve stale cache)
  const rBuf = new ArrayBuffer(16, { maxByteLength: 64 });
  const rFixed = new Int32Array(rBuf, 0, 4);
  const rTrack = new Int32Array(rBuf);
  rFixed[0] = 10; rFixed[3] = 40;
  let rBefore = 0;
  for (let r = 0; r < 80; r++) rBefore += readElem(rFixed, 3) + readElem(rTrack, 3);
  rBuf.resize(8); // shrinks below rFixed length -> OOB!
  const rShrunk = String(readElem(rFixed, 0)) + "," + String(readElem(rTrack, 1)) + "," + String(readElem(rTrack, 3));
  rBuf.resize(24);
  rTrack[5] = 99;
  const rGrown = String(readElem(rFixed, 0)) + "," + String(readElem(rTrack, 5));

  // BigInt64Array must cleanly bypass numeric ta_read_cache
  const bi = new BigInt64Array([10n, -20n, 3000000000000n]);
  let biSum = 0n;
  for (let r = 0; r < 80; r++) biSum += readElem(bi, 0) + readElem(bi, 1) + readElem(bi, 2);

  // SharedArrayBuffer view
  let sabRes = 0;
  if (typeof SharedArrayBuffer === "function") {
    const sb = new SharedArrayBuffer(16);
    const sv = new Int32Array(sb);
    sv[0] = 5; sv[1] = 7;
    for (let r = 0; r < 80; r++) sabRes += readElem(sv, 0) + readElem(sv, 1);
  }

  console.log(
    "ta",
    Math.round(acc),
    negZeroCount,
    nanCount,
    undefCount,
    crc,
    Math.round(nnSum),
    oobProtoOk,
    beforeDetach,
    afterDetach,
    rBefore,
    rShrunk,
    rGrown,
    biSum.toString(),
    sabRes
  );
}

// 2. 9B: shape::EMPTY ({}) absent-property caches (keyed_slot_memo, shape_prop_memo, SHAPE_PAIR_ABSENT_SLOT)
function testEmptyShapeAbsent() {
  function propGet(o, k) {
    return o[k];
  }
  function propHas(o, k) {
    return k in o;
  }
  function staticGet(o) {
    return o.role ?? o.ariaHidden ?? "none";
  }

  // Warm {} (default proto) and Object.create(null) on keyed get, keyed has, and static get
  const keys = ["role", "ariaHidden", "colSpan", "id", "className"];
  let undefs = 0;
  let falses = 0;
  let nones = 0;
  for (let i = 0; i < 600; i++) {
    const empty = {};
    const nullObj = Object.create(null);
    const k = keys[i % keys.length];
    if (propGet(empty, k) === undefined) undefs++;
    if (propGet(nullObj, k) === undefined) undefs++;
    if (!propHas(empty, k)) falses++;
    if (!propHas(nullObj, k)) falses++;
    if (staticGet(empty) === "none") nones++;
    if (staticGet(nullObj) === "none") nones++;
  }

  // Interleave with empty own shape + custom ES5 prototype (MUST return proto value!)
  const customProto = { role: "button", ariaHidden: "true", id: "p-id" };
  const classProtoHits = [];
  class EmptySub {
    get role() { return "cls-getter"; }
    ariaHidden() { return "cls-fn"; }
  }
  let es5Hits = 0;
  let clsHits = 0;
  for (let i = 0; i < 200; i++) {
    const es5 = Object.create(customProto);
    const cls = new EmptySub();
    if (propGet(es5, "role") === "button" && propHas(es5, "role") && staticGet(es5) === "button") es5Hits++;
    if (propGet(cls, "role") === "cls-getter" && propHas(cls, "role") && staticGet(cls) === "cls-getter") clsHits++;
    // Verify adding a property to a previously empty {} transitions shape immediately
    const mut = {};
    const before = propGet(mut, "role");
    mut.role = "added";
    const after = propGet(mut, "role");
    if (before === undefined && after === "added" && staticGet(mut) === "added") {
      if (i === 0) classProtoHits.push(after);
    } else {
      classProtoHits.push("BAD");
    }
  }

  // Special Object.prototype keys on {} vs Object.create(null)
  const e0 = {};
  const n0 = Object.create(null);
  const special = [
    typeof propGet(e0, "toString"),
    typeof propGet(n0, "toString"),
    propHas(e0, "constructor"),
    propHas(n0, "constructor"),
    propGet(e0, "__proto__") === Object.prototype,
    propGet(n0, "__proto__") === undefined,
  ].join(",");

  // Mutate Object.prototype after warming {} absent caches — must immediately invalidate!
  const beforeProto = propGet({}, "lateProp") + "|" + staticGet({});
  Object.prototype.lateProp = "fromProto";
  Object.prototype.role = "protoRole";
  let afterProtoOk = 0;
  for (let i = 0; i < 60; i++) {
    const e = {};
    const n = Object.create(null);
    if (propGet(e, "lateProp") === "fromProto" && propHas(e, "lateProp") && staticGet(e) === "protoRole") {
      if (propGet(n, "lateProp") === undefined && !propHas(n, "lateProp") && staticGet(n) === "none") {
        afterProtoOk++;
      }
    }
  }
  delete Object.prototype.lateProp;
  delete Object.prototype.role;

  console.log("empty", undefs, falses, nones, es5Hits, clsHits, classProtoHits.join(","), special, beforeProto, afterProtoOk);
}

// 3. 9C: CommitTailMut D3 captured 1-arg Array.prototype.push
function testD3CapturedPush() {
  function pushTail(arr, x) {
    const v = x;
    return arr.push(v);
  }
  const a = [];
  let lenSum = 0;
  for (let i = 0; i < 600; i++) {
    lenSum += pushTail(a, (i & 3) === 0 ? i + 0.5 : i);
  }
  // Monkey-patch own `push` on array mid-run -> must deopt cleanly, no double push!
  let customCalls = 0;
  const b = [10];
  for (let i = 0; i < 100; i++) pushTail(b, i);
  b.push = function (v) { customCalls++; return v * 10; };
  const customRet = pushTail(b, 7);

  // Non-array receiver with Array.prototype.push
  const objLike = { length: 2, push: Array.prototype.push };
  const likeRet = pushTail(objLike, "hi");

  // Frozen array must throw TypeError
  const frozen = Object.freeze([1, 2]);
  let frozenThrew = false;
  try {
    pushTail(frozen, 3);
  } catch (e) {
    frozenThrew = e instanceof TypeError;
  }

  console.log("d3CapPush", a.length, lenSum, a[0], a[599], b.length, customCalls, customRet, likeRet, objLike[2], frozenThrew);
}

testTaKindsAndFill();
testEmptyShapeAbsent();
testD3CapturedPush();
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step9_answers_as_node() {
    let expected: &[&str] = &[
        "ta 4504742150025 300 600 11400 2970817950 15060300 100 33300 undefined,undefined,222 6400 undefined,0,undefined 10,99 239999999999200 960",
        "empty 1200 1200 1200 200 200 added function,undefined,true,false,true,true undefined|none 60",
        "d3CapPush 600 180300 0.5 599 101 1 70 3 hi true",
    ];
    let got = run_ok(PROGRAM);
    assert_eq!(got, expected);
}

#[test]
fn step9_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("no_d3", "ZIPP_NO_OPT_D3", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("nursery_verify", "ZIPP_NURSERY_VERIFY", "1"),
        ("gc_stress", "ZIPP_GC_STRESS", "1"),
        ("no_9a_tacache", "ZIPP_NO_TA_READ_CACHE_JIT", "1"),
        ("no_9b_empty", "ZIPP_NO_EMPTY_SHAPE_ABSENT", "1"),
        ("no_9c_d3cappush", "ZIPP_NO_D3_CAPTURED_PUSH", "1"),
        ("no_tasnapcache", "ZIPP_NO_TA_SNAP_CACHE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("step9_answers_as_node")
            .arg("--nocapture")
            .env(key, value)
            .output()
            .expect("spawn mode child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{name} mode failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !stdout.contains("running 0 tests"),
            "the filter matched nothing in {name} mode"
        );
    }
}
