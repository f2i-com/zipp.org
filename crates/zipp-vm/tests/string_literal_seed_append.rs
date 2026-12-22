//! A string accumulator that starts from a string others hold: the literal in
//! the code, a property's value, another variable. Growing the buffer in place
//! must never show through them, in any tier.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

#[test]
fn a_literal_seed_is_the_same_on_every_call() {
    let src = r##"
function check(name, f) {
  const want = [0, 1, 2, 3].map(d => f(d, true));
  for (let i = 0; i < 3000; i++) {
    const got = f(i & 3, false);
    if (got !== want[i & 3]) { log(name + ": call " + i + " gave " + got.slice(0, 60)); return; }
  }
  log(name + " " + want[1]);
}
check("for", function (d) { let s = "seed"; for (let i = 0; i < 3; i++) s += i; return s; });
check("same operand", function (d) { var s = "lit"; for (var i = 0; i < 3; i++) s += d; return s; });
check("sum form", function (d) { let s = "seed-a"; for (let i = 0; i < 3; i++) s = s + i; return s; });
check("while", function (d) { let s = "x="; let i = 0; while (i < 3) { s += i; i++; } return s; });
check("for-of", function (d) { let s = "of:"; for (const v of [1, 2, d]) s += v; return s; });
check("string operand", function (d) { let s = "<ul>"; for (let i = 0; i < 2; i++) s += "<li>"; return s + "</ul>"; });
check("template operand", function (d) { let s = "<ul>"; for (let i = 0; i < 2; i++) s += `<li>${i}</li>`; return s; });
check("pair", function (d) { let s = "p:"; for (let i = 0; i < 3; i++) s += i + ","; return s; });
check("three parts", function (d) { let u = "/api?"; for (const k in { a: 1, b: 2 }) u += k + "=" + d + "&"; return u; });
check("indexed", function (d) { const a = ["p", "q", "r"]; let s = "arr:"; for (let i = 0; i < a.length; i++) s += a[i]; return s; });
check("character", function (d) { const a = "hey"; let s = "chr:"; for (let i = 0; i < a.length; i++) s += a[i]; return s; });
check("two loops", function (d) { let s = "sig:"; for (let i = 0; i < 2; i++) s += i; for (let i = 0; i < 2; i++) s += d; return s; });
check("one character", function (d) { let s = "a"; for (let i = 0; i < 3; i++) s += i; return s; });
check("empty", function (d) { let s = ""; for (let i = 0; i < 3; i++) s += i; return s; });
check("beyond Latin-1", function (d) { let s = "\u4f60\u597d "; for (let i = 0; i < 3; i++) s += i; return s; });
check("long", function (d) {
  let s = "a seed of more than sixty-four characters, so its sum with a short text is a rope at first";
  for (let i = 0; i < 3; i++) s += i;
  return s.length + s.slice(-5);
});
check("nested", function (d) { var r = ""; for (var j = 0; j < 2; j++) { var s = "nes"; for (var i = 0; i < 2; i++) s += d; r += s; } return r; });
check("either of two", function (d) { var s = d & 1 ? "odd" : "even"; for (var i = 0; i < 3; i++) s += d; return s; });
check("default value", function (d, _, s = "dfl") { for (var i = 0; i < 3; i++) s += d; return s; });
check("a second use", function (d) { var s = "twi", t = "twi"; for (var i = 0; i < 3; i++) s += d; return s + t; });
check("kept", function (d) { var s = "esc", keep = [s]; for (var i = 0; i < 3; i++) s += d; return s + keep[0]; });
const O = { k: "obj" };
check("a property", function (d) { var s = O.k; for (var i = 0; i < 3; i++) s += d; return s + O.k; });
"##;
    assert_eq!(
        run_ok(src),
        [
            "for seed012",
            "same operand lit111",
            "sum form seed-a012",
            "while x=012",
            "for-of of:121",
            "string operand <ul><li><li></ul>",
            "template operand <ul><li>0</li><li>1</li>",
            "pair p:0,1,2,",
            "three parts /api?a=1&b=1&",
            "indexed arr:pqr",
            "character chr:hey",
            "two loops sig:0111",
            "one character a012",
            "empty 012",
            "beyond Latin-1 \u{4f60}\u{597d} 012",
            "long 93st012",
            "nested nes11nes11",
            "either of two odd111",
            "default value dfl111",
            "a second use twi111twi",
            "kept esc111esc",
            "a property obj111obj",
        ]
    );
}

#[test]
fn a_global_accumulator_grows_only_its_own_buffer() {
    // The string is the variable's alone only while the loop that built it
    // runs and nothing else could have read the variable.
    let src = r##"
var kept, s = "seed";
function set() { s = "xy".repeat(50).slice(1); kept = s; }
set();
for (let i = 0; i < 3; i++) s += i;
log(kept.length + " " + s.length);

var seen = [], t = "seed", n;
var o = { valueOf() { seen.push(t); return 1; } };
for (let i = 0; i < 4; i++) { t += i; n = o - 1; }
log(seen.join("|") + " " + t);

let seen2 = [], u = "seed", m;
let o2 = { valueOf() { seen2.push(u); return 1; } };
for (let i = 0; i < 4; i++) { u += i; m = o2 - 1; }
log(seen2.join("|") + " " + u);

let v = "seed", early, total = 0;
Object.defineProperty(globalThis, "peek", { get() { early = v; return 1; } });
for (let i = 0; i < 4; i++) { v += i; if (i == 1) total += peek; }
log(early + " " + v + " " + total);

var w = "seed";
function name() { w = "hello"; return "hello"; }
name();
for (let i = 0; i < 3; i++) w += i;
log(w + " " + name());
"##;
    assert_eq!(
        run_ok(src),
        [
            "99 102",
            "seed0|seed01|seed012|seed0123 seed0123",
            "seed0|seed01|seed012|seed0123 seed0123",
            "seed01 seed0123 1",
            "hello012 hello",
        ]
    );
}

#[test]
fn every_mode_agrees() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, var, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("no_jit", "ZIPP_NOJIT", "1"),
        ("no_opt", "ZIPP_NO_OPT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "7"),
        ("no_fuse", "ZIPP_NO_INTERP_FUSE", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["--skip", "every_mode_agrees"])
            .env(var, value)
            .output()
            .expect("spawn mode child");
        assert!(out.status.success(), "{name} mode failed:\n{}", String::from_utf8_lossy(&out.stdout));
    }
}
