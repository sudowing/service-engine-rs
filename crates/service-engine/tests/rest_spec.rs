//! `src/tests/rest.spec.ts` (an "exists" check in Node) plus the REST
//! surface end to end on a temporary SQLite database: the Koa pipeline,
//! the routers, the resource view and the OpenAPI document. The wire-level
//! oracle is `parity compare` (parity/README.md); these tests keep the
//! main paths covered without the parity databases.

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use http::{Request, StatusCode};
use serde_json::{Value, json};
use service_engine::setup::{build_http_app, prepare_service_with};
use service_engine::{
    Client, ConnectionConfig, DbConfig, IgniteOptions, Metadata, MigrationsConfig,
};
use service_engine_core::log::Captured;
use tower::ServiceExt as _;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct App {
    dir: PathBuf,
    router: axum::Router,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn app(servers: Value) -> App {
    let dir = std::env::temp_dir().join(format!(
        "se-rest-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = DbConfig {
        client: Client::Sqlite3,
        connection: ConnectionConfig::Sqlite {
            filename: dir.join("db.sqlite").to_string_lossy().into_owned(),
        },
        migrations: Some(MigrationsConfig {
            table_name: Some("knex_migrations".into()),
        }),
        pool_max: None,
        use_null_as_default: true,
    };
    let conn = service_engine_dialects::connect(&db).await.unwrap();
    for sql in [
        "create table users (id integer primary key, handle varchar(255), active boolean)",
        "insert into users (id, handle, active) values (1, 'alpha', 1), (2, 'bravo', 0), (3, 'charlie', 1)",
        "create table logs (msg varchar(255))",
    ] {
        conn.raw(sql).await.unwrap();
    }
    conn.close().await;
    let metadata = Metadata::new()
        .with("appShortName", "rest-test")
        .with("servers", servers);
    let prepared = prepare_service_with(
        IgniteOptions::new(db, metadata),
        None,
        Some(Captured::default().logger("rest-test")),
    )
    .await
    .unwrap();
    let router = build_http_app(&prepared).unwrap();
    App { dir, router }
}

struct Reply {
    status: StatusCode,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    /// top-level JSON object keys in wire order
    fn keys(&self) -> Vec<String> {
        self.json().as_object().unwrap().keys().cloned().collect()
    }
}

async fn send(app: &App, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if !body.is_empty() {
        req = req.header("content-length", body.len().to_string());
    }
    let response = app
        .router
        .clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

async fn get(app: &App, uri: &str) -> Reply {
    send(app, "GET", uri, &[], "").await
}

#[test]
fn exists() {
    let _ = service_engine_rest::openapi::generate;
    let _ = service_engine_rest::views::service_view;
    let _ = service_engine_rest::RestRouter::new;
}

#[tokio::test]
async fn healthz_follows_koa_conventions() {
    let app = app(json!([])).await;
    let r = get(&app, "/healthz").await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.header("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(r.header("vary"), Some("Origin, Accept-Encoding"));
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert_eq!(r.header("x-request-id").unwrap().len(), 36);
    // `hostname` (P2): the instance, read once at startup
    assert_eq!(
        r.keys(),
        [
            "serviceVersion",
            "hostname",
            "timestamp",
            "metadata",
            "db_info"
        ]
    );
    assert_eq!(r.json()["hostname"], service_engine::HOSTNAME.as_str());
    assert_eq!(r.json()["metadata"]["routerPrefix"], "/rest-test");
    assert_eq!(r.json()["db_info"]["dialect"], "sqlite3");
    // HEAD keeps the headers, drops the body
    let head = send(&app, "HEAD", "/healthz", &[], "").await;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    // case-insensitive, trailing slash allowed
    assert_eq!(get(&app, "/HEALTHZ/").await.status, 200);
}

#[tokio::test]
async fn unmatched_paths_fall_through_to_not_found() {
    let app = app(json!([])).await;
    let r = get(&app, "/nope").await;
    assert_eq!(r.status, 404);
    assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(r.text(), "Not Found");
    assert!(r.header("x-request-id").is_some());
}

#[tokio::test]
async fn allowed_methods_answers_options_405_and_501() {
    let app = app(json!([])).await;
    let r = send(&app, "PATCH", "/rest-test/service/_users", &[], "").await;
    assert_eq!(r.status, 405);
    assert_eq!(r.header("allow"), Some("HEAD, GET, POST"));
    assert_eq!(r.text(), "Method Not Allowed");
    let r = send(&app, "OPTIONS", "/rest-test/service/_users/record", &[], "").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("allow"), Some("HEAD, GET, POST, PUT, DELETE"));
    assert!(r.body.is_empty());
    assert_eq!(r.header("access-control-allow-origin"), None);
    let r = send(&app, "POST", "/healthz", &[], "").await;
    assert_eq!(
        (r.status.as_u16(), r.header("allow")),
        (405, Some("HEAD, GET"))
    );
    let r = send(&app, "PROPFIND", "/nope", &[], "").await;
    assert_eq!((r.status.as_u16(), r.header("allow")), (501, Some("")));
}

#[tokio::test]
async fn cors_preflight_short_circuits() {
    let app = app(json!([])).await;
    let r = send(
        &app,
        "OPTIONS",
        "/healthz",
        &[
            ("origin", "http://example.com"),
            ("access-control-request-method", "GET"),
            ("access-control-request-headers", "x-get-sql"),
        ],
        "",
    )
    .await;
    assert_eq!(r.status, 204);
    assert_eq!(r.header("vary"), Some("Origin"));
    assert_eq!(
        r.header("access-control-allow-methods"),
        Some("GET,HEAD,PUT,POST,DELETE,PATCH")
    );
    assert_eq!(r.header("access-control-allow-headers"), Some("x-get-sql"));
    assert_eq!(r.header("x-request-id"), None);
}

#[tokio::test]
async fn body_parse_errors_answer_422_before_the_request_id() {
    let app = app(json!([])).await;
    for body in ["{bad", "\"str\""] {
        let r = send(
            &app,
            "POST",
            "/rest-test/service/_users",
            &[("content-type", "application/json")],
            body,
        )
        .await;
        assert_eq!(r.status, 422, "{body}");
        assert_eq!(r.text(), "body parse error");
        assert_eq!(r.header("vary"), Some("Origin"));
        assert_eq!(r.header("access-control-allow-origin"), Some("*"));
        assert_eq!(r.header("x-request-id"), None);
    }
}

#[tokio::test]
async fn search_with_sql_and_count_headers() {
    let app = app(json!([])).await;
    let r = send(
        &app,
        "GET",
        "/rest-test/service/_users?%7CorderBy=id%3Adesc&%7Climit=1&%7Cfields=id,active",
        &[("x-get-sql", "1"), ("x-get-count", "1")],
        "",
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json(), json!([{ "id": 3, "active": true }]));
    assert_eq!(r.header("x-count"), Some("3"));
    assert_eq!(
        r.header("x-sql"),
        Some("select `id`, `active` from `users` order by `id` desc limit 1")
    );
}

#[tokio::test]
async fn service_errors_answer_400_and_unknown_routes_the_checklist() {
    let app = app(json!([])).await;
    let r = get(&app, "/rest-test/service/_users?id=abc").await;
    assert_eq!(r.status, 400);
    assert_eq!(r.keys(), ["errorType", "error"]);
    for uri in [
        "/rest-test/nope/_users",
        "/rest-test/service/_missing",
        "/rest-test/service/_users/record/",
        "/rest-test/service/_logs/record?msg=x",
    ] {
        let r = get(&app, uri).await;
        assert_eq!(r.status, 404, "{uri}");
        assert_eq!(
            r.json(),
            service_engine_rest::views::not_found_body(),
            "{uri}"
        );
    }
}

#[tokio::test]
async fn thrown_errors_answer_500_with_the_cors_headers_only() {
    let app = app(json!([])).await;
    // an empty string validates as undefined: knex refuses the binding
    let r = send(
        &app,
        "GET",
        "/rest-test/service/_users?handle=",
        &[("x-get-sql", "1")],
        "",
    )
    .await;
    assert_eq!(r.status, 500);
    assert_eq!(r.text(), "Internal Server Error");
    assert_eq!(r.header("vary"), Some("Origin"));
    assert_eq!(r.header("x-request-id"), None);
    assert_eq!(r.header("x-sql"), None);
}

#[tokio::test]
async fn crud_round_trip_on_a_non_returning_dialect() {
    let app = app(json!([])).await;
    let json_body = [("content-type", "application/json"), ("x-get-sql", "1")];
    let r = send(
        &app,
        "POST",
        "/rest-test/service/_users",
        &json_body,
        r#"{"id":9,"handle":"x"}"#,
    )
    .await;
    assert_eq!(r.status, 204);
    assert_eq!(
        r.header("x-sql"),
        Some("insert into `users` (`handle`, `id`) values ('x', 9)")
    );
    assert!(r.header("content-type").is_none());
    let r = send(
        &app,
        "POST",
        "/rest-test/service/_users",
        &[("content-type", "application/x-www-form-urlencoded")],
        "id=10&handle=form",
    )
    .await;
    assert_eq!(r.status, 204);
    let r = get(&app, "/rest-test/service/_users/record?id=10").await;
    assert_eq!(
        r.json(),
        json!({ "id": 10, "handle": "form", "active": null })
    );
    let r = send(
        &app,
        "PUT",
        "/rest-test/service/_users/record?id=10",
        &json_body,
        r#"{"id":99,"active":true}"#,
    )
    .await;
    assert_eq!(r.status, 204);
    assert_eq!(
        r.header("x-sql"),
        Some("update `users` set `active` = true where `id` = 10")
    );
    let r = send(
        &app,
        "DELETE",
        "/rest-test/service/_users/record?id=10",
        &[],
        "",
    )
    .await;
    assert_eq!(r.json(), json!({ "count": 1 }));
    let r = get(&app, "/rest-test/service/_users/record?id=10").await;
    assert_eq!((r.status.as_u16(), r.text()), (404, "Not Found".to_owned()));
}

#[tokio::test]
async fn debug_echoes_the_call_without_executing_it() {
    let app = app(json!([])).await;
    let r = send(
        &app,
        "POST",
        "/rest-test/debug/_users",
        &[("content-type", "application/json")],
        r#"{"id":7,"handle":"dbg"}"#,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.keys(),
        [
            "now",
            "reqId",
            "url",
            "record",
            "method",
            "category",
            "resource",
            "operation",
            "input",
            "serviceResponse"
        ]
    );
    let result = &r.json()["serviceResponse"]["result"];
    let keys: Vec<&String> = result.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["context", "query", "sqlString"]);
    assert_eq!(
        r.json()["input"],
        json!({ "payload": { "id": 7, "handle": "dbg" }, "context": {}, "apiType": "REST" })
    );
    assert_eq!(
        get(&app, "/rest-test/service/_users/record?id=7")
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn compresses_large_bodies_when_asked() {
    let app = app(json!([])).await;
    let r = send(&app, "GET", "/openapi", &[("accept-encoding", "gzip")], "").await;
    assert_eq!(r.header("content-encoding"), Some("gzip"));
    let mut text = String::new();
    flate2::read::GzDecoder::new(&r.body[..])
        .read_to_string(&mut text)
        .unwrap();
    assert!(text.starts_with(r#"{"components":"#));
    let r = send(&app, "GET", "/healthz", &[("accept-encoding", "gzip")], "").await;
    assert_eq!(r.header("content-encoding"), None);
    let r = get(&app, "/openapi").await;
    assert_eq!(r.header("content-encoding"), None);
}

#[tokio::test]
async fn openapi_documents_follow_node_key_order() {
    let app = app(json!([])).await;
    let doc = get(&app, "/openapi").await;
    assert_eq!(
        doc.keys(),
        ["components", "paths", "openapi", "info", "servers"]
    );
    let doc = doc.json();
    assert_eq!(doc["servers"], json!([{ "url": "http://core-service" }]));
    assert!(
        doc["info"]
            .get("contact")
            .unwrap()
            .as_object()
            .unwrap()
            .is_empty()
    );
    let users = &doc["paths"]["/rest-test/service/_users"];
    assert_eq!(
        users["post"]["responses"],
        json!({ "204": {
            "headers": {
                "x-request-id": { "schema": { "type": "string" }, "description": "uuid issued to each request. Injected into all server logs. useful for debugging" },
                "x-sql": { "schema": { "type": "string" }, "description": "plaintext SQL used to complete db transaction." },
            },
            "description": "A NO BODY Response as DB does not support returning on CREATE or UPDATE",
        }})
    );
    assert_eq!(
        doc["components"]["schemas"]["Users"]["properties"]["id"],
        // sqlite reports `integer primary key` as nullable
        json!({ "type": "integer", "nullable": true })
    );
    // keyless: no record path
    assert!(
        doc["paths"]
            .get("/rest-test/service/_logs/record")
            .is_none()
    );
    let debug = get(&app, "/openapi?debug=1").await.json();
    let op = &debug["paths"]["/rest-test/debug/_users/record"]["get"];
    let keys: Vec<&String> = op.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["tags", "parameters", "responses", "summary", "operationId"]
    );
    assert_eq!(op["operationId"], "debug_readUsers");
    assert!(
        get(&app, "/openapi?debug=").await.json()["paths"]
            .get("/rest-test/debug/_users")
            .is_none()
    );
}

#[tokio::test]
async fn openapi_servers_come_from_metadata() {
    let app = app(json!(["http://a", "http://b"])).await;
    let doc = get(&app, "/openapi").await.json();
    assert_eq!(
        doc["servers"],
        json!([{ "url": "http://a" }, { "url": "http://b" }])
    );
}
