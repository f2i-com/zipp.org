use serde::de::{self, DeserializeOwned, IgnoredAny, MapAccess, SeqAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

#[derive(Debug, PartialEq, Clone, Copy)]
struct Span {
    secs: u64,
    nanos: u32,
}
impl<'de> Deserialize<'de> for Span {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "lowercase")]
        enum Field {
            Secs,
            Nanos,
        }
        struct SpanVisitor;
        impl<'de> Visitor<'de> for SpanVisitor {
            type Value = Span;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("struct Span")
            }
            fn visit_seq<V>(self, mut seq: V) -> Result<Span, V::Error>
            where
                V: SeqAccess<'de>,
            {
                let secs = seq.next_element()?.ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let nanos = seq.next_element()?.ok_or_else(|| de::Error::invalid_length(1, &self))?;
                Ok(Span { secs, nanos })
            }
            fn visit_map<V>(self, mut map: V) -> Result<Span, V::Error>
            where
                V: MapAccess<'de>,
            {
                let mut secs = None;
                let mut nanos = None;
                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Secs => {
                            if secs.is_some() {
                                return Err(de::Error::duplicate_field("secs"));
                            }
                            secs = Some(map.next_value()?);
                        }
                        Field::Nanos => {
                            if nanos.is_some() {
                                return Err(de::Error::duplicate_field("nanos"));
                            }
                            nanos = Some(map.next_value()?);
                        }
                    }
                }
                let secs = secs.ok_or_else(|| de::Error::missing_field("secs"))?;
                let nanos = nanos.ok_or_else(|| de::Error::missing_field("nanos"))?;
                Ok(Span { secs, nanos })
            }
        }
        const FIELDS: &[&str] = &["secs", "nanos"];
        deserializer.deserialize_struct("Span", FIELDS, SpanVisitor)
    }
}

// "string or struct", from serde's own documentation.
#[derive(Debug, Deserialize, Default)]
struct Build {
    context: String,
    #[serde(default)]
    args: BTreeMap<String, i32>,
}
#[derive(Debug)]
struct Void;
impl fmt::Display for Void {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "void")
    }
}
impl FromStr for Build {
    type Err = Void;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "bad" {
            return Err(Void);
        }
        Ok(Build { context: s.to_string(), args: BTreeMap::new() })
    }
}
fn string_or_struct<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    T: Deserialize<'de> + FromStr<Err = Void>,
    D: Deserializer<'de>,
{
    struct StringOrStruct<T>(PhantomData<fn() -> T>);
    impl<'de, T> Visitor<'de> for StringOrStruct<T>
    where
        T: Deserialize<'de> + FromStr<Err = Void>,
    {
        type Value = T;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("string or map")
        }
        fn visit_str<E>(self, value: &str) -> Result<T, E>
        where
            E: de::Error,
        {
            FromStr::from_str(value).map_err(|e: Void| E::custom(format!("bad build: {}", e)))
        }
        fn visit_map<M>(self, map: M) -> Result<T, M::Error>
        where
            M: MapAccess<'de>,
        {
            Deserialize::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_any(StringOrStruct(PhantomData))
}
#[derive(Debug, Deserialize)]
struct Service {
    #[serde(deserialize_with = "string_or_struct")]
    build: Build,
    #[serde(default)]
    n: i32,
}

// The largest of a list, without keeping the list; from the documentation.
fn deserialize_max<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    T: Deserialize<'de> + Ord,
    D: Deserializer<'de>,
{
    struct MaxVisitor<T>(PhantomData<fn() -> T>);
    impl<'de, T> Visitor<'de> for MaxVisitor<T>
    where
        T: Deserialize<'de> + Ord,
    {
        type Value = T;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a nonempty sequence of numbers")
        }
        fn visit_seq<S>(self, mut seq: S) -> Result<T, S::Error>
        where
            S: SeqAccess<'de>,
        {
            let mut max = seq.next_element()?.ok_or_else(|| de::Error::custom("no values in seq when looking for maximum"))?;
            while let Some(value) = seq.next_element()? {
                max = std::cmp::max(max, value);
            }
            Ok(max)
        }
    }
    let visitor = MaxVisitor(PhantomData);
    deserializer.deserialize_seq(visitor)
}
#[derive(Debug, Deserialize)]
struct Outer {
    id: String,
    #[serde(rename = "values", deserialize_with = "deserialize_max")]
    max_value: u64,
}

#[derive(Debug, Clone, PartialEq)]
enum Num {
    U(u64),
    I(i64),
    F(f64),
    S(String),
    B(bool),
    Nil,
    L(Vec<Num>),
    M(Vec<(String, Num)>),
}
struct NumVisitor;
impl<'de> Visitor<'de> for NumVisitor {
    type Value = Num;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "anything {}", 1)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Num, E> { Ok(Num::B(v)) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Num, E> {
        if v == 13 { Err(E::invalid_value(Unexpected::Unsigned(v), &"a lucky number")) } else { Ok(Num::U(v)) }
    }
    fn visit_i64<E>(self, v: i64) -> Result<Num, E> { Ok(Num::I(v)) }
    fn visit_f64<E>(self, v: f64) -> Result<Num, E> { Ok(Num::F(v)) }
    fn visit_string<E>(self, v: String) -> Result<Num, E> { Ok(Num::S(v)) }
    fn visit_str<E>(self, v: &str) -> Result<Num, E> where E: de::Error { self.visit_string(v.to_owned()) }
    fn visit_unit<E>(self) -> Result<Num, E> { Ok(Num::Nil) }
    fn visit_none<E>(self) -> Result<Num, E> { Ok(Num::Nil) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Num, A::Error> {
        let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(x) = seq.next_element::<Num>()? { out.push(x); }
        Ok(Num::L(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Num, A::Error> {
        let mut out = vec![];
        while let Some((k, v)) = map.next_entry::<String, Num>()? { out.push((k, v)); }
        Ok(Num::M(out))
    }
}
impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Num, D::Error> { d.deserialize_any(NumVisitor) }
}

struct Port(u16);
impl<'de> Deserialize<'de> for Port {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Port;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("a port") }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                u16::try_from(v).map(Port).map_err(|_| E::custom(format_args!("port out of range: {v}")))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v { "http" => Ok(Port(80)), other => Err(E::unknown_variant(other, &["http"])) }
            }
        }
        d.deserialize_any(V)
    }
}
impl fmt::Debug for Port { fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "Port#{}", self.0) } }

struct Skip { n: usize, last: Option<i8> }
impl<'de> Deserialize<'de> for Skip {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Skip;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("a map") }
            fn visit_map<A>(self, mut m: A) -> Result<Skip, A::Error> where A: MapAccess<'de> {
                let mut s = Skip { n: 0, last: None };
                while let Some(k) = m.next_key::<String>()? {
                    if k == "last" { s.last = m.next_value()?; } else { let _: IgnoredAny = m.next_value()?; s.n += 1; }
                }
                Ok(s)
            }
        }
        d.deserialize_map(V)
    }
}
struct Opt(Option<u8>);
impl<'de> Deserialize<'de> for Opt {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Opt;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("an optional byte") }
            fn visit_none<E>(self) -> Result<Opt, E> { Ok(Opt(None)) }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Opt, D::Error> { Ok(Opt(Some(u8::deserialize(d)? + 1))) }
        }
        d.deserialize_option(V)
    }
}

fn read<T: DeserializeOwned + fmt::Debug>(t: &str) {
    match serde_json::from_str::<T>(t) {
        Ok(v) => println!("{v:?}"),
        Err(e) => println!("{e}"),
    }
}
fn main() {
    for t in [r#"{"secs":1,"nanos":2}"#, "[3,4]", "[3]", "[]", r#"{"secs":1}"#, r#"{"secs":1,"x":2}"#, "5", r#"{"secs":"a"}"#, "[1,2,3]", "null"] {
        read::<Span>(t);
    }
    read::<Vec<Span>>(r#"[{"secs":1,"nanos":2}, [5,6], {"secs":1}, 4]"#);
    for t in [r#"{"build":"./dir","n":4}"#, r#"{"build":{"context":"c","args":{"a":1}}}"#, r#"{"build":{"contex":"c"}}"#, r#"{"build":"bad","n":4}"#, r#"{"build":5}"#, r#"{"n":5}"#] {
        read::<Service>(t);
    }
    for t in [r#"{"id":"a","values":[256,100,384,314]}"#, r#"{"id":"a","values":[]}"#, r#"{"id":"a","values":[1,"x"]}"#, r#"{"id":"a","values":7}"#] {
        read::<Outer>(t);
    }
    for t in ["1", "-1", "1.5", "\"s\"", "true", "null", r#"[1,[2.0,"\u0041"],{"k":null,"j":[]}]"#, "13", "[1, 13]", r#"{"a": 13, "b": 2}"#, r#"{"a": {"b": 13}}"#, "18446744073709551615"] {
        read::<Num>(t);
    }
    read::<HashMap<String, Num>>(r#"{"a": 13 }"#);
    for t in ["8080", "70000", "\"http\"", "\"ftp\"", "null", "-4", "1.5"] {
        read::<Port>(t);
    }
    read::<Vec<Port>>("[1, 70000 , 3]");
    read::<Vec<Option<Port>>>("[1, null, \"http\"]");
    for t in [r#"{"a":[1,2],"last":5,"b":{}}"#, "{}", "[]"] {
        match serde_json::from_str::<Skip>(t) { Ok(s) => println!("{} {:?}", s.n, s.last), Err(e) => println!("{e}") }
    }
    for t in ["4", "null", "\"x\""] {
        match serde_json::from_str::<Opt>(t) { Ok(s) => println!("{:?}", s.0), Err(e) => println!("{e}") }
    }
    println!("{:?}", serde_json::from_value::<Num>(serde_json::json!({"z": [1, 2.5], "a": "t"})).unwrap());
    println!("{:?}", Span::deserialize(serde_json::json!([8, 9])).unwrap());
    let v = serde_json::json!({"secs": 7, "nanos": 1});
    println!("{:?}", Span::deserialize(&v).unwrap());
    let mut de = serde_json::Deserializer::from_str("[1,2]");
    println!("{:?}", Vec::<u8>::deserialize(&mut de));
}
