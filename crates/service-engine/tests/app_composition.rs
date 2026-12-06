//! What the README's migration guide shows for `App.use(...)` /
//! `App.listen(...)`: `Ignited.app` is an axum `Router` that takes extra
//! routes and tower layers.

use axum::body::Body;
use axum::routing::get;
use http::Request;
use service_engine::{Client, ConnectionConfig, DbConfig, IgniteOptions, Metadata, ignite};
use tower::ServiceExt as _;

#[tokio::test]
async fn the_app_takes_extra_routes_and_layers() {
    let dir = std::env::temp_dir().join(format!("se-compose-{}", std::process::id()));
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
    conn.raw("create table users (id integer primary key, handle text)")
        .await
        .unwrap();
    conn.close().await;
    let mut options = IgniteOptions::new(
        db,
        Metadata::new()
            .with("appShortName", "compose")
            .with("servers", serde_json::json!([])),
    );
    options.grpc_port = Some(0_u16.into());
    let ignited = ignite(options).await.unwrap();
    ignited
        .logger
        .set_level(service_engine::Level::Fatal as i64);

    // `App.use(router.routes())` + `App.use(middleware)`
    let app = axum::Router::new()
        .route("/custom", get(|| async { "custom" }))
        .merge(ignited.app)
        .layer(axum::middleware::map_response(
            |mut res: axum::response::Response| async move {
                res.headers_mut()
                    .insert("x-powered-by", http::HeaderValue::from_static("rust"));
                res
            },
        ));
    for (path, status) in [("/custom", 200), ("/healthz", 200), ("/nope", 404)] {
        let res = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), status, "{path}");
        assert_eq!(res.headers()["x-powered-by"], "rust");
    }
    ignited.grpc_service.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
