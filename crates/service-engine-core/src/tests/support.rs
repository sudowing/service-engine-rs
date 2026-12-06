//! Tagged-value codec shared with `parity/tools/gen-utils-goldens.mjs`, and
//! the golden files.

use std::path::PathBuf;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::js::JsThrow;
use crate::value::{JsValue, js_number_json};

pub fn repo_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

/// `parity/fixtures/utils.json`
pub static UTILS: LazyLock<Value> = LazyLock::new(|| {
    let text = std::fs::read_to_string(repo_file("parity/fixtures/utils.json")).unwrap();
    serde_json::from_str(&text).unwrap()
});

pub fn cases(section: &str) -> &'static [Value] {
    UTILS[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"))
}

/// Tagged JSON -> `JsValue` (the generator's `dec`).
pub fn decode(v: &Value) -> JsValue {
    match v {
        Value::Array(items) => JsValue::Array(items.iter().map(decode).collect()),
        Value::Object(map) => {
            if let Some(Value::String(s)) = map.get("$num") {
                return JsValue::Number(match s.as_str() {
                    "NaN" => f64::NAN,
                    "Infinity" => f64::INFINITY,
                    "-Infinity" => f64::NEG_INFINITY,
                    other => other.parse().unwrap(),
                });
            }
            if map.contains_key("$undefined") {
                return JsValue::Undefined;
            }
            if let Some(d) = map.get("$date") {
                return JsValue::Date(d.as_f64().unwrap_or(f64::NAN));
            }
            if let Some(Value::Array(bytes)) = map.get("$buffer") {
                return JsValue::Buffer(bytes.iter().map(|b| b.as_u64().unwrap() as u8).collect());
            }
            assert!(!map.contains_key("$function"), "functions have no JsValue");
            JsValue::Object(map.iter().map(|(k, x)| (k.clone(), decode(x))).collect())
        }
        other => JsValue::from(other.clone()),
    }
}

/// `JsValue` -> tagged JSON (the generator's `enc`), keys in JS order.
pub fn encode(v: &JsValue) -> Value {
    match v {
        JsValue::Undefined => json!({ "$undefined": true }),
        JsValue::Null => Value::Null,
        JsValue::Bool(b) => Value::Bool(*b),
        JsValue::Number(n) => {
            if n.is_nan() {
                json!({ "$num": "NaN" })
            } else if n.is_infinite() {
                json!({ "$num": if *n > 0.0 { "Infinity" } else { "-Infinity" } })
            } else if *n == 0.0 && n.is_sign_negative() {
                json!({ "$num": "-0" })
            } else {
                js_number_json(*n)
            }
        }
        JsValue::String(s) => Value::String(s.clone()),
        JsValue::Date(ms) => {
            json!({ "$date": if ms.is_finite() { js_number_json(*ms) } else { Value::Null } })
        }
        JsValue::Buffer(bytes) => json!({ "$buffer": bytes }),
        JsValue::Array(items) => Value::Array(items.iter().map(encode).collect()),
        JsValue::Object(map) => Value::Object(
            JsValue::ordered_entries(map)
                .into_iter()
                .map(|(k, x)| (k.clone(), encode(x)))
                .collect(),
        ),
    }
}

/// A call result as the generator's `attempt` records it.
pub fn encode_result(r: Result<JsValue, JsThrow>) -> Value {
    match r {
        Ok(v) => encode(&v),
        Err(JsThrow(message)) => json!({ "$throws": message }),
    }
}

/// Compare as text: key order matters (serde_json's `Map` equality ignores it).
pub fn same(actual: &Value, expected: &Value) -> bool {
    format!("{actual}") == format!("{expected}")
}

/// Ordered pairs -> the object `Object.fromEntries(pairs)` builds.
pub fn object_from_pairs(pairs: &Value) -> IndexMap<String, JsValue> {
    let mut out = IndexMap::new();
    for pair in pairs.as_array().unwrap() {
        out.insert(pair[0].as_str().unwrap().to_owned(), decode(&pair[1]));
    }
    out
}

/// Collect mismatches instead of stopping at the first one.
#[derive(Default)]
pub struct Failures(Vec<String>);

impl Failures {
    pub fn check(&mut self, ok: bool, what: impl FnOnce() -> String) {
        if !ok {
            self.0.push(what());
        }
    }
    pub fn assert_none(self, total: usize) {
        assert!(
            self.0.is_empty(),
            "{} of {total} cases differ:\n{}",
            self.0.len(),
            self.0
                .iter()
                .take(25)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
