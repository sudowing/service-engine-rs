//! Port of `src/index.ts` (`ignite`) and `src/setup.ts` (`prepare`): the
//! startup sequence of PARITY §2.
//!
//! [`prepare_service`] runs everything up to the interfaces, in Node's order:
//! `supportsReturn`, permissions, `appName` / `routerPrefix`, the logger, the
//! `ENABLE_HARD_DELETE` check, the page limit, then `prepare()` (survey,
//! name check, validators, redaction, geometry columns, resources, complex
//! resources, warnings). [`build_http_app`] adds OpenAPI, REST, GraphQL and
//! the Koa pipeline, [`start_grpc`] binds the gRPC server, and [`ignite`]
//! runs them all and logs the startup credit.

use std::sync::Arc;

use serde_json::{Value, json};
use service_engine_core::constants::{
    DEFAULT_PAGINATION_LIMIT, INVALID_GRAPHQL_SCHEMA, SOFT_DELETE_REMOVED, STARTUP_FAILED,
};
use service_engine_core::health::{GrpcState, HOSTNAME, ReadinessCheck};
use service_engine_core::js::{to_number, truthy};
use service_engine_core::log::Fields;
use service_engine_core::permissions::{PERMIT_CRUD, ServicePermissions, extract_permissions};
use service_engine_core::resource::Db;
use service_engine_core::service::ServiceState;
use service_engine_core::setup::{PrepareOptions, prepare};
use service_engine_core::typecast::cast_boolean;
use service_engine_core::{
    IgniteError, IgniteOptions, JsValue, Logger, NumberLike, StartupError, StartupErrorCode,
};
use service_engine_graphql::{GraphqlService, InvalidSchema};
use service_engine_grpc::ServeError;

use crate::Ignited;

/// The default gRPC port (`DEFAULT_GRPC_PORT`).
pub const DEFAULT_GRPC_PORT: f64 = 50051.0;

/// What [`prepare_service`] hands to the interface builders.
pub struct PreparedService {
    /// everything the interfaces share (resources, metadata, permissions)
    pub state: Arc<ServiceState>,
    /// `grpcPort || DEFAULT_GRPC_PORT`, as given
    pub grpc_port: JsValue,
    /// `/<appName>/graphql/`
    pub graphql_path: String,
    /// `checkReadiness`: `/readyz` and `grpc.health.v1` share it (P2)
    pub readiness: ReadinessCheck,
    /// the gRPC server as readiness reports it (`grpcState`)
    pub grpc_state: Arc<GrpcState>,
    /// `servedByHeader` (P23)
    pub served_by_header: bool,
    /// the GraphQL module, built once: the schema the endpoint executes and
    /// the SDL `/schema` serves (P21)
    pub graphql: Arc<GraphqlService>,
    /// the `.proto` text, built once: `/proto` and the gRPC server share it
    pub proto: String,
}

fn number_like(value: &Option<NumberLike>) -> JsValue {
    match value {
        None => JsValue::Undefined,
        Some(NumberLike::Number(n)) => JsValue::Number(*n),
        Some(NumberLike::Text(s)) => JsValue::String(s.clone()),
    }
}

/// The `ENABLE_HARD_DELETE` check (O15): set and not truthy -> refuse.
pub fn check_hard_delete(logger: &Logger, value: Option<String>) -> Result<(), IgniteError> {
    let Some(value) = value else { return Ok(()) };
    if cast_boolean(&JsValue::String(value.clone())) {
        return Ok(());
    }
    let fields: Fields = [
        ("summary".to_owned(), json!("soft delete removed")),
        ("detail".to_owned(), json!(SOFT_DELETE_REMOVED)),
    ]
    .into_iter()
    .collect();
    logger.fatal(fields, STARTUP_FAILED);
    Err(IgniteError::Startup(StartupError {
        code: StartupErrorCode::SoftDeleteRemoved,
        message: SOFT_DELETE_REMOVED.to_owned(),
        detail: json!({ "ENABLE_HARD_DELETE": value }),
    }))
}

/// `ignite()` up to the interfaces.
pub async fn prepare_service(options: IgniteOptions) -> Result<PreparedService, IgniteError> {
    prepare_service_with(options, std::env::var("ENABLE_HARD_DELETE").ok(), None).await
}

/// [`prepare_service`] with the environment and logger given (tests).
pub async fn prepare_service_with(
    options: IgniteOptions,
    enable_hard_delete: Option<String>,
    logger: Option<Logger>,
) -> Result<PreparedService, IgniteError> {
    let IgniteOptions {
        db,
        mut metadata,
        resource_search_middleware,
        complex_resources,
        system_permissions,
        resource_permissions,
        pagination_limit,
        grpc_port,
        redacted_fields,
        log_format,
        readiness,
        served_by_header,
    } = options;
    // the hostname is read once, at startup
    service_engine_core::health::init();

    let supports_return = db.client.supports_return();
    let permissions = ServicePermissions {
        system: system_permissions.map_or(PERMIT_CRUD, |p| p.get()),
        resources: extract_permissions(&resource_permissions),
    };

    // used by the routers, OpenAPI, gRPC and GraphQL (P-011)
    let app_name = metadata
        .get_str("appShortName")
        .filter(|s| !s.is_empty())
        .unwrap_or("service-engine-app")
        .to_owned();
    metadata
        .0
        .insert("appName".into(), Value::from(app_name.clone()));
    metadata
        .0
        .insert("routerPrefix".into(), Value::from(format!("/{app_name}")));

    let logger = logger.unwrap_or_else(|| Logger::with_format(app_name.clone(), log_format));
    check_hard_delete(&logger, enable_hard_delete)?;

    let pagination = number_like(&pagination_limit);
    let page_limit = if truthy(&pagination) {
        to_number(&pagination)
    } else {
        DEFAULT_PAGINATION_LIMIT
    };
    let grpc = number_like(&grpc_port);
    let grpc_port = if truthy(&grpc) {
        grpc
    } else {
        JsValue::Number(DEFAULT_GRPC_PORT)
    };

    let dialect = service_engine_dialects::dialect_for_config(&db);
    let connection = service_engine_dialects::connect(&db)
        .await
        .map_err(|e| IgniteError::Database(e.message))?;
    let db_handle = Db {
        dialect,
        connection,
    };
    let db_connection = Arc::clone(&db_handle.connection);
    let migration_table = db
        .migrations
        .as_ref()
        .and_then(|m| m.table_name.clone())
        .unwrap_or_default();

    let prepared = prepare(
        &db_handle,
        PrepareOptions {
            metadata: &mut metadata,
            logger: &logger,
            middleware: &resource_search_middleware,
            supports_return,
            complex_resources: &complex_resources,
            permissions: &permissions,
            page_limit,
            redacted_fields: &redacted_fields,
            migration_table: &migration_table,
        },
    )
    .await?;

    // `pascalCase(metadata.appShortName)` (setup.ts): change-case 5
    // throws a TypeError for anything but a string. Node builds the GraphQL
    // module first, so its failure is reported first.
    let app_short_name = match metadata.0.get("appShortName") {
        Some(Value::String(name)) => Ok(service_engine_core::naming::pascal_case(name)),
        other => Err(IgniteError::Config(
            match other {
                None => "Cannot read properties of undefined (reading 'length')",
                Some(Value::Null) => "Cannot read properties of null (reading 'length')",
                Some(Value::Array(_)) => "input.charAt is not a function",
                Some(_) => "input.slice is not a function",
            }
            .to_owned(),
        )),
    };
    let state = Arc::new(ServiceState {
        metadata,
        logger,
        resources: prepared.resources,
        db_resources: prepared.db_resources,
        survey_rows: prepared.survey_rows,
        validators: prepared.validators,
        permissions,
        supports_return,
        hard_delete: true,
        // only read once `appShortName` is known to be valid (below)
        app_short_name: app_short_name.as_ref().cloned().unwrap_or_default(),
    });
    // built once: the schema the endpoint executes and the SDL served at
    // /schema (P21). The SDL does not depend on `appShortName`.
    let graphql = GraphqlService::new(Arc::clone(&state))
        .map_err(|e| invalid_graphql_schema(&state.logger, e))?;
    app_short_name?;
    // built once: `/proto` and the gRPC server share it
    let proto = generate_proto(&state);
    // readiness: `/readyz` and grpc.health.v1 share one check
    let grpc_state = Arc::new(GrpcState::new(grpc_port.to_json_value()));
    let readiness = ReadinessCheck::new(
        db_connection,
        db.client.knex_name(),
        readiness,
        Some(state.logger.clone()),
        Some(Arc::clone(&grpc_state)),
    );
    Ok(PreparedService {
        state,
        grpc_port,
        graphql_path: format!("/{app_name}/graphql/"),
        readiness,
        grpc_state,
        served_by_header,
        graphql: Arc::new(graphql),
        proto,
    })
}

/// `gqlModule(...).catch(...)` in `setup.ts`: an SDL that does not parse is
/// logged at fatal with the SDL and rejects startup with
/// `StartupError("INVALID_GRAPHQL_SCHEMA")`; no files are written (P26).
fn invalid_graphql_schema(logger: &Logger, error: InvalidSchema) -> IgniteError {
    let fields: Fields = [
        ("summary".to_owned(), json!("invalid GraphQL schema")),
        ("detail".to_owned(), json!(INVALID_GRAPHQL_SCHEMA)),
        ("error".to_owned(), json!(error.message)),
        ("sdl".to_owned(), json!(error.sdl)),
    ]
    .into_iter()
    .collect();
    logger.fatal(fields, STARTUP_FAILED);
    IgniteError::Startup(StartupError {
        code: StartupErrorCode::InvalidGraphqlSchema,
        message: INVALID_GRAPHQL_SCHEMA.to_owned(),
        detail: json!({ "error": error.message }),
    })
}

/// The HTTP application of a prepared service: the OpenAPI documents (a
/// generation error fails startup, P-250), the REST routers and the Koa
/// pipeline with the GraphQL endpoint. `/proto` publishes the gRPC text
/// (prompt 16).
pub fn build_http_app(prepared: &PreparedService) -> Result<axum::Router, IgniteError> {
    let state = &prepared.state;
    let openapi = service_engine_rest::openapi::generate(state, false)
        .map_err(|e| IgniteError::Config(e.0))?;
    let openapi_debug = service_engine_rest::openapi::generate(state, true)
        .map_err(|e| IgniteError::Config(e.0))?;
    // `/schema` serves the SDL of the schema the endpoint executes (P21)
    let artifacts = service_engine_rest::RestArtifacts {
        proto: prepared.proto.clone(),
        graphql_sdl: prepared.graphql.sdl.clone(),
        openapi,
        openapi_debug,
    };
    let rest = service_engine_rest::RestRouter::new(Arc::clone(state), artifacts)
        .with_readiness(prepared.readiness.clone());
    let endpoint = service_engine_graphql::GraphqlEndpoint::new(
        Arc::clone(&prepared.graphql),
        prepared.graphql_path.clone(),
    );
    Ok(crate::server::build_app_with(
        state.logger.clone(),
        rest,
        Some(Arc::new(endpoint)),
        prepared.served_by_header.then(|| HOSTNAME.clone()),
    ))
}

/// The `.proto` text (`grpcSchema(...).protoString`, `GET /proto`), as
/// built once at startup.
pub fn proto_text(prepared: &PreparedService) -> String {
    prepared.proto.clone()
}

/// `grpcSchema(...).protoString`.
fn generate_proto(state: &ServiceState) -> String {
    let dialect = state
        .resources
        .values()
        .next()
        .map(|r| r.db.dialect.clone());
    let to_scalar = move |t: &str| dialect.as_ref().map_or("string", |d| d.to_proto_scalar(t));
    service_engine_grpc::proto::proto_string(state, &to_scalar)
}

/// The gRPC server: compile the proto and bind `0.0.0.0:<grpcPort>`, with
/// `grpc.health.v1` and `x-served-by` metadata (P2, P23); a bind
/// failure logs `startup_failed` and is `StartupError BAD_GRPC_BIND` (P-041).
pub async fn start_grpc(
    prepared: &PreparedService,
) -> Result<service_engine_grpc::GrpcServer, IgniteError> {
    let state = &prepared.state;
    // grpc-js calls back `(err, 0)`; `err` is a plain Error, which bunyan
    // (no serializers) writes as `{}`
    let fail = |_error: String| {
        let fields: Fields = [
            (
                "summary".to_owned(),
                json!("gRPC service not bound to port"),
            ),
            (
                "detail".to_owned(),
                json!(service_engine_core::constants::BAD_GRPC_BIND),
            ),
            ("error".to_owned(), json!({})),
            ("port".to_owned(), json!(0)),
        ]
        .into_iter()
        .collect();
        state.logger.fatal(fields, STARTUP_FAILED);
        IgniteError::Startup(StartupError {
            code: StartupErrorCode::BadGrpcBind,
            message: service_engine_core::constants::BAD_GRPC_BIND.to_owned(),
            detail: json!({ "port": prepared.grpc_port.to_json_value(), "error": {} }),
        })
    };
    let port_text = service_engine_core::js::to_js_string(&prepared.grpc_port);
    let port: u16 = port_text
        .parse()
        .map_err(|_| fail(format!("invalid port {port_text}")))?;
    let proto = &prepared.proto;
    let health = service_engine_grpc::HealthService::new(
        service_engine_grpc::health::probe(prepared.readiness.clone()),
        vec![String::new(), format!("service.{}", state.app_short_name)],
        std::time::Duration::from_secs(1),
    );
    let options = service_engine_grpc::ServeOptions {
        health: Some(health),
        served_by: prepared.served_by_header.then(|| HOSTNAME.clone()),
        state: Some(Arc::clone(&prepared.grpc_state)),
    };
    service_engine_grpc::serve_with(proto, Arc::clone(state), port, options)
        .await
        .map_err(|e| match e {
            // `protoLoader.loadSync` throws before the bind, with no log
            ServeError::Proto(message) => {
                IgniteError::Config(proto_load_error(proto, &state.app_short_name, message))
            }
            ServeError::Bind(message) => fail(message),
        })
}

/// The error `protoLoader.loadSync` throws for a proto that does not
/// parse. An empty `appShortName` gives `service  {`, which protobufjs
/// reports as an illegal service name; Node names its own file path, which
/// has no Rust equivalent, so the path is `service.proto`.
fn proto_load_error(proto: &str, app_short_name: &str, fallback: String) -> String {
    if app_short_name.is_empty()
        && let Some(line) = proto.lines().position(|l| l.trim() == "service  {")
    {
        return format!(
            "illegal service name '{{' (service.proto, line {})",
            line + 1
        );
    }
    fallback
}

/// `ignite(options)`: prepare the service, build the HTTP app (OpenAPI
/// generation can fail startup), bind the gRPC server, then log the startup
/// credit, in Node's order.
pub async fn ignite(options: IgniteOptions) -> Result<Ignited, IgniteError> {
    let prepared = prepare_service(options).await?;
    let app = build_http_app(&prepared)?;
    let grpc_service = start_grpc(&prepared).await?;
    let state = &prepared.state;
    service_engine_core::credit::log_startup(&state.logger);
    Ok(Ignited {
        app,
        logger: state.logger.clone(),
        apollo_server: crate::GraphqlServer {
            graphql_path: prepared.graphql_path.clone(),
        },
        app_short_name: state.app_short_name.clone(),
        grpc_service,
        metadata: state.metadata.clone(),
    })
}

#[cfg(test)]
mod tests;
