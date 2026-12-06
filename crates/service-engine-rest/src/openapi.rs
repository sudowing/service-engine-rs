//! Port of `src/rest/openapi.ts` (P-170..P-179): the OpenAPI 3 document,
//! normal and debug. Built with `serde_json` (`preserve_order`) in the
//! order Node's object literals and spreads produce, so `JSON.stringify` of
//! the Node document and this one are the same text.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use service_engine_core::constants::{
    DEBUG, PIPE, SUPPORTED_OPERATIONS, URL_ROOT_SERVICE, search_query_context,
    search_query_context_description, search_subquery_context, service_version,
};
use service_engine_core::js::{js_ordered, truthy};
use service_engine_core::naming::{get_first_if_separated, pascal_case};
use service_engine_core::service::ServiceState;
use service_engine_core::validation::{FieldReport, Report};
use service_engine_core::value::JsValue;

type Object = Map<String, Value>;

/// A `TypeError` Node throws while generating the document (it fails
/// `ignite()`, e.g. P-250).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct OpenApiError(pub String);

fn obj(value: Value) -> Object {
    match value {
        Value::Object(map) => map,
        _ => Object::new(),
    }
}

/// `standardHeaders`
fn standard_headers() -> Value {
    json!({
        "x-request-id": {
            "schema": { "type": "string" },
            "description": "uuid issued to each request. Injected into all server logs. useful for debugging",
        },
        "x-sql": {
            "schema": { "type": "string" },
            "description": "plaintext SQL used to complete db transaction.",
        },
    })
}

/// `searchHeaders`
fn search_headers() -> Value {
    let mut headers = obj(standard_headers());
    headers.insert(
        "x-count".into(),
        json!({
            "schema": { "type": "string" },
            "description": "full count of all records that meet query criteria (omitting any pagiation specs). useful for rendering pagiation limits without making another service call.",
        }),
    );
    Value::Object(headers)
}

/// `NO_BODY_204`
fn no_body_204() -> Value {
    json!({
        "204": {
            "headers": standard_headers(),
            "description": "A NO BODY Response as DB does not support returning on CREATE or UPDATE",
        }
    })
}

/// `requestHeaderParams`
fn request_header_params() -> Vec<Value> {
    ["x-get-count", "x-get-sql"]
        .into_iter()
        .map(|name| {
            json!({
                "name": name,
                "in": "header",
                "schema": { "type": "string" },
                "description": search_query_context_description(name).unwrap_or(""),
            })
        })
        .collect()
}

/// `genSearchContextParam(prefix)(key)`
fn search_context_param(prefix: &str, key: &str) -> Value {
    let description = search_query_context_description(key)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("query context: {key}"));
    let kind = if key == "page" || key == "limit" {
        "number"
    } else {
        "string"
    };
    json!({
        "name": format!("{prefix}{key}"),
        "description": description,
        "in": "query",
        "schema": { "type": kind },
    })
}

fn search_context_params() -> Vec<Value> {
    search_query_context()
        .keys()
        .map(|k| search_context_param(PIPE, k))
        .collect()
}

fn search_complex_context_params() -> Vec<Value> {
    let mut params = search_context_params();
    params.extend(
        search_subquery_context()
            .keys()
            .map(|k| search_context_param("]", k)),
    );
    params
}

/// `fieldsContext`
fn fields_context() -> Value {
    search_context_param(PIPE, "fields")
}

/// `ServiceModels`
fn service_models() -> Object {
    let interfaces: Object = SUPPORTED_OPERATIONS
        .iter()
        .map(|(op, _)| (format!("field.{op}"), json!({ "type": "string" })))
        .collect();
    obj(json!({
        "_service_count": {
            "type": "object",
            "properties": { "count": { "type": "number" } },
        },
        "_search_interfaces": {
            "type": "object",
            "properties": interfaces,
        },
        "_debug_resource_response": {
            "type": "object",
            "properties": {
                "payload": { "type": "object" },
                "context": { "type": "object" },
                "requestId": { "type": "string" },
                "searchQuery": { "type": "object", "nullable": true },
                "hardDelete": { "type": "boolean", "nullable": true },
                "sql": { "type": "string" },
            },
        },
    }))
}

fn kind_name(report: &FieldReport) -> String {
    serde_json::to_value(report.field_type)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

struct Generator<'a> {
    state: &'a ServiceState,
}

impl Generator<'_> {
    /// `oa3DataSchema({ resource, name, type })`
    fn data_schema(&self, resource: &str, name: &str, kind: &str) -> Result<Value, OpenApiError> {
        let resource = if resource.contains(':') {
            get_first_if_separated(resource, ":")
        } else {
            resource
        };
        let name = name.strip_prefix('>').unwrap_or(name);
        let columns = self.state.db_resources.get(resource).ok_or_else(|| {
            OpenApiError(format!(
                "Cannot read properties of undefined (reading '{name}')"
            ))
        })?;
        let column = columns.get(name).ok_or_else(|| {
            OpenApiError("Cannot read properties of undefined (reading 'notnull')".into())
        })?;
        let field = |key: &str| column.get(key).cloned().unwrap_or(JsValue::Undefined);
        let mut schema = Object::new();
        schema.insert("type".into(), Value::from(kind));
        if !truthy(&field("notnull")) {
            schema.insert("nullable".into(), Value::Bool(true));
        }
        if kind == "number" {
            // dbDataTypetoOA3DataType: `{ type: "integer", format: undefined }`
            // for `integer`, else `{ type: <db type> }` (an undefined type
            // drops the key)
            let db_type = field("type");
            if matches!(&db_type, JsValue::String(t) if t == "integer") {
                schema.insert("type".into(), Value::from("integer"));
            } else if db_type.is_undefined() {
                schema.shift_remove("type");
            } else {
                schema.insert("type".into(), db_type.to_json_value());
            }
        }
        Ok(Value::Object(schema))
    }

    /// `genSearchParams(oa3DataSchema, resource)` over a report's entries
    fn search_params(
        &self,
        resource: &str,
        entries: &[(String, &FieldReport)],
    ) -> Result<Vec<Value>, OpenApiError> {
        entries
            .iter()
            .map(|(name, report)| {
                Ok(json!({
                    "name": name,
                    "description": name,
                    "in": "query",
                    "required": report.required,
                    "schema": self.data_schema(resource, name, &kind_name(report))?,
                }))
            })
            .collect()
    }

    fn generate(&self, debug_mode: bool) -> Result<Value, OpenApiError> {
        let state = self.state;
        let reports: IndexMap<&str, &service_engine_core::validation::Operations<Report>> = state
            .resources
            .iter()
            .map(|(name, r)| (name.as_str(), &r.expander.report))
            .collect();
        let prefix = state
            .metadata
            .0
            .get("routerPrefix")
            .and_then(Value::as_str)
            .unwrap_or("undefined")
            .to_owned();

        let mut schemas = service_models();
        let mut record: IndexMap<String, Object> = IndexMap::new();
        let mut debug_record: IndexMap<String, Object> = IndexMap::new();

        for (resource, report) in &reports {
            let resource = *resource;
            let is_complex = resource.contains(':');
            let sub_resource = resource.split(':').nth(1);
            let search_entries: Vec<(String, &FieldReport)> = js_ordered(&report.search)
                .into_iter()
                .map(|(k, v)| (k.clone(), v))
                .collect();
            let sub_entries: Vec<(String, &FieldReport)> = match sub_resource {
                Some(sub) if is_complex => reports
                    .get(sub)
                    .map(|r| {
                        js_ordered(&r.search)
                            .into_iter()
                            .map(|(k, v)| (format!(">{k}"), v))
                            .collect()
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let keys: Vec<(String, String)> = search_entries
                .iter()
                .filter(|(_, r)| r.key_component)
                .map(|(field, r)| (field.clone(), kind_name(r)))
                .collect();

            let pascal = pascal_case(resource);
            let permit = state.publication(resource);
            if !permit.any {
                continue;
            }

            let path_resource = format!("{prefix}{URL_ROOT_SERVICE}/{resource}");
            let path_record = format!("{path_resource}/record");

            let mut parameters = self.search_params(resource, &search_entries)?;
            if is_complex {
                parameters
                    .extend(self.search_params(sub_resource.unwrap_or_default(), &sub_entries)?);
                parameters.extend(search_complex_context_params());
            } else {
                parameters.extend(search_context_params());
            }
            parameters.extend(request_header_params());

            let item_ref = json!({ "$ref": format!("#/components/schemas/{pascal}") });
            let mut collection = obj(json!({
                "get": {
                    "summary": format!("search {resource}"),
                    "operationId": format!("search{pascal}"),
                    "tags": [pascal],
                    "parameters": parameters,
                    "responses": {
                        "200": {
                            "headers": search_headers(),
                            "description": format!("A paged array of {pascal} Records"),
                            "content": { "application/json": { "schema": { "type": "array", "items": item_ref } } },
                        }
                    },
                },
                "post": {
                    "summary": format!("create {resource}"),
                    "operationId": format!("create{pascal}"),
                    "tags": [pascal],
                    "parameters": [fields_context()],
                    "requestBody": {
                        "description": format!("Single {pascal} or array of {pascal}"),
                        "required": true,
                        "content": { "application/json": { "schema": { "type": "array", "items": item_ref } } },
                    },
                    "responses": {
                        "200": {
                            "headers": standard_headers(),
                            "description": format!("A {pascal} Record"),
                            "content": { "application/json": { "schema": { "type": "array", "items": item_ref } } },
                        }
                    },
                },
            }));
            if !state.supports_return
                && let Some(Value::Object(post)) = collection.get_mut("post")
            {
                post.insert("responses".into(), no_body_204());
            }

            // the resource schema: search params without context keys or headers
            let mut properties = Object::new();
            for param in &parameters {
                let name = param["name"].as_str().unwrap_or_default();
                if name.starts_with(PIPE) || param["in"] == "header" {
                    continue;
                }
                properties.insert(name.to_owned(), param["schema"].clone());
            }
            schemas.insert(
                pascal.clone(),
                json!({ "type": "object", "properties": properties }),
            );

            if !permit.search {
                collection.shift_remove("get");
            }
            if !permit.create {
                collection.shift_remove("post");
            }
            record.insert(path_resource.clone(), collection);

            if !keys.is_empty() {
                let key_params: Vec<Value> = keys
                    .iter()
                    .map(|(name, kind)| {
                        Ok(json!({
                            "name": name,
                            "description": name,
                            "in": "query",
                            "required": true,
                            "schema": self.data_schema(resource, name, kind)?,
                        }))
                    })
                    .collect::<Result<_, OpenApiError>>()?;
                let mut with_fields = key_params.clone();
                with_fields.push(fields_context());
                let one = json!({ "application/json": { "schema": item_ref } });
                let mut ops = obj(json!({
                    "get": {
                        "summary": format!("read {resource}"),
                        "operationId": format!("read{pascal}"),
                        "tags": [pascal],
                        "parameters": with_fields,
                        "responses": {
                            "200": {
                                "headers": standard_headers(),
                                "description": format!("A {pascal} Record"),
                                "content": one,
                            }
                        },
                    },
                    "put": {
                        "summary": format!("update {resource}"),
                        "operationId": format!("update{pascal}"),
                        "tags": [pascal],
                        "parameters": with_fields,
                        "requestBody": {
                            "description": format!("Single {pascal}"),
                            "required": true,
                            "content": one,
                        },
                        "responses": {
                            "200": {
                                "headers": standard_headers(),
                                "description": format!("A {pascal} Record"),
                                "content": one,
                            }
                        },
                    },
                }));
                if !state.supports_return
                    && let Some(Value::Object(put)) = ops.get_mut("put")
                {
                    put.insert("responses".into(), no_body_204());
                }
                ops.insert(
                    "delete".into(),
                    json!({
                        "summary": format!("delete {resource}"),
                        "operationId": format!("delete{pascal}"),
                        "tags": [pascal],
                        "parameters": key_params,
                        "responses": {
                            "200": {
                                "headers": standard_headers(),
                                "description": format!("A {pascal} Record"),
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/_service_count" } } },
                            }
                        },
                    }),
                );
                if !permit.read {
                    ops.shift_remove("get");
                }
                if !permit.update {
                    ops.shift_remove("put");
                }
                if !permit.delete {
                    ops.shift_remove("delete");
                }
                record.insert(path_record, ops);
            }

            if debug_mode {
                let debug_responses = json!({
                    "200": {
                        "description": "objects generated by the framework for inspection up until the DB call.",
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/_debug_resource_response" } } },
                    }
                });
                // every path so far, including earlier debug copies (skipped)
                for (url, operations) in &record {
                    let chunks: Vec<&str> = url.split('/').collect();
                    if chunks.get(2) == Some(&DEBUG) {
                        continue;
                    }
                    let mut debug_chunks: Vec<&str> = chunks.iter().take(2).copied().collect();
                    debug_chunks.push(DEBUG);
                    debug_chunks.extend(chunks.iter().skip(3));
                    let debug_path = debug_chunks.join("/");
                    let mut debug_ops = Object::new();
                    for (operation, doc) in operations {
                        let mut doc = obj(doc.clone());
                        let summary = doc.shift_remove("summary").unwrap_or(Value::Null);
                        let operation_id = doc.shift_remove("operationId").unwrap_or(Value::Null);
                        doc.insert(
                            "summary".into(),
                            Value::from(format!("debug {}", js_text(&summary))),
                        );
                        doc.insert(
                            "operationId".into(),
                            Value::from(format!("debug_{}", js_text(&operation_id))),
                        );
                        doc.insert("responses".into(), debug_responses.clone());
                        debug_ops.insert(operation.clone(), Value::Object(doc));
                    }
                    debug_record.insert(debug_path, debug_ops);
                }
            }
            // `return { ...record, ...debugRecord }`
            for (path, ops) in &debug_record {
                record.insert(path.clone(), ops.clone());
            }
        }

        let mut paths: Object = record
            .into_iter()
            .map(|(k, v)| (k, Value::Object(v)))
            .collect();
        paths.extend(service_routes());

        let base = self.base()?;
        let mut doc = Object::new();
        doc.insert("components".into(), json!({ "schemas": schemas }));
        doc.insert("paths".into(), Value::Object(paths));
        doc.extend(base);
        Ok(Value::Object(doc))
    }

    /// `base`: `openapi`, `info`, `servers` from the metadata.
    fn base(&self) -> Result<Object, OpenApiError> {
        let metadata = &self.state.metadata.0;
        let mut contact = obj(json!({
            "name": "Joe Wingard",
            "email": "open-source@joewingard.com",
            "url": "https://github.com/sudowing/service-engine",
        }));
        for key in ["name", "email", "url"] {
            // `...metaContact`: an absent key is `undefined` and drops out
            match metadata.get(key) {
                Some(v) => {
                    contact.insert(key.into(), v.clone());
                }
                None => {
                    contact.shift_remove(key);
                }
            }
        }
        let mut info = obj(json!({
            "version": service_version(),
            "title": "Some Service Name",
            "description": "Super Early (not fully functional yet) description of service resources.",
            "termsOfService": "http://swagger.io/terms/",
        }));
        info.insert("contact".into(), Value::Object(contact));
        for (key, value) in metadata {
            if !["name", "email", "url", "servers"].contains(&key.as_str()) {
                info.insert(key.clone(), value.clone());
            }
        }
        // `servers` is optional: absent, it used to crash ignite() with a
        // TypeError (P22). A single URL string is accepted too:
        // `Array.isArray(servers) ? servers : servers ? [servers] : []`
        let servers = match metadata.get("servers") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|url| json!({ "url": url }))
                .collect::<Vec<_>>(),
            Some(server) if truthy(&JsValue::from(server.clone())) => {
                vec![json!({ "url": server })]
            }
            _ => Vec::new(),
        };
        let servers = if servers.is_empty() {
            vec![json!({ "url": "http://core-service" })]
        } else {
            servers
        };
        let mut base = Object::new();
        base.insert("openapi".into(), Value::from("3.0.0"));
        base.insert("info".into(), Value::Object(info));
        base.insert("servers".into(), Value::Array(servers));
        Ok(base)
    }
}

/// `${value}` for a string field of an operation document.
fn js_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "undefined".into(),
        other => other.to_string(),
    }
}

/// `genDatabaseResourceOpenApiDocs({ debugMode })`.
pub fn generate(state: &ServiceState, debug_mode: bool) -> Result<Value, OpenApiError> {
    Generator { state }.generate(debug_mode)
}

fn x_request_id_header() -> Value {
    json!({
        "x-request-id": {
            "schema": { "type": "string" },
            "description": "uuid issued to each request. Injected into all server logs. useful for debugging",
        }
    })
}

/// `serviceRoutes`: the unprefixed service paths.
fn service_routes() -> Object {
    let json_object = json!({ "application/json": { "schema": { "type": "object" } } });
    obj(json!({
        "/healthz": {
            "get": {
                "summary": "healthcheck resource",
                "operationId": "healthz",
                "tags": ["_service"],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "heathcheck resource",
                        "content": json_object,
                    }
                },
            }
        },
        "/schema": {
            "get": {
                "summary": "graphql schema txt",
                "operationId": "schema",
                "tags": ["_service"],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "definition of dynamically generated graphql schema.",
                    }
                },
            }
        },
        "/proto": {
            "get": {
                "summary": "proto txt",
                "operationId": "proto",
                "tags": ["_service"],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "definition of dynamically generated .proto file.",
                    }
                },
            }
        },
        "/openapi": {
            "get": {
                "summary": "openapi json",
                "operationId": "openapi",
                "tags": ["_service"],
                "parameters": [{
                    "name": "debug",
                    "description": "include debug routes (disabled by default)",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "string" },
                }],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "A paged array of Account Records",
                        "content": json_object,
                    }
                },
            }
        },
        "/resources": {
            "get": {
                "summary": "resources available in service (resource & CRUD + Search Operations)",
                "operationId": "resources",
                "tags": ["_service"],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "blah blah blah",
                        "content": json_object,
                    }
                },
            }
        },
        "/db_resources": {
            "get": {
                "summary": "db resources available in service (tables, views, mat views)",
                "operationId": "dbResources",
                "tags": ["_service"],
                "parameters": [{
                    "name": "resource",
                    "description": "name of single db resource (table/view/materialized view)",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "string" },
                }],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "A paged array of Account Records",
                        "content": json_object,
                    }
                },
            }
        },
        "/db_resources/raw": {
            "get": {
                "summary": "db resources available in service",
                "operationId": "dbResourcesRaw",
                "tags": ["_service"],
                "responses": {
                    "200": {
                        "headers": x_request_id_header(),
                        "description": "A paged array of Account Records",
                    }
                },
            }
        },
    }))
}
