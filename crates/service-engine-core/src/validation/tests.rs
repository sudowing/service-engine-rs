//! `src/tests/validation.spec.ts`, the Joi goldens of
//! `parity/fixtures/validation.json` (`parity/tools/gen-validation-goldens.mjs`)
//! and a replay of every `validation_error` the parity harness recorded.

use std::path::PathBuf;

use indexmap::IndexMap;
use serde_json::Value;

use super::*;
use crate::naming::pascal_case;
use crate::tests::support::{decode, encode};
use crate::value::JsValue;

fn repo_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn goldens() -> Value {
    let text = std::fs::read_to_string(repo_file("parity/fixtures/validation.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// A column validator from its Joi description (see the generator).
fn schema_from(desc: &Value) -> Schema {
    let mut schema = Schema::new(serde_json::from_value(desc["type"].clone()).unwrap());
    for rule in desc["rules"].as_array().unwrap() {
        match rule["name"].as_str().unwrap() {
            "integer" => schema = schema.integer(),
            "max" => schema = schema.max(rule["args"]["limit"].as_u64().unwrap() as usize),
            other => panic!("unsupported Joi rule {other}"),
        }
    }
    for marker in desc["invalid"].as_array().unwrap() {
        let m = Marker::ALL
            .into_iter()
            .find(|m| m.description() == marker.as_str().unwrap())
            .unwrap_or_else(|| panic!("unknown marker {marker}"));
        schema = schema.invalid([m]);
    }
    schema = schema
        .truthy(desc["truthy"].as_array().unwrap().iter().map(decode))
        .falsy(desc["falsy"].as_array().unwrap().iter().map(decode));
    if desc["required"] == Value::Bool(true) {
        schema = schema.required();
    }
    schema
}

fn validator_from(desc: &Value) -> ResourceValidator {
    ResourceValidator::new(
        desc.as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), schema_from(v)))
            .collect(),
    )
}

fn outcome(
    r: Result<JsValue, Box<ValidationError>>,
) -> (Option<String>, Option<Value>, Option<String>) {
    match r {
        Ok(v) => (None, Some(encode(&v)), None),
        Err(e) => (e.to_js().to_json_string(), None, Some(e.message())),
    }
}

#[test]
fn validate_one_or_many_matches_joi() {
    let g = goldens();
    let base = validator_from(&g["synthetic"]);
    let cases = g["cases"].as_array().unwrap();
    let mut failures = Vec::new();
    for c in cases {
        let op = c["operation"].as_str().unwrap();
        let validator = modify_validator(&base, op);
        let (error, value, message) =
            outcome(validator.validate_one_or_many(&decode(&c["payload"])));
        let ok = error.as_deref() == c["error"].as_str()
            && message.as_deref() == c["message"].as_str()
            && value.map(|v| v.to_string()) == c.get("value").map(Value::to_string);
        if !ok {
            failures.push(format!(
                "{op} {}:\n  got      {error:?} {message:?}\n  expected {} {}",
                c["payload"],
                c["error"],
                c.get("value").unwrap_or(&Value::Null)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        cases.len(),
        failures[..failures.len().min(20)].join("\n")
    );
}

/// The operation and resource a recorded request validated against.
fn target(fixture: &Value, names: &[String]) -> Option<(String, &'static str)> {
    let req = &fixture["request"];
    let by_method_name = |method: &str| {
        ["Create", "Read", "Update", "Delete", "Search"]
            .into_iter()
            .find_map(|op| {
                let rest = method.strip_prefix(op)?;
                let name = names.iter().find(|n| pascal_case(n) == rest)?;
                Some((
                    name.clone(),
                    match op {
                        "Create" => "create",
                        "Read" => "read",
                        "Update" => "update",
                        "Delete" => "delete",
                        _ => "search",
                    },
                ))
            })
    };
    match req["kind"].as_str()? {
        "rest" => {
            let path = req["path"].as_str()?;
            let mut parts = path.trim_start_matches('/').split('/').skip(2);
            let resource = parts.next()?.to_owned();
            let record = parts.next() == Some("record");
            let op = match (req["method"].as_str()?, record) {
                ("POST", _) => "create",
                ("GET", true) => "read",
                ("PUT", _) => "update",
                ("DELETE", _) => "delete",
                _ => return None,
            };
            Some((resource, op))
        }
        "grpc" => by_method_name(req["method"].as_str()?),
        "graphql" => {
            let query = req["body"]["query"].as_str().or(req["query"].as_str())?;
            let start = query.find('{')? + 1;
            let method = query[start..]
                .trim_start()
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()?;
            by_method_name(method)
        }
        _ => None,
    }
}

fn find_errors<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(map) => {
            if map.contains_key("_original") && map.contains_key("details") {
                out.push(v);
                return;
            }
            map.values().for_each(|x| find_errors(x, out));
        }
        Value::Array(items) => items.iter().for_each(|x| find_errors(x, out)),
        _ => {}
    }
}

/// Every Joi error body recorded from the Node app (REST 400s, GraphQL
/// `extensions.detail`, gRPC details) is reproduced byte for byte by the
/// validators Node built for that dialect.
#[test]
fn recorded_validation_errors_replay() {
    let g = goldens();
    let mut checked = 0;
    let mut failures = Vec::new();
    for (dialect, resources) in g["validators"].as_object().unwrap() {
        let names: Vec<String> = resources.as_object().unwrap().keys().cloned().collect();
        let dir = repo_file("parity/fixtures").join(dialect);
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        for path in files {
            let fixture: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let mut errors = Vec::new();
            find_errors(&fixture["response"], &mut errors);
            if errors.is_empty() {
                continue;
            }
            let id = path.file_stem().unwrap().to_string_lossy().into_owned();
            let Some((resource, op)) = target(&fixture, &names) else {
                failures.push(format!("{dialect}/{id}: cannot tell which validator ran"));
                continue;
            };
            let expander = validation_expander(&validator_from(&resources[&resource]), &[]);
            let validator = expander.schema.get(op).unwrap();
            let keys = &expander.meta.unique_key_components;
            for expected in errors {
                let original = decode(&expected["_original"]);
                let got = validator
                    .validate_one_or_many(&original)
                    .err()
                    .or_else(|| {
                        // `Resource::update`'s check after validation (P3)
                        match &original {
                            JsValue::Object(fields)
                                if op == "update" && fields.keys().all(|f| keys.contains(f)) =>
                            {
                                Some(Box::new(super::empty_update_error(&original, keys)))
                            }
                            _ => None,
                        }
                    })
                    .and_then(|e| e.to_js().to_json_string());
                let expected = serde_json::to_string(expected).unwrap();
                if got.as_deref() != Some(expected.as_str()) {
                    failures.push(format!("{dialect}/{id} ({resource} {op}):\n  got      {got:?}\n  expected {expected}"));
                }
                checked += 1;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(checked >= 140, "only {checked} recorded errors");
}

// ------------------------------------------------------------------ validation.spec.ts

fn report(schema: Schema) -> FieldReport {
    let v = ResourceValidator::new(IndexMap::from([("field".to_owned(), schema)]));
    validator_inspector(&v, &[]).shift_remove("field").unwrap()
}

#[test]
fn flags_unique_key_components_by_type() {
    for (schema, kind) in [
        (joi_unique_key_component_string(), SchemaKind::String),
        (joi_unique_key_component_number(), SchemaKind::Number),
        (joi_unique_key_component_boolean(), SchemaKind::Boolean),
    ] {
        let r = report(schema);
        assert_eq!(r.field_type, kind);
        assert!(r.key_component);
    }
}

#[test]
fn flags_geo_query_fields_and_soft_delete_flags() {
    assert_eq!(
        report(joi_geofield_point()).geoquery_type,
        Some(GeoqueryType::Point)
    );
    assert_eq!(
        report(joi_geofield_polygon()).geoquery_type,
        Some(GeoqueryType::Polygon)
    );
    assert!(report(Schema::boolean().invalid([Marker::SoftDelete])).soft_delete_flag);
}

#[test]
fn still_validates_ordinary_values() {
    let schema = joi_unique_key_component_number();
    assert_eq!(
        schema.validate(&JsValue::Number(5.0)).unwrap(),
        JsValue::Number(5.0)
    );
    let error = schema.validate(&JsValue::from("x")).unwrap_err();
    assert!(error.message().contains("must be a number"));
}
