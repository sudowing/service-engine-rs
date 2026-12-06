//! The `utils.ts` port against `parity/fixtures/utils.json`, generated from
//! the Node implementation by `parity/tools/gen-utils-goldens.mjs`.

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::support::{
    Failures, UTILS, cases, decode, encode, encode_result, object_from_pairs, same,
};
use crate::constants::SYMBOLS_GEO_POINT;
use crate::context::{context_transformer, normalize_context_aliases, query_context_parser};
use crate::geo::wkt_to_geojson;
use crate::interop::{SelectionNode, encode_struct, extract_selected_fields};
use crate::js::{string_to_number, to_js_string, to_number, truthy};
use crate::naming::{pascal_case, snake_case, transform_name_for_resolver};
use crate::payload::{gql_parse_payload, string_values};
use crate::permissions::{ServicePermissions, publication_policy, subquery_input_resources};
use crate::resource::ApiType;
use crate::search::{SearchParse, search_query_parser};
use crate::service::DbResources;
use crate::typecast::{cast_boolean, cast_number};
use crate::validation::{Marker, ResourceValidator, Schema};
use crate::value::JsValue;

#[test]
fn change_case() {
    let all = cases("changeCase");
    let mut f = Failures::default();
    for c in all {
        let input = c["input"].as_str().unwrap();
        for (what, actual) in [
            ("pascal", pascal_case(input)),
            ("snake", snake_case(input)),
            ("resolver", transform_name_for_resolver(input)),
        ] {
            let expected = c[what].as_str().unwrap();
            f.check(actual == expected, || {
                format!("{what}({input:?}): {actual:?} != {expected:?}")
            });
        }
    }
    f.assert_none(all.len());
}

#[test]
fn number_conversions() {
    let all = cases("jsNumber");
    let mut f = Failures::default();
    for c in all {
        let input = c["input"].as_str().unwrap();
        let s = JsValue::from(input);
        let n = encode(&JsValue::Number(string_to_number(input)));
        f.check(same(&n, &c["number"]), || {
            format!("Number({input:?}) = {n} != {}", c["number"])
        });
        let cn = encode(&cast_number(&s));
        f.check(same(&cn, &c["castNumber"]), || {
            format!("castNumber({input:?}) = {cn}")
        });
        let cb = cast_boolean(&s);
        f.check(Value::Bool(cb) == c["castBoolean"], || {
            format!("castBoolean({input:?}) = {cb}")
        });
    }
    f.assert_none(all.len());
}

#[test]
fn value_conversions() {
    let all = cases("jsString");
    let mut f = Failures::default();
    for c in all {
        let v = decode(&c["value"]);
        let s = to_js_string(&v);
        f.check(s == c["string"].as_str().unwrap(), || {
            format!("String({v:?}) = {s:?}")
        });
        let n = encode(&JsValue::Number(to_number(&v)));
        f.check(same(&n, &c["number"]), || format!("Number({v:?}) = {n}"));
        f.check(Value::Bool(truthy(&v)) == c["boolean"], || {
            format!("Boolean({v:?})")
        });
        f.check(Value::Bool(cast_boolean(&v)) == c["castBoolean"], || {
            format!("castBoolean({v:?})")
        });
        let cn = encode(&cast_number(&v));
        f.check(same(&cn, &c["castNumber"]), || {
            format!("castNumber({v:?}) = {cn}")
        });
    }
    f.assert_none(all.len());
}

fn scalar_schema(name: &str) -> Schema {
    match name {
        "string" => Schema::string(),
        "string.max(3)" => Schema::string().max(3),
        "number" => Schema::number(),
        "number.integer" => Schema::number().integer(),
        "boolean" => Schema::boolean(),
        "boolean.truthy(1,'1').falsy(0,'0')" => Schema::boolean()
            .truthy([JsValue::Number(1.0), JsValue::from("1")])
            .falsy([JsValue::Number(0.0), JsValue::from("0")]),
        "string.required" => Schema::string().required(),
        "number.required" => Schema::number().required(),
        other => panic!("unknown schema {other}"),
    }
}

#[test]
fn joi_scalar_rules() {
    let all = cases("joiScalar");
    let mut f = Failures::default();
    for c in all {
        let schema = scalar_schema(c["schema"].as_str().unwrap());
        let input = decode(&c["input"]);
        let actual = match schema.validate(&input) {
            Ok(v) => json!({ "value": encode(&v) }),
            Err(e) => json!({ "error": {
                "type": e.details[0].code,
                "message": e.details[0].message,
                "original": encode(&e.original),
            } }),
        };
        let expected = match c.get("error") {
            Some(e) => json!({ "error": e }),
            None => json!({ "value": c["value"] }),
        };
        f.check(same(&actual, &expected), || {
            format!("{} {}: {actual} != {expected}", c["schema"], c["input"])
        });
    }
    f.assert_none(all.len());
}

/// `searchValidator` of the generator.
fn search_validator() -> ResourceValidator {
    ResourceValidator::new(IndexMap::from([
        ("alpha".to_owned(), Schema::string().required()),
        ("bravo".to_owned(), Schema::string()),
        ("charlie".to_owned(), Schema::number()),
        ("delta".to_owned(), Schema::number().integer()),
        ("echo".to_owned(), Schema::boolean()),
        (
            "sqlite_bool".to_owned(),
            Schema::boolean()
                .truthy([JsValue::Number(1.0), JsValue::from("1")])
                .falsy([JsValue::Number(0.0), JsValue::from("0")]),
        ),
        ("short".to_owned(), Schema::string().max(3)),
        (
            "mike".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POINT),
        ),
        (
            "zulu".to_owned(),
            Schema::boolean().invalid([Marker::SoftDelete]),
        ),
    ]))
}

/// `{ errors, components }` as the Node objects are shaped (a component's
/// `type` member exists even when undefined).
pub fn search_parse_js(parse: &SearchParse) -> JsValue {
    let errors = parse
        .errors
        .iter()
        .map(|e| {
            JsValue::Object(IndexMap::from([
                ("field".to_owned(), JsValue::from(e.field.as_str())),
                ("error".to_owned(), JsValue::from(e.error.as_str())),
            ]))
        })
        .collect();
    let components = parse
        .components
        .iter()
        .map(|c| {
            JsValue::Object(IndexMap::from([
                ("field".to_owned(), JsValue::from(c.field.as_str())),
                ("rawValue".to_owned(), c.raw_value.clone()),
                ("operation".to_owned(), JsValue::from(c.operation.as_str())),
                (
                    "type".to_owned(),
                    c.field_type.map_or(JsValue::Undefined, |t| {
                        JsValue::from(serde_json::to_value(t).unwrap())
                    }),
                ),
                ("value".to_owned(), c.value.clone()),
            ]))
        })
        .collect();
    JsValue::Object(IndexMap::from([
        ("errors".to_owned(), JsValue::Array(errors)),
        ("components".to_owned(), JsValue::Array(components)),
    ]))
}

#[test]
fn search_query_parser_matches_node() {
    let validator = search_validator();
    let all = cases("searchQueryParser");
    let mut f = Failures::default();
    for c in all {
        let query = object_from_pairs(&c["pairs"]);
        let separator = decode(&c["separator"]);
        let separator = match &separator {
            JsValue::String(s) => Some(s.as_str()),
            _ => None,
        };
        let actual = encode_result(
            search_query_parser(&validator, &query, separator).map(|p| search_parse_js(&p)),
        );
        f.check(same(&actual, &c["result"]), || {
            format!(
                "{} sep={}:\n  got      {actual}\n  expected {}",
                c["pairs"], c["separator"], c["result"]
            )
        });
    }
    f.assert_none(all.len());
}

fn api_type(name: &str) -> ApiType {
    serde_json::from_value(json!(name)).unwrap()
}

#[test]
fn query_context_parser_matches_node() {
    let validator = search_validator();
    let all = cases("queryContextParser");
    let mut f = Failures::default();
    for c in all {
        let query = object_from_pairs(&c["pairs"]);
        let actual = encode_result(
            query_context_parser(
                &validator,
                &query,
                api_type(c["apiType"].as_str().unwrap()),
                &[],
                None,
            )
            .map(|(errors, context)| {
                let errors = errors
                    .iter()
                    .map(|e| JsValue::from(serde_json::to_value(e).unwrap()))
                    .collect();
                JsValue::Object(IndexMap::from([
                    ("errors".to_owned(), JsValue::Array(errors)),
                    ("context".to_owned(), JsValue::Object(context)),
                ]))
            }),
        );
        f.check(same(&actual, &c["result"]), || {
            format!(
                "{} {}:\n  got      {actual}\n  expected {}",
                c["apiType"], c["pairs"], c["result"]
            )
        });
    }
    f.assert_none(all.len());
}

#[test]
fn context_transformer_matches_node() {
    let all = cases("contextTransformer");
    let mut f = Failures::default();
    for c in all {
        let actual = encode_result(context_transformer(
            c["key"].as_str().unwrap(),
            &decode(&c["value"]),
        ));
        f.check(same(&actual, &c["result"]), || {
            format!("{} {}: {actual} != {}", c["key"], c["value"], c["result"])
        });
    }
    f.assert_none(all.len());
}

#[test]
fn normalize_context_aliases_matches_node() {
    for c in cases("normalizeContextAliases") {
        let JsValue::Object(input) = decode(&c["input"]) else {
            panic!()
        };
        let actual = encode(&JsValue::Object(normalize_context_aliases(&input)));
        assert!(
            same(&actual, &c["result"]),
            "{}: {actual} != {}",
            c["input"],
            c["result"]
        );
    }
}

fn optional_str(v: &JsValue) -> Option<String> {
    match v {
        JsValue::Undefined => None,
        other => Some(to_js_string(other)),
    }
}

#[test]
fn gql_parse_payload_matches_node() {
    for c in cases("gqlParsePayload") {
        let sep = optional_str(&decode(&c["separator"]));
        let actual = encode_result(
            gql_parse_payload(&decode(&c["input"]), sep.as_deref()).map(JsValue::Object),
        );
        assert!(
            same(&actual, &c["result"]),
            "{}: {actual} != {}",
            c["input"],
            c["result"]
        );
    }
}

#[test]
fn string_values_matches_node() {
    for c in cases("stringValues") {
        let sep = optional_str(&decode(&c["separator"]));
        let actual =
            encode_result(string_values(&decode(&c["input"]), sep.as_deref()).map(JsValue::Object));
        assert!(
            same(&actual, &c["result"]),
            "{}: {actual} != {}",
            c["input"],
            c["result"]
        );
    }
}

#[test]
fn encode_struct_matches_node() {
    for c in cases("encodeStruct") {
        if c["input"].to_string().contains("$function") {
            // a JS function has no JsValue; Node throws "not supported" like Buffer
            assert_eq!(c["result"], json!({ "$throws": "not supported" }));
            continue;
        }
        let actual = encode_result(encode_struct(&decode(&c["input"])));
        assert!(
            same(&actual, &c["result"]),
            "{}: {actual} != {}",
            c["input"],
            c["result"]
        );
    }
}

#[test]
fn wkb_to_geojson_matches_node() {
    let all = cases("wktToGeoJSON");
    let mut f = Failures::default();
    for c in all {
        let actual = encode_result(wkt_to_geojson(&decode(&c["hex"])));
        f.check(same(&actual, &c["result"]), || {
            format!("{} {}: {actual} != {}", c["wkt"], c["form"], c["result"])
        });
    }
    f.assert_none(all.len());
}

#[test]
fn extract_selected_fields_matches_node() {
    for c in cases("extractSelectedFields") {
        let nodes: Vec<SelectionNode> = serde_json::from_value(c["fieldNodes"].clone()).unwrap();
        // the generator passes `{ fieldNodes }` only: no fragments
        let actual =
            serde_json::to_value(extract_selected_fields(&nodes, &Default::default())).unwrap();
        assert!(
            same(&actual, &c["result"]),
            "{}: {actual} != {}",
            c["query"],
            c["result"]
        );
    }
}

#[test]
fn publication_policy_matches_node() {
    let db: DbResources = UTILS["publicationPolicyDbResources"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, cols)| {
            let cols = cols
                .as_object()
                .unwrap()
                .iter()
                .map(|(col, row)| {
                    let JsValue::Object(row) = decode(row) else {
                        panic!()
                    };
                    (col.clone(), row)
                })
                .collect();
            (name.clone(), cols)
        })
        .collect();
    let names: Vec<String> =
        serde_json::from_value(UTILS["publicationPolicyNames"].clone()).unwrap();
    for c in cases("publicationPolicy") {
        let perms: ServicePermissions = serde_json::from_value(c["permissions"].clone()).unwrap();
        let policy = |name: &str| publication_policy(&perms, &db, name);
        let policies: serde_json::Map<String, Value> = names
            .iter()
            .map(|n| (n.clone(), serde_json::to_value(policy(n)).unwrap()))
            .collect();
        assert!(
            same(&Value::Object(policies.clone()), &c["policies"]),
            "{}: {} != {}",
            c["permissions"],
            Value::Object(policies),
            c["policies"]
        );
        let inputs = subquery_input_resources(policy, &names);
        assert_eq!(
            json!(inputs),
            c["subqueryInputResources"],
            "{}",
            c["permissions"]
        );
    }
}
