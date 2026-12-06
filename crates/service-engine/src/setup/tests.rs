//! `src/tests/setup.spec.ts`, up to the interfaces: startup failures log a
//! fatal record and reject with a `StartupError`. The cases that need the
//! interfaces are in `tests/rest_spec.rs`, `tests/graphql_spec.rs` and
//! `tests/grpc_spec.rs` (`BAD_GRPC_BIND`), and `ignite()` end to end in
//! `tests/integration_spec.rs`.

use std::path::PathBuf;

use service_engine_core::config::{
    ComplexResourceConfig, ConnectionConfig, DbConfig, Metadata, MigrationsConfig,
};
use service_engine_core::constants::{
    DEFAULT_PAGINATION_LIMIT, INVALID_GRAPHQL_SCHEMA, UNSUPPORTED_CHARACTER_IN_DB,
};
use service_engine_core::log::{Captured, Level};
use service_engine_core::{Client, IgniteError, IgniteOptions, StartupError, permit};

use super::*;

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct TempDb {
    dir: PathBuf,
}

impl TempDb {
    async fn new(statements: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "se-setup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let this = TempDb { dir };
        let conn = service_engine_dialects::connect(&this.config(None))
            .await
            .unwrap();
        conn.raw("create table users (id integer primary key, handle text)")
            .await
            .unwrap();
        for sql in statements {
            conn.raw(sql).await.unwrap();
        }
        conn.close().await;
        this
    }

    fn config(&self, migrations: Option<&str>) -> DbConfig {
        DbConfig {
            client: Client::Sqlite3,
            connection: ConnectionConfig::Sqlite {
                filename: self.dir.join("db.sqlite").to_string_lossy().into_owned(),
            },
            migrations: migrations.map(|t| MigrationsConfig {
                table_name: Some(t.to_owned()),
            }),
            pool_max: None,
            use_null_as_default: true,
        }
    }

    fn options(&self) -> IgniteOptions {
        IgniteOptions::new(
            self.config(Some("knex_migrations")),
            Metadata::new()
                .with("appShortName", "setup-test")
                .with("servers", serde_json::json!([])),
        )
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn startup_error(options: IgniteOptions, env: Option<&str>) -> (StartupError, Captured) {
    let capture = Captured::default();
    let result = prepare_service_with(
        options,
        env.map(str::to_owned),
        Some(capture.logger("setup-test")),
    )
    .await;
    match result {
        Err(IgniteError::Startup(e)) => (e, capture),
        Err(other) => panic!("expected a StartupError, got {other}"),
        Ok(_) => panic!("expected a StartupError"),
    }
}

#[test]
fn re_exports_the_public_helpers() {
    let _ = crate::permit;
    let _ = crate::init_post_processing;
    let _ = crate::gen_next_migration_name;
    let _ = crate::modular_migration;
}

#[tokio::test]
async fn starts_with_a_knex_config_that_has_no_migrations_key() {
    let db = TempDb::new(&[]).await;
    let mut options = db.options();
    options.db = db.config(None);
    let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    assert!(prepared.state.resources.contains_key("_users"));
    assert_eq!(prepared.state.app_short_name, "SetupTest");
    assert_eq!(prepared.graphql_path, "/setup-test/graphql/");
}

#[tokio::test]
async fn refuses_db_names_graphql_cannot_represent() {
    let db = TempDb::new(&["create table \"bad-name\" (id integer primary key)"]).await;
    let (error, capture) = startup_error(db.options(), None).await;
    assert_eq!(error.code.as_str(), "UNSUPPORTED_CHARACTER_IN_DB");
    assert_eq!(error.message, UNSUPPORTED_CHARACTER_IN_DB);
    let names: Vec<&str> = error.detail["problemResources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["resource_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["bad-name"]);
    assert_eq!(
        error.detail["fieldsOfConcern"],
        serde_json::json!(["resource_schema", "resource_name", "resource_column_name"])
    );
    let (level, record) = capture.last().unwrap();
    assert_eq!(level, Level::Fatal);
    assert_eq!(record["msg"], "startup_failed");
    assert_eq!(
        record["summary"],
        "unsupported character breaking GraphqL Schema"
    );
}

#[tokio::test]
async fn accepts_unsupported_names_on_resources_it_does_not_publish() {
    let db = TempDb::new(&["create table \"bad-name\" (id integer primary key, \"odd-col\" text)"])
        .await;
    let mut options = db.options();
    options
        .resource_permissions
        .insert("_bad-name".into(), permit().none());
    let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    assert!(!prepared.state.publication("_bad-name").any);
    assert!(prepared.state.publication("_users").search);
}

#[tokio::test]
async fn refuses_names_made_only_of_unsupported_characters() {
    let db = TempDb::new(&["create table \"-\" (id integer primary key)"]).await;
    let (error, _) = startup_error(db.options(), None).await;
    assert_eq!(error.code.as_str(), "UNSUPPORTED_CHARACTER_IN_DB");
}

/// P26: a GraphQL parse failure wrote `schema.error.*` files into the
/// working directory (and on a read-only filesystem that write replaced the
/// real error). `1col` passes the name check, but a GraphQL name can't start
/// with a digit.
#[tokio::test]
async fn rejects_an_unparseable_graphql_schema_with_a_startup_error_writing_nothing() {
    let db = TempDb::new(&["create table digits (\"1col\" text, id integer primary key)"]).await;
    let (error, capture) = startup_error(db.options(), None).await;
    assert_eq!(error.code.as_str(), "INVALID_GRAPHQL_SCHEMA");
    assert_eq!(error.message, INVALID_GRAPHQL_SCHEMA);
    assert_eq!(
        error.detail,
        serde_json::json!({
            "error": "Syntax Error: Invalid number, expected digit but got: \"c\"."
        })
    );
    let (level, record) = capture.last().unwrap();
    assert_eq!(level, Level::Fatal);
    assert_eq!(record["msg"], "startup_failed");
    assert_eq!(record["summary"], "invalid GraphQL schema");
    assert_eq!(record["detail"], INVALID_GRAPHQL_SCHEMA);
    assert_eq!(record["error"], error.detail["error"]);
    assert!(record["sdl"].as_str().unwrap().contains("1col"));
    assert!(!std::path::Path::new("schema.error.typeDefsString.txt").exists());
    assert!(!std::path::Path::new("schema.error.json").exists());
}

/// Node builds the GraphQL module before `pascalCase(appShortName)`, so an
/// unparseable schema is reported first.
#[tokio::test]
async fn reports_the_graphql_schema_before_the_app_short_name() {
    let db = TempDb::new(&["create table digits (\"1col\" text, id integer primary key)"]).await;
    let mut options = db.options();
    options
        .metadata
        .0
        .insert("appShortName".into(), serde_json::json!(5));
    let (error, _) = startup_error(options, None).await;
    assert_eq!(error.code.as_str(), "INVALID_GRAPHQL_SCHEMA");
}

#[tokio::test]
async fn refuses_complex_resources_that_reference_missing_resources() {
    let db = TempDb::new(&[]).await;
    let mut options = db.options();
    options.complex_resources.push(ComplexResourceConfig {
        top_resource_name: "_users".into(),
        sub_resource_name: "_missing".into(),
        ..ComplexResourceConfig::default()
    });
    let (error, capture) = startup_error(options, None).await;
    assert_eq!(error.code.as_str(), "BAD_CONFIG_COMPLEX_RESOURCE");
    assert_eq!(
        error.detail["complex_query"],
        serde_json::json!({ "topResourceName": "_users", "subResourceName": "_missing" })
    );
    assert_eq!(capture.last().unwrap().1["summary"], "bad configuration");
}

#[tokio::test]
async fn refuses_to_start_when_soft_delete_is_requested() {
    for value in ["false", "0", ""] {
        let db = TempDb::new(&[]).await;
        let (error, capture) = startup_error(db.options(), Some(value)).await;
        assert_eq!(error.code.as_str(), "SOFT_DELETE_REMOVED", "{value:?}");
        assert!(error.message.contains("DELETE always removes records"));
        assert_eq!(
            error.detail,
            serde_json::json!({ "ENABLE_HARD_DELETE": value })
        );
        assert_eq!(capture.last().unwrap().1["summary"], "soft delete removed");
    }
}

#[tokio::test]
async fn starts_with_enable_hard_delete_true() {
    let db = TempDb::new(&[]).await;
    assert!(
        prepare_service_with(
            db.options(),
            Some("true".into()),
            Some(Captured::default().logger("x"))
        )
        .await
        .is_ok()
    );
}

#[tokio::test]
async fn applies_the_default_pagination_limit_and_hard_delete_setting() {
    let db = TempDb::new(&[]).await;
    let prepared = prepare_service_with(db.options(), None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    let info = &prepared.state.metadata.0["db_info"];
    assert_eq!(
        info["pageLimit"],
        serde_json::json!(DEFAULT_PAGINATION_LIMIT as i64)
    );
    assert_eq!(info["dialect"], "sqlite3");
    assert!(info["version"].as_str().unwrap().starts_with('3'));
    assert!(prepared.state.hard_delete);
    assert_eq!(prepared.state.metadata.0["routerPrefix"], "/setup-test");
}

#[tokio::test]
async fn warns_about_complex_resources_over_unreadable_subresources() {
    let db = TempDb::new(&["create table posts (id integer primary key, user_id integer)"]).await;
    let mut options = db.options();
    options
        .resource_permissions
        .insert("_posts".into(), permit().none());
    options.complex_resources.push(ComplexResourceConfig {
        top_resource_name: "_users".into(),
        sub_resource_name: "_posts".into(),
        ..ComplexResourceConfig::default()
    });
    let capture = Captured::default();
    let prepared = prepare_service_with(options, None, Some(capture.logger("x")))
        .await
        .unwrap();
    let warning = capture
        .records()
        .into_iter()
        .find(|(l, _)| *l == Level::Warn)
        .expect("a warning")
        .1;
    assert_eq!(warning["complexResource"], "_users:_posts");
    assert_eq!(warning["subResource"], "_posts");
    assert!(
        warning["msg"]
            .as_str()
            .unwrap()
            .ends_with(r#"resourcePermissions: { "_users:_posts": permit().read() }"#)
    );
    // P-039: the complex resource points at its top resource's columns
    assert_eq!(
        prepared.state.db_resources["_users:_posts"],
        prepared.state.db_resources["_users"]
    );
}

// ------------------------------------------------------------- prompt 19

/// `pascalCase(metadata.appShortName)` rejects anything but a string, with
/// change-case 5's TypeError messages.
#[tokio::test]
async fn rejects_an_app_short_name_change_case_cannot_convert() {
    let db = TempDb::new(&[]).await;
    for (value, message) in [
        (
            None,
            "Cannot read properties of undefined (reading 'length')",
        ),
        (
            Some(serde_json::Value::Null),
            "Cannot read properties of null (reading 'length')",
        ),
        (Some(serde_json::json!(5)), "input.slice is not a function"),
        (
            Some(serde_json::json!(["ab"])),
            "input.charAt is not a function",
        ),
    ] {
        let mut options = db.options();
        options.metadata.0.shift_remove("appShortName");
        if let Some(value) = value {
            options.metadata.0.insert("appShortName".into(), value);
        }
        match prepare_service_with(options, None, Some(Captured::default().logger("x"))).await {
            Err(IgniteError::Config(m)) => assert_eq!(m, message),
            Err(other) => panic!("expected a TypeError, got {other}"),
            Ok(_) => panic!("expected a TypeError"),
        }
    }
}

/// An empty `appShortName` gives `service  {`, which proto-loader refuses
/// before the bind (no `startup_failed` record).
#[tokio::test]
async fn an_empty_app_short_name_fails_loading_the_proto() {
    let db = TempDb::new(&[]).await;
    let mut options = db.options();
    options
        .metadata
        .0
        .insert("appShortName".into(), serde_json::json!(""));
    options.grpc_port = Some(service_engine_core::NumberLike::Number(0.0));
    let capture = Captured::default();
    let prepared = prepare_service_with(options, None, Some(capture.logger("x")))
        .await
        .unwrap();
    assert_eq!(
        prepared.state.metadata.get_str("appName"),
        Some("service-engine-app")
    );
    match start_grpc(&prepared).await {
        Err(IgniteError::Config(m)) => {
            assert!(
                m.starts_with("illegal service name '{' (service.proto, line "),
                "{m}"
            );
        }
        Err(other) => panic!("expected a proto error, got {other}"),
        Ok(_) => panic!("expected a proto error"),
    }
    assert!(capture.records().iter().all(|(l, _)| *l != Level::Fatal));
}

/// grpc-js calls back `(err, 0)`: the fatal record has `error: {}` and
/// `port: 0`; the StartupError detail keeps the configured port.
#[tokio::test]
async fn logs_a_bind_failure_like_grpc_js() {
    let db = TempDb::new(&[]).await;
    let taken = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let mut options = db.options();
    options.grpc_port = Some(service_engine_core::NumberLike::Number(f64::from(port)));
    let capture = Captured::default();
    let prepared = prepare_service_with(options, None, Some(capture.logger("x")))
        .await
        .unwrap();
    let Err(IgniteError::Startup(e)) = start_grpc(&prepared).await else {
        panic!("expected BAD_GRPC_BIND");
    };
    assert_eq!(e.detail, serde_json::json!({ "port": port, "error": {} }));
    let (level, record) = capture.last().unwrap();
    assert_eq!(level, Level::Fatal);
    assert_eq!(record["error"], serde_json::json!({}));
    assert_eq!(record["port"], 0);
}

/// Answers the version query with fixed rows; everything else goes to SQLite.
struct VersionRows {
    inner: std::sync::Arc<dyn service_engine_core::dialect::Connection>,
    version_query: &'static str,
    rows: Vec<service_engine_core::value::Row>,
}

#[async_trait::async_trait]
impl service_engine_core::dialect::Connection for VersionRows {
    async fn raw(
        &self,
        sql: &str,
    ) -> Result<Vec<service_engine_core::value::Row>, service_engine_core::dialect::DriverError>
    {
        if sql == self.version_query {
            return Ok(self.rows.clone());
        }
        self.inner.raw(sql).await
    }
    async fn execute(
        &self,
        query: &service_engine_core::dialect::CompiledQuery,
    ) -> Result<service_engine_core::dialect::QueryOutput, service_engine_core::dialect::DriverError>
    {
        self.inner.execute(query).await
    }
    async fn close(&self) {
        self.inner.close().await;
    }
}

/// `dbVersionRawRows[0].db_version`: no row is a TypeError; a row without
/// the column leaves `db_info.version` out.
#[tokio::test]
async fn reads_the_version_like_node() {
    use service_engine_core::setup::{PrepareOptions, prepare};
    let db = TempDb::new(&[]).await;
    let config = db.config(None);
    let dialect = service_engine_dialects::dialect_for_config(&config);
    let inner = service_engine_dialects::connect(&config).await.unwrap();
    let version_query = dialect.version_query();
    let run = |rows: Vec<service_engine_core::value::Row>| {
        let handle = service_engine_core::resource::Db {
            dialect: std::sync::Arc::clone(&dialect),
            connection: std::sync::Arc::new(VersionRows {
                inner: std::sync::Arc::clone(&inner),
                version_query,
                rows,
            }),
        };
        async move {
            let mut metadata = Metadata::new().with("appShortName", "v");
            let logger = Captured::default().logger("v");
            let permissions = ServicePermissions {
                system: PERMIT_CRUD,
                resources: Default::default(),
            };
            let result = prepare(
                &handle,
                PrepareOptions {
                    metadata: &mut metadata,
                    logger: &logger,
                    middleware: &Default::default(),
                    supports_return: false,
                    complex_resources: &[],
                    permissions: &permissions,
                    page_limit: 100.0,
                    redacted_fields: &Default::default(),
                    migration_table: "",
                },
            )
            .await
            .map(|_| ());
            (result, metadata)
        }
    };
    let (result, _) = run(Vec::new()).await;
    match result {
        Err(IgniteError::Config(m)) => {
            assert_eq!(
                m,
                "Cannot read properties of undefined (reading 'db_version')"
            );
        }
        other => panic!(
            "expected a TypeError, got {:?}",
            other.err().map(|e| e.to_string())
        ),
    }
    let (result, metadata) = run(vec![Default::default()]).await;
    assert!(result.is_ok());
    assert_eq!(
        metadata.0["db_info"],
        serde_json::json!({ "dialect": "sqlite3", "pageLimit": 100 })
    );
}

/// P22: `metadata.servers` is optional (its absence was a TypeError from
/// `servers.map`); a single URL string is accepted, and anything falsy is
/// an empty list, so OpenAPI keeps its default server.
#[tokio::test]
async fn starts_without_metadata_servers_and_accepts_a_single_url() {
    let db = TempDb::new(&[]).await;
    for (servers, expected) in [
        (None, vec!["http://core-service"]),
        (Some(serde_json::Value::Null), vec!["http://core-service"]),
        (Some(serde_json::json!("")), vec!["http://core-service"]),
        (
            Some(serde_json::json!("https://api.example.com")),
            vec!["https://api.example.com"],
        ),
        (
            Some(serde_json::json!([
                "https://a.example.com",
                "https://b.example.com"
            ])),
            vec!["https://a.example.com", "https://b.example.com"],
        ),
    ] {
        let mut options = db.options();
        options.metadata.0.shift_remove("servers");
        if let Some(servers) = servers {
            options.metadata.0.insert("servers".into(), servers);
        }
        let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
            .await
            .unwrap();
        let _app = build_http_app(&prepared).expect("startup succeeds");
        let doc = service_engine_rest::openapi::generate(&prepared.state, false).unwrap();
        let urls: Vec<&str> = doc["servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["url"].as_str().unwrap())
            .collect();
        assert_eq!(urls, expected);
    }
}

/// P10 (Node `b0b8946`; was the deliberate divergence P-250): a complex
/// resource whose top resource has redacted fields starts, and inherits the
/// redaction.
#[tokio::test]
async fn a_complex_resource_inherits_its_top_resources_redactions() {
    let db = TempDb::new(&["alter table users add column secret text"]).await;
    let mut options = db.options();
    options
        .redacted_fields
        .insert("_users".into(), vec!["secret".into()]);
    options.complex_resources.push(ComplexResourceConfig {
        top_resource_name: "_users".into(),
        sub_resource_name: "_users".into(),
        ..ComplexResourceConfig::default()
    });
    let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    let _app = build_http_app(&prepared).expect("OpenAPI generation succeeds");
    let complex = &prepared.state.resources["_users:_users"];
    for report in [
        &complex.expander.report.search,
        &complex.expander.report.read,
        &complex.expander.report.create,
    ] {
        assert!(report.contains_key("handle"));
        assert!(!report.contains_key("secret"));
    }
}

// P10: redacting a column of a complex resource's top resource crashed
// OpenAPI generation (a plain TypeError, not a StartupError)
async fn complex_redactions(redacted: (&str, &str)) {
    let db = TempDb::new(&[
        "create table posts (id integer primary key, user_id integer, views integer)",
        "insert into posts (id, user_id, views) values (1, 1, 5), (2, 1, 7), (3, 2, 1)",
        "create view post_counts as select user_id, count(id) as n from posts group by user_id",
    ])
    .await;
    let mut options = db.options();
    options
        .redacted_fields
        .insert(redacted.0.to_owned(), vec![redacted.1.to_owned()]);
    options.complex_resources.push(ComplexResourceConfig {
        top_resource_name: "_post_counts".into(),
        sub_resource_name: "_posts".into(),
        group_by: Some(vec!["user_id".into()]),
        calculated_fields: [("n".to_owned(), "count(id)".to_owned())]
            .into_iter()
            .collect(),
    });
    let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    let app = build_http_app(&prepared).expect("OpenAPI generation succeeds");
    let base = "/setup-test/service/_post_counts:_posts";
    let label = redacted.0;
    let rows = json_body(get(&app, "GET", base, None).await).await;
    assert!(rows[0].get("user_id").is_some(), "{label}");
    assert!(rows[0].get("n").is_none(), "{label}");
    let selected = get(&app, "GET", &format!("{base}?%7Cfields=user_id,n"), None).await;
    assert_eq!(selected.status(), 400, "{label}");
    // a redacted calculated field can still be ordered (and filtered) on
    let ordered = get(
        &app,
        "GET",
        &format!("{base}?%7CorderBy=n:desc&%7Cfields=user_id"),
        None,
    )
    .await;
    assert_eq!(ordered.status(), 200, "{label}");
    assert_eq!(
        json_body(ordered).await,
        serde_json::json!([{ "user_id": 1 }, { "user_id": 2 }]),
        "{label}"
    );
}

#[tokio::test]
async fn inherits_redactions_set_on_the_top_resource_still_queryable() {
    complex_redactions(("_post_counts", "n")).await;
}

#[tokio::test]
async fn inherits_redactions_set_on_the_complex_resource_still_queryable() {
    complex_redactions(("_post_counts:_posts", "n")).await;
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn get(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> axum::response::Response {
    use tower::ServiceExt as _;
    let mut request = http::Request::builder().method(method).uri(uri);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .header("content-length", body.len().to_string());
    }
    let body = axum::body::Body::from(body.unwrap_or("").to_owned());
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// `ignite({ servedByHeader: false })` turns off the HTTP header and the
/// gRPC metadata (P23).
#[tokio::test]
async fn served_by_header_false_sends_neither_header_nor_metadata() {
    let db = TempDb::new(&[]).await;
    let mut options = db.options();
    options.served_by_header = false;
    let port = free_port();
    options.grpc_port = Some(service_engine_core::NumberLike::Number(f64::from(port)));
    let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    let app = build_http_app(&prepared).unwrap();
    for (method, uri, body, status) in [
        ("GET", "/healthz", None, 200),
        ("GET", "/readyz", None, 503), // gRPC not started
        ("GET", "/no/such/route", None, 404),
        ("POST", "/setup-test/service/_users", Some("{nope"), 422),
    ] {
        let response = get(&app, method, uri, body).await;
        assert_eq!(response.status(), status, "{uri}");
        assert!(response.headers().get("x-served-by").is_none(), "{uri}");
    }

    let server = start_grpc(&prepared).await.unwrap();
    let channel = tonic::transport::Channel::from_shared(format!("http://127.0.0.1:{port}"))
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.unwrap();
    let response = grpc
        .unary(
            tonic::Request::new(bytes::Bytes::new()),
            http::uri::PathAndQuery::from_static("/service.SetupTest/service_healthz"),
            service_engine_grpc::RawCodec,
        )
        .await
        .unwrap();
    assert!(response.metadata().get("x-served-by").is_none());
    server.shutdown();
}

/// `checks.grpc` is down until the port is bound, on the configured port;
/// a closed pool is `DB_UNREACHABLE` without a `pool` block (`readinessCheck`
/// "works against a real database").
#[tokio::test]
async fn readiness_follows_the_grpc_server_and_the_pool() {
    let db = TempDb::new(&[]).await;
    let mut options = db.options();
    let port = free_port();
    options.grpc_port = Some(service_engine_core::NumberLike::Text(port.to_string()));
    options.readiness.cache_ms = 0;
    let prepared = prepare_service_with(options, None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    let app = build_http_app(&prepared).unwrap();

    let response = get(&app, "GET", "/readyz", None).await;
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        response.headers()["x-served-by"],
        service_engine_core::health::HOSTNAME.as_str()
    );
    let body = json_body(response).await;
    assert_eq!(body["status"], "not_ready");
    // the port as configured until bound (a string here, like Node)
    assert_eq!(
        body["checks"]["grpc"],
        serde_json::json!({ "status": "down", "port": port.to_string() })
    );
    assert_eq!(body["checks"]["database"]["status"], "up");
    assert_eq!(body["checks"]["database"]["dialect"], "sqlite3");
    assert_eq!(
        body["checks"]["pool"]["max"], 1,
        "knex's sqlite pool holds one connection"
    );

    let server = start_grpc(&prepared).await.unwrap();
    let body = json_body(get(&app, "GET", "/readyz", None).await).await;
    assert_eq!(body["status"], "ready");
    assert_eq!(
        body["checks"]["grpc"],
        serde_json::json!({ "status": "up", "port": port })
    );

    // HEAD is served by the GET route
    let head = get(&app, "HEAD", "/readyz", None).await;
    assert_eq!(head.status(), 200);

    let connection = &prepared
        .state
        .resources
        .values()
        .next()
        .unwrap()
        .db
        .connection;
    connection.close().await;
    let response = get(&app, "GET", "/readyz", None).await;
    assert_eq!(response.status(), 503);
    let body = json_body(response).await;
    assert_eq!(
        body["checks"]["database"],
        serde_json::json!({
            "status": "down",
            "latencyMs": 0,
            "dialect": "sqlite3",
            "error": { "code": "DB_UNREACHABLE", "message": "connection pool closed" },
        })
    );
    assert!(body["checks"].get("pool").is_none());
    server.shutdown();
}

/// P21: the GraphQL module is built once at startup; `/schema` serves the
/// SDL of the schema the endpoint executes, and `/proto` the text the gRPC
/// server compiles. Building the HTTP app does not build them again.
#[tokio::test]
async fn builds_the_graphql_module_and_proto_once() {
    let db = TempDb::new(&[]).await;
    let prepared = prepare_service_with(db.options(), None, Some(Captured::default().logger("x")))
        .await
        .unwrap();
    assert_eq!(Arc::strong_count(&prepared.graphql), 1);
    let app = build_http_app(&prepared).unwrap();
    // the endpoint holds the prepared module itself, not a second build
    assert_eq!(Arc::strong_count(&prepared.graphql), 2);
    for (path, expected) in [
        ("/schema", &prepared.graphql.sdl),
        ("/proto", &prepared.proto),
    ] {
        let response = get(&app, "GET", path, None).await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes), expected.as_str(), "{path}");
    }
    assert!(prepared.graphql.sdl.contains("SearchUsers"));
    assert_eq!(proto_text(&prepared), prepared.proto);
}
