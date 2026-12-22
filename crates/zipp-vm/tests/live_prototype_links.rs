//! A property read, a write, `in`, `Reflect.set`, `instanceof`, `super()` and
//! enumeration all go through the prototype links as they are at that moment,
//! for every kind of object: a method added after a miss was remembered, a
//! parent whose `prototype` or whose own link was replaced, a link to a class
//! instance, a constructor, a proxy or null on a Map, an array, a function or
//! a typed array, setters and read-only properties a class inherits from a
//! function, and an index past the end of a string that `String.prototype`
//! answers. The expected lines are Node 24's.

use std::process::Command;

const CHILD_ENV: &str = "ZIPP_LIVE_PROTOTYPE_LINKS_CHILD";

fn compare(source: &str, want: &str) {
    let out = zipp_vm::run(source).expect("compiles");
    assert_eq!(out.error, None, "after {:#?}", out.output);
    let want: Vec<&str> = want.lines().collect();
    for (i, (got, want)) in out.output.iter().zip(&want).enumerate() {
        assert_eq!(got, want, "line {}", i + 1);
    }
    assert_eq!(out.output.len(), want.len());
}

#[test]
fn links_are_read_as_they_are_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    compare(
        include_str!("fixtures/live_prototype_links.js"),
        include_str!("fixtures/live_prototype_links.txt"),
    );
    // Functions several levels inside the scope whose variables they use.
    compare(include_str!("fixtures/outer_capture_mix.js"), include_str!("fixtures/outer_capture_mix.txt"));
}

#[test]
fn links_are_read_as_they_are_in_every_mode() {
    for vars in [
        &[][..],
        &[("ZIPP_NOJIT", "1")][..],
        &[("ZIPP_JIT_THRESHOLD", "1")][..],
        &[("ZIPP_GC_STRESS", "1")][..],
        &[("ZIPP_OPT_DEOPT_EVERY", "7")][..],
    ] {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "links_are_read_as_they_are_child", "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_JIT_THRESHOLD")
            .env_remove("ZIPP_GC_STRESS")
            .env_remove("ZIPP_OPT_DEOPT_EVERY")
            .envs(vars.iter().copied())
            .output()
            .expect("spawn the child");
        assert!(
            output.status.success(),
            "{vars:?}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
