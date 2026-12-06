//! Redshift parts of `dialects.spec.ts` (and of `test-databases.spec.ts`,
//! whose Redshift target is the Postgres container), the recorded
//! validators and query texts, and live checks against the parity
//! `se_parity_redshift` database.

use indexmap::IndexMap;
use serde_json::json;
use service_engine_core::config::Client;
use service_engine_core::database::{to_create_query, to_update_query};
use service_engine_core::dialect::Dialect;
use service_engine_core::resource::SchemaResource;
use service_engine_core::validation::Marker;
use service_engine_core::value::JsValue;

use super::*;
use crate::knex::{KnexOptions, to_string};
use crate::test_support::{describe, fixture};

#[test]
fn maps_every_database_type_to_joi_graphql_and_proto() {
    let maps = fixture("type-maps.json");
    let types = maps["redshift"].as_object().unwrap();
    assert!(types.len() > 15);
    for (t, expected) in types {
        let actual = json!({
            "joi": describe(&joi_base(t)),
            "graphql": to_schema_scalar(t),
            "proto": to_proto_scalar(t),
        });
        assert_eq!(actual, *expected, "redshift: {t:?}");
    }
}

#[test]
fn joi_base_reproduces_the_recorded_validators() {
    let rows = fixture("redshift/svc.db_resources.raw.json")["response"]["body"]["json"].clone();
    let goldens = fixture("validation.json");
    for row in rows.as_array().unwrap() {
        let resource = format!(
            "{}_{}",
            row["resource_schema"].as_str().unwrap(),
            row["resource_name"].as_str().unwrap()
        );
        let column = row["resource_column_name"].as_str().unwrap();
        let expected = &goldens["validators"]["redshift"][&resource][column];
        let mut schema = joi_base(row["type"].as_str().unwrap());
        if row["primarykey"] == json!(true) {
            schema = schema.invalid([Marker::UniqueKeyComponent]);
        }
        assert_eq!(json!(schema.kind), expected["type"], "{resource}.{column}");
        let integer = expected["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "integer");
        assert_eq!(schema.integer, integer, "{resource}.{column}");
        assert_eq!(
            schema.markers.len(),
            expected["invalid"].as_array().unwrap().len()
        );
    }
}

#[test]
fn survey_and_version_queries_are_verbatim() {
    let q = fixture("dialect-queries.json");
    for (table, expected) in q["dialects"]["redshift"].as_object().unwrap() {
        assert_eq!(
            survey_query(table),
            expected["dbSurveyQuery"].as_str().unwrap(),
            "{table:?}"
        );
        assert_eq!(VERSION_QUERY, expected["versionQuery"].as_str().unwrap());
    }
    // getDatabaseResources: no geometry_columns query off Postgres
    let dialect = RedshiftDialect {
        options: KnexOptions::default(),
    };
    assert_eq!(dialect.geometry_columns_query(), None);
    assert!(q["clients"]["redshift:"]["dbGeometryColumns"].is_null());
    assert!(
        dialect
            .survey_query("custom_migrations")
            .contains("custom_migrations")
    );
    assert!(dialect.version_query().contains("db_version"));
}

#[test]
fn writes_never_return_rows() {
    let resource = SchemaResource {
        resource_schema: "public".into(),
        resource_name: "users".into(),
    };
    let ctx = IndexMap::from([("fields".to_owned(), JsValue::from(json!(["id", "handle"])))]);
    let create = to_create_query(
        &resource,
        &JsValue::from(json!({ "id": 1, "handle": "a" })),
        &ctx,
        true,
    );
    assert_eq!(
        to_string(Client::Redshift, KnexOptions::default(), &create).unwrap(),
        r#"insert into "public"."users" ("handle", "id") values ('a', 1)"#
    );
    let update = to_update_query(
        &["id".into()],
        &resource,
        &JsValue::from(json!({ "id": 1, "handle": "b" })),
        &ctx,
        true,
    )
    .unwrap();
    assert_eq!(
        to_string(Client::Redshift, KnexOptions::default(), &update).unwrap(),
        r#"update "public"."users" set "handle" = 'b' where "id" = 1"#
    );
}

#[cfg(feature = "postgres")]
mod live {
    //! `node parity/bin/parity.mjs seed --dialect redshift`, then
    //! `cargo test -p service-engine-dialects -- --ignored`.

    use indexmap::IndexMap;
    use serde_json::{Value, json};
    use service_engine_core::config::Client;
    use service_engine_core::database::to_read_query;
    use service_engine_core::dialect::{Connection, Dialect, QueryOutput};
    use service_engine_core::resource::SchemaResource;
    use service_engine_core::value::JsValue;

    use crate::drivers::postgres::{PgPool, PgSettings};
    use crate::knex::{KnexOptions, to_sql};
    use crate::redshift::RedshiftDialect;
    use crate::test_support::fixture;

    fn pool() -> PgPool {
        PgPool::new(
            Client::Redshift,
            PgSettings {
                host: "localhost".into(),
                port: 15432,
                user: "postgres".into(),
                password: "sepass".into(),
                database: "se_parity_redshift".into(),
                ssl: None,
            },
            4,
        )
    }

    fn body(id: &str) -> Value {
        fixture(&format!("redshift/{id}.json"))["response"]["body"]["json"].clone()
    }

    #[tokio::test]
    #[ignore = "needs the parity Postgres (redshift database)"]
    async fn survey_returns_the_recorded_rows() {
        let dialect = RedshiftDialect {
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
            &SchemaResource {
                resource_schema: "public".into(),
                resource_name: "typed_values".into(),
            },
            &JsValue::from(json!({ "id": id })),
            &context,
        );
        let compiled = to_sql(Client::Redshift, KnexOptions::default(), &query).unwrap();
        let QueryOutput::Rows(rows) = pool().execute(&compiled).await.unwrap() else {
            panic!()
        };
        assert_eq!(
            JsValue::Object(rows[0].clone()).to_json_string().unwrap(),
            serde_json::to_string(&expected).unwrap()
        );
    }

    #[tokio::test]
    #[ignore = "needs the parity Postgres (redshift database)"]
    async fn typed_values_map_like_node_pg() {
        read_typed(1.0, "typed.read").await;
        read_typed(2.0, "typed.read-nulls").await;
    }
}
