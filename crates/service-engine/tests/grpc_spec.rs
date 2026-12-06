//! `src/tests/grpc.spec.ts` (the error guard, P3) plus the gRPC
//! service end to end on a temporary SQLite database: the generated proto,
//! dispatch through the generic handler, protobufjs conversions, status
//! codes and `details`, and the server bind. The wire-level oracle is
//! `parity compare`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use prost_reflect::DynamicMessage;
use serde_json::{Value, json};
use service_engine::setup::{PreparedService, prepare_service_with, proto_text, start_grpc};
use service_engine::{
    Client, ConnectionConfig, DbConfig, IgniteError, IgniteOptions, Metadata, NumberLike,
};
use service_engine_core::log::Captured;
use service_engine_core::value::JsValue;
use service_engine_grpc::GrpcService;
use service_engine_grpc::structs::{encode_object, to_object};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    dir: PathBuf,
    prepared: PreparedService,
    service: GrpcService,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn fixture(grpc_port: NumberLike) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "se-grpc-{}-{}",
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
    ] {
        conn.raw(sql).await.unwrap();
    }
    conn.close().await;
    let mut options = IgniteOptions::new(
        db,
        Metadata::new()
            .with("appShortName", "grpc-test")
            .with("servers", json!([])),
    );
    options.grpc_port = Some(grpc_port);
    let prepared =
        prepare_service_with(options, None, Some(Captured::default().logger("grpc-test")))
            .await
            .unwrap();
    let service = GrpcService::new(&proto_text(&prepared), Arc::clone(&prepared.state)).unwrap();
    Fixture {
        dir,
        prepared,
        service,
    }
}

/// A unary call with a JS request; the response as protobufjs decodes it.
async fn call(f: &Fixture, method: &str, request: Value) -> Result<Value, tonic::Status> {
    let path = format!("/service.GrpcTest/{method}");
    let (input, output) = f.service.message_types(&path).expect("method in proto");
    let bytes = encode_object(&input, &JsValue::from(request)).unwrap();
    let response = f.service.call_path(&path, Bytes::from(bytes)).await?;
    let message = DynamicMessage::decode(output, response).unwrap();
    Ok(to_object(&message).to_json_value())
}

fn details(status: &tonic::Status) -> Value {
    serde_json::from_str(status.message()).unwrap()
}

#[test]
fn exists() {
    let _ = service_engine_grpc::proto::proto_string;
    let _ = service_engine_grpc::methods::handle;
    let _ = service_engine_grpc::serve;
}

#[tokio::test]
async fn generates_and_compiles_the_proto() {
    let f = fixture(NumberLike::Number(0.0)).await;
    let proto = proto_text(&f.prepared);
    assert!(proto.starts_with("\n\n      syntax = \"proto3\";\n\n      package service;"));
    assert!(proto.contains(
        "service GrpcTest {\n        rpc SearchUsers(args_search_Users) returns (resSearchUsers);"
    ));
    assert!(
        proto.contains("rpc CreateUsers(args_create_Users) returns (NonReturningSuccessResponse);")
    );
    assert!(proto.contains("rpc service_healthz(no_args) returns (serviceAppHealthz);"));
    assert!(service_engine_grpc::service::compile(&proto).is_ok());
}

#[tokio::test]
async fn serves_healthz_and_search() {
    let f = fixture(NumberLike::Number(0.0)).await;
    let health = call(&f, "service_healthz", json!({})).await.unwrap();
    assert_eq!(health["metadata"]["appName"], "grpc-test");
    assert_eq!(health["db_info"]["dialect"], "sqlite3");
    let r = call(
        &f,
        "SearchUsers",
        json!({ "context": { "fields": "id,active", "orderBy": "id" }, "options": { "count": true } }),
    )
    .await
    .unwrap();
    assert_eq!(
        r,
        json!({ "data": [{ "id": 1, "active": true }, { "id": 2, "active": false }], "count": 2 })
    );
    // an empty result encodes nothing
    let r = call(
        &f,
        "SearchUsers",
        json!({ "payload": { "equal": { "id": 99 } } }),
    )
    .await
    .unwrap();
    assert_eq!(r, json!({}));
}

#[tokio::test]
async fn answers_status_codes_with_json_details() {
    let f = fixture(NumberLike::Number(0.0)).await;
    let e = call(&f, "ReadUsers", json!({ "id": 999 }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::NotFound);
    let keys: Vec<String> = details(&e).as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["message", "reqId", "err", "detail"]);
    assert_eq!(
        details(&e)["detail"],
        "Unique Record Not Found with those keys"
    );

    let e = call(
        &f,
        "SearchUsers",
        json!({ "context": { "fields": "nope" } }),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    assert_eq!(details(&e)["detail"]["errorType"], "context_errors");

    let e = call(
        &f,
        "CreateUsers",
        json!({ "payload": [{ "id": 1, "handle": "dup" }] }),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), tonic::Code::Internal);
    assert_eq!(
        details(&e)["err"],
        json!({ "errno": 19, "code": "SQLITE_CONSTRAINT" })
    );
    assert!(
        details(&e)["detail"]
            .as_str()
            .unwrap()
            .starts_with("insert into `users` (`handle`, `id`) values ('dup', 1) - ")
    );

    let e = f
        .service
        .call_path("/service.GrpcTest/Nope", Bytes::new())
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::Unimplemented);
}

#[tokio::test]
async fn writes_on_a_non_returning_dialect() {
    let f = fixture(NumberLike::Number(0.0)).await;
    let r = call(
        &f,
        "CreateUsers",
        json!({ "payload": [{ "id": 3, "handle": "charlie" }] }),
    )
    .await
    .unwrap();
    assert_eq!(r, json!({ "success": true }));
    let r = call(
        &f,
        "UpdateUsers",
        json!({ "keys": { "id": 99 }, "payload": { "handle": "x" } }),
    )
    .await
    .unwrap();
    assert_eq!(r, json!({ "success": false }));
    let r = call(&f, "DeleteUsers", json!({ "id": 3 })).await.unwrap();
    assert_eq!(r, json!({ "number": 1 }));
}

#[tokio::test]
async fn binds_the_server_or_fails_startup() {
    let f = fixture(NumberLike::Number(0.0)).await;
    let server = start_grpc(&f.prepared).await.unwrap();
    assert_ne!(server.local_addr.port(), 0);
    server.shutdown();
    let f = fixture(NumberLike::Text("nope".into())).await;
    match start_grpc(&f.prepared).await {
        Err(IgniteError::Startup(e)) => assert_eq!(e.code.as_str(), "BAD_GRPC_BIND"),
        other => panic!(
            "expected BAD_GRPC_BIND, got {:?}",
            other.map(|s| s.local_addr)
        ),
    }
}

// P3: grpc-js ignores the promise a handler returns, so an escaping error
// was an unhandled rejection that ended the process. Rust has no unhandled
// rejection; the failure that escapes a handler is a panic.
mod with_error_guard {
    use super::*;
    use service_engine_core::log::Level;
    use service_engine_grpc::methods::guard;

    #[tokio::test]
    async fn answers_internal_for_a_panic_and_logs_it_once() {
        let capture = Captured::default();
        let logger = capture.logger("guard");
        let e = guard::<(), _>(&logger, "M", async { panic!("sync") })
            .await
            .unwrap_err();
        assert_eq!(e.code(), tonic::Code::Internal);
        assert_eq!(
            details(&e),
            json!({ "message": "INTERNAL_SERVER_ERROR", "detail": "sync" })
        );
        let errors: Vec<Value> = capture
            .records()
            .into_iter()
            .filter(|(level, _)| *level == Level::Error)
            .map(|(_, r)| r)
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["method"], "M");
        assert_eq!(errors[0]["msg"], "grpc handler error");
    }

    #[tokio::test]
    async fn answers_internal_for_a_panic_after_an_await() {
        let logger = Captured::default().logger("guard");
        let e = guard::<(), _>(&logger, "M", async {
            tokio::task::yield_now().await;
            panic!("async")
        })
        .await
        .unwrap_err();
        assert_eq!(e.code(), tonic::Code::Internal);
    }

    #[tokio::test]
    async fn passes_results_and_statuses_through() {
        let logger = Captured::default().logger("guard");
        assert_eq!(
            guard(&logger, "M", async { Ok(json!({ "ok": true })) })
                .await
                .unwrap(),
            json!({ "ok": true })
        );
        let e = guard::<(), _>(&logger, "M", async { Err(tonic::Status::not_found("x")) })
            .await
            .unwrap_err();
        assert_eq!(e.code(), tonic::Code::NotFound);
    }
}

/// P3: an update that changes nothing (only keys) is INVALID_ARGUMENT with
/// a Joi-shaped `validation_error`, not INTERNAL from the query builder.
#[tokio::test]
async fn rejects_an_update_without_changes() {
    let f = fixture(NumberLike::Number(0.0)).await;
    for request in [
        json!({ "keys": { "id": 2 } }),
        json!({ "keys": { "id": 2 }, "payload": {} }),
    ] {
        let e = call(&f, "UpdateUsers", request).await.unwrap_err();
        assert_eq!(e.code(), tonic::Code::InvalidArgument);
        let detail = &details(&e)["detail"];
        assert_eq!(detail["errorType"], "validation_error");
        assert_eq!(
            detail["error"]["details"][0],
            json!({
                "message": "\"value\" must include at least one field to update besides the key (id)",
                "path": [],
                "type": "object.min",
                "context": { "label": "value", "value": { "id": 2 }, "keys": ["id"] }
            })
        );
    }
}
