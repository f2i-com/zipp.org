use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt::Display;
use std::str::FromStr;

mod helpers {
    use serde::de::{Deserialize, Deserializer, Error as DeError};
    pub fn from_text<'de, T, D>(d: D) -> Result<T, D::Error>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
        D: Deserializer<'de>,
    {
        let s = String::deserialize(d)?;
        s.trim().parse::<T>().map_err(D::Error::custom)
    }
    pub fn double<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
    where
        T: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Some(Option::deserialize(de)?))
    }
    pub fn trimmed<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let s: String = Deserialize::deserialize(d)?;
        if s.is_empty() {
            return Err(DeError::custom("must not be empty"));
        }
        Ok(s.trim().to_string())
    }
}
mod cents {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S>(v: &i64, s: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        s.serialize_str(&format!("{}.{:02}", v / 100, v % 100))
    }
    pub fn deserialize<'de, D>(d: D) -> Result<i64, D::Error>
    where
        D: Deserializer<'de>,
    {
        let f = f64::deserialize(d)?;
        Ok((f * 100.0).round() as i64)
    }
}
fn num_or_text<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        N(u32),
        S(String),
    }
    match Either::deserialize(d)? {
        Either::N(n) => Ok(n),
        Either::S(s) => s.parse().map_err(de::Error::custom),
    }
}
fn upper<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&v.to_uppercase())
}
fn joined<T: Display, S: Serializer>(v: &Vec<T>, s: S) -> Result<S::Ok, S::Error> {
    let parts: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    s.serialize_str(&parts.join("|"))
}
fn split<'de, T: FromStr, D: Deserializer<'de>>(d: D) -> Result<Vec<T>, D::Error>
where
    <T as FromStr>::Err: Display,
{
    let s = <String as Deserialize>::deserialize(d)?;
    s.split('|').map(|p| p.parse::<T>().map_err(<D::Error as de::Error>::custom)).collect()
}
fn seven() -> i32 {
    7
}
fn whole() -> Conf {
    Conf { host: "h".into(), port: 80, tags: vec!["t".into()] }
}

#[derive(Deserialize, Serialize, Debug, PartialEq)]
struct Row {
    #[serde(deserialize_with = "helpers::from_text")]
    n: u16,
    #[serde(deserialize_with = "helpers::from_text")]
    f: f64,
    #[serde(default, deserialize_with = "helpers::double", skip_serializing_if = "Option::is_none")]
    a: Option<Option<Vec<i32>>>,
    #[serde(with = "cents")]
    price: i64,
    #[serde(deserialize_with = "num_or_text")]
    k: u32,
    #[serde(deserialize_with = "helpers::trimmed", serialize_with = "upper")]
    name: String,
    #[serde(deserialize_with = "split", serialize_with = "joined")]
    list: Vec<i32>,
}
#[derive(Deserialize, Serialize, Debug)]
struct Gen<T: std::fmt::Debug> {
    #[serde(default, deserialize_with = "helpers::double")]
    #[serde(bound(deserialize = "T: Deserialize<'de>"))]
    v: Option<Option<T>>,
    id: u8,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(default = "whole", rename_all = "camelCase")]
struct Conf {
    host: String,
    port: u16,
    tags: Vec<String>,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(tag = "op")]
enum Op {
    Move {
        #[serde(default = "seven")]
        steps: i32,
        #[serde(deserialize_with = "helpers::from_text", default)]
        by: i64,
    },
    Say {
        #[serde(rename = "msg", serialize_with = "upper")]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
}

fn show<T: for<'a> Deserialize<'a> + Serialize + std::fmt::Debug>(t: &str) {
    match serde_json::from_str::<T>(t) {
        Ok(v) => println!("{v:?} {}", serde_json::to_string(&v).unwrap()),
        Err(e) => println!("{e}"),
    }
}

fn main() {
    show::<Row>(r#"{"n":" 12 ","f":"1.5","a":[1,2],"price":12.345,"k":"44","name":" bob ","list":"1|2|3"}"#);
    show::<Row>(r#"{"n":"12","f":"2","price":3,"k":5,"name":"x","list":"9"}"#);
    show::<Row>(r#"{"n":"12","f":"2","a":null,"price":3,"k":5,"name":"x","list":"9"}"#);
    show::<Row>(r#"{"n":"-1","f":"2","price":3,"k":5,"name":"x","list":"9"}"#);
    show::<Row>(r#"{"n":"1","f":"2","price":3,"k":"zz","name":"x","list":"9"}"#);
    show::<Row>(r#"{"n":"1","f":"2","price":3,"k":true,"name":"x","list":"9"}"#);
    show::<Row>(r#"{"n":"1","f":"2","price":3,"k":1,"name":"","list":"9"}"#);
    show::<Row>(r#"{"n":"1","f":"2","price":3,"k":1,"name":"a","list":"9|x"}"#);
    show::<Row>(r#"{"n":"1","f":"2","price":3,"k":1,"name":"a"}"#);
    show::<Row>(r#"{"n":1}"#);
    show::<Gen<String>>(r#"{"id":1,"v":"s"}"#);
    show::<Gen<f64>>(r#"{"id":1,"v":2}"#);
    show::<Gen<f64>>(r#"{"id":1,"v":null}"#);
    show::<Gen<Vec<Gen<u8>>>>(r#"{"id":1,"v":[{"id":2},{"id":3,"v":null},{"id":4,"v":9}]}"#);
    show::<Gen<u8>>(r#"{"id":1,"v":300}"#);
    show::<Gen<u8>>(r#"{"id":1}"#);
    show::<Conf>("{}");
    show::<Conf>(r#"{"port":1}"#);
    show::<Op>(r#"{"op":"Move","by":"5"}"#);
    show::<Op>(r#"{"op":"Move","steps":1}"#);
    show::<Op>(r#"{"op":"Say","msg":"hi"}"#);
    show::<Op>(r#"{"op":"Say","msg":"hi","to":"b"}"#);
    let m: HashMap<String, Gen<i64>> = serde_json::from_str(r#"{"x":{"id":1,"v":null}}"#).unwrap();
    println!("{m:?}");
    println!("{:?}", serde_json::from_value::<Gen<bool>>(serde_json::json!({"id": 3, "v": true})));
    println!("{:?}", serde_json::from_value::<Row>(serde_json::json!({"n": 3})));
}
