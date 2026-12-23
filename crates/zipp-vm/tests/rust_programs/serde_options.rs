use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;

fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

#[derive(Deserialize, Debug, Default)]
struct Patch {
    #[serde(default, deserialize_with = "double_option")]
    reason: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    minutes: Option<Option<i64>>,
}

// A hand-written Deserialize on a generic type.
#[derive(Debug, Default, Clone, PartialEq)]
enum Field<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(d)? {
            Some(v) => Field::Value(v),
            None => Field::Null,
        })
    }
}
#[derive(Debug, Default)]
struct Wrapped<T>(Option<Option<T>>);
impl<'de, T> Deserialize<'de> for Wrapped<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(d: D) -> Result<Wrapped<T>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::deserialize(d).map(|v| Wrapped(Some(v)))
    }
}
#[derive(Deserialize, Debug)]
struct P2 {
    #[serde(default)]
    a: Field<String>,
    #[serde(default)]
    b: Field<i64>,
    #[serde(default)]
    c: Wrapped<f64>,
}

// Untagged.
#[derive(Deserialize, Debug, Default)]
#[serde(untagged)]
enum U1<T> {
    #[default]
    #[serde(skip)]
    Missing,
    Set(Option<T>),
}
#[derive(Deserialize, Debug, Default)]
#[serde(untagged)]
enum U2<T> {
    #[default]
    #[serde(skip_deserializing)]
    Missing,
    Null,
    Value(T),
}
#[derive(Deserialize, Debug)]
#[serde(untagged)]
enum U3<T> {
    Value(T),
    Null,
}
#[derive(Deserialize, Debug)]
#[serde(untagged)]
enum U4<T> {
    Set(T),
    Clear(()),
}
#[derive(Deserialize, Debug)]
struct P3 {
    #[serde(default)]
    a: U1<String>,
    #[serde(default)]
    b: U2<i64>,
    c: Option<U3<i64>>,
    d: Option<U4<String>>,
}
#[derive(Deserialize, Serialize, Debug)]
enum Sk { A, #[serde(skip)] B, #[serde(skip_deserializing)] C(i32), #[serde(skip_serializing)] D }

fn main() {
    for t in [r#"{}"#, r#"{"reason":null,"minutes":null}"#, r#"{"reason":"x","minutes":5}"#, r#"{"reason":5}"#] {
        println!("{:?}", serde_json::from_str::<Patch>(t));
    }
    for t in [r#"{}"#, r#"{"a":null,"b":null,"c":null}"#, r#"{"a":"x","b":5,"c":1.5}"#, r#"{"b":"no"}"#] {
        println!("{:?}", serde_json::from_str::<P2>(t));
    }
    for t in [r#"{}"#, r#"{"a":null,"b":null,"c":null,"d":null}"#, r#"{"a":"x","b":5,"c":7,"d":"y"}"#, r#"{"b":"no"}"#] {
        println!("{:?}", serde_json::from_str::<P3>(t));
    }
    println!("{:?}", serde_json::from_str::<U4<String>>("null"));
    println!("{:?}", serde_json::from_str::<U3<Option<i64>>>("null"));
    for t in [r#""A""#, r#""B""#, r#"{"C":1}"#, r#""D""#] { println!("{:?}", serde_json::from_str::<Sk>(t)); }
    println!("{:?} {:?} {:?}", serde_json::to_string(&Sk::B).map_err(|e| e.to_string()), serde_json::to_string(&Sk::C(1)), serde_json::to_string(&Sk::D).map_err(|e| e.to_string()));
    println!("{}", json!({"ok": true}));
}
