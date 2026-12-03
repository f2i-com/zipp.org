//! Method calls on a Date, a number and a wrapped string or number whose
//! method is no longer the intrinsic.
//!
//! The builtin-method dispatcher served these three receiver kinds on the
//! method's name alone. `class Fixed extends Date { getTime() { return 7; } }`
//! ran the intrinsic `getTime` on every call; so did a Date after
//! `Date.prototype.getTime = f` from a script's top-level code, a number
//! after `Number.prototype.toFixed = f`, and a `new Number(…)` or
//! `new String(…)` of a subclass that defines the method. Each arm now asks
//! whether the name still resolves, with nothing run, to that kind's
//! intrinsic along the receiver's own chain (`Vm::kind_method_is_intrinsic`),
//! and leaves anything else to the ordinary Get and call.
//!
//! Asked from hot functions and from top-level code: a subclass that defines
//! the method, one whose prototype gains and loses it, an own property of the
//! receiver, the intrinsic replaced, restored, deleted, defined again and
//! made an accessor, another intrinsic stored under the name, a method the
//! prototype never had, and the receiver's own [[Prototype]] replaced by a
//! plain object, `null` and a subclass's prototype.
//!
//! The expected lines are Node 24's.
const PROGRAM: &str = r##"
// A method call on a Date, a number, or a wrapped string or number, where the
// method of that name is no longer the intrinsic: a subclass defines it, the
// prototype's was replaced or removed, or the receiver's prototype changed.
var out = [];
function show(label, f) { try { out.push(label + "=" + f()); } catch (e) { out.push(label + "=!" + e.constructor.name); } }
function time(d) { var n = 0; for (var i = 0; i < 300; i++) n += d.getTime(); return n; }
function year(d) { var n = 0; for (var i = 0; i < 300; i++) n += d.getUTCFullYear(); return n; }
function fixed(x) { var s = ""; for (var i = 0; i < 300; i++) s = x.toFixed(1); return s; }
function sliced(x) { var s = ""; for (var i = 0; i < 300; i++) s = x.slice(1); return s; }
function charAt(x) { var s = ""; for (var i = 0; i < 300; i++) s = x.charAt(1); return s; }

class Stamp extends Date {}
class Fixed extends Date { getTime() { return 7; } }
class Money extends Number { toFixed() { return "money"; } }
class Plain extends Number {}
class Text extends String { slice() { return "text"; } }
class PlainText extends String {}
var date = new Date(86400000), stamp = new Stamp(86400000), fixedDate = new Fixed(86400000);
var money = new Money(5), plainNum = new Plain(5), boxNum = new Number(5);
var text = new Text("abc"), plainText = new PlainText("abc"), boxStr = new String("abc");
function all(label) {
  show(label + " date", function () { return time(date) + "," + year(date) + "," + date.getTime(); });
  show(label + " stamp", function () { return time(stamp) + "," + year(stamp) + "," + stamp.getTime(); });
  show(label + " fixed", function () { return time(fixedDate) + "," + year(fixedDate) + "," + fixedDate.getTime(); });
  show(label + " num", function () { return fixed(5) + "," + fixed(2.5) + "," + (5).toFixed(1) + "," + (1.25).toPrecision(2) + "," + (5).toExponential(1); });
  show(label + " boxnum", function () { return fixed(boxNum) + "," + fixed(plainNum) + "," + fixed(money) + "," + money.toFixed(1); });
  show(label + " str", function () { return sliced("abc") + "," + charAt("abc") + "," + "abc".slice(1); });
  show(label + " boxstr", function () { return sliced(boxStr) + "," + sliced(plainText) + "," + sliced(text) + "," + charAt(text) + "," + text.slice(1); });
}
all("warm"); out.length = 0; all("warm"); out.length = 0;
all("base");

// The subclass prototype gains the method, then loses it.
Stamp.prototype.getTime = function () { return 5; }; Plain.prototype.toFixed = function () { return "plain"; };
PlainText.prototype.slice = function () { return "plaintext"; }; all("sub-added");
delete Stamp.prototype.getTime; delete Plain.prototype.toFixed; delete PlainText.prototype.slice; all("sub-removed");

// An own property of the receiver.
date.getTime = function () { return 6; }; boxNum.toFixed = function () { return "own"; }; boxStr.slice = function () { return "own"; };
all("own"); delete date.getTime; delete boxNum.toFixed; delete boxStr.slice;

// The intrinsic replaced in place, removed, defined again, made an accessor.
var getTime = Date.prototype.getTime, toFixed = Number.prototype.toFixed, slice = String.prototype.slice;
Date.prototype.getTime = function () { return 8; }; Number.prototype.toFixed = function () { return "nf"; };
String.prototype.slice = function () { return "ss"; }; all("replaced");
Date.prototype.getTime = getTime; Number.prototype.toFixed = toFixed; String.prototype.slice = slice; all("restored");
delete Date.prototype.getTime; delete Number.prototype.toFixed; delete String.prototype.slice; all("deleted");
function def(o, k, d) { d.configurable = true; Object.defineProperty(o, k, d); }
def(Date.prototype, "getTime", { value: getTime, writable: true }); def(Number.prototype, "toFixed", { value: toFixed, writable: true });
def(String.prototype, "slice", { value: slice, writable: true }); all("redefined");
def(Date.prototype, "getTime", { get: function () { return function () { return 9; }; } });
def(Number.prototype, "toFixed", { get: function () { return function () { return "ng"; }; } });
def(String.prototype, "slice", { get: function () { return function () { return "sg"; }; } }); all("accessor");
def(Date.prototype, "getTime", { value: getTime, writable: true }); def(Number.prototype, "toFixed", { value: toFixed, writable: true });
def(String.prototype, "slice", { value: slice, writable: true });

// Another kind's intrinsic of the same name, and a name the prototype never had.
Date.prototype.getUTCFullYear = Date.prototype.getUTCMonth; Number.prototype.toPrecision = Number.prototype.toFixed; all("other-intrinsic");
Date.prototype.getUTCFullYear = Object.getPrototypeOf(new Date(0)).getUTCFullYear;
Number.prototype.twice = function () { return this * 2; }; Date.prototype.twice = function () { return this.getTime() * 2; };
show("added", function () { return (5).twice() + "," + date.twice() + "," + boxNum.twice() + "," + stamp.twice(); });

// The receiver's own [[Prototype]].
Object.setPrototypeOf(date, { getTime: function () { return 10; } });
Object.setPrototypeOf(boxNum, { toFixed: function () { return "np"; } });
Object.setPrototypeOf(boxStr, { slice: function () { return "sp"; } }); all("proto-replaced");
Object.setPrototypeOf(date, null); Object.setPrototypeOf(boxNum, null); Object.setPrototypeOf(boxStr, null); all("proto-null");
Object.setPrototypeOf(date, Stamp.prototype); Object.setPrototypeOf(boxNum, Money.prototype); Object.setPrototypeOf(boxStr, Text.prototype);
all("proto-subclass");
Object.setPrototypeOf(date, Date.prototype); Object.setPrototypeOf(boxNum, Number.prototype); Object.setPrototypeOf(boxStr, String.prototype);
all("final");
// A script's top-level code, where no function is compiled.
var d2 = new Date(0); Date.prototype.getTime = function () { return 11; }; out.push("top=" + d2.getTime() + "," + new Fixed(0).getTime());
Date.prototype.getTime = getTime; out.push("top-restored=" + d2.getTime() + "," + d2.toGMTString());
console.log(out.join("\n"));
"##;

fn run_ok(src: &str) -> Vec<String> {
    let out = zipp_vm::run(src).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn method_override_answers_as_node() {
    let expected: &[&str] = &[
        r##"base date=25920000000,591000,86400000"##,
        r##"base stamp=25920000000,591000,86400000"##,
        r##"base fixed=2100,591000,7"##,
        r##"base num=5.0,2.5,5.0,1.3,5.0e+0"##,
        r##"base boxnum=5.0,5.0,money,money"##,
        r##"base str=bc,b,bc"##,
        r##"base boxstr=bc,bc,text,b,text"##,
        r##"sub-added date=25920000000,591000,86400000"##,
        r##"sub-added stamp=1500,591000,5"##,
        r##"sub-added fixed=2100,591000,7"##,
        r##"sub-added num=5.0,2.5,5.0,1.3,5.0e+0"##,
        r##"sub-added boxnum=5.0,plain,money,money"##,
        r##"sub-added str=bc,b,bc"##,
        r##"sub-added boxstr=bc,plaintext,text,b,text"##,
        r##"sub-removed date=25920000000,591000,86400000"##,
        r##"sub-removed stamp=25920000000,591000,86400000"##,
        r##"sub-removed fixed=2100,591000,7"##,
        r##"sub-removed num=5.0,2.5,5.0,1.3,5.0e+0"##,
        r##"sub-removed boxnum=5.0,5.0,money,money"##,
        r##"sub-removed str=bc,b,bc"##,
        r##"sub-removed boxstr=bc,bc,text,b,text"##,
        r##"own date=1800,591000,6"##,
        r##"own stamp=25920000000,591000,86400000"##,
        r##"own fixed=2100,591000,7"##,
        r##"own num=5.0,2.5,5.0,1.3,5.0e+0"##,
        r##"own boxnum=own,5.0,money,money"##,
        r##"own str=bc,b,bc"##,
        r##"own boxstr=own,bc,text,b,text"##,
        r##"replaced date=2400,591000,8"##,
        r##"replaced stamp=2400,591000,8"##,
        r##"replaced fixed=2100,591000,7"##,
        r##"replaced num=nf,nf,nf,1.3,5.0e+0"##,
        r##"replaced boxnum=nf,nf,money,money"##,
        r##"replaced str=ss,b,ss"##,
        r##"replaced boxstr=ss,ss,text,b,text"##,
        r##"restored date=25920000000,591000,86400000"##,
        r##"restored stamp=25920000000,591000,86400000"##,
        r##"restored fixed=2100,591000,7"##,
        r##"restored num=5.0,2.5,5.0,1.3,5.0e+0"##,
        r##"restored boxnum=5.0,5.0,money,money"##,
        r##"restored str=bc,b,bc"##,
        r##"restored boxstr=bc,bc,text,b,text"##,
        r##"deleted date=!TypeError"##,
        r##"deleted stamp=!TypeError"##,
        r##"deleted fixed=2100,591000,7"##,
        r##"deleted num=!TypeError"##,
        r##"deleted boxnum=!TypeError"##,
        r##"deleted str=!TypeError"##,
        r##"deleted boxstr=!TypeError"##,
        r##"redefined date=25920000000,591000,86400000"##,
        r##"redefined stamp=25920000000,591000,86400000"##,
        r##"redefined fixed=2100,591000,7"##,
        r##"redefined num=5.0,2.5,5.0,1.3,5.0e+0"##,
        r##"redefined boxnum=5.0,5.0,money,money"##,
        r##"redefined str=bc,b,bc"##,
        r##"redefined boxstr=bc,bc,text,b,text"##,
        r##"accessor date=2700,591000,9"##,
        r##"accessor stamp=2700,591000,9"##,
        r##"accessor fixed=2100,591000,7"##,
        r##"accessor num=ng,ng,ng,1.3,5.0e+0"##,
        r##"accessor boxnum=ng,ng,money,money"##,
        r##"accessor str=sg,b,sg"##,
        r##"accessor boxstr=sg,sg,text,b,text"##,
        r##"other-intrinsic date=25920000000,0,86400000"##,
        r##"other-intrinsic stamp=25920000000,0,86400000"##,
        r##"other-intrinsic fixed=2100,0,7"##,
        r##"other-intrinsic num=5.0,2.5,5.0,1.25,5.0e+0"##,
        r##"other-intrinsic boxnum=5.0,5.0,money,money"##,
        r##"other-intrinsic str=bc,b,bc"##,
        r##"other-intrinsic boxstr=bc,bc,text,b,text"##,
        r##"added=10,172800000,10,172800000"##,
        r##"proto-replaced date=!TypeError"##,
        r##"proto-replaced stamp=25920000000,0,86400000"##,
        r##"proto-replaced fixed=2100,0,7"##,
        r##"proto-replaced num=5.0,2.5,5.0,1.25,5.0e+0"##,
        r##"proto-replaced boxnum=np,5.0,money,money"##,
        r##"proto-replaced str=bc,b,bc"##,
        r##"proto-replaced boxstr=sp,bc,text,b,text"##,
        r##"proto-null date=!TypeError"##,
        r##"proto-null stamp=25920000000,0,86400000"##,
        r##"proto-null fixed=2100,0,7"##,
        r##"proto-null num=5.0,2.5,5.0,1.25,5.0e+0"##,
        r##"proto-null boxnum=!TypeError"##,
        r##"proto-null str=bc,b,bc"##,
        r##"proto-null boxstr=!TypeError"##,
        r##"proto-subclass date=25920000000,0,86400000"##,
        r##"proto-subclass stamp=25920000000,0,86400000"##,
        r##"proto-subclass fixed=2100,0,7"##,
        r##"proto-subclass num=5.0,2.5,5.0,1.25,5.0e+0"##,
        r##"proto-subclass boxnum=money,5.0,money,money"##,
        r##"proto-subclass str=bc,b,bc"##,
        r##"proto-subclass boxstr=text,bc,text,b,text"##,
        r##"final date=25920000000,0,86400000"##,
        r##"final stamp=25920000000,0,86400000"##,
        r##"final fixed=2100,0,7"##,
        r##"final num=5.0,2.5,5.0,1.25,5.0e+0"##,
        r##"final boxnum=5.0,5.0,money,money"##,
        r##"final str=bc,b,bc"##,
        r##"final boxstr=bc,bc,text,b,text"##,
        r##"top=11,7"##,
        r##"top-restored=0,Thu, 01 Jan 1970 00:00:00 GMT"##,
    ];
    let got = run_ok(PROGRAM);
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once and with no native code.
#[test]
fn method_override_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [("eager", "ZIPP_JIT_THRESHOLD", "1"), ("nojit", "ZIPP_NOJIT", "1")] {
        let out = std::process::Command::new(&exe)
            .arg("method_override_answers")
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
