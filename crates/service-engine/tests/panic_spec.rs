//! P3 on HTTP: a panicking `resourceSearchMiddleware` answers like a
//! throwing Node middleware (REST: Koa's plain 500; GraphQL:
//! `INTERNAL_SERVER_ERROR`), keeps `x-served-by`, and the app keeps serving.

use axum::body::Body;
use http::Request;
use http_body_util::BodyExt as _;
use service_engine::{
    Client, ConnectionConfig, DbConfig, IgniteOptions, Metadata, ignite, search_middleware,
};
use tower::ServiceExt as _;

async fn call(app: &axum::Router, req: Request<Body>) -> (u16, http::HeaderMap, String) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn a_panicking_search_middleware_answers_500_and_internal_server_error() {
    let dir = std::env::temp_dir().join(format!("se-panic-{}", std::process::id()));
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
    conn.raw("create table if not exists users (id integer primary key, handle text)")
        .await
        .unwrap();
    conn.close().await;
    let mut options = IgniteOptions::new(
        db,
        Metadata::new()
            .with("appShortName", "panic")
            .with("servers", serde_json::json!([])),
    );
    options.grpc_port = Some(0_u16.into());
    options.resource_search_middleware.insert(
        "_users".into(),
        search_middleware(|_| panic!("middleware exploded")),
    );
    let ignited = ignite(options).await.unwrap();
    ignited
        .logger
        .set_level(service_engine::Level::Fatal as i64);
    let app = ignited.app.clone();

    let (status, headers, body) = call(
        &app,
        Request::get("/panic/service/_users")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(body, "Internal Server Error");
    assert!(headers.contains_key("x-served-by"));
    assert_eq!(headers["access-control-allow-origin"], "*");

    let query = serde_json::json!({ "query": "{ SearchUsers { data { id } } }" }).to_string();
    let (status, headers, body) = call(
        &app,
        Request::post("/panic/graphql/")
            .header("content-type", "application/json")
            .header("content-length", query.len().to_string())
            .body(Body::from(query))
            .unwrap(),
    )
    .await;
    assert!(headers.contains_key("x-served-by"), "{status} {body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        json["errors"][0]["extensions"]["code"], "INTERNAL_SERVER_ERROR",
        "{body}"
    );
    assert_eq!(json["errors"][0]["message"], "middleware exploded");
    assert_eq!(
        json["errors"][0]["path"],
        serde_json::json!(["SearchUsers"])
    );
    assert_eq!(status, 200);

    // still serving
    let (status, _, _) = call(&app, Request::get("/healthz").body(Body::empty()).unwrap()).await;
    assert_eq!(status, 200);
    ignited.grpc_service.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
