#![cfg(feature = "rust")]
//! Whole programs whose output has to be that of rustc, serde 1.0.230 and
//! serde_json 1.0.157, recorded next to them.

use zipp_vm::embed::JsValue;
use zipp_vm::frontend::{compile_rust_program, compile_source, Frontend, RustMode, RustProgramConfig};

const SCRIPT: Frontend = Frontend::Rust {
    mode: RustMode::Script,
};

#[track_caller]
fn same_as_rustc(src: &str, expected: &str) {
    let mut compiled = compile_source(src, SCRIPT).expect("rust compile");
    let run = compiled.state_mut().run_init().map(|_| ());
    let out = String::from_utf8(compiled.state_mut().take_rust_output()).expect("utf8 output");
    let expected = expected.replace("\r\n", "\n");
    for (i, (a, b)) in out.lines().zip(expected.lines()).enumerate() {
        assert_eq!(a, b, "line {}", i + 1);
    }
    run.expect("rust run");
    assert_eq!(out, expected);
}

macro_rules! programs {
    ($($name:ident)*) => {$(
        #[test]
        fn $name() {
            same_as_rustc(
                include_str!(concat!("rust_programs/", stringify!($name), ".rs")),
                include_str!(concat!("rust_programs/", stringify!($name), ".txt")),
            );
        }
    )*};
}

programs! {
    serde_options
    serde_helpers
    serde_visitors
    serde_writing
    local_types
    tuple_rest
}

/// A request body that says "leave it", "clear it" and "set it" about a field.
#[test]
fn a_patch_tells_missing_fields_from_null() {
    let src = r##"
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Clone, Serialize)]
struct Delay { reason: Option<String>, minutes: Option<i64>, note: Option<String> }
fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where T: Deserialize<'de>, D: Deserializer<'de> {
    Deserialize::deserialize(de).map(Some)
}
enum Field<T> { Missing, Set(Option<T>) }
impl<T> Default for Field<T> { fn default() -> Self { Field::Missing } }
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(d).map(Field::Set)
    }
}
#[derive(Deserialize, Default)]
#[serde(untagged)]
enum Note { #[default] #[serde(skip)] Missing, Clear(()), Text(String) }
#[derive(Deserialize)]
struct PatchBody {
    #[serde(default, deserialize_with = "double_option")]
    reason: Option<Option<String>>,
    #[serde(default)]
    minutes: Field<i64>,
    #[serde(default)]
    note: Note,
}
fn from_text<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<i32>, D::Error> {
    let s = String::deserialize(d)?;
    s.split(',').map(|p| p.parse().map_err(serde::de::Error::custom)).collect()
}
#[derive(Deserialize)]
struct Find { #[serde(deserialize_with = "from_text")] ids: Vec<i32> }

type Shared = Arc<Mutex<Delay>>;
async fn change(State(s): State<Shared>, Path(id): Path<i64>, Json(body): Json<PatchBody>) -> impl IntoResponse {
    let mut d = s.lock().unwrap();
    if let Some(r) = body.reason { d.reason = r; }
    if let Field::Set(m) = body.minutes { d.minutes = m; }
    match body.note { Note::Missing => {} Note::Clear(()) => d.note = None, Note::Text(t) => d.note = Some(t) }
    (StatusCode::OK, Json(serde_json::json!({ "id": id, "delay": d.clone() })))
}
async fn find(Query(q): Query<Find>) -> Json<i32> { Json(q.ids.iter().sum()) }
fn router() -> Router {
    let state: Shared = Arc::new(Mutex::new(Delay { reason: Some("late".into()), minutes: Some(5), note: Some("n".into()) }));
    Router::new().route("/delays/:id", patch(change)).route("/find", get(find)).with_state(state)
}
"##;
    let cfg = RustProgramConfig { mode: "worker_boot".to_owned(), ..Default::default() };
    let mut compiled = compile_rust_program(src, cfg).expect("compile router");
    compiled.state_mut().run_init().expect("boot router");
    let mut request = |method: &str, uri: &str, body: &str| {
        let request = format!(r#"{{"method":"{method}","uri":"{uri}","headers":{{"content-type":"application/json"}},"body":{body:?}}}"#);
        match compiled.state_mut().call_global("__zipp_rs_worker_request", &[JsValue::String(request)]) {
            Ok(JsValue::String(s)) => s.replace('\\', ""),
            other => panic!("unexpected response: {other:?}"),
        }
    };
    for (body, delay) in [
        ("{}", r#"{"minutes":5,"note":"n","reason":"late"}"#),
        (r#"{"reason":null}"#, r#"{"minutes":5,"note":"n","reason":null}"#),
        (r#"{"reason":"rain","minutes":null}"#, r#"{"minutes":null,"note":"n","reason":"rain"}"#),
        (r#"{"minutes":9,"note":null}"#, r#"{"minutes":9,"note":null,"reason":"rain"}"#),
        (r#"{"note":"back"}"#, r#"{"minutes":9,"note":"back","reason":"rain"}"#),
    ] {
        let got = request("PATCH", "/delays/7", body);
        assert!(got.contains("\"status\":200") && got.contains(&format!(r#""delay":{delay}"#)), "{body}: {got}");
    }
    let got = request("PATCH", "/delays/7", r#"{"minutes":"x"}"#);
    assert!(got.contains("\"status\":400") && got.contains("expected i64"), "{got}");
    let got = request("GET", "/find?ids=1,2,30", "");
    assert!(got.contains("\"status\":200") && got.contains("33"), "{got}");
    let got = request("GET", "/find?ids=1,b", "");
    assert!(got.contains("\"status\":400"), "{got}");
}
