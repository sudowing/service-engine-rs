use std::path::PathBuf;

use serde_json::Value;

use super::*;

fn repo_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

/// Decode the tagged values of `parity/fixtures/js-json.json` (see
/// `parity/tools/gen-core-goldens.mjs`) the way the Node generator does.
fn decode(v: &Value) -> JsValue {
    match v {
        Value::Array(items) => JsValue::Array(items.iter().map(decode).collect()),
        Value::Object(map) => {
            if let Some(Value::String(s)) = map.get("$num") {
                return JsValue::Number(js_parse_number_literal(s));
            }
            if let Some(d) = map.get("$date") {
                return JsValue::Date(d.as_f64().unwrap_or(f64::NAN));
            }
            if let Some(Value::Array(bytes)) = map.get("$buffer") {
                return JsValue::Buffer(bytes.iter().map(|b| b.as_u64().unwrap() as u8).collect());
            }
            if map.contains_key("$undefined") {
                return JsValue::Undefined;
            }
            if let Some(Value::Array(entries)) = map.get("$object") {
                return JsValue::Object(
                    entries
                        .iter()
                        .map(|e| (e[0].as_str().unwrap().to_owned(), decode(&e[1])))
                        .collect(),
                );
            }
            JsValue::Object(map.iter().map(|(k, x)| (k.clone(), decode(x))).collect())
        }
        other => JsValue::from(other.clone()),
    }
}

/// `Number(literal)` for the literals used in the golden.
fn js_parse_number_literal(s: &str) -> f64 {
    match s {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        other => other.parse().unwrap(),
    }
}

#[test]
fn json_stringify_matches_node_goldens() {
    let text = std::fs::read_to_string(repo_file("parity/fixtures/js-json.json")).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&text).unwrap();
    assert!(cases.len() > 40);
    let mut failures = Vec::new();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let value = decode(&case["value"]);
        let expected = case["json"].as_str().map(str::to_owned);
        // the generator records JS `undefined` (no output) as null
        let actual = value.to_json_string();
        if actual != expected {
            failures.push(format!("{name}: expected {expected:?} got {actual:?}"));
        }
        // serde output must be the same text as the exact writer
        if let Some(exact) = &expected {
            let via_serde = serde_json::to_string(&value).unwrap();
            if &via_serde != exact {
                failures.push(format!("{name}: serde gave {via_serde} expected {exact}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every JSON body recorded from the Node app must survive
/// JSON.parse -> JsValue -> JSON.stringify unchanged (key order included).
#[test]
fn recorded_fixture_bodies_round_trip() {
    let root = repo_file("parity/fixtures");
    let mut checked = 0;
    for dialect in std::fs::read_dir(&root).unwrap() {
        let dir = dialect.unwrap().path();
        if !dir.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&dir).unwrap() {
            let path = file.unwrap().path();
            let fixture: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let Some(body) = fixture.pointer("/response/body/json") else {
                continue;
            };
            let expected = serde_json::to_string(body).unwrap();
            let actual = JsValue::from(body.clone()).to_json_string().unwrap();
            assert_eq!(actual, expected, "{}", path.display());
            checked += 1;
        }
    }
    assert!(checked > 1000, "only {checked} fixture bodies found");
}

#[test]
fn number_to_string_follows_ecmascript() {
    for (n, s) in [
        (0.0, "0"),
        (-0.0, "0"),
        (1.0, "1"),
        (-2.5, "-2.5"),
        (1e21, "1e+21"),
        (1e20, "100000000000000000000"),
        (1e-7, "1e-7"),
        (1.5e-7, "1.5e-7"),
        (0.000001, "0.000001"),
        (123e-20, "1.23e-18"),
        (f64::NAN, "NaN"),
        (f64::NEG_INFINITY, "-Infinity"),
    ] {
        assert_eq!(js_number_to_string(n), s, "{n}");
    }
}

#[test]
fn integer_like_keys_enumerate_first() {
    let obj = JsValue::Object(IndexMap::from([
        ("b".to_owned(), JsValue::Number(1.0)),
        ("10".to_owned(), JsValue::Number(2.0)),
        ("2".to_owned(), JsValue::Number(3.0)),
        ("02".to_owned(), JsValue::Number(4.0)),
    ]));
    assert_eq!(
        obj.to_json_string().unwrap(),
        r#"{"2":3,"10":2,"b":1,"02":4}"#
    );
}

#[test]
fn json_parse_semantics() {
    let v = JsValue::from(serde_json::json!({ "a": 1, "b": [true, null, "x"] }));
    assert_eq!(
        v,
        JsValue::Object(IndexMap::from([
            ("a".to_owned(), JsValue::Number(1.0)),
            (
                "b".to_owned(),
                JsValue::Array(vec![JsValue::Bool(true), JsValue::Null, JsValue::from("x")])
            ),
        ]))
    );
}
