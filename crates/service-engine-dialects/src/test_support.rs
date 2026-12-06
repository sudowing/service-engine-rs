//! Shared by the dialect tests: the parity fixtures and the tagged-value
//! codec of `parity/tools/gen-*.mjs`.

use std::path::PathBuf;

use serde_json::{Value, json};
use service_engine_core::validation::{Schema, SchemaKind};
use service_engine_core::value::{JsValue, js_number_json};

pub fn fixture(rel: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../parity/fixtures")
        .join(rel);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// Tagged JSON -> `JsValue`.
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
            JsValue::Object(map.iter().map(|(k, x)| (k.clone(), decode(x))).collect())
        }
        other => JsValue::from(other.clone()),
    }
}

/// `JsValue` -> tagged JSON, keys in JS order.
pub fn encode(v: &JsValue) -> Value {
    match v {
        JsValue::Undefined => json!({ "$undefined": true }),
        JsValue::Number(n) if n.is_nan() => json!({ "$num": "NaN" }),
        JsValue::Number(n) if n.is_infinite() => {
            json!({ "$num": if *n > 0.0 { "Infinity" } else { "-Infinity" } })
        }
        JsValue::Number(n) if *n == 0.0 && n.is_sign_negative() => json!({ "$num": "-0" }),
        JsValue::Number(n) => js_number_json(*n),
        JsValue::Array(items) => Value::Array(items.iter().map(encode).collect()),
        JsValue::Object(map) => Value::Object(
            JsValue::ordered_entries(map)
                .into_iter()
                .map(|(k, x)| (k.clone(), encode(x)))
                .collect(),
        ),
        other => other.to_json_value(),
    }
}

/// `describeJoi` of `dialects.spec.ts`.
pub fn describe(schema: &Schema) -> Value {
    let mut rules = Vec::new();
    if schema.integer {
        rules.push("integer".to_owned());
    }
    if let Some(n) = schema.max_length {
        rules.push(format!("max{{\"limit\":{n}}}"));
    }
    let mut invalid: Vec<&str> = schema.markers.iter().map(|m| m.description()).collect();
    invalid.sort_unstable();
    let kind = match schema.kind {
        SchemaKind::String => "string",
        SchemaKind::Number => "number",
        SchemaKind::Boolean => "boolean",
    };
    json!({ "type": kind, "rules": rules, "invalid": invalid })
}
