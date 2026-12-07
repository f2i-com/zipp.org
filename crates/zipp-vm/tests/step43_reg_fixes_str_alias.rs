//! Step 43 (`43A` `ZIPP_NO_PLAIN_ADD_DATA_KEYS`, `43B` `ZIPP_NO_COLL_MEMO_SIZE_CAP`,
//! `43C` `ZIPP_NO_CONCAT_CHAIN_SMALL_FLAT` + unconditional empty-side concat &
//! `flatten_cold` `freeze_shared` soundness fix):
//!
//! - Unconditional soundness fix: `try_concat_flat_wellformed` calls
//!   `freeze_shared_str` before returning an existing `HeapObj::Str` operand on
//!   empty-side concat (`a + ""` / `"" + a`), `flatten_cold` freezes flattened
//!   ropes, and `jit_concat_chain_fast` freezes and returns `a` directly on
//!   already-string `a + ""` so `StrConcatChain` / `StrAppendInPlace` can never
//!   mutate an aliased binding or trip the refetch-elision invariant.
//! - `43A`: wrap `jit_set_index` plain dynamic-key `shape::add` in
//!   `shape::data_keys()` and skip `shape_key_plan` on `DICT` (recovers
//!   `bench/real/json-large`).
//! - `43B`: skip populating the 4096-slot `Vm::coll_lookup_memo` for oversized
//!   `Map`/`Set` instances (`> 8192` slots) (recovers `bench/real/map-set-heavy`).
//! - `43C`: scope `SMALL_CONS_CONCAT` `eff_limit` to single Unicode code points
//!   (`rlen == 1 || (rlen == 2 && !is_ascii)`) so 2-byte ASCII delimiters stay
//!   flat for `StrConcatChain`, and materialize small `Cons` chain heads into a
//!   fresh non-frozen flat builder in `jit_concat_chain_fast` (recovers
//!   `bench/real/regex-log-scan`).
//!
//! Expected output matches Node 24.19.0 across 16 execution modes.

const PROGRAM: &str = r##"
"use strict";
const log = (...a) => console.log(a.map(String).join(" "));

// 1. Empty-side concat aliasing soundness (must NEVER mutate original string!)
function aliasRight(a, e) { return a + e + "!" + "?" + "123"; }
function aliasLeft(e, a) { return e + a + "!" + "?" + "123"; }
function aliasFrozenEmpty(a, e) { return a + "x" + e + "y" + e + "z"; }
let aliasOk = 0;
for (let i = 0; i < 320; i++) {
  const shortS = "s_" + i;
  const longS = "prefix_" + i + "_0123456789abcdef";
  const r1 = aliasRight(shortS, "");
  const r2 = aliasRight(longS, "");
  const l1 = aliasLeft("", shortS);
  const l2 = aliasLeft("", longS);
  if (shortS === "s_" + i && longS === "prefix_" + i + "_0123456789abcdef" &&
      r1 === shortS + "!?123" && r2 === longS + "!?123" &&
      l1 === shortS + "!?123" && l2 === longS + "!?123") {
    aliasOk++;
  } else {
    throw new Error("alias mutation at " + i + ": " + longS);
  }
}
// Cons empty-side alias + flatten_cold freeze
let consAliasOk = 0;
for (let i = 0; i < 60; i++) {
  let c = "base_" + i + "_0123456789abcdefghi";
  c = c + "a"; // rlen == 1 past STR_INLINE_CAP -> Cons
  const orig = "base_" + i + "_0123456789abcdefghia";
  const y = c + "";
  const ch0 = y.charCodeAt(0); // forces flatten_cold on shared Cons slot
  const z = aliasRight(y, "");
  const w = aliasFrozenEmpty(y, "");
  if (c === orig && y === orig && ch0 === 98 && z === orig + "!?123" && w === orig + "xyz") {
    consAliasOk++;
  } else {
    throw new Error("cons alias bug at " + i + ": " + c);
  }
}
// Side-effecting object returning "" inside concat chain
let toStrCalls = 0;
const emptyObj = { toString() { toStrCalls++; return ""; } };
function chainWithObj(a, o) { return a + o + "_tail_" + 7; }
let objChainRes = "";
for (let i = 0; i < 20; i++) objChainRes = chainWithObj("head_0123456789abcdefghij", emptyObj);

// 2. 43C: StrConcatChain heads (2-byte ASCII delim, 1-byte delim, astral, surrogate seam, int)
function build2(tf, lv, n) { return tf + " [" + lv + "] " + n + " end" + "!"; }
function build1(tf, lv, n) { return tf + "[" + lv + "]" + n + " end" + "!"; }
function buildAstral(tf, lv, n) { return tf + "😀" + lv + " " + n + "!"; }
function buildConsInt(tf, n) { return (tf + ":") + n + ":" + (n + 1) + "!"; }
const tf = "2026-01-01T12:34:56.123Z";
let cLen = 0;
for (let i = 0; i < 300; i++) {
  cLen += build2(tf, "INFO", i).length + build1(tf, "WARN", i).length +
          buildAstral(tf, "OK", i).length + buildConsInt(tf, i).length;
}
// Surrogate pair seam across small Cons chain head + flat Str link
const hiCons = "012345678901234567890123" + "\uD83D";
const seam = hiCons + "\uDE00" + "_after_" + 42;
log("43C:", aliasOk, consAliasOk, toStrCalls, objChainRes, cLen, seam.length, seam.codePointAt(24));

// 3. 43A: PLAIN_ADD_DATA_KEYS (160 x 28 = 4480 > DATA_SHAPE_MAX unique 2-key transitions)
const dynKeys = [];
for (let i = 0; i < 64; i++) dynKeys.push("dk" + i);
let dynSum = 0;
for (let i = 0; i < 160; i++) {
  const k0 = "a" + i;
  for (let j = 0; j < 28; j++) {
    const o = {};
    o[k0] = i;
    o[dynKeys[j]] = j;
    dynSum += o[k0] + o[dynKeys[j]];
  }
}
let repSum = 0;
for (let i = 0; i < 300; i++) {
  const o = {};
  o["href"] = i;
  o["class"] = i + 1;
  o["id"] = i + 2;
  repSum += o.href + o.class + o.id;
}
log("43A:", dynSum, repSum);

// 4. 43B: COLL_MEMO_SIZE_CAP (small hot Map/Set + oversized >8192 Map/Set)
const smallM = new Map([["a", 1], ["long_key_123456", 2], [42, 3]]);
const smallS = new Set(["x", "long_set_key_99", 7]);
const objK = { tag: 1 };
smallM.set(objK, 99);
let smSum = 0;
for (let i = 0; i < 300; i++) {
  if (i === 150) { smallM.set("a", 10); smallS.add("y"); }
  smSum += smallM.get("a") + smallM.get("long_key_123456") + smallM.get(42) + smallM.get(objK);
  if (smallM.has("miss")) smSum += 1000;
  if (smallS.has("x")) smSum++;
  if (smallS.has("y")) smSum += 2;
  if (smallS.has(7)) smSum++;
}
const bigM = new Map();
const bigS = new Set();
for (let i = 0; i < 8250; i++) {
  bigM.set(i, i * 2);
  bigS.add(i);
}
bigM.set("sk", 777);
bigM.set("long_big_key_abcdef", 888);
bigM.set(objK, 999);
bigS.add("ss");
let bigSum = 0;
for (let i = 0; i < 400; i++) {
  const k = (i * 19) % 8250;
  bigSum += bigM.get(k);
  if (bigM.has(99999)) bigSum += 10000;
  if (bigS.has(k)) bigSum++;
  if (bigS.has(99999)) bigSum += 10000;
}
bigSum += bigM.get("sk") + bigM.get("long_big_key_abcdef") + bigM.get(objK) + (bigS.has("ss") ? 1 : 0);
bigM.delete("sk");
bigM.set(0, 555);
log("43B:", smSum, bigM.size, bigS.size, bigSum, bigM.get("sk"), bigM.get(0));
"##;

fn run_ok(src: &str) -> Vec<String> {
    zipp_vm::run(src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn step43_answers_as_node() {
    let expected: &[&str] = &[
        "43C: 320 60 20 head_0123456789abcdefghij_tail_7 42652 35 128512",
        "43A: 416640 135450",
        "43B: 33750 8252 8251 3035465 undefined 555",
    ];
    assert_eq!(run_ok(PROGRAM), expected);
}

#[test]
fn step43_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    let modes: &[(&str, &[(&str, &str)])] = &[
        ("eager", &[("ZIPP_JIT_THRESHOLD", "1")]),
        ("opt_tier_up1", &[("ZIPP_OPT_TIER_UP", "1")]),
        ("nojit", &[("ZIPP_NOJIT", "1")]),
        ("no_opt", &[("ZIPP_NO_OPT", "1")]),
        ("no_d3", &[("ZIPP_NO_OPT_D3", "1")]),
        ("deopt1", &[("ZIPP_OPT_DEOPT_EVERY", "1")]),
        ("deopt3", &[("ZIPP_OPT_DEOPT_EVERY", "3")]),
        (
            "nursery_shape_verify",
            &[("ZIPP_NURSERY_VERIFY", "1"), ("ZIPP_SHAPE_VERIFY", "1")],
        ),
        ("gc_stress", &[("ZIPP_GC_STRESS", "1")]),
        ("no_small_cons", &[("ZIPP_NO_SMALL_CONS_CONCAT", "1")]),
        ("no_coll_memo", &[("ZIPP_NO_COLL_LOOKUP_MEMO", "1")]),
        ("no_43a", &[("ZIPP_NO_PLAIN_ADD_DATA_KEYS", "1")]),
        ("no_43b", &[("ZIPP_NO_COLL_MEMO_SIZE_CAP", "1")]),
        ("no_43c", &[("ZIPP_NO_CONCAT_CHAIN_SMALL_FLAT", "1")]),
        (
            "all_off",
            &[
                ("ZIPP_NO_PLAIN_ADD_DATA_KEYS", "1"),
                ("ZIPP_NO_COLL_MEMO_SIZE_CAP", "1"),
                ("ZIPP_NO_CONCAT_CHAIN_SMALL_FLAT", "1"),
            ],
        ),
    ];
    for &(name, envs) in modes {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("step43_answers_as_node").arg("--nocapture");
        for &(k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn mode child");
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
