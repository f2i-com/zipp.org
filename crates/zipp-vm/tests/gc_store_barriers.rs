//! Objects the collector must learn of from the runtime itself. A value stored
//! into an object that is already old is found by a minor collection only
//! through the write barrier: those scripts age their holders, have the
//! runtime store into them, and use what was stored after more collections. An
//! object only Rust code holds is not found at all once user code collects.

/// Allocates enough to run several minor collections.
const CHURN: &str = r#"
function churn() {
  let kept = 0;
  for (let i = 0; i < 300000; i++) {
    const o = { i, pair: [i, i + 1], when: new Date(i) };
    kept += o.pair.length;
  }
  return kept;
}
"#;

fn run(body: &str) -> Vec<String> {
    let out = zipp_vm::run(&format!("{CHURN}{body}")).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output
}

#[test]
fn an_old_formatter_keeps_its_bound_function() {
    let out = run(r#"
const nf = new Intl.NumberFormat("en-US");
const df = new Intl.DateTimeFormat("en-US", { timeZone: "UTC", year: "numeric" });
const co = new Intl.Collator("en");
churn();
const first = [nf.format(1234), df.format(0), co.compare("a", "b")].join(" ");
churn();
const second = [nf.format(1234), df.format(0), co.compare("a", "b")].join(" ");
print(first, "|", second, "|", nf.format === nf.format);
"#);
    assert_eq!(out, ["1,234 1970 -1 | 1,234 1970 -1 | true"]);
}

#[test]
fn an_old_suppressed_error_keeps_what_super_stored() {
    let out = run(r#"
class Both extends SuppressedError {
  constructor(a, b) {
    super({ tag: a }, { tag: b }, { toString() { churn(); return "m" + a; } });
  }
}
const e = new Both("x", "y");
churn();
print(e.message, e.error.tag, e.suppressed.tag);
"#);
    assert_eq!(out, ["mx x y"]);
}

#[test]
fn a_redefined_global_keeps_its_value() {
    let out = run(r#"
churn();
held = { tag: "held" };
Object.defineProperty(globalThis, "held", { enumerable: false });
churn();
print(held.tag, globalThis.held.tag, Object.getOwnPropertyDescriptor(globalThis, "held").value.tag);
"#);
    assert_eq!(out, ["held held held"]);
}

#[test]
fn zoned_date_time_differences_survive_option_getters_that_collect() {
    let out = run(r#"
const from = new Temporal.ZonedDateTime(1_000_000_000_000_000_000n, "UTC");
const to = new Temporal.ZonedDateTime(1_000_090_061_987_654_321n, "UTC");
const options = { largestUnit: { toString() { churn(); return "day"; } } };
print(String(to.since(from, options)), String(from.until(to, options)));
"#);
    assert_eq!(out, ["P1DT1H1M1.987654321S P1DT1H1M1.987654321S"]);
}
