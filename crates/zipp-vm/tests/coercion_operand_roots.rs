//! A value a coercion, an option getter or a template returns is held by the
//! operation alone while it goes on to run more of the program. A collection
//! in there must not take it.

fn run_ok(src: &str) -> Vec<String> {
    let src = format!("var log = (...a) => console.log(...a.map(String));\n{src}");
    zipp_vm::run(&src)
        .unwrap_or_else(|e| panic!("unexpected JS error: {e:?}"))
        .output
}

/// Enough garbage to collect more than once.
const CHURN: &str = r##"
function churn() { var x = []; for (var i = 0; i < 200000; i++) x[i & 255] = { i: i, s: "k" + i }; }
function late(v) { return { valueOf() { churn(); return v; }, toString() { churn(); return v; } }; }
"##;

fn churned(src: &str) -> Vec<String> {
    run_ok(&format!("{CHURN}{src}"))
}

#[test]
fn a_comparison_keeps_its_first_operand() {
    let out = churned(
        r##"
var n = 0;
var a = { toString() { return "n left" + n++; } }, b = { toString() { churn(); return "m right" + n++; } };
log([a > b, a >= b, a < b, a <= b, b < a, b <= a].join());
var big = { valueOf() { return 10n ** 30n + 1n; } }, bigger = { valueOf() { churn(); return 10n ** 30n + 2n; } };
log([big < bigger, big <= bigger, big > bigger, big >= bigger].join());
"##,
    );
    assert_eq!(out, ["true,true,false,false,true,true", "true,true,false,false"]);
}

#[test]
fn a_string_method_keeps_its_converted_receiver() {
    let out = churned(
        r##"
var P = String.prototype, o = { toString() { return "the receiver " + String(this.n++); }, n: 0 };
function t(f) { o.n = 0; log(JSON.stringify(f())); }
t(() => P.slice.call(o, late(4)));
t(() => P.substring.call(o, late(4)));
t(() => P.at.call(o, late(1)));
t(() => P.charAt.call(o, late(2)));
t(() => P.charCodeAt.call(o, late(2)));
t(() => P.indexOf.call(o, "receiver", late(0)));
t(() => P.includes.call(o, late("receiver")));
t(() => P.padEnd.call(o, late(18), "*"));
t(() => P.repeat.call(o, late(2)));
t(() => P.normalize.call(o, late("NFC")));
t(() => P.split.call(o, " ", late(2)));
t(() => P.replace.call(o, "receiver", late("text")));
t(() => P.replaceAll.call(o, "e", late("E")));
t(() => P.replace.call(o, /receiver/, late("text")));
"##,
    );
    assert_eq!(
        out,
        [
            r#""receiver 0""#,
            r#""receiver 0""#,
            r#""h""#,
            r#""e""#,
            "101",
            "4",
            "true",
            r#""the receiver 0****""#,
            r#""the receiver 0the receiver 0""#,
            r#""the receiver 0""#,
            r#"["the","receiver"]"#,
            r#""the text 0""#,
            r#""thE rEcEivEr 0""#,
            r#""the text 0""#,
        ]
    );
}

#[test]
fn string_raw_keeps_its_strings() {
    let out = churned(
        r##"
var strings = () => ({
  get length() { return late(2); },
  get 0() { return late("first"); },
  get 1() { return late("second"); },
});
log(String.raw({ get raw() { return strings(); } }, late("-")));
"##,
    );
    assert_eq!(out, ["first-second"]);
}

#[test]
fn an_intl_service_keeps_the_options_it_has_read() {
    let out = churned(
        r##"
function options(r) {
  var t = {};
  for (const k in r) Object.defineProperty(t, k, { get() { churn(); return { toString() { return r[k] + ""; } }; } });
  return t;
}
var r = new Intl.RelativeTimeFormat("en", options({ style: "short", numeric: "auto" }));
log(r.format(-1, "day") + " " + r.resolvedOptions().style + " " + r.resolvedOptions().numeric);
r = new Intl.ListFormat("en", options({ type: "disjunction", style: "short" })).resolvedOptions();
log(r.type + " " + r.style);
r = new Intl.PluralRules("en", options({ type: "ordinal" })).resolvedOptions();
log(r.type);
r = new Intl.Collator("en", options({ usage: "search", sensitivity: "base", caseFirst: "upper" })).resolvedOptions();
log(r.usage + " " + r.sensitivity + " " + r.caseFirst);
r = new Intl.Segmenter("en", options({ granularity: "word" })).resolvedOptions();
log(r.granularity);
r = new Intl.DisplayNames("en", options({ type: "currency", style: "short", fallback: "none" })).resolvedOptions();
log(r.type + " " + r.style + " " + r.fallback);
r = new Intl.NumberFormat("en", options({ style: "currency", currency: "EUR", currencyDisplay: "code" })).resolvedOptions();
log(r.style + " " + r.currency + " " + r.currencyDisplay);
r = new Intl.NumberFormat("en", options({ minimumFractionDigits: 2, maximumFractionDigits: 3 }));
log(r.format(1.23456) + " " + r.format(1));
"##,
    );
    assert_eq!(
        out,
        [
            "yesterday short auto",
            "disjunction short",
            "ordinal",
            "search base upper",
            "word",
            "currency short none",
            "currency EUR code",
            "1.235 1.00",
        ]
    );
}

/// Iterators whose every accessor is an arrow, so that no `this` keeps the
/// object it was read from.
const LAZY: &str = r##"
function lazy(d) {
  var o = {};
  for (let k of Reflect.ownKeys(d)) Object.defineProperty(o, k, { get: () => { var r = d[k](); churn(); return r; }, enumerable: true, configurable: true });
  return o;
}
var method = f => () => () => { churn(); return f(); };
function items(values) {
  var n = 0;
  return lazy({ [Symbol.iterator]: method(() => lazy({
    next: method(() => { var m = n++; return lazy({ done: () => m >= values.length, value: () => m < values.length ? values[m]() : undefined }); }),
    return: method(() => ({})),
  })) });
}
var text = t => () => t + "-" + String(t.length);
var two = () => items([text("first"), text("second")]);
"##;

fn lazily(src: &str) -> Vec<String> {
    churned(&format!("{LAZY}{src}"))
}

#[test]
fn a_step_result_outlives_its_done_accessor() {
    let out = lazily(
        r##"
var r = []; for (var x of two()) r.push(x); log(r.join());
var [a, ...b] = two(); log(a + " " + b.join());
function* g() { yield* two(); } r = []; for (var y of g()) r.push(y); log(r.join());
log([...two()].join());
"##,
    );
    assert_eq!(out, ["first-5,second-6", "first-5 second-6", "first-5,second-6", "first-5,second-6"]);
}

#[test]
fn a_built_in_holds_the_iterator_it_steps() {
    let out = lazily(
        r##"
log(Math.sumPrecise(items([() => 1.5, () => 2, () => 3])));
log(new Intl.ListFormat("en").format(two()));
log(Iterator.from(two()).toArray().join());
log(Iterator.from(two()).map(x => x + "!").toArray().join());
log(Iterator.from(items([text("outer")])).flatMap(() => two()).toArray().join());
log(Iterator.from(two()).reduce((p, q) => p + "|" + q));
log(Iterator.concat(two(), two()).toArray().join());
log(JSON.stringify(Iterator.zip([two(), two()]).toArray()));
"##,
    );
    assert_eq!(
        out,
        [
            "6.5",
            "first-5 and second-6",
            "first-5,second-6",
            "first-5!,second-6!",
            "first-5,second-6",
            "first-5|second-6",
            "first-5,second-6,first-5,second-6",
            r#"[["first-5","first-5"],["second-6","second-6"]]"#,
        ]
    );
}

#[test]
fn promise_combinators_hold_each_step() {
    let out = lazily(
        r##"
Promise.all(two()).then(v => log("all " + v.join()));
Promise.allSettled(two()).then(v => log("settled " + v.map(s => s.value).join()));
Promise.race(two()).then(v => log("race " + v));
"##,
    );
    let mut out = out;
    out.sort();
    assert_eq!(out, ["all first-5,second-6", "race first-5", "settled first-5,second-6"]);
}
