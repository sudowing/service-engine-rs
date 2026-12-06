//! `src/tests/graphql.spec.ts`: `formatLegacyError`, `gqlModule`
//! publication by permission and `graphqlMiddleware` routing, end to end on
//! a temporary SQLite database. The wire-level oracle is `parity compare`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use http::Request;
use serde_json::{Value, json};
use service_engine::setup::{build_http_app, prepare_service_with};
use service_engine::{Client, ConnectionConfig, DbConfig, IgniteOptions, Metadata, permit};
use service_engine_core::log::Captured;
use tower::ServiceExt as _;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct App {
    dir: PathBuf,
    router: axum::Router,
    capture: Captured,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn app() -> App {
    let dir = std::env::temp_dir().join(format!(
        "se-gql-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = DbConfig {
        client: Client::Sqlite3,
        connection: ConnectionConfig::Sqlite {
            filename: dir.join("db.sqlite").to_string_lossy().into_owned(),
        },
        migrations: None,
        pool_max: None,
        use_null_as_default: true,
    };
    let conn = service_engine_dialects::connect(&db).await.unwrap();
    for sql in [
        "create table users (id integer primary key, handle varchar(255) not null, active boolean)",
        "insert into users (id, handle, active) values (1, 'alpha', 1), (2, 'bravo', 0)",
        "create table notes (id integer primary key, body varchar(255))",
    ] {
        conn.raw(sql).await.unwrap();
    }
    conn.close().await;
    let mut options = IgniteOptions::new(
        db,
        Metadata::new()
            .with("appShortName", "gql-test")
            .with("servers", json!([])),
    );
    options
        .resource_permissions
        .insert("_notes".into(), permit().read());
    let capture = Captured::default();
    let prepared = prepare_service_with(options, None, Some(capture.logger("gql-test")))
        .await
        .unwrap();
    let router = build_http_app(&prepared).unwrap();
    App {
        dir,
        router,
        capture,
    }
}

struct Reply {
    status: u16,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
}

async fn send(
    app: &App,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let body = match body {
        Some(b) => {
            let text = b.to_string();
            req = req
                .header("content-type", "application/json")
                .header("content-length", text.len().to_string());
            Body::from(text)
        }
        None => Body::empty(),
    };
    let response = app
        .router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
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

async fn query(app: &App, q: &str) -> Reply {
    send(
        app,
        "POST",
        "/gql-test/graphql/",
        Some(json!({ "query": q })),
        &[],
    )
    .await
}

#[tokio::test]
async fn only_handles_the_exact_graphql_path() {
    let app = app().await;
    assert_eq!(
        send(
            &app,
            "POST",
            "/gql-test/graphql",
            Some(json!({ "query": "{ __typename }" })),
            &[]
        )
        .await
        .status,
        404
    );
    assert_eq!(
        query(&app, "{ __typename }").await.json(),
        json!({ "data": { "__typename": "Query" } })
    );
}

#[tokio::test]
async fn answers_options_with_a_bare_204() {
    let app = app().await;
    let r = send(&app, "OPTIONS", "/gql-test/graphql/", None, &[]).await;
    assert_eq!(r.status, 204);
    assert!(r.body.is_empty());
    assert_eq!(r.header("content-type"), None);
}

#[tokio::test]
async fn serves_the_apollo_health_check() {
    let app = app().await;
    let r = send(&app, "GET", "/.well-known/apollo/server-health", None, &[]).await;
    assert_eq!((r.status, r.json()), (200, json!({ "status": "pass" })));
}

#[tokio::test]
async fn hands_requests_to_apollo_with_query_string_and_context() {
    let app = app().await;
    let r = send(
        &app,
        "GET",
        "/gql-test/graphql/?query=query%20(%24l%3A%20Float)%20%7B%20SearchUsers(context%3A%20%7B%20limit%3A%20%24l%2C%20orderBy%3A%20%22id%22%20%7D)%20%7B%20data%20%7B%20id%20active%20%7D%20debug%20%7D%20%7D&variables=%7B%22l%22%3A1%7D",
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let body = r.json();
    assert_eq!(
        body["data"]["SearchUsers"]["data"],
        json!([{ "id": 1, "active": true }])
    );
    // the request id reaches the resolvers' context
    assert_eq!(
        body["data"]["SearchUsers"]["debug"]["reqId"].as_str(),
        r.header("x-request-id")
    );
}

#[tokio::test]
async fn formats_errors_like_apollo_server_2() {
    let app = app().await;
    let r = query(
        &app,
        "{ SearchUsers(payload: { equal: { id: 1.5 } }) { data { id } } }",
    )
    .await;
    assert_eq!(r.status, 200);
    let error = &r.json()["errors"][0];
    assert_eq!(error["message"], "Bad request: context_errors");
    let extensions = error["extensions"].as_object().unwrap();
    let keys: Vec<&String> = extensions.keys().collect();
    assert_eq!(keys, ["detail", "reqId", "code", "exception"]);
    assert_eq!(extensions["code"], "BAD_USER_INPUT");
    let exception = extensions["exception"].as_object().unwrap();
    let keys: Vec<&String> = exception.keys().collect();
    assert_eq!(keys, ["detail", "reqId", "stacktrace"]);

    let r = query(&app, "{ nope").await;
    assert_eq!(r.status, 400);
    assert_eq!(
        r.json()["errors"][0]["message"],
        "Syntax Error: Expected Name, found <EOF>."
    );
    let exception = r.json()["errors"][0]["extensions"]["exception"]
        .as_object()
        .unwrap()
        .clone();
    let keys: Vec<&String> = exception.keys().collect();
    assert_eq!(keys, ["stacktrace"]);

    let r = query(&app, "{ SearchUsers { data { hande } } }").await;
    assert_eq!(r.status, 400);
    assert_eq!(
        r.json()["errors"][0]["message"],
        "Cannot query field \"hande\" on type \"Users\". Did you mean \"handle\"?"
    );
}

#[tokio::test]
async fn only_publishes_resolvers_the_permissions_allow() {
    let app = app().await;
    let r = query(
        &app,
        "{ __schema { mutationType { fields { name } } queryType { fields { name } } } }",
    )
    .await;
    let names = |path: &str| -> Vec<String> {
        r.json()["data"]["__schema"][path]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        names("queryType"),
        [
            "service_healthz",
            "SearchNotes",
            "ReadNotes",
            "SearchUsers",
            "ReadUsers"
        ]
    );
    assert_eq!(
        names("mutationType"),
        ["CreateUsers", "UpdateUsers", "DeleteUsers"]
    );
    let r = query(
        &app,
        "mutation { CreateNotes(payload: [{ id: 1 }]) { sql } }",
    )
    .await;
    assert_eq!(r.status, 400);
}

#[tokio::test]
async fn runs_mutations_on_a_non_returning_dialect() {
    let app = app().await;
    let r = query(&app, "mutation { CreateUsers(payload: [{ id: 3, handle: \"charlie\" }]) { data { success } sql } }").await;
    assert_eq!(
        r.json(),
        json!({ "data": { "CreateUsers": { "data": { "success": true }, "sql": "insert into `users` (`handle`, `id`) values ('charlie', 3)" } } })
    );
    let r = query(
        &app,
        "mutation { DeleteUsers(payload: { id: 3 }) { data } }",
    )
    .await;
    assert_eq!(
        r.json(),
        json!({ "data": { "DeleteUsers": { "data": 1 } } })
    );
    // GET cannot run mutations
    let r = send(&app, "GET", "/gql-test/graphql/?query=mutation%20%7B%20DeleteUsers(payload%3A%20%7B%20id%3A%201%20%7D)%20%7B%20data%20%7D%20%7D", None, &[]).await;
    assert_eq!((r.status, r.header("allow")), (405, Some("POST")));
}

#[tokio::test]
async fn serves_the_sdl_at_schema() {
    let app = app().await;
    let r = send(&app, "GET", "/schema", None, &[]).await;
    let text = String::from_utf8(r.body).unwrap();
    assert!(
        text.starts_with("\n        type Query {\n            service_healthz: serviceAppHealthz")
    );
    assert!(text.contains("scalar JSONB"));
    assert!(text.contains("type Mutation {"));
}

#[tokio::test]
async fn renders_the_landing_page_for_browsers() {
    let app = app().await;
    let r = send(
        &app,
        "GET",
        "/gql-test/graphql/",
        None,
        &[("accept", "text/html")],
    )
    .await;
    assert_eq!(r.header("content-type"), Some("text/html"));
    assert!(
        String::from_utf8(r.body)
            .unwrap()
            .contains("embeddable-sandbox.cdn.apollographql.com/v2")
    );
}

/// bunyan has no serializers here: the resolver error's `err` is the
/// driver error's enumerable properties (`JSON.stringify(err)`).
#[tokio::test]
async fn logs_resolver_errors_with_the_driver_error_object() {
    let app = app().await;
    let r = query(
        &app,
        r#"mutation { CreateUsers(payload: [{ id: 1, handle: "dup" }]) { data { success } } }"#,
    )
    .await;
    assert_eq!(r.json()["errors"][0]["message"], "Internal server error");
    let (_, record) = app
        .capture
        .records()
        .into_iter()
        .find(|(_, r)| r["msg"] == "graphql resolver error")
        .expect("a resolver error record");
    assert_eq!(
        record["err"],
        json!({ "errno": 19, "code": "SQLITE_CONSTRAINT" })
    );
}

/// Explicit nulls reach the resolver as in Node: `context: null` cannot take
/// `fields` (or, with no columns selected, be read for `orderBy`);
/// `options: null` fails reading `count` on every search, since a requested
/// count runs with or without `data` (P6).
#[tokio::test]
async fn null_context_and_options_fail_like_node() {
    let app = app().await;
    let r = query(&app, "{ SearchUsers(context: null) { data { id } } }").await;
    assert_eq!(
        r.json()["errors"][0]["message"],
        "Cannot set properties of null (setting 'fields')"
    );
    let r = query(&app, "{ SearchUsers(context: null) { sql } }").await;
    assert_eq!(
        r.json()["errors"][0]["message"],
        "Cannot read properties of null (reading 'orderBy')"
    );
    let r = query(&app, "{ SearchUsers(options: null) { data { id } } }").await;
    assert_eq!(r.json()["errors"][0]["message"], "Internal server error");
    assert!(
        r.json()["errors"][0]["extensions"]["detail"]["result"]
            .get("sqlString")
            .is_none()
    );
    let r = query(&app, "{ SearchUsers(options: null) { sql } }").await;
    assert_eq!(r.json()["errors"][0]["message"], "Internal server error");
    // the failure comes before `delete result.sqlString`: the statement
    // rendered for the selected `sql` is still in the detail (P18)
    assert!(
        r.json()["errors"][0]["extensions"]["detail"]["result"]["sqlString"]
            .as_str()
            .unwrap()
            .starts_with("select ")
    );
}
