//! Against the parity MySQL (`node parity/bin/parity.mjs seed --dialect
//! mysql2`), then `cargo test -p service-engine-dialects -- --ignored`.

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::config::Client;
use service_engine_core::database::{to_create_query, to_read_query, to_update_query};
use service_engine_core::dialect::{Connection, Dialect, QueryOutput};
use service_engine_core::resource::SchemaResource;
use service_engine_core::value::JsValue;

use super::MysqlConnection;
use crate::knex::{KnexOptions, to_sql};
use crate::mysql::MysqlDialect;
use crate::test_support::fixture;

async fn db() -> MysqlConnection {
    MysqlConnection::open("localhost", 13306, "parity", "sepass", "se_parity", None, 2)
        .await
        .unwrap()
}

fn body(id: &str) -> Value {
    fixture(&format!("mysql2/{id}.json"))["response"]["body"]["json"].clone()
}

fn resource(name: &str) -> SchemaResource {
    SchemaResource {
        resource_schema: "se_parity".into(),
        resource_name: name.into(),
    }
}

#[tokio::test]
#[ignore = "needs the parity MySQL"]
async fn survey_returns_the_recorded_rows() {
    let dialect = MysqlDialect {
        client: Client::Mysql2,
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
    let compiled = to_sql(Client::Mysql2, KnexOptions::default(), &query).unwrap();
    let QueryOutput::Rows(rows) = db().await.execute(&compiled).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        JsValue::Object(rows[0].clone()).to_json_string().unwrap(),
        serde_json::to_string(&expected).unwrap()
    );
}

#[tokio::test]
#[ignore = "needs the parity MySQL"]
async fn typed_values_map_like_mysql2() {
    read_typed(1.0, "typed.read").await;
    read_typed(2.0, "typed.read-nulls").await;
}

#[tokio::test]
#[ignore = "needs the parity MySQL"]
async fn errors_are_mysql2_errors() {
    let query = to_create_query(
        &resource("users"),
        &JsValue::from(json!({ "id": 1, "handle": "dup" })),
        &IndexMap::new(),
        false,
    );
    let compiled = to_sql(Client::Mysql2, KnexOptions::default(), &query).unwrap();
    let error = db().await.execute(&compiled).await.unwrap_err();
    assert_eq!(error.js_object, body("crud.create-duplicate")["error"]);
}

/// P7: an update that matches a row but changes nothing still counts it
/// (`CLIENT_FOUND_ROWS`, mysql2's default), or REST would answer 404.
#[tokio::test]
#[ignore = "needs the parity MySQL"]
async fn an_unchanged_update_counts_the_matched_row() {
    let conn = db().await;
    for sql in [
        "drop table if exists p7_found_rows",
        "create table p7_found_rows (id int primary key, handle varchar(20))",
        "insert into p7_found_rows values (1, 'same')",
    ] {
        conn.raw(sql).await.unwrap();
    }
    let dialect = MysqlDialect {
        client: Client::Mysql2,
        options: KnexOptions::default(),
    };
    let query = to_update_query(
        &["id".to_owned()],
        &resource("p7_found_rows"),
        &JsValue::from(json!({ "id": 1, "handle": "same" })),
        &IndexMap::new(),
        false,
    )
    .unwrap();
    let output = conn
        .execute(&dialect.compile(&query).unwrap())
        .await
        .unwrap();
    conn.raw("drop table p7_found_rows").await.unwrap();
    assert!(matches!(output, QueryOutput::Count(1)), "{output:?}");
}
