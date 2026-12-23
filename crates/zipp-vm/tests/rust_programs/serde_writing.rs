use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple, SerializeStructVariant, SerializeTupleStruct};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Default)]
enum Field<T> { #[default] Missing, Null, Value(T) }
impl<T> Field<T> { fn is_missing(&self) -> bool { matches!(self, Field::Missing) } }
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(d).map(|o| match o { Some(v) => Field::Value(v), None => Field::Null })
    }
}
impl<T: Serialize> Serialize for Field<T> {
    fn serialize<S>(&self, s: S) -> Result<S::Ok, S::Error> where S: Serializer {
        match self { Field::Missing | Field::Null => s.serialize_none(), Field::Value(v) => v.serialize(s) }
    }
}
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Patch {
    #[serde(default, skip_serializing_if = "Field::is_missing")] a: Field<String>,
    #[serde(default, skip_serializing_if = "Field::is_missing")] b: Field<Vec<Field<i32>>>,
    #[serde(default, skip_serializing_if = "Field::is_missing")] c: Field<BTreeMap<String, Field<bool>>>,
}

struct Point { x: i32, y: i32, tag: Option<String> }
impl Serialize for Point {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let n = if self.tag.is_some() { 3 } else { 2 };
        let mut st = serializer.serialize_struct("Point", n)?;
        st.serialize_field("x", &self.x)?;
        st.serialize_field("why", &(self.y * 2))?;
        if let Some(t) = &self.tag { st.serialize_field("tag", t)?; } else { st.skip_field("tag")?; }
        st.end()
    }
}
struct Pairs(Vec<(String, f64)>);
impl Serialize for Pairs {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 { m.serialize_entry(k, v)?; }
        m.serialize_key("end")?;
        m.serialize_value(&None::<u8>)?;
        m.end()
    }
}
struct Evens(u32);
impl Serialize for Evens {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut q = s.serialize_seq(None)?;
        for i in 0..self.0 { if i % 2 == 0 { q.serialize_element(&i)?; } }
        q.end()
    }
}
struct Rgb(u8, u8, u8);
impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() { s.serialize_str(&format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)) }
        else { let mut t = s.serialize_tuple(3)?; t.serialize_element(&self.0)?; t.end() }
    }
}
enum Shape { Circle { r: f64 }, Pair(i32, i32), Unit, New(Rgb) }
impl Serialize for Shape {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Shape::Circle { r } => { let mut v = s.serialize_struct_variant("Shape", 0, "circle", 1)?; v.serialize_field("r", r)?; v.end() }
            Shape::Pair(a, b) => { let mut v = s.serialize_tuple_struct("P", 2)?; v.serialize_field(a)?; v.serialize_field(b)?; v.end() }
            Shape::Unit => s.serialize_unit_variant("Shape", 2, "unit"),
            Shape::New(c) => s.serialize_newtype_variant("Shape", 3, "new", c),
        }
    }
}
struct Tags(Vec<&'static str>);
impl Serialize for Tags { fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_seq(self.0.iter().map(|t| t.len())) } }
struct Table(BTreeMap<u8, Rgb>);
impl Serialize for Table { fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_map(self.0.iter()) } }
struct Ver(u8, u8);
impl fmt::Display for Ver { fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "{}.{}", self.0, self.1) } }
impl Serialize for Ver { fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_str(self) } }
struct Secret;
impl Serialize for Secret { fn serialize<S: Serializer>(&self, _s: S) -> Result<S::Ok, S::Error> { Err(serde::ser::Error::custom("secrets stay here")) } }
struct Nums { i: i64, u: u8, f: f32, c: char, b: bool, o: Option<i8>, y: () }
impl Serialize for Nums {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct One<'a>(&'a Nums, u8);
        impl Serialize for One<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                match self.1 { 0 => s.serialize_i64(self.0.i), 1 => s.serialize_u8(self.0.u), 2 => s.serialize_f32(self.0.f), 3 => s.serialize_char(self.0.c),
                    4 => s.serialize_bool(self.0.b), 5 => match &self.0.o { Some(v) => s.serialize_some(v), None => s.serialize_none() }, 6 => { let _ = self.0.y; s.serialize_unit() }
                    7 => s.serialize_bytes(b"ab"), _ => s.serialize_newtype_struct("N", &self.0.i) }
            }
        }
        s.collect_seq((0..9).map(|k| One(self, k)))
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(from = "Raw", into = "Raw")]
struct Temp { c: f64 }
#[derive(Serialize, Deserialize)]
struct Raw { f: f64 }
impl From<Raw> for Temp { fn from(r: Raw) -> Self { Temp { c: (r.f - 32.0) / 1.8 } } }
impl From<Temp> for Raw { fn from(t: Temp) -> Self { Raw { f: t.c * 1.8 + 32.0 } } }
#[derive(Deserialize, Debug, Serialize, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(try_from = "i32")]
struct Even(i32);
impl TryFrom<i32> for Even { type Error = String; fn try_from(n: i32) -> Result<Self, String> { if n % 2 == 0 { Ok(Even(n)) } else { Err(format!("{n} is odd")) } } }

// A visitor that keeps the first key and hands on the rest.
#[derive(Debug, Deserialize)] struct Rest { n: i32, #[serde(default)] list: Vec<u8> }
#[derive(Debug)] struct First(String, Rest);
impl<'de> Deserialize<'de> for First {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = First;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("first") }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<First, A::Error> {
                let (k, _): (String, Value) = m.next_entry()?.ok_or_else(|| de::Error::custom("empty"))?;
                Ok(First(k, Rest::deserialize(de::value::MapAccessDeserializer::new(m))?))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<First, A::Error> {
                let k = s.next_element::<String>()?.ok_or_else(|| de::Error::invalid_length(0, &"a name first"))?;
                Ok(First(k, Rest::deserialize(de::value::SeqAccessDeserializer::new(s))?))
            }
        }
        d.deserialize_any(V)
    }
}
#[derive(Deserialize, Debug)] #[serde(field_identifier, rename_all = "snake_case")] enum Key { FirstName, #[serde(alias = "yrs")] Age, Other(String) }
#[derive(Deserialize, Debug)] #[serde(variant_identifier)] enum Var { One, Two }
#[derive(Deserialize, Debug, PartialEq, Eq, Hash)] enum Color { Red, #[serde(other)] Unknown }
#[derive(Deserialize, Serialize, Debug)] #[serde(untagged)] enum Id { Num(u64), Text(String), Pair(i32, i32), Obj { id: i8 }, Nil }
#[derive(Deserialize, Serialize, Debug)] #[serde(tag = "t", content = "c", rename_all = "UPPERCASE", rename_all_fields = "camelCase")] enum Adj { One(i32), Two { first_part: i32 }, Three }
#[derive(Deserialize, Serialize, Debug)] #[serde(rename_all(serialize = "kebab-case", deserialize = "camelCase"))] struct Both { long_name: i32, #[serde(rename(serialize = "o"))] other_one: i32 }
#[derive(Deserialize, Debug)] #[serde(deny_unknown_fields)] struct Strict { a: i32 }
#[derive(Deserialize, Serialize, Debug)] #[serde(tag = "type", rename = "thing")] struct Tagged { v: i32 }

fn show<T: for<'a> Deserialize<'a> + fmt::Debug>(t: &str) {
    match serde_json::from_str::<T>(t) { Ok(v) => println!("{v:?}"), Err(e) => println!("{e}") }
}
fn both<T: for<'a> Deserialize<'a> + Serialize + fmt::Debug>(t: &str) {
    match serde_json::from_str::<T>(t) { Ok(v) => println!("{v:?} {}", serde_json::to_string(&v).unwrap()), Err(e) => println!("{e}") }
}
fn main() {
    for t in ["{}", r#"{"a":null,"b":null}"#, r#"{"a":"x","b":[1,null,3],"c":{"k":null,"j":true}}"#, r#"{"a":5}"#, r#"{"b":[1,"2"]}"#, r#"{"c":{"k":3}}"#] { both::<Patch>(t); }
    println!("{:?}", serde_json::from_value::<Patch>(json!({"a": "v", "b": [null]})).unwrap());
    println!("{}", serde_json::to_string(&vec![Point { x: 1, y: 2, tag: None }, Point { x: 3, y: 4, tag: Some("t".into()) }]).unwrap());
    println!("{}", serde_json::to_string_pretty(&Pairs(vec![("a".into(), 1.0), ("b".into(), 2.5)])).unwrap());
    println!("{} {}", serde_json::to_string(&Evens(7)).unwrap(), json!({"c": Rgb(255, 0, 16), "p": Point { x: 0, y: 1, tag: None }}));
    println!("{}", serde_json::to_string(&[Shape::Circle { r: 1.0 }, Shape::Pair(1, 2), Shape::Unit, Shape::New(Rgb(1, 2, 3))]).unwrap());
    println!("{} {} {}", serde_json::to_string(&Tags(vec!["a", "bcd"])).unwrap(), serde_json::to_string(&Table(BTreeMap::from([(1, Rgb(0, 0, 0)), (2, Rgb(9, 9, 9))]))).unwrap(), serde_json::to_string(&Ver(1, 53)).unwrap());
    match serde_json::to_string(&vec![Secret]) { Ok(s) => println!("{s}"), Err(e) => println!("{e}") }
    println!("{}", serde_json::to_string(&Nums { i: -5, u: 7, f: 1.5, c: 'q', b: true, o: Some(-1), y: () }).unwrap());
    println!("{:?}", serde_json::to_value(Point { x: 1, y: 1, tag: None }).unwrap());
    both::<Temp>(r#"{"f":212}"#); both::<Temp>(r#"{"g":212}"#);
    both::<Even>("4"); both::<Even>("5"); both::<Vec<Even>>("[2, 3 , 4]"); show::<HashMap<String, Even>>(r#"{"a": 7}"#);
    for t in [r#"{"who":1,"n":2,"list":[1]}"#, r#"{"who":1,"list":[1]}"#, r#"{"who":1,"n":"x"}"#, r#"{"who":1,"n":3,"list":[300]}"#, "{}", r#"["a",5,[1]]"#, r#"["a",5,["1"]]"#, r#"["a","b",[]]"#, "[]", "3"] { show::<First>(t); }
    show::<HashMap<String, i32>>(r#"{"a":1}"#);
    for t in [r#""first_name""#, r#""yrs""#, r#""zip""#, "3.5"] { show::<Key>(t); }
    for t in [r#""One""#, r#""Two""#, r#""zip""#, "null"] { show::<Var>(t); }
    show::<Vec<Color>>(r#"["Red","Blue"]"#); show::<Color>("5");
    for t in ["5", "-5", r#""a""#, "[1,2]", "[1,2,3]", r#"{"id":4}"#, r#"{"id":400}"#, "null", "true"] { both::<Id>(t); }
    for t in [r#"{"t":"ONE","c":3}"#, r#"{"t":"TWO","c":{"firstPart":1}}"#, r#"{"t":"TWO","c":{"first_part":1}}"#, r#"{"t":"THREE"}"#, r#"{"t":"ONE"}"#, r#"{"t":"X","c":1}"#, r#"{"c":1}"#] { both::<Adj>(t); }
    both::<Both>(r#"{"longName":1,"otherOne":2}"#); both::<Both>(r#"{"longName":1,"o":2}"#);
    show::<Strict>(r#"{"a":1}"#); show::<Strict>(r#"{"a":1,"b":2}"#); show::<Strict>(r#"{"b":2}"#);
    both::<Tagged>(r#"{"type":"thing","v":1}"#); both::<Tagged>(r#"{"v":1}"#); both::<Tagged>(r#"{"type":"other","v":1}"#);
    println!("{:?}", serde_json::from_value::<(i32, i32)>(json!([1, 2, 3])).map_err(|e| e.to_string()));
    let v: Value = serde_json::from_str(r#"{"a":[1,2]}"#).unwrap();
    println!("{:?}", Vec::<i64>::deserialize(&v["a"]).unwrap());
}
