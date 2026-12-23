//! `serde_json` programs. The expected output is that of the crate itself
//! (1.0.157, default features).
#![cfg(feature = "rust")]

use zipp_vm::frontend::{compile_source, Frontend, RustMode};

const SCRIPT: Frontend = Frontend::Rust {
    mode: RustMode::Script,
};

#[track_caller]
fn same_as_serde(src: &str, expected: &str) {
    let mut compiled = compile_source(src, SCRIPT).expect("rust compile");
    let run = compiled.state_mut().run_init().map(|_| ());
    let out = String::from_utf8(compiled.state_mut().take_rust_output()).expect("utf8 output");
    for (i, (a, b)) in out.lines().zip(expected.lines()).enumerate() {
        assert_eq!(a, b, "line {}", i + 1);
    }
    assert_eq!(out, expected);
    run.expect("rust run");
}

#[test]
fn numbers_keep_their_type_and_digits() {
    same_as_serde(
        r##"
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Reading {
    x: f64,
    y: f32,
    n: i64,
    u: u64,
    o: Option<f64>,
    v: Vec<f64>,
    t: (f64, i32),
    m: BTreeMap<String, f64>,
    c: char,
}

fn main() {
    for f in [5.0f64, 0.1, 1e15, 1e16, 1.5e16, 1e-4, 1e-5, 1e-6, 1.5e-7, -0.0, 5e-324, 1e300, f64::NAN] {
        println!("{} {}", serde_json::to_string(&f).unwrap(), json!(f));
    }
    for f in [5.0f32, 0.1, 1e12, 1e13, 1e-6, 1e-7, 16777216.0] {
        println!("{} {}", serde_json::to_string(&f).unwrap(), json!(f));
    }
    let r = Reading {
        x: 5.0,
        y: 0.1,
        n: i64::MIN,
        u: u64::MAX,
        o: Some(2.0),
        v: vec![1.0, 2.5, 1e21],
        t: (4.0, 4),
        m: BTreeMap::from([("k".to_string(), 3.0)]),
        c: 'q',
    };
    let text = serde_json::to_string(&r).unwrap();
    println!("{text}");
    // The type of the variable decides what is read.
    let back: Reading = serde_json::from_str(&text).unwrap();
    println!("{back:?} {}", back == r);
    println!("{}", serde_json::to_string_pretty(&r.t).unwrap());
    println!("{}", serde_json::from_str::<Vec<f64>>("[1, 2.0, 3e2]").unwrap().iter().sum::<f64>() / 2.0);

    let v: Value = serde_json::from_str(r#"{"b": 5.0, "a": 5, "big": 9007199254740993, "s": "x", "l": [1.0, -0, 0]}"#).unwrap();
    println!("{v}");
    println!("{:?} {:?} {:?} {:?}", v["b"].as_i64(), v["b"].as_f64(), v["a"].as_f64(), v["big"].as_u64());
    println!("{} {} {}", v["b"].is_f64(), v["a"].is_i64(), v["l"][2].is_u64());
    println!("{} {} {} {}", v["a"] == 5, v["s"] == "x", v["s"] == *"y", v["none"].is_null());
    println!("{}", json!({"b": 1, "a": {"z": 1.0, "y": null}}) == json!({"a": {"y": null, "z": 1.0}, "b": 1}));
    println!("{:?} {:#}", v, json!({"b": [1, []], "a": {}}));
    let mut w = json!({"c": 1});
    w["b"] = json!(2.0);
    w["d"] = json!([1]);
    println!("{w} {}", serde_json::to_value(&r.v).unwrap());

    println!("{}", serde_json::to_string(&VecDeque::from([1i64, i64::MAX])).unwrap());
    println!("{:?}", serde_json::from_str::<BTreeSet<u8>>("[3, 1, 3]").unwrap());
    println!("{:?}", serde_json::from_str::<BTreeMap<u32, char>>(r#"{"2": "a", "10": "b"}"#).unwrap());
    println!("{:?}", serde_json::from_str::<f32>("16777217").unwrap());
}
"##,
        r##"5.0 5.0
0.1 0.1
1000000000000000.0 1000000000000000.0
1e+16 1e+16
1.5e+16 1.5e+16
0.0001 0.0001
0.00001 0.00001
1e-6 1e-6
1.5e-7 1.5e-7
-0.0 -0.0
5e-324 5e-324
1e+300 1e+300
null null
5.0 5.0
0.1 0.10000000149011612
1000000000000.0 999999995904.0
1e+13 9999999827968.0
0.000001 9.999999974752427e-7
1e-7 1.0000000116860974e-7
16777216.0 16777216.0
{"x":5.0,"y":0.1,"n":-9223372036854775808,"u":18446744073709551615,"o":2.0,"v":[1.0,2.5,1e+21],"t":[4.0,4],"m":{"k":3.0},"c":"q"}
Reading { x: 5.0, y: 0.1, n: -9223372036854775808, u: 18446744073709551615, o: Some(2.0), v: [1.0, 2.5, 1e21], t: (4.0, 4), m: {"k": 3.0}, c: 'q' } true
[
  4.0,
  4
]
151.5
{"a":5,"b":5.0,"big":9007199254740993,"l":[1.0,-0.0,0],"s":"x"}
None Some(5.0) Some(5.0) Some(9007199254740993)
true true true
true true false true
true
Object {"a": Number(5), "b": Number(5.0), "big": Number(9007199254740993), "l": Array [Number(1.0), Number(-0.0), Number(0)], "s": String("x")} {
  "a": {},
  "b": [
    1,
    []
  ]
}
{"b":2.0,"c":1,"d":[1]} [1.0,2.5,1e+21]
[1,9223372036854775807]
{1, 3}
{2: 'a', 10: 'b'}
16777216.0
"##,
    );
}

#[test]
fn attributes_and_errors() {
    same_as_serde(
        r##"
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Id(u32);
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Pair(u32, f64);
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Unit;
#[derive(Serialize, Deserialize, Debug, PartialEq, Default)]
#[serde(default)]
struct Options {
    depth: i32,
    scale: Option<f64>,
}
fn five() -> i32 {
    5
}
fn is_zero(n: &i32) -> bool {
    *n == 0
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    user_name: String,
    #[serde(default = "five")]
    max_items: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero", alias = "off", alias = "shift")]
    offset: i32,
    #[serde(skip)]
    cache: Option<i32>,
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
enum Shape {
    Empty,
    Circle(f64),
    Line(i32, i32),
    #[serde(rename = "rect", rename_all = "UPPERCASE")]
    Rect { w: f64, h: f64 },
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    KeyUp,
    Moved { x: f64 },
    Configured(Options),
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    A,
    B(i32),
    C(i32, i32),
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(untagged)]
enum Any {
    Int(i32),
    Float(f64),
    Text(String),
    List(Vec<Any>),
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Flat {
    id: u8,
    #[serde(flatten)]
    options: Options,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

fn both<T: Serialize + for<'a> Deserialize<'a> + std::fmt::Debug + PartialEq>(v: T) {
    let text = serde_json::to_string(&v).unwrap();
    let back: T = serde_json::from_str(&text).unwrap();
    println!("{text} {back:?} {}", back == v);
}
fn error<T: for<'a> Deserialize<'a> + std::fmt::Debug>(text: &str) {
    match serde_json::from_str::<T>(text) {
        Ok(v) => println!("{text} gives {v:?}"),
        Err(e) => println!("{e}"),
    }
}
fn read(text: &str) -> Result<Settings, Box<dyn std::error::Error>> {
    Ok(serde_json::from_str(text)?)
}

fn main() {
    both(Id(5));
    both(Pair(1, 2.0));
    both(Unit);
    both(vec![Shape::Empty, Shape::Circle(1.0), Shape::Line(1, 2), Shape::Rect { w: 1.0, h: 2.5 }]);
    both(vec![Event::KeyUp, Event::Moved { x: 3.0 }, Event::Configured(Options::default())]);
    both(vec![Adjacent::A, Adjacent::B(1), Adjacent::C(1, 2)]);
    both(vec![Any::Int(1), Any::Float(1.0), Any::Text("x".into()), Any::List(vec![Any::Int(2)])]);
    both(Flat { id: 1, options: Options { depth: 2, scale: None }, rest: BTreeMap::from([("z".to_string(), json!(1.0))]) });
    both(Settings { user_name: "a".into(), max_items: 1, tags: vec![], offset: 0, cache: None });
    println!("{:?}", read(r#"{"userName": "b", "shift": 3}"#).unwrap());
    println!("{}", read(r#"{"userName": "b", "extra": 3}"#).is_err());
    println!("{:?}", serde_json::from_str::<Options>("{\"scale\": 2}").unwrap());

    error::<Settings>("{}");
    error::<Settings>("{\n  \"userName\": 5\n}");
    error::<Settings>("5");
    error::<Vec<i32>>("[1, 2.5]");
    error::<Vec<u8>>("[1, 300]");
    error::<Vec<i32>>("[1, \"a\"]");
    error::<(i32, i32)>("[1]");
    error::<bool>("null");
    error::<char>("\"ab\"");
    error::<Shape>("\"Square\"");
    error::<Shape>("{\"rect\": {\"W\": 1}}");
    error::<u64>("18446744073709551616");
    for text in ["", "{", "[1,", "[1 2]", "{\"a\":1,}", "[1,]", "{a:1}", "tru", "1 2", "\"abc", "\"a\\qb\"", "01", "1.", "\n\n  x", "1e400", "{\"a\" 1}"] {
        error::<Value>(text);
    }
    println!("{:?}", serde_json::from_value::<Id>(json!("x")));
    println!("{:?}", serde_json::from_value::<Pair>(json!([1, 2])).unwrap());
}
"##,
        r##"5 Id(5) true
[1,2.0] Pair(1, 2.0) true
null Unit true
["Empty",{"Circle":1.0},{"Line":[1,2]},{"rect":{"W":1.0,"H":2.5}}] [Empty, Circle(1.0), Line(1, 2), Rect { w: 1.0, h: 2.5 }] true
[{"type":"key_up"},{"type":"moved","x":3.0},{"type":"configured","depth":0,"scale":null}] [KeyUp, Moved { x: 3.0 }, Configured(Options { depth: 0, scale: None })] true
[{"t":"A"},{"t":"B","c":1},{"t":"C","c":[1,2]}] [A, B(1), C(1, 2)] true
[1,1.0,"x",[2]] [Int(1), Float(1.0), Text("x"), List([Int(2)])] true
{"id":1,"depth":2,"scale":null,"z":1.0} Flat { id: 1, options: Options { depth: 2, scale: None }, rest: {"z": Number(1.0)} } true
{"userName":"a","maxItems":1} Settings { user_name: "a", max_items: 1, tags: [], offset: 0, cache: None } true
Settings { user_name: "b", max_items: 5, tags: [], offset: 3, cache: None }
true
Options { depth: 0, scale: Some(2.0) }
missing field `userName` at line 1 column 2
invalid type: integer `5`, expected a string at line 2 column 15
invalid type: integer `5`, expected struct Settings at line 1 column 1
invalid type: floating point `2.5`, expected i32 at line 1 column 7
invalid value: integer `300`, expected u8 at line 1 column 7
invalid type: string "a", expected i32 at line 1 column 7
invalid length 1, expected a tuple of size 2 at line 1 column 3
invalid type: null, expected a boolean at line 1 column 4
invalid value: string "ab", expected a character at line 1 column 4
unknown variant `Square`, expected one of `Empty`, `Circle`, `Line`, `rect` at line 1 column 8
missing field `H` at line 1 column 17
invalid type: floating point `1.8446744073709552e+19`, expected u64 at line 1 column 20
EOF while parsing a value at line 1 column 0
EOF while parsing an object at line 1 column 1
EOF while parsing a value at line 1 column 3
expected `,` or `]` at line 1 column 4
trailing comma at line 1 column 8
trailing comma at line 1 column 4
key must be a string at line 1 column 2
EOF while parsing a value at line 1 column 3
trailing characters at line 1 column 3
EOF while parsing a string at line 1 column 4
invalid escape at line 1 column 4
invalid number at line 1 column 2
EOF while parsing a value at line 1 column 2
expected value at line 3 column 3
number out of range at line 1 column 5
expected `:` at line 1 column 6
Err(Error("invalid type: string \"x\", expected u32", line: 0, column: 0))
Pair(1, 2.0)
"##,
    );
}

#[test]
fn values_have_typed_accessors() {
    same_as_serde(
        r##"
use serde_json::{json, Value};

fn total(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap(),
        Value::Array(a) => a.iter().map(total).sum(),
        Value::Object(m) => m.values().map(total).sum(),
        Value::String(s) => s.len() as f64,
        Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Null => 0.0,
    }
}

fn main() {
    let v = json!({ "n": 7, "f": 2.5, "l": [1, 2, 3], "o": { "k": "vv" }, "t": true });
    println!("{}", v["n"].as_i64().unwrap() / 2);
    println!("{}", v["n"].as_f64().unwrap() / 2.0);
    println!("{}", total(&v));
    let sum: i64 = v["l"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).sum();
    println!("{}", sum / 4);
    for (k, x) in v.as_object().unwrap() {
        println!("{k}={x}");
    }
    if let Some(s) = v["o"]["k"].as_str() {
        println!("{s} {}", s.len());
    }
    println!("{}", v["n"] == 7 && v["o"]["k"] == "vv" && v["t"] == true && v["f"] == 2.5);
    println!("{} {}", v["n"] != 8, v.get("zz").is_none());
    let name = v.get("o").and_then(|o| o.get("k")).and_then(|k| k.as_str()).unwrap_or("none");
    println!("{name} {}", v["n"].to_string() + "!");
    let items: Vec<Value> = (0..3).map(|i| json!({ "id": i, "half": i as f64 / 2.0 })).collect();
    println!("{}", Value::Array(items.clone()));
    println!("{}", json!({ "items": items, "n": items.len() }));
    if let Some(m) = v.as_object() {
        println!("{} {:?} {}", m.len(), m.keys().collect::<Vec<_>>(), m.contains_key("f"));
    }
}
"##,
        r##"3
3.5
18.5
1
f=2.5
l=[1,2,3]
n=7
o={"k":"vv"}
t=true
vv 2
true
true true
vv 7!
[{"half":0.0,"id":0},{"half":0.5,"id":1},{"half":1.0,"id":2}]
{"items":[{"half":0.0,"id":0},{"half":0.5,"id":1},{"half":1.0,"id":2}],"n":3}
5 ["f", "l", "n", "o", "t"] true
"##,
    );
}

#[test]
fn unsupported_attributes_do_not_compile() {
    for (attr, what) in [
        ("with = \"hex\"", "cannot find the function `hex::serialize`"),
        ("deserialize_with = \"missing\"", "cannot find the function `missing`"),
        ("getter = \"get\"", "serde attribute `getter`"),
    ] {
        let src = format!(
            "use serde::{{Deserialize, Serialize}};\n#[derive(Serialize, Deserialize)]\nstruct A {{ #[serde({attr})] id: Vec<u8> }}\nfn main() {{}}\n"
        );
        match compile_source(&src, SCRIPT) {
            Ok(_) => panic!("compiled with {attr}"),
            Err(e) => assert!(format!("{e:?}").contains(what), "{e:?}"),
        }
    }
}
