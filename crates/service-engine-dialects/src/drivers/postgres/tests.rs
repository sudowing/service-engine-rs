//! Against the parity Postgres (`node parity/bin/parity.mjs db up`, then
//! `node parity/bin/parity.mjs seed --dialect pg`):
//!
//!     cargo test -p service-engine-dialects -- --ignored
//!
//! The driver must return what the Node app recorded: the survey rows, the
//! typed values (every column type), and node-pg's error objects.

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::config::Client;
use service_engine_core::database::{to_read_query, to_update_query};
use service_engine_core::dialect::{Connection, Dialect, QueryOutput};
use service_engine_core::resource::SchemaResource;
use service_engine_core::value::JsValue;

use super::{PgPool, PgSettings};
use crate::knex::{KnexOptions, to_sql};
use crate::postgres::PostgresDialect;
use crate::test_support::fixture;

fn pool() -> PgPool {
    PgPool::new(
        Client::Pg,
        PgSettings {
            host: "localhost".into(),
            port: 15432,
            user: "postgres".into(),
            password: "sepass".into(),
            database: "se_parity".into(),
            ssl: None,
        },
        4,
    )
}

fn body(id: &str) -> Value {
    fixture(&format!("pg/{id}.json"))["response"]["body"]["json"].clone()
}

#[tokio::test]
#[ignore = "needs the parity Postgres"]
async fn survey_returns_the_recorded_rows() {
    let dialect = PostgresDialect {
        options: KnexOptions::default(),
    };
    let rows = pool()
        .raw(&dialect.survey_query("knex_migrations"))
        .await
        .unwrap();
    let rows: Vec<String> = rows
        .iter()
        .map(|r| JsValue::Object(r.clone()).to_json_string().unwrap())
        .collect();
    // /db_resources/raw shows the published resources' rows, in survey order
    let mut position = 0;
    for expected in body("svc.db_resources.raw").as_array().unwrap() {
        let expected = serde_json::to_string(expected).unwrap();
        let found = rows[position..].iter().position(|r| *r == expected);
        let Some(offset) = found else {
            panic!("missing or out of order: {expected}")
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
        &SchemaResource {
            resource_schema: "public".into(),
            resource_name: "typed_values".into(),
        },
        &JsValue::from(json!({ "id": id })),
        &context,
    );
    let compiled = to_sql(Client::Pg, KnexOptions::default(), &query).unwrap();
    let QueryOutput::Rows(rows) = pool().execute(&compiled).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        JsValue::Object(rows[0].clone()).to_json_string().unwrap(),
        serde_json::to_string(&expected).unwrap()
    );
}

#[tokio::test]
#[ignore = "needs the parity Postgres"]
async fn typed_values_map_like_node_pg() {
    read_typed(1.0, "typed.read").await;
}

#[tokio::test]
#[ignore = "needs the parity Postgres"]
async fn typed_nulls_map_like_node_pg() {
    read_typed(2.0, "typed.read-nulls").await;
}

#[tokio::test]
#[ignore = "needs the parity Postgres"]
async fn errors_are_node_pg_database_errors() {
    // crud.update-invalid: `score` is real; text parameters make Postgres
    // parse 'abc' as float4 (22P02), as node-pg does
    let context = IndexMap::from([(
        "fields".to_owned(),
        JsValue::from(json!(["active", "email", "handle", "id", "score"])),
    )]);
    let query = to_update_query(
        &["id".into()],
        &SchemaResource {
            resource_schema: "public".into(),
            resource_name: "users".into(),
        },
        &JsValue::from(json!({ "score": "abc", "id": 100 })),
        &context,
        true,
    )
    .unwrap();
    let compiled = to_sql(Client::Pg, KnexOptions::default(), &query).unwrap();
    let error = pool().execute(&compiled).await.unwrap_err();
    let expected = &fixture("pg/crud.update-invalid.json")["response"]["body"]["json"]["error"];
    assert_eq!(error.js_object, *expected);
}
