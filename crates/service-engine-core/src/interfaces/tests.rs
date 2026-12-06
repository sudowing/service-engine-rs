//! The serde types must reproduce the JSON the Node app actually sent: every
//! recorded fixture containing one of these shapes is deserialized and
//! re-serialized, and the text (key order included) must not change.

use std::path::PathBuf;

use indexmap::IndexMap;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::*;
use crate::config::ComplexResourceConfig;
use crate::error::ServiceRejection;
use crate::permissions::ServicePermissions;
use crate::query::OrderBy;
use crate::resource::{ApiType, GeoField, ResourceInput, SchemaResource};
use crate::search::SearchComponent;
use crate::validation::Report;

const DIALECTS: [&str; 6] = ["sqlite3", "pg", "redshift", "mysql2", "mssql", "oracledb"];

fn fixture(dialect: &str, id: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../parity/fixtures")
        .join(dialect)
        .join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// deserialize as `T`, serialize again, compare the JSON text
fn round_trip<T: DeserializeOwned + Serialize>(value: &Value, what: &str) {
    let typed: T = serde_json::from_value(value.clone())
        .unwrap_or_else(|e| panic!("{what}: does not deserialize: {e}\n{value}"));
    let again = serde_json::to_string(&typed).unwrap();
    assert_eq!(again, serde_json::to_string(value).unwrap(), "{what}");
}

#[test]
fn resource_reports_match_get_resources() {
    for d in DIALECTS {
        let body = &fixture(d, "svc.resources")["response"]["body"]["json"];
        assert!(body.as_object().unwrap().len() > 3, "{d}");
        round_trip::<IndexMap<String, IndexMap<String, Report>>>(body, d);
    }
}

#[test]
fn search_components_match_debug_output() {
    for d in DIALECTS {
        for id in ["debug.search", "debug.search-context", "debug.complex"] {
            let query =
                &fixture(d, id)["response"]["body"]["json"]["serviceResponse"]["result"]["query"];
            round_trip::<Vec<SearchComponent>>(query, &format!("{d} {id}"));
        }
    }
}

#[test]
fn rejections_match_400_bodies() {
    for d in DIALECTS {
        for id in [
            "search.many-errors",
            "search.in-partly-invalid",
            "crud.create-bad-type",
            "ctx.fields-unknown",
        ] {
            let body = &fixture(d, id)["response"]["body"]["json"];
            round_trip::<ServiceRejection>(body, &format!("{d} {id}"));
            if body["errorType"] == "context_errors" {
                round_trip::<Vec<SearchError>>(&body["error"], &format!("{d} {id} errors"));
            }
        }
    }
}

#[test]
fn graphql_debug_matches_resolver_output() {
    for d in DIALECTS {
        let data = &fixture(d, "gql.search-debug")["response"]["body"]["json"]["data"];
        let (_, response) = data.as_object().unwrap().iter().next().unwrap();
        round_trip::<ResolverDebug>(&response["debug"], d);

        let full = &fixture(d, "gql.search")["response"]["body"]["json"]["data"];
        let (_, response) = full.as_object().unwrap().iter().next().unwrap();
        // the query selected { data sql count }: no debug member to model
        assert_eq!(response["count"], Value::Null, "{d}");
    }
}

#[test]
fn node_shapes() {
    round_trip::<ComplexResourceConfig>(
        &serde_json::json!({
            "topResourceName": "public_i001_post_counts",
            "subResourceName": "public_posts",
            "calculatedFields": { "n": "count(id)" },
            "groupBy": ["user_id"]
        }),
        "complex resource",
    );
    round_trip::<ComplexResourceConfig>(
        &serde_json::json!({
            "topResourceName": "a", "subResourceName": "b", "calculatedFields": {}
        }),
        "complex resource without groupBy",
    );
    round_trip::<SchemaResource>(
        &serde_json::json!({ "resource_schema": "public", "resource_name": "users" }),
        "schema resource",
    );
    round_trip::<GeoField>(
        &serde_json::json!({ "type": "POINT", "srid": 4326 }),
        "geo field",
    );
    round_trip::<OrderBy>(
        &serde_json::json!({ "column": "id", "order": "desc" }),
        "orderBy",
    );
    round_trip::<ServicePermissions>(
        &serde_json::json!({ "systemPermissions": 15, "resourcePermissions": { "public_ro": 2 } }),
        "permissions",
    );
    round_trip::<FieldAndOperation>(
        &serde_json::json!({ "field": "id", "operation": "in" }),
        "field op",
    );
    assert_eq!(
        serde_json::to_string(&ApiType::Graphql).unwrap(),
        "\"GRAPHQL\""
    );
}

#[test]
fn resource_input_omits_undefined_members() {
    let input = ResourceInput {
        payload: JsValue::from(serde_json::json!({ "id.in": "1,2" })),
        context: Some(IndexMap::from([
            ("fields".to_owned(), JsValue::Undefined),
            ("separator".to_owned(), JsValue::from(",")),
        ])),
        request_id: "r1".to_owned(),
        api_type: ApiType::Rest,
        hard_delete: None,
        include_sql: None,
    };
    assert_eq!(
        serde_json::to_string(&input).unwrap(),
        r#"{"payload":{"id.in":"1,2"},"context":{"separator":","},"requestId":"r1","apiType":"REST"}"#
    );
}
