//! Port of `src/rest/views.ts`: the resource view shared by every
//! `/:category/:resource[/record]` route (P-070..P-089).

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::constants::{
    DB_CALL_FAILED, HEADER_COUNT, HEADER_GET_COUNT, HEADER_GET_SQL, HEADER_SQL,
    HEADER_SQL_ENCODING, PIPE, service_resource_not_found_body,
};
use service_engine_core::database::gen_count_query;
use service_engine_core::dialect::QueryOutput;
use service_engine_core::js::{object_entries, to_js_string};
use service_engine_core::koa::{KoaBody, KoaRequest, KoaResponse};
use service_engine_core::log::Fields;
use service_engine_core::payload::Payload;
use service_engine_core::query::Query;
use service_engine_core::resource::{
    ApiType, CallFailure, CallResult, Resource, ResourceInput, SubqueryOptions, ThrownError,
    call_complex_resource,
};
use service_engine_core::service::ServiceState;
use service_engine_core::value::JsValue;

/// `SERVICE_RESOURCE_NOT_FOUND_BODY` (P-072, P-073).
pub fn not_found_body() -> Value {
    service_resource_not_found_body()
}

/// The operations map (P-070): `(method, record)` -> operation.
pub fn operation(method: &str, record: bool) -> Option<&'static str> {
    match (method, record) {
        ("POST", false) => Some("create"),
        ("GET", false) => Some("search"),
        ("PUT", true) => Some("update"),
        ("DELETE", true) => Some("delete"),
        ("GET", true) => Some("read"),
        _ => None,
    }
}

/// `separateQueryAndContext(query)` (P-074): `|key` -> context (the first
/// `|` anywhere in a key is removed, for payload keys too).
fn separate_query_and_context(query: &IndexMap<String, JsValue>) -> (Payload, Payload) {
    let mut payload = Payload::new();
    let mut context = Payload::new();
    for (key, value) in JsValue::ordered_entries(query) {
        let target = if key.starts_with(PIPE) {
            &mut context
        } else {
            &mut payload
        };
        let key = key.replacen(PIPE, "", 1);
        // `info[key] = value` on a plain `{}`: `__proto__` hits the
        // prototype setter and never becomes a key
        if key == "__proto__" {
            continue;
        }
        target.insert(key, value.clone());
    }
    (payload, context)
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

/// `records[0]`
fn first(records: &JsValue) -> JsValue {
    match records {
        JsValue::Array(items) => items.first().cloned().unwrap_or(JsValue::Undefined),
        JsValue::String(s) => s
            .encode_utf16()
            .next()
            .map(|u| JsValue::String(String::from_utf16_lossy(&[u])))
            .unwrap_or(JsValue::Undefined),
        _ => JsValue::Undefined,
    }
}

fn obj(pairs: Vec<(&str, JsValue)>) -> JsValue {
    JsValue::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

async fn call(
    state: &ServiceState,
    resource: &Resource,
    name: &str,
    operation: &str,
    input: &ResourceInput,
) -> CallResult {
    if resource.has_subquery() {
        return call_complex_resource(&state.resources, name, input, None).await;
    }
    match operation {
        "create" => resource.create(input).await,
        "read" => resource.read(input).await,
        "update" => resource.update(input).await,
        "delete" => resource.delete(input).await,
        _ => resource.search(input, SubqueryOptions::default()).await,
    }
}

/// `await result.sql` plus `transformRecords`.
async fn execute(resource: &Resource, sql: &Query) -> Result<JsValue, Value> {
    let compiled = resource.db.dialect.compile(sql).map_err(|_| json!({}))?;
    let output = resource
        .db
        .connection
        .execute(&compiled)
        .await
        .map_err(|e| e.js_object)?;
    Ok(match output {
        QueryOutput::Rows(rows) => {
            let rows = resource.transform_records(rows).map_err(|e| e.js_object)?;
            JsValue::Array(rows.into_iter().map(JsValue::Object).collect())
        }
        QueryOutput::Count(n) => JsValue::Number(n as f64),
        QueryOutput::Value(v) => v,
    })
}

/// `await countQuery`: `countRows[0].count`. A count without rows is the
/// TypeError Node raises reading it (logged as `{}`).
async fn count(resource: &Resource, query: &Query) -> Result<JsValue, Value> {
    let compiled = resource.db.dialect.compile(query).map_err(|_| json!({}))?;
    let output = resource
        .db
        .connection
        .execute(&compiled)
        .await
        .map_err(|e| e.js_object)?;
    match output {
        QueryOutput::Rows(rows) => rows
            .into_iter()
            .next()
            .map(|row| row.get("count").cloned().unwrap_or_default())
            .ok_or_else(|| json!({})),
        _ => Err(json!({})),
    }
}

/// `serviceView(...)(ctx)` for `/:category/:resource[/record]`.
pub async fn service_view(
    state: &ServiceState,
    req: &KoaRequest,
    category: &str,
    resource_name: &str,
    res: &mut KoaResponse,
) -> Result<(), ThrownError> {
    let req_id = req.req_id.clone();
    let method = req.method.as_str();
    let record = req.path.ends_with("/record");
    let operation = operation(method, record);
    let resource = state.resources.get(resource_name);

    let permit = match (operation, resource) {
        (Some(op), Some(_)) => {
            let p = state.publication(resource_name);
            match op {
                "create" => p.create,
                "read" => p.read,
                "update" => p.update,
                "delete" => p.delete,
                _ => p.search,
            }
        }
        _ => false,
    };
    let keyless = resource.is_some_and(|r| r.expander.meta.unique_key_components.is_empty());
    let (Some(operation), Some(resource)) = (operation, resource) else {
        res.set_status(404);
        res.set_body(Some(KoaBody::Json(not_found_body().to_string())));
        return Ok(());
    };
    if (category != "service" && category != "debug")
        || !permit
        || (record && keyless)
        || req.path.ends_with("/record/")
    {
        res.set_status(404);
        res.set_body(Some(KoaBody::Json(not_found_body().to_string())));
        return Ok(());
    }

    let (query_payload, context) = separate_query_and_context(&req.query);
    let mut input_payload = JsValue::Object(query_payload.clone());
    if method != "GET" {
        input_payload = if method == "POST" {
            req.body.clone()
        } else {
            let keys = &resource.expander.meta.unique_key_components;
            let mut merged = Payload::new();
            for (key, value) in object_entries(&req.body).map_err(|e| ThrownError::plain(e.0))? {
                if !keys.contains(&key) {
                    merged.insert(key, value);
                }
            }
            for (key, value) in query_payload {
                merged.insert(key, value);
            }
            JsValue::Object(merged)
        };
    }
    // `input` as the debug category shows it
    let input = obj(vec![
        ("payload", input_payload.clone()),
        ("context", JsValue::Object(context.clone())),
        ("apiType", JsValue::from("REST")),
    ]);
    let call_input = ResourceInput {
        payload: input_payload.clone(),
        context: Some(context),
        request_id: req_id.clone(),
        api_type: ApiType::Rest,
        hard_delete: (operation == "delete").then_some(state.hard_delete),
        // render the SQL only when asked for: `x-get-sql`, or the debug
        // category (which returns it) (P18)
        include_sql: Some(category == "debug" || !req.get(HEADER_GET_SQL).is_empty()),
    };

    let result = match call(state, resource, resource_name, operation, &call_input).await {
        Ok(result) => result,
        Err(CallFailure::Rejected(rejection)) => {
            res.set_status(400);
            let body = serde_json::to_string(&rejection).unwrap_or_default();
            res.set_body(Some(KoaBody::Json(body)));
            return Ok(());
        }
        Err(CallFailure::Thrown(e)) => return Err(e),
    };

    let sql_string = result.sql_string.clone().unwrap_or_default();
    if !req.get(HEADER_GET_SQL).is_empty() {
        // header values must be printable ASCII to arrive intact: SQL with
        // other characters (`handle = '日'`) is sent percent-encoded and
        // flagged (P12); it used to fail the whole request with a 500
        if sql_string
            .chars()
            .all(|c| c == '\t' || (' '..='~').contains(&c))
        {
            res.set(HEADER_SQL, sql_string.clone());
        } else {
            res.set(HEADER_SQL, encode_uri_component(&sql_string));
            res.set(HEADER_SQL_ENCODING, "uri-component".to_owned());
        }
    }

    let mut db_call_successful = true;
    let mut records = JsValue::Null;
    if category == "service" {
        // the count is built from the validated search query itself and runs
        // alongside it on a second pool connection (P19); it used to re-run
        // parsing, middleware and validation, then wait for the records
        let count_query = if operation == "search" && !req.get(HEADER_GET_COUNT).is_empty() {
            gen_count_query(&result.sql)
        } else {
            None
        };
        let counted = async {
            match &count_query {
                Some(query) => count(resource, query).await.map(Some),
                None => Ok(None),
            }
        };
        match tokio::try_join!(execute(resource, &result.sql), counted) {
            Ok((rows, count_rows)) => {
                records = rows;
                if let Some(n) = count_rows {
                    res.set(HEADER_COUNT, to_js_string(&n));
                }
            }
            Err(error) => {
                // `sql: serviceResponse.result.sql.toString()`: rendered
                // here, and its error (a query that cannot be compiled)
                // escapes the handler
                let sql = resource
                    .db
                    .dialect
                    .to_sql_string(&result.sql)
                    .map_err(|e| ThrownError::plain(e.0))?;
                let request_detail = json!({
                    "category": category,
                    "resource": resource_name,
                    "method": method,
                    "record": record,
                    "reqId": req_id,
                    "operation": operation,
                    "sql": sql,
                });
                let mut fields = Fields::new();
                fields.insert("error".into(), error.clone());
                fields.insert("request_detail".into(), request_detail.clone());
                state.logger.error(fields, DB_CALL_FAILED);
                let entry =
                    JsValue::from(json!({ "error": error, "request_detail": request_detail }));
                records = JsValue::Array(vec![entry]);
                res.set_status(500);
                db_call_successful = false;
            }
        }
    }

    // checked below, once `records` has moved into `output`
    let nothing_updated = matches!(records, JsValue::Number(n) if n == 0.0);
    let output = if category == "service" {
        if record {
            match &records {
                JsValue::Array(_) => first(&records),
                // unique resources that are not arrays are only delete
                other => obj(vec![("count", other.clone())]),
            }
        } else if method != "POST" || matches!(input_payload, JsValue::Array(_)) {
            records
        } else {
            first(&records)
        }
    } else {
        let mut service_result: Vec<(&str, JsValue)> = Vec::new();
        let context_js = JsValue::Object(result.context.clone());
        if operation == "search" {
            service_result.push(("query", result.query.clone()));
            service_result.push(("context", context_js));
        } else {
            service_result.push(("context", context_js));
            service_result.push(("query", result.query.clone()));
        }
        if let Some(sql) = &result.sql_string {
            service_result.push(("sqlString", JsValue::String(sql.clone())));
        }
        obj(vec![
            ("now", JsValue::Number(now_ms())),
            ("reqId", JsValue::String(req_id.clone())),
            ("url", JsValue::String(req.url.clone())),
            ("record", JsValue::Bool(record)),
            ("method", JsValue::from(method)),
            ("category", JsValue::from(category)),
            ("resource", JsValue::from(resource_name)),
            ("operation", JsValue::from(operation)),
            ("input", input),
            (
                "serviceResponse",
                obj(vec![("result", obj(service_result))]),
            ),
        ])
    };

    // an update that matched no row is a 404 on every dialect. Dialects
    // without RETURNING report the affected-row count; they used to answer
    // 204 regardless (P7). Returning dialects reach the empty-output 404.
    if category == "service"
        && db_call_successful
        && !state.supports_return
        && operation == "update"
        && nothing_updated
    {
        res.set_status(404);
        return Ok(());
    }

    // non-returning dialects answer a successful create/update with 204
    if category == "service"
        && db_call_successful
        && !state.supports_return
        && (operation == "create" || operation == "update")
    {
        res.set_status(204);
        res.body = None;
        return Ok(());
    }

    if matches!(output, JsValue::Null | JsValue::Undefined) {
        res.set_status(404);
        return Ok(());
    }

    res.set_body(KoaBody::json(&output));
    Ok(())
}

/// JS `encodeURIComponent(s)`: UTF-8 percent-encoding of everything but
/// `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
