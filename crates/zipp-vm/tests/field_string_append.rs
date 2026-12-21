//! Compound field updates must retain the original value across coercion,
//! and look up the destination again after any user code.

const EFFECTS: &str = r#"
"use strict";
function append(obj, text) {
    obj.value += text;
}
const node = {value: ''};
for (let i = 0; i < 2000; i++) {
    node.value = 'start';
    append(node, '!');
}
const log = [];
append(node, {
    [Symbol.toPrimitive](hint) {
        log.push(hint);
        node.extra = 1;
        node.value = 'changed';
        return '?';
    }
});
console.log(node.value, node.extra, log.join(','));
try {
    append(node, {valueOf() { node.value = 'retained'; throw 'coercion'; }});
} catch (e) { console.log(e, node.value); }

append(node, {valueOf() {
    Object.defineProperty(node, 'value', {
        get() { log.push('read'); return 'old'; },
        set(v) { log.push(this === node, v); if (v === 'old!') throw 'setter'; }
    });
    return '+';
}});
try { append(node, '!'); } catch (e) { console.log(e, log.join(',')); }

const other = {value: 9};
append(other, 3);
append(other, 'A');
append(other, false);
append(other, null);
try { append(Object.freeze(other), 'x'); }
catch (e) { console.log(e.name, other.value); }
"#;

const RETAINED: &str = r#"
function insert(parent, text) {
    const nodes = parent.nodes;
    if (nodes.length > 0) {
        const last = nodes[nodes.length - 1];
        if (last.kind === 'text') {
            last.value += text;
            return;
        }
    }
    nodes.push({kind: 'text', value: text});
}
const parent = {nodes: []};
const chunk = 'abc0123456789xyz';
insert(parent, '');
const first = parent.nodes[0];
const saved = [];
for (let i = 0; i < 1024; i++) {
    if (i % 64 === 0) saved.push(first.value);
    insert(parent, chunk);
}
const prefix = first.value;
insert(parent, String.fromCharCode(0xd83d));
const lone = first.value;
insert(parent, String.fromCharCode(0xde42));
insert(parent, 'é');
parent.nodes.push({kind: 'break'});
insert(parent, 'tail');
for (let i = 0; i < saved.length; i++) {
    if (saved[i] !== chunk.repeat(i * 64)) throw Error('mutated snapshot ' + i);
}
console.log(prefix === chunk.repeat(1024), lone.length, lone.charCodeAt(prefix.length));
console.log(first.value.length, first.value.codePointAt(prefix.length),
            first.value.charCodeAt(prefix.length + 2), parent.nodes[2].value);
"#;

#[test]
fn coercion_can_change_the_destination_or_throw() {
    let output = zipp_vm::run(EFFECTS).unwrap().output;
    assert_eq!(
        output,
        [
            "start!? 1 default",
            "coercion retained",
            "setter default,true,retained+,read,true,old!",
            "TypeError 12Afalsenull"
        ]
    );
}

#[test]
fn evaluating_the_suffix_can_install_a_setter() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const log = [];
        const node = {count: 0, value: ""};
        function suffix() {
            if (node.count === 1) {
                log.push("rhs");
                Object.defineProperty(node, "value", {
                    get() { log.push("extra read"); return "wrong"; },
                    set(s) { log.push("set", s, this === node); }
                });
                node.count++;
            }
            return "-suffix";
        }
        function append(obj, makeRhs) {
            const prior = obj.count;
            obj.value += makeRhs();
            return prior;
        }
        for (let i = 0; i < 2000; i++) {
            node.value = "old";
            append(node, suffix);
        }
        node.value = "original";
        node.count = 1;
        console.log(append(node, suffix), node.count, log.join(","));
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1 2 rhs,set,original-suffix,true"]);
}

#[test]
fn retained_prefixes_and_split_surrogates() {
    let output = zipp_vm::run(RETAINED).unwrap().output;
    assert_eq!(output, ["true 16385 55357", "16387 128578 233 tail"]);
}

#[test]
fn retained_prefixes_survive_gc() {
    // Stress forces the slow path. A small nursery also exercises the
    // optimized store and its write barrier between collections.
    for (key, value) in [
        ("ZIPP_GC_STRESS", "1"),
        ("ZIPP_NURSERY_YOUNG_BUDGET", "1024"),
    ] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "retained_prefixes_and_split_surrogates"])
            .env_remove("ZIPP_GC_STRESS")
            .env(key, value)
            .env("ZIPP_NURSERY_VERIFY", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{key}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
