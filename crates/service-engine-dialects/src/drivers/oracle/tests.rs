//! Against the parity Oracle (and Instant Client) (`node parity/bin/parity.mjs seed --dialect
//! oracledb`; Instant Client on `DYLD_LIBRARY_PATH` / `LD_LIBRARY_PATH`), then `cargo test -p service-engine-dialects -- --ignored`.

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::config::Client;
use service_engine_core::database::{to_create_query, to_read_query};
use service_engine_core::dialect::{Connection, Dialect, QueryOutput};
use service_engine_core::resource::SchemaResource;
use service_engine_core::value::JsValue;

use super::OracleConnection;
use crate::knex::{KnexOptions, to_sql};
use crate::oracle::OracleDialect;
use crate::test_support::fixture;

async fn db() -> OracleConnection {
    OracleConnection::open("parity", "sepass", "localhost:11521/FREEPDB1", 2)
        .await
        .unwrap()
}

fn body(id: &str) -> Value {
    fixture(&format!("oracledb/{id}.json"))["response"]["body"]["json"].clone()
}

fn resource(name: &str) -> SchemaResource {
    SchemaResource {
        resource_schema: "PARITY".into(),
        resource_name: name.into(),
    }
}

#[tokio::test]
#[ignore = "needs the parity Oracle (and Instant Client)"]
async fn survey_returns_the_recorded_rows() {
    let dialect = OracleDialect {
        options: KnexOptions::default(),
    };
    let rows = db()
        .await
        .raw(&dialect.survey_query("knex_migrations"))
        .await
        .unwrap();
    let rows: Vec<String> = rows
        .iter()
        .map(|r| JsValue::Object(r.clone()).to_json_string().unwrap())
        .collect();
    let mut position = 0;
    for expected in body("svc.db_resources.raw").as_array().unwrap() {
        let expected = serde_json::to_string(expected).unwrap();
        let Some(offset) = rows[position..].iter().position(|r| *r == expected) else {
            panic!("missing or out of order: {expected}\nin {rows:#?}")
        };
        position += offset + 1;
    }
}

async fn read_typed(id: f64, fixture_id: &str) {
    let expected = body(fixture_id);
    let fields: Vec<JsValue> = expected
        .as_object()
        .unwrap()
        .keys()
        .map(|k| JsValue::from(k.as_str()))
        .collect();
    let context = IndexMap::from([("fields".to_owned(), JsValue::Array(fields))]);
    let query = to_read_query(
        &resource("typed_values"),
        &JsValue::from(json!({ "id": id })),
        &context,
    );
    let compiled = to_sql(Client::Oracledb, KnexOptions::default(), &query).unwrap();
    let QueryOutput::Rows(rows) = db().await.execute(&compiled).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        JsValue::Object(rows[0].clone()).to_json_string().unwrap(),
        serde_json::to_string(&expected).unwrap()
    );
}

#[tokio::test]
#[ignore = "needs the parity Oracle (and Instant Client)"]
async fn typed_values_map_like_node_oracledb() {
    read_typed(1.0, "typed.read").await;
    read_typed(2.0, "typed.read-nulls").await;
}

#[tokio::test]
#[ignore = "needs the parity Oracle (and Instant Client)"]
async fn errors_are_node_oracledb_errors() {
    let query = to_create_query(
        &resource("users"),
        &JsValue::from(json!({ "id": 1, "handle": "dup" })),
        &IndexMap::new(),
        false,
    );
    let compiled = to_sql(Client::Oracledb, KnexOptions::default(), &query).unwrap();
    let error = db().await.execute(&compiled).await.unwrap_err();
    assert_eq!(error.js_object, body("crud.create-duplicate")["error"]);
}
