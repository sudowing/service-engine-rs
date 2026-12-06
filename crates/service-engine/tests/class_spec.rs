//! `src/tests/class.spec.ts`: the Resource class against a SQLite database.
//! Node awaits `result.sql` (a knex builder) to run it; here the resolved
//! `ResolvedCall::sql` is compiled and run on the resource's connection.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::config::{ConnectionConfig, DbConfig, search_middleware};
use service_engine_core::constants::{
    CONTEXT_ERRORS, POINT, RESOURCE_CALL, RESOURCE_RESPONSE, SEARCH, SUBQUERY, VALIDATION_ERROR,
};
use service_engine_core::dialect::{CompiledQuery, Connection, DriverError, QueryOutput};
use service_engine_core::log::{Captured, Level};
use service_engine_core::resource::{
    ApiType, CallFailure, Db, Resource, ResourceConfig, ResourceInput, SchemaResource,
    SubqueryOptions, transform_boolean_records, transform_geo_records, transform_oracle_records,
};
use service_engine_core::validation::{
    FieldReport, GeoqueryType, Marker, ResourceValidator, Schema, SchemaKind,
};
use service_engine_core::value::{JsValue, Row};
use service_engine_core::{Client, constants::SYMBOLS_GEO_POINT};
use service_engine_dialects::knex::KnexOptions;

fn validator() -> ResourceValidator {
    ResourceValidator::new(IndexMap::from([
        (
            "id".to_owned(),
            Schema::number()
                .integer()
                .invalid([Marker::UniqueKeyComponent]),
        ),
        ("handle".to_owned(), Schema::string()),
        ("score".to_owned(), Schema::number()),
        (
            "geom".to_owned(),
            Schema::string().invalid(SYMBOLS_GEO_POINT),
        ),
    ]))
}

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Fixture {
    dir: PathBuf,
    connection: Arc<dyn Connection>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "se-class-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config = DbConfig {
            client: Client::Sqlite3,
            connection: ConnectionConfig::Sqlite {
                filename: dir.join("db.sqlite").to_string_lossy().into_owned(),
            },
            migrations: None,
            pool_max: Some(1),
            use_null_as_default: true,
        };
        let connection = service_engine_dialects::connect(&config).await.unwrap();
        connection
            .raw("create table users (id integer primary key, handle varchar(255), score float, geom varchar(255))")
            .await
            .unwrap();
        connection
            .raw("insert into users (id, handle, score) values (1, 'alpha', 1.5), (2, 'bravo', 2.5), (3, 'charlie', 3.5)")
            .await
            .unwrap();
        Fixture { dir, connection }
    }

    fn resource(&self, capture: &Captured, tweak: impl FnOnce(&mut ResourceConfig)) -> Resource {
        let mut config = ResourceConfig {
            db: Db {
                dialect: service_engine_dialects::dialect_for(
                    Client::Sqlite3,
                    KnexOptions {
                        use_null_as_default: true,
                    },
                ),
                connection: Arc::clone(&self.connection),
            },
            logger: capture.logger("class-test"),
            name: "_users".into(),
            validator: validator(),
            schema_resource: SchemaResource {
                resource_schema: String::new(),
                resource_name: "users".into(),
            },
            middleware: None,
            sub_resource_name: None,
            aggregation: None,
            geo_fields: None,
            supports_return: false,
            page_limit: 5.0,
            redacted_fields: Vec::new(),
        };
        tweak(&mut config);
        Resource::new(config)
    }

    /// `await result.sql`
    async fn run(
        &self,
        resource: &Resource,
        sql: &service_engine_core::query::Query,
    ) -> QueryOutput {
        let compiled = resource.db.dialect.compile(sql).unwrap();
        resource.db.connection.execute(&compiled).await.unwrap()
    }

    async fn count(&self) -> f64 {
        let rows = self
            .connection
            .raw("select count(*) as n from users")
            .await
            .unwrap();
        match rows[0]["n"] {
            JsValue::Number(n) => n,
            _ => panic!(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn input(payload: Value, context: Option<Value>) -> ResourceInput {
    ResourceInput {
        payload: JsValue::from(payload),
        context: context.map(|c| match JsValue::from(c) {
            JsValue::Object(map) => map,
            _ => panic!(),
        }),
        request_id: "req-1".into(),
        api_type: ApiType::Rest,
        hard_delete: None,
        include_sql: None,
    }
}

/// `result.sql.toString()`
fn sql_text(r: &Resource, sql: &service_engine_core::query::Query) -> String {
    r.db.dialect.to_sql_string(sql).unwrap()
}

fn rows_json(output: QueryOutput) -> Value {
    match output {
        QueryOutput::Rows(rows) => {
            JsValue::Array(rows.into_iter().map(JsValue::Object).collect()).to_json_value()
        }
        QueryOutput::Count(n) => json!(n),
        QueryOutput::Value(v) => v.to_json_value(),
    }
}

fn rejection(failure: CallFailure) -> service_engine_core::error::ServiceRejection {
    match failure {
        CallFailure::Rejected(r) => r,
        CallFailure::Thrown(t) => panic!("thrown: {}", t.message),
    }
}

// ------------------------------------------------------------------ construction

#[tokio::test]
async fn exposes_the_full_public_surface() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    for op in ["create", "read", "update", "delete", "search"] {
        assert!(r.expander.schema.get(op).is_some());
        assert!(r.expander.report.get(op).is_some());
    }
    assert_eq!(r.expander.meta.unique_key_components, ["id"]);
    assert!(!r.has_subquery());
    assert_eq!(
        r.expander.report.search["geom"].geoquery_type,
        Some(GeoqueryType::Point)
    );
    assert_eq!(POINT, "point");
}

#[tokio::test]
async fn flags_complex_resources_and_omits_redacted_fields_from_reports() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |c| {
        c.sub_resource_name = Some("_posts".into());
        c.redacted_fields = vec!["score".into()];
    });
    assert!(r.has_subquery());
    assert_eq!(r.sub_resource_name.as_deref(), Some("_posts"));
    assert!(!r.expander.report.search.contains_key("score"));
}

// ------------------------------------------------------------------ redacted fields

// P4: a redacted field is never rendered, but can be queried (the
// partition-key pattern: engineers know it exists, it isn't advertised)
fn redacted(c: &mut ResourceConfig) {
    c.redacted_fields = vec!["score".into()];
}

#[tokio::test]
async fn redacted_field_is_never_rendered_not_by_default_and_not_via_fields() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), redacted);
    let response = r
        .search(
            &input(json!({}), Some(json!({ "orderBy": "id" }))),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    let rows = rows_json(db.run(&r, &response.sql).await);
    assert!(rows[0].get("score").is_none());
    let fields = |f: &str| Some(json!({ "fields": f }));
    for call in [
        r.search(
            &input(json!({}), fields("id,score")),
            SubqueryOptions::default(),
        )
        .await,
        r.read(&input(json!({ "id": 2 }), fields("id,score"))).await,
        r.create(&input(json!({ "id": 9 }), fields("id,score")))
            .await,
        r.update(&input(json!({ "id": 2, "handle": "x" }), fields("score")))
            .await,
    ] {
        let Err(failure) = call else {
            panic!("selected a redacted field")
        };
        assert_eq!(rejection(failure).error_type, CONTEXT_ERRORS);
    }
}

#[tokio::test]
async fn redacted_field_can_be_filtered_on_and_ordered_by() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), redacted);
    let response = r
        .search(
            &input(
                json!({ "score.gte": "2" }),
                Some(json!({ "fields": "id", "orderBy": "score:desc" })),
            ),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        rows_json(db.run(&r, &response.sql).await),
        json!([{ "id": 3 }, { "id": 2 }])
    );
}

#[tokio::test]
async fn redacted_field_can_be_a_read_condition() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), redacted);
    let hit = r
        .read(&input(json!({ "id": 2, "score": 2.5 }), None))
        .await
        .unwrap();
    assert_eq!(
        rows_json(db.run(&r, &hit.sql).await),
        json!([{ "id": 2, "handle": "bravo", "geom": null }])
    );
    let miss = r
        .read(&input(json!({ "id": 2, "score": 9 }), None))
        .await
        .unwrap();
    assert_eq!(rows_json(db.run(&r, &miss.sql).await), json!([]));
}

#[tokio::test]
async fn redacted_field_can_be_set_by_middleware() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |c| {
        redacted(c);
        c.middleware = Some(search_middleware(|mut query| {
            query.insert("score.gte".into(), JsValue::from("2"));
            query
        }));
    });
    let response = r
        .search(
            &input(
                json!({ "handle.like": "%a%" }),
                Some(json!({ "fields": "id", "orderBy": "id" })),
            ),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        rows_json(db.run(&r, &response.sql).await),
        json!([{ "id": 2 }, { "id": 3 }])
    );
}

// ------------------------------------------------------------------ CRUD

#[tokio::test]
async fn create_validates_one_or_many_records_and_builds_the_insert() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let one = r
        .create(&input(json!({ "id": 9, "handle": "x" }), None))
        .await
        .unwrap();
    assert_eq!(
        sql_text(&r, &one.sql),
        "insert into `users` (`handle`, `id`) values ('x', 9)"
    );
    let many = r
        .create(&input(
            json!([{ "id": 10, "handle": "y" }, { "id": 11, "handle": "z" }]),
            None,
        ))
        .await
        .unwrap();
    db.run(&r, &many.sql).await;
    assert_eq!(db.count().await, 5.0);
}

#[tokio::test]
async fn create_rejects_invalid_payloads_and_logs_a_validation_error() {
    let db = Fixture::new().await;
    let capture = Captured::default();
    let r = db.resource(&capture, |_| {});
    let rejection = rejection(
        r.create(&input(json!({ "id": "nope" }), None))
            .await
            .unwrap_err(),
    );
    assert_eq!(rejection.error_type, VALIDATION_ERROR);
    assert_eq!(rejection.error["details"][0]["path"], json!(["id"]));
    let (level, record) = capture.last().unwrap();
    assert_eq!(level, Level::Error);
    assert_eq!(record["msg"], VALIDATION_ERROR);
    assert_eq!(record["requestId"], "req-1");
    assert_eq!(record["resource"], "_users");
    assert_eq!(record["operation"], "create");
}

#[tokio::test]
async fn read_requires_every_key_and_honours_fields() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let missing = rejection(r.read(&input(json!({}), None)).await.unwrap_err());
    assert_eq!(missing.error_type, VALIDATION_ERROR);
    let response = r
        .read(&input(
            json!({ "id": 2 }),
            Some(json!({ "fields": "handle" })),
        ))
        .await
        .unwrap();
    assert_eq!(
        rows_json(db.run(&r, &response.sql).await),
        json!([{ "handle": "bravo" }])
    );
}

#[tokio::test]
async fn rejects_unknown_context_fields_before_validating() {
    let db = Fixture::new().await;
    let capture = Captured::default();
    let r = db.resource(&capture, |_| {});
    let rejection = rejection(
        r.read(&input(
            json!({ "id": 2 }),
            Some(json!({ "fields": "nope" })),
        ))
        .await
        .unwrap_err(),
    );
    assert_eq!(rejection.error_type, CONTEXT_ERRORS);
    assert_eq!(capture.last().unwrap().1["msg"], CONTEXT_ERRORS);
}

#[tokio::test]
async fn update_only_matches_on_keys() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let response = r
        .update(&input(json!({ "id": 1, "handle": "new" }), None))
        .await
        .unwrap();
    assert_eq!(
        sql_text(&r, &response.sql),
        "update `users` set `handle` = 'new' where `id` = 1"
    );
    db.run(&r, &response.sql).await;
    let row = db
        .connection
        .raw("select handle from users where id = 1")
        .await
        .unwrap();
    assert_eq!(row[0]["handle"], JsValue::from("new"));
}

/// P3: an update that changes nothing (only key fields) is a validation
/// error in the shared resource layer, so every interface reports it alike
/// (it reached the query builder: "Empty .update() call detected!").
#[tokio::test]
async fn update_without_changes_is_a_validation_error() {
    let db = Fixture::new().await;
    let capture = Captured::default();
    let r = db.resource(&capture, |_| {});
    let rejection = rejection(
        r.update(&input(json!({ "id": 1 }), None))
            .await
            .unwrap_err(),
    );
    assert_eq!(rejection.error_type, VALIDATION_ERROR);
    assert_eq!(
        rejection.error,
        json!({
            "_original": { "id": 1 },
            "details": [{
                "message": "\"value\" must include at least one field to update besides the key (id)",
                "path": [],
                "type": "object.min",
                "context": { "label": "value", "value": { "id": 1 }, "keys": ["id"] }
            }]
        })
    );
    let (level, record) = capture.last().unwrap();
    assert_eq!(level, Level::Error);
    assert_eq!(record["msg"], VALIDATION_ERROR);
    assert_eq!(record["operation"], "update");
}

#[tokio::test]
async fn delete_hard_deletes_when_requested() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let mut request = input(json!({ "id": 3 }), None);
    request.hard_delete = Some(true);
    let response = r.delete(&request).await.unwrap();
    assert_eq!(rows_json(db.run(&r, &response.sql).await), json!(1));
}

/// P18: the SQL is rendered (and logged) only when the caller asked for it.
#[tokio::test]
async fn logs_the_call_and_the_sql_only_when_the_caller_asked_for_it() {
    let db = Fixture::new().await;
    let capture = Captured::default();
    let r = db.resource(&capture, |_| {});
    let plain = r.read(&input(json!({ "id": 1 }), None)).await.unwrap();
    let records = capture.records();
    let debug = records
        .iter()
        .rev()
        .find(|(l, _)| *l == Level::Debug)
        .unwrap();
    assert_eq!(debug.1["msg"], RESOURCE_CALL);
    // REST's input object is `{ payload, context, apiType }` plus `requestId`
    let keys: Vec<&String> = debug.1.as_object().unwrap().keys().collect();
    let at = |k: &str| keys.iter().position(|x| *x == k).unwrap();
    assert!(at("payload") < at("apiType") && at("apiType") < at("requestId"));
    assert!(at("requestId") < at("resource") && at("resource") < at("operation"));
    let last_info = |capture: &Captured| {
        capture
            .records()
            .into_iter()
            .rev()
            .find(|(l, _)| *l == Level::Info)
            .unwrap()
            .1
    };
    let info = last_info(&capture);
    assert_eq!(info["msg"], RESOURCE_RESPONSE);
    assert!(info.get("sql").is_none(), "{info}");
    assert_eq!(plain.sql_string, None);

    let mut request = input(json!({ "id": 1 }), None);
    request.include_sql = Some(true);
    let asked = r.read(&request).await.unwrap();
    let info = last_info(&capture);
    let logged = info["sql"].as_str().unwrap();
    assert!(logged.contains("from `users` where `id` = 1"), "{logged}");
    assert_eq!(asked.sql_string.as_deref(), Some(logged));
    // REST: `{ ..., apiType, requestId, includeSql }`
    let debug = capture
        .records()
        .into_iter()
        .rev()
        .find(|(l, _)| *l == Level::Debug)
        .unwrap()
        .1;
    let keys: Vec<String> = debug.as_object().unwrap().keys().cloned().collect();
    let at = |k: &str| keys.iter().position(|x| x == k).unwrap();
    assert!(at("requestId") < at("includeSql") && at("includeSql") < at("resource"));
}

/// P18: a search renders its SQL once when asked; a subquery never does
/// (it is part of its parent's SQL).
#[tokio::test]
async fn search_renders_the_sql_once_when_asked_never_for_a_subquery() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let mut request = input(json!({ "id": "1" }), None);
    request.include_sql = Some(true);
    let before = service_engine_dialects::knex::render_count();
    let asked = r
        .search(&request, SubqueryOptions::default())
        .await
        .unwrap();
    assert_eq!(service_engine_dialects::knex::render_count() - before, 1);
    assert!(asked.sql_string.unwrap().starts_with("select "));
    let sub = r
        .search(
            &request,
            SubqueryOptions {
                subquery_context: true,
                ..SubqueryOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(sub.sql_string, None);
    let plain = r
        .search(
            &input(json!({ "id": "1" }), None),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(plain.sql_string, None);
    assert_eq!(service_engine_dialects::knex::render_count() - before, 1);
}

// ------------------------------------------------------------------ search

#[tokio::test]
async fn search_defaults_fields_and_clamps_the_limit_to_page_limit() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let response = r
        .search(
            &input(json!({}), Some(json!({ "limit": "5000" }))),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(response.context["limit"], JsValue::Number(5.0));
    assert_eq!(
        response.context["fields"].to_json_value(),
        json!(["id", "handle", "score", "geom"])
    );
}

#[tokio::test]
async fn search_applies_operations_ordering_and_paging() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let response = r
        .search(
            &input(
                json!({ "score.gte": "2", "handle.like": "%a%" }),
                Some(json!({ "fields": "id", "orderBy": "id:desc", "limit": "1", "page": "2" })),
            ),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        sql_text(&r, &response.sql),
        "select `id` from `users` where (`score` >= 2 and `handle` like '%a%') order by `id` desc limit 1 offset 1"
    );
    assert_eq!(
        rows_json(db.run(&r, &response.sql).await),
        json!([{ "id": 2 }])
    );
}

#[tokio::test]
async fn normalizes_array_values_from_graphql_and_grpc_without_mutating_input() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let mut request = input(json!({ "id.in": [1, 3] }), None);
    request.api_type = ApiType::Graphql;
    let response = r
        .search(&request, SubqueryOptions::default())
        .await
        .unwrap();
    assert_eq!(
        rows_json(db.run(&r, &response.sql).await)
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(request.payload.to_json_value(), json!({ "id.in": [1, 3] }));
}

#[tokio::test]
async fn returns_context_errors_logged_as_validation_error_for_bad_values() {
    let db = Fixture::new().await;
    let capture = Captured::default();
    let r = db.resource(&capture, |_| {});
    let rejection = rejection(
        r.search(
            &input(json!({ "id": "abc" }), None),
            SubqueryOptions::default(),
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(rejection.error_type, CONTEXT_ERRORS);
    let (_, record) = capture.last().unwrap();
    assert_eq!(record["msg"], VALIDATION_ERROR);
    assert_eq!(record["operation"], SEARCH);
}

#[tokio::test]
async fn strips_outer_query_context_when_used_as_a_subquery() {
    let db = Fixture::new().await;
    let capture = Captured::default();
    let r = db.resource(&capture, |_| {});
    let response = r
        .search(
            &input(
                json!({ "handle": "alpha" }),
                Some(json!({ "orderBy": "id", "limit": "1" })),
            ),
            SubqueryOptions {
                subquery_context: true,
                ..SubqueryOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        sql_text(&r, &response.sql),
        "select `id`, `handle`, `score`, `geom` from `users` where (`handle` = 'alpha')"
    );
    assert_eq!(capture.last().unwrap().1["operation"], SUBQUERY);
}

#[tokio::test]
async fn accepts_separator_and_the_legacy_seperator_spelling() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    for key in ["separator", "seperator"] {
        let response = r
            .search(
                &input(
                    json!({ "id.in": "1|3" }),
                    Some(json!({ key: "|", "fields": "id" })),
                ),
                SubqueryOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(response.context["separator"], JsValue::from("|"), "{key}");
        assert_eq!(
            rows_json(db.run(&r, &response.sql).await),
            json!([{ "id": 1 }, { "id": 3 }]),
            "{key}"
        );
    }
}

#[tokio::test]
async fn parses_subquery_payloads_with_the_subquery_separator() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let response = r
        .search(
            &input(json!({ "id.in": "1;3" }), Some(json!({ "separator": ";" }))),
            SubqueryOptions {
                subquery_context: true,
                ..SubqueryOptions::default()
            },
        )
        .await
        .unwrap();
    assert!(!response.context.contains_key("separator"));
    let ids: Vec<Value> = rows_json(db.run(&r, &response.sql).await)
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    assert_eq!(ids, [json!(1), json!(3)]);
}

#[tokio::test]
async fn runs_middleware_over_the_normalized_payload() {
    let db = Fixture::new().await;
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen_in = Arc::clone(&seen);
    let r = db.resource(&Captured::default(), move |c| {
        c.middleware = Some(search_middleware(move |mut payload| {
            seen_in
                .lock()
                .unwrap()
                .push(JsValue::Object(payload.clone()).to_json_value());
            payload.insert("score.lt".into(), JsValue::from("3"));
            payload
        }));
    });
    let response = r
        .search(
            &input(json!({ "id.in": "1,2,3" }), None),
            SubqueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap()[0], json!({ "id.in": "1,2,3" }));
    assert_eq!(
        rows_json(db.run(&r, &response.sql).await)
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

// P9: GraphQL / gRPC list values reach the middleware (and the parser) as
// typed arrays; REST lists stay text, and a repeated REST key is joined
#[tokio::test]
async fn middleware_receives_graphql_and_grpc_lists_as_arrays() {
    let db = Fixture::new().await;
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen_in = Arc::clone(&seen);
    let r = db.resource(&Captured::default(), move |c| {
        c.middleware = Some(search_middleware(move |payload| {
            seen_in
                .lock()
                .unwrap()
                .push(JsValue::Object(payload.clone()).to_json_value());
            payload
        }));
    });
    for api_type in [ApiType::Graphql, ApiType::Grpc, ApiType::Rest] {
        let mut call = input(json!({ "id.in": [1, 3] }), None);
        call.api_type = api_type;
        let response = r.search(&call, SubqueryOptions::default()).await.unwrap();
        let ids: Vec<Value> = rows_json(db.run(&r, &response.sql).await)
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect();
        assert_eq!(ids, [json!(1), json!(3)], "{api_type:?}");
    }
    assert_eq!(
        *seen.lock().unwrap(),
        [
            json!({ "id.in": [1, 3] }),
            json!({ "id.in": [1, 3] }),
            json!({ "id.in": "1,3" })
        ]
    );
}

// P12: a REST single-value filter sent twice is ambiguous
#[tokio::test]
async fn rejects_a_repeated_rest_single_value_filter() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let Err(CallFailure::Rejected(rejection)) = r
        .search(
            &input(json!({ "id": ["1", "2"] }), None),
            SubqueryOptions::default(),
        )
        .await
    else {
        panic!("expected a rejection");
    };
    assert_eq!(
        serde_json::to_value(&rejection).unwrap()["error"],
        json!([{ "field": "id", "error": "'id' was sent more than once; the 'equal' operation takes a single value" }])
    );
}

// ------------------------------------------------------------------ transformRecords

const POINT_WKB: &str = "0101000000000000000000F03F0000000000000040"; // POINT(1 2)

fn row(pairs: Value) -> Row {
    match JsValue::from(pairs) {
        JsValue::Object(map) => map,
        _ => panic!(),
    }
}

#[tokio::test]
async fn passes_records_through_for_non_postgres_dialects() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |_| {});
    let records = vec![row(json!({ "id": 1, "geom": POINT_WKB }))];
    assert_eq!(r.transform_records(records.clone()).unwrap(), records);
}

/// A connection for resources whose queries are never run.
struct Unused;

#[async_trait::async_trait]
impl Connection for Unused {
    async fn raw(&self, _sql: &str) -> Result<Vec<Row>, DriverError> {
        unreachable!()
    }
    async fn execute(&self, _query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        unreachable!()
    }
    async fn close(&self) {}
}

#[tokio::test]
async fn converts_postgis_wkb_to_geojson_for_postgres() {
    let db = Fixture::new().await;
    let r = db.resource(&Captured::default(), |c| {
        c.db = Db {
            dialect: service_engine_dialects::dialect_for(Client::Pg, KnexOptions::default()),
            connection: Arc::new(Unused),
        };
    });
    let out = r
        .transform_records(vec![row(json!({ "id": 1, "geom": POINT_WKB }))])
        .unwrap();
    assert_eq!(
        JsValue::Object(out[0].clone()).to_json_value(),
        json!({ "id": 1, "geom": { "type": "Point", "coordinates": [1, 2] } })
    );
    let out = r
        .transform_records(vec![row(json!({ "id": 1, "geom": null }))])
        .unwrap();
    assert_eq!(
        JsValue::Object(out[0].clone()).to_json_value(),
        json!({ "id": 1, "geom": null })
    );
    // native pg geometry (parsed to an object by node-pg) is not WKB: Node throws
    let error = r
        .transform_records(vec![row(json!({ "id": 1, "geom": { "x": 1, "y": 2 } }))])
        .unwrap_err();
    assert_eq!(
        error.js_object,
        json!({ "code": "ERR_BUFFER_OUT_OF_BOUNDS" })
    );
}

fn report_entry(kind: SchemaKind) -> FieldReport {
    FieldReport {
        field_type: kind,
        required: false,
        key_component: false,
        geoquery_type: None,
        json_type: false,
        soft_delete_flag: false,
        update_disabled: false,
        create_required: false,
        create_disabled: false,
    }
}

#[test]
fn returns_0_1_boolean_columns_as_true_false() {
    let report = IndexMap::from([
        ("on".to_owned(), report_entry(SchemaKind::Boolean)),
        ("n".to_owned(), report_entry(SchemaKind::Number)),
    ]);
    let out = transform_boolean_records(
        &report,
        vec![
            row(json!({ "on": 1, "n": 1 })),
            row(json!({ "on": 0, "n": 0 })),
            row(json!({ "on": null, "n": 2 })),
        ],
    );
    let out: Vec<Value> = out
        .into_iter()
        .map(|r| JsValue::Object(r).to_json_value())
        .collect();
    assert_eq!(
        out,
        [
            json!({ "on": true, "n": 1 }),
            json!({ "on": false, "n": 0 }),
            json!({ "on": null, "n": 2 })
        ]
    );
}

#[test]
fn removes_knex_rownum_paging_column_oracledb() {
    let to_json = |rows: Vec<service_engine_core::value::Row>| -> Vec<Value> {
        rows.into_iter()
            .map(|r| JsValue::Object(r).to_json_value())
            .collect()
    };
    let report = IndexMap::from([("id".to_owned(), report_entry(SchemaKind::Number))]);
    let out = transform_oracle_records(
        &report,
        vec![
            row(json!({ "id": 3, "ROWNUM_": 3 })),
            row(json!({ "id": 4, "ROWNUM_": 4 })),
        ],
    );
    assert_eq!(to_json(out), [json!({ "id": 3 }), json!({ "id": 4 })]);
    // a page-1 query has no ROWNUM_; the rows come back unchanged
    let out = transform_oracle_records(&report, vec![row(json!({ "id": 1 }))]);
    assert_eq!(to_json(out), [json!({ "id": 1 })]);
    // a real column of that name is data, and stays
    let real = IndexMap::from([
        ("id".to_owned(), report_entry(SchemaKind::Number)),
        ("ROWNUM_".to_owned(), report_entry(SchemaKind::Number)),
    ]);
    let out = transform_oracle_records(&real, vec![row(json!({ "id": 1, "ROWNUM_": 9 }))]);
    assert_eq!(to_json(out), [json!({ "id": 1, "ROWNUM_": 9 })]);
    assert!(transform_oracle_records(&report, Vec::new()).is_empty());
}

#[test]
fn leaves_empty_results_untouched() {
    assert!(
        transform_geo_records(&IndexMap::new(), Vec::new())
            .unwrap()
            .is_empty()
    );
}
