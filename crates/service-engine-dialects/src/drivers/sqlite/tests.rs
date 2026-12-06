//! Against the parity SQLite file (`node parity/bin/parity.mjs seed
//! --dialect sqlite3`), then `cargo test -p service-engine-dialects -- --ignored`.

use std::path::PathBuf;

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::config::Client;
use service_engine_core::database::{to_create_query, to_read_query};
use service_engine_core::dialect::{Connection, Dialect, QueryOutput};
use service_engine_core::resource::SchemaResource;
use service_engine_core::value::JsValue;

use super::SqliteConnection;
use crate::knex::{KnexOptions, to_sql};
use crate::sqlite::SqliteDialect;
use crate::test_support::fixture;

const OPTIONS: KnexOptions = KnexOptions {
    use_null_as_default: true,
};

async fn db() -> SqliteConnection {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../parity/.work/parity.sqlite3");
    SqliteConnection::open(path.to_str().unwrap(), 1)
        .await
        .unwrap()
}

fn body(id: &str) -> Value {
    fixture(&format!("sqlite3/{id}.json"))["response"]["body"]["json"].clone()
}

fn resource(name: &str) -> SchemaResource {
    SchemaResource {
        resource_schema: String::new(),
        resource_name: name.into(),
    }
}

#[tokio::test]
#[ignore = "needs the seeded parity sqlite file"]
async fn survey_returns_the_recorded_rows() {
    let dialect = SqliteDialect { options: OPTIONS };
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
        &resource("typed_values"),
        &JsValue::from(json!({ "id": id })),
        &context,
    );
    let compiled = to_sql(Client::Sqlite3, OPTIONS, &query).unwrap();
    let QueryOutput::Rows(mut rows) = db().await.execute(&compiled).await.unwrap() else {
        panic!()
    };
    // transformRecords turns sqlite booleans into true/false (prompt 13): compare raw values
    let row = rows.remove(0);
    for (key, value) in expected.as_object().unwrap() {
        let actual = row[key.as_str()].to_json_value();
        let matches = actual == *value
            || (value.is_boolean() && actual == json!(if value == &json!(true) { 1 } else { 0 }));
        assert!(matches, "{key}: {actual} != {value}");
    }
}

#[tokio::test]
#[ignore = "needs the seeded parity sqlite file"]
async fn typed_values_map_like_node_sqlite3() {
    read_typed(1.0, "typed.read").await;
    read_typed(2.0, "typed.read-nulls").await;
}

#[tokio::test]
#[ignore = "needs the seeded parity sqlite file"]
async fn errors_are_node_sqlite3_errors() {
    let context = IndexMap::new();
    let query = to_create_query(
        &resource("users"),
        &JsValue::from(json!({ "id": 1, "handle": "dup" })),
        &context,
        false,
    );
    let compiled = to_sql(Client::Sqlite3, OPTIONS, &query).unwrap();
    let error = db().await.execute(&compiled).await.unwrap_err();
    assert_eq!(error.js_object, body("crud.create-duplicate")["error"]);
    assert!(
        error.message.starts_with("SQLITE_CONSTRAINT: "),
        "{}",
        error.message
    );
}

/// The readiness probe's view of the pool (P2): tarn's numbers, the
/// `acquired` signal, pending acquires and a closed pool.
#[tokio::test]
async fn reports_pool_numbers_for_readiness() {
    use service_engine_core::dialect::PoolStats;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let db = Arc::new(SqliteConnection::open(":memory:", 1).await.unwrap());
    let acquired = Arc::new(AtomicBool::new(false));
    db.ping("select 1", Arc::clone(&acquired)).await.unwrap();
    assert!(acquired.load(Ordering::SeqCst));
    // free at once, as in tarn, although sqlx returns the connection to its
    // idle queue in a task of its own
    assert_eq!(
        db.pool_stats().await,
        Some(PoolStats {
            used: 0,
            free: 1,
            pending: 0,
            max: 1
        })
    );

    // hold the only connection: a second caller waits
    let held = db.acquire().await.unwrap();
    assert_eq!(db.pool_stats().await.unwrap().used, 1);
    let waiting = {
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            let acquired = Arc::new(AtomicBool::new(false));
            db.ping("select 1", acquired).await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        db.pool_stats().await,
        Some(PoolStats {
            used: 1,
            free: 0,
            pending: 1,
            max: 1
        })
    );
    drop(held);
    waiting.await.unwrap().unwrap();
    assert_eq!(db.pool_stats().await.unwrap().pending, 0);

    assert!(!db.is_closed());
    db.close().await;
    assert!(db.is_closed());
}
