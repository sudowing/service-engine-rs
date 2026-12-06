//! Port of `src/grpc/methods.ts` (`grpcMethodGenerator`) and the
//! `service_healthz` method (`src/grpc/index.ts`), P-208..P-212.
//!
//! A handler never lets an error escape (Node `a011b79`, P3; it was the
//! port's divergence P-252): an unexpected failure, a panic included, is
//! logged and answered `INTERNAL` with details
//! `{ message: "INTERNAL_SERVER_ERROR", reqId, detail }`. Known outcomes keep
//! their codes: `INVALID_ARGUMENT` for bad requests, `NOT_FOUND` for a
//! missing record. [`guard`] is the generic safety net the service puts
//! around every handler (`withErrorGuard`).

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::constants::{
    UNIQUE_RECORD_NOT_FOUND_WITH_KEYS, non_returning_response, service_version,
};
use service_engine_core::context::{context_transformer, normalize_context_aliases};
use service_engine_core::database::gen_count_query;
use service_engine_core::dialect::QueryOutput;
use std::future::Future;

use service_engine_core::interop::{encode_struct, encode_value};
use service_engine_core::js::{js_ordered, truthy};
use service_engine_core::log::Fields;
use service_engine_core::log::Logger;
use service_engine_core::payload::gql_parse_payload;
use service_engine_core::query::Query;
use service_engine_core::resource::{
    ApiType, CallFailure, ResolvedCall, Resource, ResourceInput, SubqueryOptions,
    call_complex_resource,
};
use service_engine_core::service::ServiceState;
use service_engine_core::value::JsValue;

/// knex prefixes a driver error's message with the query (`_formatQuery(sql,
/// bindings) + " - "`): the native SQL, whose `?` placeholders (sqlite,
/// mysql) are filled in like `toString()`.
fn knex_message(
    compiled: &service_engine_core::dialect::CompiledQuery,
    sql_text: &str,
    message: &str,
) -> String {
    let sql = if compiled.native_sql == compiled.sql {
        sql_text
    } else {
        compiled.native_sql.as_str()
    };
    format!("{sql} - {message}")
}

/// `await query`: compile and execute. A driver error's message carries the
/// query (rendered only then).
async fn execute(resource: &Resource, query: &Query) -> Result<QueryOutput, Caught> {
    let compiled = resource
        .db
        .dialect
        .compile(query)
        .map_err(|e| Caught::plain(e.0))?;
    resource
        .db
        .connection
        .execute(&compiled)
        .await
        .map_err(|e| {
            let sql_text = resource.db.dialect.to_sql_string(query).unwrap_or_default();
            Caught {
                message: knex_message(&compiled, &sql_text, &e.message),
                err: e.js_object.clone(),
            }
        })
}

pub use service_engine_core::unwind::{CatchPanic, catch_panic};

/// `withErrorGuard(handlers, logger)` for one handler: a failure escaping
/// it (here, a panic) is logged and answered `INTERNAL` with
/// `{ message: "INTERNAL_SERVER_ERROR", detail }` (P3).
pub async fn guard<T, F>(logger: &Logger, method: &str, future: F) -> Result<T, tonic::Status>
where
    F: Future<Output = Result<T, tonic::Status>>,
{
    catch_panic(future).await.unwrap_or_else(|detail| {
        let mut fields = Fields::new();
        fields.insert("method".into(), json!(method));
        fields.insert("err".into(), json!({}));
        fields.insert("detail".into(), json!(detail));
        logger.error(fields, "grpc handler error");
        Err(grpc_error(
            tonic::Code::Internal,
            &json!({ "message": "INTERNAL_SERVER_ERROR", "detail": detail }),
        ))
    })
}

/// `grpcError(code, body)`: message and details are `JSON.stringify(body)`.
pub fn grpc_error(code: tonic::Code, body: &Value) -> tonic::Status {
    tonic::Status::new(code, body.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Read,
    Search,
    Create,
    Update,
    Delete,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Read => "read",
            Operation::Search => "search",
            Operation::Create => "create",
            Operation::Update => "update",
            Operation::Delete => "delete",
        }
    }
}

/// `service_healthz`
pub fn healthz(state: &ServiceState) -> JsValue {
    let mut metadata = state.metadata.0.clone();
    let db_info = metadata.shift_remove("db_info");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64);
    let mut out = IndexMap::new();
    out.insert(
        "serviceVersion".to_owned(),
        JsValue::from(service_version()),
    );
    out.insert("timestamp".to_owned(), JsValue::Number(now));
    out.insert(
        "metadata".to_owned(),
        JsValue::from(Value::Object(metadata.into_iter().collect())),
    );
    if let Some(info) = db_info {
        out.insert("db_info".to_owned(), JsValue::from(info));
    }
    JsValue::Object(out)
}

fn object_of(v: &JsValue) -> IndexMap<String, JsValue> {
    match v {
        JsValue::Object(m) => m.clone(),
        _ => IndexMap::new(),
    }
}

/// A failure inside the handler's `try`: `{ message, reqId, err, detail }`.
struct Caught {
    message: String,
    err: Value,
}

impl Caught {
    fn plain(message: impl Into<String>) -> Self {
        Caught {
            message: message.into(),
            err: json!({}),
        }
    }
}

async fn call(
    state: &ServiceState,
    resource: &Resource,
    operation: Operation,
    input: &ResourceInput,
    sub: &ResourceInput,
) -> Result<ResolvedCall, CallFailure> {
    if resource.has_subquery() {
        return call_complex_resource(&state.resources, &resource.name, input, Some(sub.clone()))
            .await;
    }
    match operation {
        Operation::Read => resource.read(input).await,
        Operation::Search => resource.search(input, SubqueryOptions::default()).await,
        Operation::Create => resource.create(input).await,
        Operation::Update => resource.update(input).await,
        Operation::Delete => resource.delete(input).await,
    }
}

/// The method's own catch: an unexpected error (a panic included, e.g.
/// from a `resourceSearchMiddleware`) is logged and answered `INTERNAL`
/// with `{ message: "INTERNAL_SERVER_ERROR", reqId, detail }` (P3).
fn unexpected(resource: &Resource, req_id: &str, detail: String, err: Value) -> tonic::Status {
    let mut fields = Fields::new();
    fields.insert("message".into(), json!("INTERNAL_SERVER_ERROR"));
    fields.insert("reqId".into(), json!(req_id));
    fields.insert("err".into(), err);
    fields.insert("detail".into(), json!(detail));
    resource.logger.error(fields, "grpc method call error");
    grpc_error(
        tonic::Code::Internal,
        &json!({ "message": "INTERNAL_SERVER_ERROR", "reqId": req_id, "detail": detail }),
    )
}

/// `grpcMethodGenerator(resourcesMap)(resource, hardDelete)(operation)`
pub async fn handle(
    state: &ServiceState,
    name: &str,
    operation: Operation,
    args: JsValue,
) -> Result<JsValue, tonic::Status> {
    let req_id = uuid::Uuid::new_v4().to_string();
    let Some(resource) = state.resources.get(name).cloned() else {
        return Err(grpc_error(
            tonic::Code::Internal,
            &json!({ "message": "INTERNAL_SERVER_ERROR", "reqId": req_id, "detail": format!("unknown resource {name}") }),
        ));
    };
    match catch_panic(serve(state, &resource, operation, args, &req_id)).await {
        Ok(result) => result,
        Err(detail) => Err(unexpected(&resource, &req_id, detail, json!({}))),
    }
}

async fn serve(
    state: &ServiceState,
    resource: &std::sync::Arc<Resource>,
    operation: Operation,
    args: JsValue,
    req_id: &str,
) -> Result<JsValue, tonic::Status> {
    let req_id = req_id.to_owned();
    let report = resource
        .expander
        .report
        .get(operation.as_str())
        .cloned()
        .unwrap_or_default();
    let resource_fields: Vec<JsValue> = js_ordered(&report)
        .into_iter()
        .map(|(k, _)| JsValue::String(k.clone()))
        .collect();
    let single = matches!(operation, Operation::Read | Operation::Update);
    let arg_keys = matches!(operation, Operation::Read | Operation::Delete);
    let empty = || JsValue::Object(IndexMap::new());
    let args_map = object_of(&args);
    let get = |k: &str| {
        if arg_keys {
            None
        } else {
            args_map.get(k).cloned()
        }
    };
    let payload = if arg_keys {
        args.clone()
    } else {
        get("payload").unwrap_or_else(empty)
    };
    let options = get("options").unwrap_or_else(empty);
    let keys = get("keys").unwrap_or(JsValue::Undefined);
    let subquery = get("subquery").unwrap_or_else(empty);
    let mut context = normalize_context_aliases(&object_of(&get("context").unwrap_or_else(empty)));
    let non_returning =
        !resource.supports_return && matches!(operation, Operation::Create | Operation::Update);

    // a throw here is caught by the method's own catch (P3)
    let prepared: Result<(ResourceInput, ResourceInput), String> = (|| {
        let fields = match context.get("fields") {
            Some(f) if truthy(f) => context_transformer("fields", f).map_err(|e| e.0)?,
            _ => JsValue::Array(resource_fields.clone()),
        };
        context.insert(
            "fields".into(),
            if non_returning {
                JsValue::Array(Vec::new())
            } else {
                fields
            },
        );
        if let Some(order_by) = context.get("orderBy").cloned()
            && truthy(&order_by)
        {
            context.insert(
                "orderBy".into(),
                context_transformer("orderBy", &order_by).map_err(|e| e.0)?,
            );
        }
        let query_payload = match operation {
            Operation::Update => {
                let mut merged = object_of(&payload);
                for (k, v) in object_of(&keys) {
                    merged.insert(k, v);
                }
                JsValue::Object(merged)
            }
            Operation::Search => {
                let separator = match context.get("separator") {
                    Some(JsValue::String(s)) => Some(s.clone()),
                    _ => None,
                };
                JsValue::Object(gql_parse_payload(&payload, separator.as_deref()).map_err(|e| e.0)?)
            }
            _ => payload.clone(),
        };
        let query = ResourceInput {
            payload: query_payload,
            context: Some(context.clone()),
            request_id: req_id.clone(),
            api_type: ApiType::Grpc,
            hard_delete: Some(state.hard_delete),
            // gRPC has no way to return the SQL: never rendered (P18)
            include_sql: None,
        };
        let sub = ResourceInput {
            payload: JsValue::Object(gql_parse_payload(&subquery, None).map_err(|e| e.0)?),
            context: None,
            request_id: req_id.clone(),
            api_type: ApiType::Grpc,
            hard_delete: None,
            include_sql: None,
        };
        Ok((query, sub))
    })();
    let (query, sub) = prepared.map_err(|m| unexpected(resource, &req_id, m, json!({})))?;

    let result = match call(state, resource, operation, &query, &sub).await {
        Ok(r) => r,
        Err(CallFailure::Rejected(rejection)) => {
            let detail = serde_json::to_value(&rejection).unwrap_or(Value::Null);
            let mut fields = Fields::new();
            fields.insert("message".into(), json!("BAD_REQUEST"));
            fields.insert("detail".into(), detail.clone());
            fields.insert("reqId".into(), json!(req_id));
            resource
                .logger
                .error(fields, "grpc method call error: bad request");
            return Err(grpc_error(
                tonic::Code::InvalidArgument,
                &json!({ "message": "BAD_REQUEST", "detail": detail, "reqId": req_id }),
            ));
        }
        Err(CallFailure::Thrown(e)) => {
            return Err(unexpected(resource, &req_id, e.message, e.js_object));
        }
    };

    let attempt: Result<JsValue, Caught> = async {
        // the count is built from the validated search query itself and runs
        // alongside it on a second pool connection (P19); it used to re-run
        // the whole search pipeline afterwards
        let count_query = if operation == Operation::Search
            && truthy(
                object_of(&options)
                    .get("count")
                    .unwrap_or(&JsValue::Undefined),
            ) {
            gen_count_query(&result.sql)
        } else {
            None
        };
        let counted = async {
            match &count_query {
                Some(q) => {
                    let output = execute(resource, q).await?;
                    let count = match output {
                        QueryOutput::Rows(rows) => rows
                            .into_iter()
                            .next()
                            .map(|r| r.get("count").cloned().unwrap_or_default()),
                        _ => None,
                    }
                    .ok_or_else(|| {
                        Caught::plain("Cannot read properties of undefined (reading 'count')")
                    })?;
                    Ok(Some(count))
                }
                None => Ok(None),
            }
        };
        let (output, count) = tokio::try_join!(execute(resource, &result.sql), counted)?;
        let records = match output {
            QueryOutput::Rows(rows) => {
                let rows = resource.transform_records(rows).map_err(|e| Caught {
                    message: e.message,
                    err: e.js_object,
                })?;
                JsValue::Array(rows.into_iter().map(JsValue::Object).collect())
            }
            QueryOutput::Count(n) => JsValue::Number(n as f64),
            QueryOutput::Value(v) => v,
        };
        let data = if non_returning {
            let r = JsValue::from(non_returning_response(truthy(&records)));
            if operation == Operation::Update {
                JsValue::Array(vec![r])
            } else {
                r
            }
        } else {
            records
        };
        let data = if single {
            match &data {
                JsValue::Array(items) if !items.is_empty() => items[0].clone(),
                _ => JsValue::Null,
            }
        } else {
            data
        };
        let mut response: IndexMap<String, JsValue> = IndexMap::new();
        response.insert("data".into(), data);

        if let Some(count) = count {
            response.insert("count".into(), count);
        }

        // transformJson: geometry (GeoJSON, always an object) becomes a
        // google.protobuf.Struct; a JSON column may hold any JSON value and
        // becomes a google.protobuf.Value (P11: arrays and scalars were
        // mangled into a Struct)
        let transform = |record: &JsValue| -> Result<JsValue, Caught> {
            let JsValue::Object(map) = record else {
                return match record {
                    JsValue::Null | JsValue::Undefined => {
                        Err(Caught::plain("Cannot convert undefined or null to object"))
                    }
                    other => Ok(other.clone()),
                };
            };
            let mut out = map.clone();
            for (key, value) in js_ordered(map) {
                let Some(r) = report.get(key) else {
                    continue;
                };
                let encoded = if r.geoquery_type.is_some() {
                    encode_struct(value)
                } else if r.json_type {
                    encode_value(value)
                } else {
                    continue;
                };
                out.insert(key.clone(), encoded.map_err(|e| Caught::plain(e.0))?);
            }
            Ok(JsValue::Object(out))
        };
        let data = response["data"].clone();
        Ok(if non_returning {
            data
        } else {
            match operation {
                Operation::Delete => JsValue::Object(IndexMap::from([("number".to_owned(), data)])),
                Operation::Read => {
                    if !truthy(&data) {
                        return Err(Caught::plain(UNIQUE_RECORD_NOT_FOUND_WITH_KEYS));
                    }
                    transform(&data)?
                }
                Operation::Update => {
                    // no row matched: NOT_FOUND, like read (P13: the null
                    // record crashed the JSON transform and answered INTERNAL)
                    if !truthy(&data) {
                        return Err(Caught::plain(UNIQUE_RECORD_NOT_FOUND_WITH_KEYS));
                    }
                    transform(&data)?
                }
                Operation::Create => match &data {
                    JsValue::Array(items) => JsValue::Object(IndexMap::from([(
                        "data".to_owned(),
                        JsValue::Array(items.iter().map(&transform).collect::<Result<_, _>>()?),
                    )])),
                    // `jsonToStructs(response).data[0]`
                    _ => JsValue::Undefined,
                },
                Operation::Search => {
                    let items = match &data {
                        JsValue::Array(items) => items
                            .iter()
                            .map(&transform)
                            .collect::<Result<Vec<_>, _>>()?,
                        _ => return Err(Caught::plain("response.data.map is not a function")),
                    };
                    response.insert("data".into(), JsValue::Array(items));
                    JsValue::Object(response)
                }
            }
        })
    }
    .await;

    attempt.map_err(|caught| {
        let not_found = caught.message == UNIQUE_RECORD_NOT_FOUND_WITH_KEYS;
        let message = if not_found { "BAD_REQUEST" } else { "INTERNAL_SERVER_ERROR" };
        let body = json!({ "message": message, "reqId": req_id, "err": caught.err, "detail": caught.message });
        let mut fields = Fields::new();
        fields.insert("message".into(), json!(message));
        fields.insert("reqId".into(), json!(req_id));
        fields.insert("err".into(), body["err"].clone());
        fields.insert("detail".into(), json!(caught.message));
        resource.logger.error(fields, "grpc method call error");
        grpc_error(if not_found { tonic::Code::NotFound } else { tonic::Code::Internal }, &body)
    })
}
