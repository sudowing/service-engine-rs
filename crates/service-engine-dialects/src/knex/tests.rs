//! Replays `parity/fixtures/sql-snapshots.json`: every `database.ts` call
//! the generator made (the spec's cases plus 700 random ones) is rebuilt
//! with `core::database`, compiled, and compared with what knex produced:
//! `toString()`, `toSQL().sql`, `toNative().sql`, the bindings, and the
//! count query. Errors compare by message (knex throws some while building
//! and some while compiling; the Rust port throws at the same moments, but
//! a single error form is compared).

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::config::Client;
use service_engine_core::database::{
    Aggregation, SearchArgs, gen_count_query, to_create_query, to_delete_query, to_read_query,
    to_search_query, to_update_query,
};
use service_engine_core::query::Query;
use service_engine_core::resource::{GeoField, SchemaResource};
use service_engine_core::search::SearchComponent;
use service_engine_core::value::JsValue;

use super::{KnexOptions, to_sql, to_string};
use crate::test_support::{decode, encode, fixture};

/// The clients ported so far (prompts 8-12 add theirs).
const CLIENTS: [(&str, Client); 6] = [
    ("pg", Client::Pg),
    ("redshift", Client::Redshift),
    ("sqlite3", Client::Sqlite3),
    ("mysql2", Client::Mysql2),
    ("mssql", Client::Mssql),
    ("oracledb", Client::Oracledb),
];

fn options(client: Client) -> KnexOptions {
    KnexOptions {
        use_null_as_default: client == Client::Sqlite3,
    }
}

fn object(v: &Value) -> IndexMap<String, JsValue> {
    match decode(v) {
        JsValue::Object(map) => map,
        JsValue::Undefined | JsValue::Null => IndexMap::new(),
        other => panic!("not an object: {other:?}"),
    }
}

fn schema_resource(v: &Value) -> SchemaResource {
    serde_json::from_value(v.clone()).unwrap()
}

fn geo_fields(v: &Value) -> Option<IndexMap<String, GeoField>> {
    match v {
        Value::Object(map) if !map.contains_key("$undefined") => Some(
            map.iter()
                .map(|(k, g)| {
                    let geo = GeoField {
                        geometry_type: g["type"].as_str().unwrap_or_default().to_owned(),
                        srid: decode(&g["srid"]),
                    };
                    (k.clone(), geo)
                })
                .collect(),
        ),
        _ => None,
    }
}

fn components(v: &Value) -> Vec<SearchComponent> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|c| SearchComponent {
            field: c["field"].as_str().unwrap().to_owned(),
            raw_value: JsValue::Undefined,
            operation: c["operation"].as_str().unwrap().to_owned(),
            field_type: None,
            value: c.get("value").map(decode).unwrap_or_default(),
        })
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    serde_json::from_value(v.clone()).unwrap()
}

/// Build the case's query the way `database.ts` was called.
fn build(c: &Value, client: Client) -> Result<Query, String> {
    let resource = schema_resource(&c["schemaResource"]);
    let geo = geo_fields(&c["geoFields"]);
    let context = object(&c["context"]);
    match c["kind"].as_str().unwrap() {
        "search" => {
            let subquery = match c.get("subquery") {
                Some(sub) => {
                    let sub_resource = schema_resource(&sub["schemaResource"]);
                    let sub_geo = geo_fields(&sub["geoFields"]);
                    let sub_context = object(&sub["context"]);
                    let sub_components = components(&sub["components"]);
                    Some(to_search_query(SearchArgs {
                        client,
                        components: &sub_components,
                        context: &sub_context,
                        schema_resource: &sub_resource,
                        subquery: None,
                        aggregation: None,
                        geo_fields: sub_geo.as_ref(),
                        key_fields: &[],
                    })?)
                }
                None => None,
            };
            let aggregation = c
                .get("aggregation")
                .filter(|a| !a.get("$undefined").is_some())
                .map(|a| Aggregation {
                    calculated_fields: serde_json::from_value(a["calculatedFields"].clone())
                        .unwrap(),
                    group_by: a.get("groupBy").filter(|g| g.is_array()).map(strings),
                });
            let comps = components(&c["components"]);
            to_search_query(SearchArgs {
                client,
                components: &comps,
                context: &context,
                schema_resource: &resource,
                subquery,
                aggregation: aggregation.as_ref(),
                geo_fields: geo.as_ref(),
                key_fields: &[],
            })
        }
        "create" => Ok(to_create_query(
            &resource,
            &decode(&c["query"]),
            &context,
            c["supportsReturn"] == json!(true),
        )),
        "read" => Ok(to_read_query(&resource, &decode(&c["query"]), &context)),
        "update" => to_update_query(
            &strings(&c["keys"]),
            &resource,
            &decode(&c["query"]),
            &context,
            c["supportsReturn"] == json!(true),
        ),
        "delete" => to_delete_query(
            &strings(&c["keys"]),
            &resource,
            &decode(&c["query"]),
            c.get("hardDelete").and_then(Value::as_bool),
        ),
        other => panic!("unknown kind {other}"),
    }
}

/// The generator's record for one compiled query.
fn record(client: Client, query: &Query) -> Value {
    let compiled = match to_sql(client, options(client), query) {
        Ok(c) => c,
        Err(e) => return json!({ "throws": e.0 }),
    };
    let string = to_string(client, options(client), query).expect("compiled once already");
    json!({
        "string": string,
        "sql": compiled.sql,
        "native": compiled.native_sql,
        "bindings": compiled.bindings.iter().map(encode).collect::<Vec<_>>(),
    })
}

/// `{buildThrows}` and `{throws}` both mean "this call threw this message".
fn normalize(v: &Value) -> Value {
    match v.get("buildThrows").or_else(|| v.get("throws")) {
        Some(m) => json!({ "throws": m }),
        None => {
            let mut v = v.clone();
            if let Some(obj) = v.as_object_mut() {
                obj.remove("count");
            }
            v
        }
    }
}

#[test]
fn sql_matches_knex() {
    let cases = fixture("sql-snapshots.json");
    let cases = cases.as_array().unwrap();
    assert!(cases.len() > 700);
    let mut failures = Vec::new();
    for (name, client) in CLIENTS {
        for c in cases {
            let expected = &c["results"][name];
            let (actual, count) = match build(c, client) {
                Err(message) => (json!({ "throws": message }), None),
                Ok(query) => {
                    let search = record(client, &query);
                    let count = (c["kind"] == "search" && search.get("throws").is_none())
                        .then(|| record(client, &gen_count_query(&query).expect("a select")));
                    (search, count)
                }
            };
            let mut check = |what: &str, actual: &Value, expected: &Value| {
                let (a, e) = (normalize(actual), normalize(expected));
                if format!("{a}") != format!("{e}") {
                    failures.push(format!(
                        "{name} {} {what}:\n  got      {a}\n  expected {e}",
                        c["name"]
                    ));
                }
            };
            check("", &actual, expected);
            if let (Some(count), Some(expected_count)) = (count, expected.get("count")) {
                check("count", &count, expected_count);
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures[..failures.len().min(12)].join("\n")
    );
}
