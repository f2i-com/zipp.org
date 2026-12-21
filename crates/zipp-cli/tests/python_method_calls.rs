//! Guard failures in optimized Python methods must run the normal code
//! exactly once, including descriptors and rebinding of inherited methods.
#![cfg(feature = "plugin-tests")]
use std::process::Command;

fn check(source: &str, expected: &str) {
    for options in [
        &[("ZIPP_NOJIT", "1")][..],
        &[],
        &[("ZIPP_JIT_THRESHOLD", "1"), ("ZIPP_GC_STRESS", "1")],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_zipp"))
            .args(["py", "-c", source])
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_PY_NOFAST")
            .envs(options.iter().copied())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{options:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().replace('\r', ""),
            expected,
            "{options:?}"
        );
    }
}

#[test]
fn append_preserves_method_resolution_results_and_growing_lists() {
    check(
        r#"
def fill(obj, n):
    for i in range(n):
        value = [i]
        result = obj.append(value)
        if result is not None:
            print("override", result)
        else:
            assert len(obj) > 0 and obj[-1] is value

items = []
fill(items, 2000)
print(len(items), items[0], items[999], items[-1])
try:
    fill(bytearray(), 1)
except TypeError:
    print("bad element")

class Custom(list):
    def append(self, value):
        return value[0] + 10

custom = Custom()
fill(custom, 2)
custom.append = lambda value: value[0] + 20
fill(custom, 2)
print(len(custom))
fill(items, 3)
print(len(items), items[-3:])
"#,
        "2000 [0] [999] [1999]\nbad element\noverride 10\noverride 11\noverride 20\noverride 21\n0\n2003 [[0], [1], [2]]\n",
    );
}

#[test]
fn field_updates_preserve_layout_changes_overflow_and_descriptors() {
    check(
        r#"
class Ledger:
    def __init__(self):
        self.total = 4000
    def debit(self, amount):
        self.total -= amount
        return self.total
    def divide(self, n):
        self.total //= n
        return self.total

def divide(item):
    for i in range(1000):
        try:
            item.divide(1 if i < 999 else 0)
        except ZeroDivisionError:
            print(item.total)

def run(item, amount, n):
    for i in range(n):
        if i == 800:
            item.extra = True
        last = item.debit(amount)
    print(last, item.total)

item = Ledger()
divide(item)
run(item, 2, 1000)
item.total = -(2**46) + 2
run(item, 1, 4)
run(Ledger(), 1.5, 2)

def save(self, value):
    self.saved = value + 1

Ledger.total = property(lambda self: self.saved, save)
item.saved = 12
run(item, 3, 2)
"#,
        "4000\n2000 2000\n-70368744177666 -70368744177666\n3997.0 3997.0\n8 8\n",
    );
}

#[test]
fn super_lookup_observes_rebinding_and_argument_expressions() {
    check(
        r#"
class Base:
    def adjust(self, n):
        return n * 3

class Child(Base):
    def adjust(self, n):
        return super().adjust(n + 2) - 1

class Forward(Base):
    def adjust(self, n):
        return super().adjust(n) + 5

def run(obj, n):
    total = 0
    for i in range(n):
        total += obj.adjust(i)
    print(total)

child = Child()
forward = Forward()
run(forward, 1000)
run(child, 1000)
print(child.adjust(2**48))
print(forward.adjust(2**48))
Base.adjust = lambda self, n: n - 4
run(child, 10)
run(forward, 10)
"#,
        "1503500\n1503500\n844424930131973\n844424930131973\n15\n55\n",
    );
}
