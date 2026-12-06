//! One database resource or complex resource (`src/class.ts`, PARITY
//! §7-§11): turns calls from every interface into validated queries. Nothing
//! is executed here; the interfaces run [`ResolvedCall::sql`] on
//! [`Resource::db`] and pass the rows through [`Resource::transform_records`].
//!
//! Outcomes mirror Node: a rejection (`{ errorType, error }`, logged at
//! `error`) is [`CallFailure::Rejected`]; an exception Node would throw out of
//! the call (knex compile errors when the SQL is rendered on request (P18),
//! an unkeyed write, a TypeError from odd input) is [`CallFailure::Thrown`].

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use crate::config::SearchMiddleware;
use crate::constants::{
    CONTEXT_ERRORS, RESOURCE_CALL, RESOURCE_RESPONSE, SEARCH, SUBQUERY, VALIDATION_ERROR,
};
use crate::context::{Context, default_context, normalize_context_aliases, query_context_parser};
use crate::database::{
    Aggregation, SearchArgs, to_create_query, to_delete_query, to_read_query, to_search_query,
    to_update_query,
};
use crate::dialect::{Connection, Dialect};
use crate::error::ServiceRejection;
use crate::js::{JsThrow, object_entries, to_js_string, to_number, truthy};
use crate::log::{Fields, Logger};
use crate::payload::{Payload, split_complex_payload, string_values};
use crate::query::Query;
use crate::search::{
    FieldAndOperation, SearchComponent, SearchError, parse_field_and_operation,
    support_multiple_values,
};
use crate::validation::{ResourceValidator, SchemaKind, ValidationExpander, validation_expander};
use crate::value::{JsValue, Row};

/// `ISchemaResource`: `{ resource_schema, resource_name }`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SchemaResource {
    pub resource_schema: String,
    pub resource_name: String,
}

/// `IObjectGeoFields[column]`. Node builds it as `{ type, srid }`
/// (`src/setup.ts:180-183`), so that is the key order (P-035).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GeoField {
    #[serde(rename = "type")]
    pub geometry_type: String,
    /// a number from `geometry_columns` (kept as the JS value: knex-postgis
    /// and the radius search treat numeric strings differently)
    pub srid: JsValue,
}

/// Which interface a call came from (`apiType`): REST transforms context
/// strings, GraphQL/gRPC send typed values (P-116).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ApiType {
    Rest,
    Graphql,
    Grpc,
}

/// Input to a resource call (`IParamsProcessBase`,
/// `IParamsProcessWithSearch`, `IParamsProcessDelete`). Serialized in the
/// gRPC key order `{ payload, context, requestId, apiType, hardDelete }`;
/// the `resource_call` log line reorders it like each interface's own
/// input object (P-230): REST `{ payload, context, apiType, requestId,
/// includeSql, hardDelete }`, GraphQL `{ includeSql, payload, ... }`.
/// `searchQuery` is never set by any interface and is not modelled.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInput {
    pub payload: JsValue,
    #[serde(
        default,
        with = "crate::value::js_object::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub context: Option<IndexMap<String, JsValue>>,
    pub request_id: String,
    pub api_type: ApiType,
    /// set for deletes (REST) and on every GraphQL/gRPC call
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_delete: Option<bool>,
    /// `includeSql` (P18): the caller asked for the SQL (REST `x-get-sql`
    /// or `/debug/`, GraphQL `sql` selected), so it is rendered once as
    /// [`ResolvedCall::sql_string`] and included in the `resource_response`
    /// log line. Rendering costs CPU, so it is skipped otherwise. `None`
    /// where the interface sets no such key (gRPC, GraphQL subqueries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_sql: Option<bool>,
}

/// `result` of a resolved call: `{ sql, context, query }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCall {
    /// the knex statement (`result.sql`)
    pub sql: Query,
    /// `result.sqlString`: `result.sql.toString()`, rendered only when the
    /// caller asked for it ([`ResourceInput::include_sql`], P18); logged and
    /// sent in `x-sql` / debug output / GraphQL `sql`
    pub sql_string: Option<String>,
    pub context: Context,
    /// the validated payload (CRUD) or the search components (search)
    pub query: JsValue,
}

/// An exception Node would throw out of a resource call. `js_object` is the
/// error's enumerable properties (what a REST 500 body shows).
#[derive(Debug, Clone, PartialEq)]
pub struct ThrownError {
    pub message: String,
    pub js_object: Value,
}

impl ThrownError {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            js_object: Value::Object(Default::default()),
        }
    }
}

impl From<JsThrow> for ThrownError {
    fn from(e: JsThrow) -> Self {
        let js_object = crate::geo::node_error_object(&e.0);
        Self {
            message: e.0,
            js_object,
        }
    }
}

/// Why a call did not resolve.
#[derive(Debug, Clone, PartialEq)]
pub enum CallFailure {
    /// `{ errorType, error }`: a 400 / bad request on every interface
    Rejected(ServiceRejection),
    /// a thrown exception: REST 500, GraphQL internal error, gRPC (P-252)
    Thrown(ThrownError),
}

pub type CallResult = Result<ResolvedCall, CallFailure>;

/// Shared database handles.
#[derive(Clone)]
pub struct Db {
    pub dialect: Arc<dyn Dialect>,
    pub connection: Arc<dyn Connection>,
}

/// Search context keys only the outermost query uses; stripped from a
/// complex resource's subquery.
const SUBQUERY_EXCLUDED_CONTEXT_KEYS: [&str; 5] =
    ["separator", "orderBy", "distinct", "page", "limit"];

/// What [`Resource::new`] takes (`IClassResourceConstructor`).
pub struct ResourceConfig {
    pub db: Db,
    pub logger: Logger,
    pub name: String,
    pub validator: ResourceValidator,
    pub schema_resource: SchemaResource,
    pub middleware: Option<SearchMiddleware>,
    pub sub_resource_name: Option<String>,
    /// `aggregationFnBuilder(db)(calculatedFields, groupBy)`
    pub aggregation: Option<Aggregation>,
    pub geo_fields: Option<IndexMap<String, GeoField>>,
    pub supports_return: bool,
    pub page_limit: f64,
    pub redacted_fields: Vec<String>,
}

pub struct Resource {
    pub db: Db,
    pub logger: Logger,
    pub name: String,
    pub validator: ResourceValidator,
    pub schema_resource: SchemaResource,
    pub middleware: Option<SearchMiddleware>,
    pub sub_resource_name: Option<String>,
    pub aggregation: Option<Aggregation>,
    pub geo_fields: Option<IndexMap<String, GeoField>>,
    pub supports_return: bool,
    pub page_limit: f64,
    /// columns never rendered: not in reports, not selectable with context
    /// `fields`, still usable in filters, conditions and `orderBy` (P4)
    pub redacted_fields: Vec<String>,
    /// `schema`, `report` and `meta` of `validationExpander`
    pub expander: ValidationExpander,
}

/// `ISubqueryOptions`
#[derive(Debug, Clone, Default)]
pub struct SubqueryOptions {
    /// this resource is the inner query of a complex resource
    pub subquery_context: bool,
    /// the subresource's search (`subquery`), for the outer query
    pub subquery: Option<Query>,
    /// apply this resource's `aggregationFn`
    pub aggregate: bool,
}

fn json_fields(pairs: Vec<(&str, Value)>) -> Fields {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

impl Resource {
    pub fn new(config: ResourceConfig) -> Self {
        let expander = validation_expander(&config.validator, &config.redacted_fields);
        Resource {
            db: config.db,
            logger: config.logger,
            name: config.name,
            validator: config.validator,
            schema_resource: config.schema_resource,
            middleware: config.middleware,
            sub_resource_name: config.sub_resource_name,
            aggregation: config.aggregation,
            geo_fields: config.geo_fields,
            supports_return: config.supports_return,
            page_limit: config.page_limit,
            redacted_fields: config.redacted_fields,
            expander,
        }
    }

    pub fn has_subquery(&self) -> bool {
        self.sub_resource_name.is_some()
    }

    /// `logger.debug({ ...input, resource, operation }, "resource_call")`
    fn log_call(&self, input: &ResourceInput, operation: &str) {
        let mut fields: Fields = match serde_json::to_value(input) {
            Ok(Value::Object(map)) => map.into_iter().collect(),
            _ => Fields::new(),
        };
        // REST builds `{ payload, context, apiType }` and adds `requestId`,
        // `includeSql` (and `hardDelete`) afterwards (`src/rest/views.ts`);
        // GraphQL's input starts with `includeSql`
        match input.api_type {
            ApiType::Rest => {
                for key in ["requestId", "includeSql", "hardDelete"] {
                    if let Some(value) = fields.shift_remove(key) {
                        fields.insert(key.into(), value);
                    }
                }
            }
            ApiType::Graphql => {
                if let Some(value) = fields.shift_remove("includeSql") {
                    fields.shift_insert(0, "includeSql".into(), value);
                }
            }
            ApiType::Grpc => {}
        }
        fields.insert("resource".into(), Value::from(self.name.clone()));
        fields.insert("operation".into(), Value::from(operation));
        self.logger.debug(fields, RESOURCE_CALL);
    }

    /// `reject(caller, operation, requestId, errorType, detail, logMessage)`
    fn reject(
        &self,
        operation: &str,
        request_id: &str,
        error_type: &str,
        detail_key: &str,
        detail: JsValue,
        log_message: &str,
    ) -> CallFailure {
        let detail_json = detail.to_json_value();
        self.logger.error(
            json_fields(vec![
                ("requestId", Value::from(request_id)),
                ("resource", Value::from(self.name.clone())),
                ("operation", Value::from(operation)),
                (detail_key, detail_json.clone()),
            ]),
            log_message,
        );
        CallFailure::Rejected(ServiceRejection {
            error_type: error_type.to_owned(),
            error: detail_json,
        })
    }

    /// `resolve(caller, operation, requestId, result, includeSql)`: logs the
    /// response. The SQL is rendered to text only when the caller asked for
    /// it (P18): then once, as `sqlString`, shared by the log line and the
    /// interface's response. `toString()` throws for undefined bindings and
    /// the like (P-252); unrendered, those errors surface when the query is
    /// executed.
    fn resolve(
        &self,
        operation: &str,
        request_id: &str,
        sql: Query,
        context: Context,
        query: JsValue,
        include_sql: bool,
    ) -> CallResult {
        let sql_string = if include_sql {
            let text = self
                .db
                .dialect
                .to_sql_string(&sql)
                .map_err(|e| CallFailure::Thrown(ThrownError::plain(e.0)))?;
            Some(text)
        } else {
            None
        };
        let mut fields = vec![
            ("requestId", Value::from(request_id)),
            ("resource", Value::from(self.name.clone())),
            ("operation", Value::from(operation)),
        ];
        if let Some(text) = &sql_string {
            fields.push(("sql", Value::from(text.clone())));
        }
        self.logger.info(json_fields(fields), RESOURCE_RESPONSE);
        Ok(ResolvedCall {
            sql,
            sql_string,
            context,
            query,
        })
    }

    /// `contextParser(input)`: the default context without one, else the
    /// parsed context and its errors.
    pub fn context_parser(
        &self,
        input: &ResourceInput,
    ) -> Result<(Context, Vec<crate::search::SearchError>), ThrownError> {
        let Some(context) = &input.context else {
            return Ok((default_context(), Vec::new()));
        };
        let (errors, context) = query_context_parser(
            &self.validator,
            &normalize_context_aliases(context),
            input.api_type,
            &self.redacted_fields,
            Some(self.page_limit),
        )?;
        Ok((context, errors))
    }

    /// `genericResourceCall(operation, ...)` (P-131..P-134).
    async fn generic(&self, operation: &str, input: &ResourceInput) -> CallResult {
        let request_id = input.request_id.as_str();
        self.log_call(input, operation);

        let (mut context, errors) = self.context_parser(input).map_err(CallFailure::Thrown)?;
        if !errors.is_empty() {
            let errors = JsValue::from(serde_json::to_value(&errors).unwrap_or_default());
            return Err(self.reject(
                operation,
                request_id,
                CONTEXT_ERRORS,
                "errors",
                errors,
                CONTEXT_ERRORS,
            ));
        }
        let fields: Vec<JsValue> = self
            .expander
            .report
            .get(operation)
            .map(|r| r.keys().map(|k| JsValue::from(k.as_str())).collect())
            .unwrap_or_default();
        if !truthy(context.get("fields").unwrap_or(&JsValue::Undefined)) {
            context.insert("fields".into(), JsValue::Array(fields));
        }

        let schema = self
            .expander
            .schema
            .get(operation)
            .expect("a CRUD operation");
        let query = match schema.validate_one_or_many(&input.payload) {
            Ok(v) => v,
            Err(e) => {
                return Err(self.reject(
                    operation,
                    request_id,
                    VALIDATION_ERROR,
                    "error",
                    e.to_js(),
                    VALIDATION_ERROR,
                ));
            }
        };

        let keys = &self.expander.meta.unique_key_components;
        // an update must change something besides the key (P3): knex threw
        // "Empty .update() call detected!" (a 500 / INTERNAL)
        if operation == "update"
            && let JsValue::Object(fields) = &query
            && fields.keys().all(|field| keys.contains(field))
        {
            return Err(self.reject(
                operation,
                request_id,
                VALIDATION_ERROR,
                "error",
                crate::validation::empty_update_error(&query, keys).to_js(),
                VALIDATION_ERROR,
            ));
        }
        let sql = match operation {
            "create" => Ok(to_create_query(
                &self.schema_resource,
                &query,
                &context,
                self.supports_return,
            )),
            "read" => Ok(to_read_query(&self.schema_resource, &query, &context)),
            "update" => to_update_query(
                keys,
                &self.schema_resource,
                &query,
                &context,
                self.supports_return,
            ),
            _ => to_delete_query(
                keys,
                &self.schema_resource,
                &query,
                Some(input.hard_delete == Some(true)),
            ),
        }
        .map_err(|e| CallFailure::Thrown(ThrownError::plain(e)))?;
        let include_sql = input.include_sql == Some(true);
        self.resolve(operation, request_id, sql, context, query, include_sql)
    }

    pub async fn create(&self, input: &ResourceInput) -> CallResult {
        self.generic("create", input).await
    }
    pub async fn read(&self, input: &ResourceInput) -> CallResult {
        self.generic("read", input).await
    }
    pub async fn update(&self, input: &ResourceInput) -> CallResult {
        self.generic("update", input).await
    }
    pub async fn delete(&self, input: &ResourceInput) -> CallResult {
        self.generic("delete", input).await
    }

    /// `search(input, { subqueryContext, subquery, aggregationFn })`
    /// (P-120, P-136, P-138, P-161). The input is not modified.
    pub async fn search(&self, input: &ResourceInput, options: SubqueryOptions) -> CallResult {
        let request_id = input.request_id.as_str();
        let operation = if options.subquery_context {
            SUBQUERY
        } else {
            SEARCH
        };
        self.log_call(input, operation);

        let (mut context, errors) = self.context_parser(input).map_err(CallFailure::Thrown)?;
        if !truthy(context.get("fields").unwrap_or(&JsValue::Undefined)) {
            let fields = self
                .expander
                .report
                .search
                .keys()
                .map(|k| JsValue::from(k.as_str()))
                .collect();
            context.insert("fields".into(), JsValue::Array(fields));
        }
        // validated by the context parser (a whole number >= 1, or absent);
        // above the maximum it is capped (P8)
        let limit = context.get("limit").cloned().unwrap_or_default();
        let limit = if truthy(&limit) {
            to_number(&limit).min(self.page_limit)
        } else {
            self.page_limit
        };
        context.insert("limit".into(), JsValue::Number(limit));

        if !errors.is_empty() {
            let errors = JsValue::from(serde_json::to_value(&errors).unwrap_or_default());
            return Err(self.reject(
                operation,
                request_id,
                CONTEXT_ERRORS,
                "errors",
                errors,
                CONTEXT_ERRORS,
            ));
        }

        let entries = if truthy(&input.payload) {
            object_entries(&input.payload).map_err(|e| CallFailure::Thrown(e.into()))?
        } else {
            Vec::new()
        };
        // a REST filter sent twice arrives as an array: multi-value
        // operations (in, not_in, ...) combine it; a single-value operation
        // can't (P12: it used to search for the joined text)
        if input.api_type == ApiType::Rest {
            let repeated: Vec<SearchError> = entries
                .iter()
                .filter(|(_, value)| matches!(value, JsValue::Array(_)))
                .map(|(key, _)| parse_field_and_operation(key))
                .filter(|fo| !support_multiple_values(&fo.operation))
                .map(|FieldAndOperation { field, operation }| SearchError {
                    error: format!(
                        "'{field}' was sent more than once; the '{operation}' operation takes a single value"
                    ),
                    field,
                })
                .collect();
            if !repeated.is_empty() {
                let errors = JsValue::from(serde_json::to_value(&repeated).unwrap_or_default());
                return Err(self.reject(
                    operation,
                    request_id,
                    CONTEXT_ERRORS,
                    "errors",
                    errors,
                    CONTEXT_ERRORS,
                ));
            }
        }

        // REST lists are text (a repeated key arrives as an array and is
        // joined), split on the separator by the parser. GraphQL & gRPC send
        // typed arrays, which stay arrays (P9)
        let separator = context.get("separator").cloned().unwrap_or_default();
        let separator_text = truthy(&separator).then(|| to_js_string(&separator));
        let payload: Payload = if input.api_type == ApiType::Rest {
            string_values(&input.payload, separator_text.as_deref())
                .map_err(|e| CallFailure::Thrown(e.into()))?
        } else {
            entries.into_iter().collect()
        };

        if options.subquery_context {
            for key in SUBQUERY_EXCLUDED_CONTEXT_KEYS {
                context.shift_remove(key);
            }
        }

        // parse with the request separator, even when stripped above
        let payload = match &self.middleware {
            Some(middleware) => middleware(payload),
            None => payload,
        };
        let mut parse_context = context.clone();
        parse_context.insert("separator".into(), separator);
        let parsed = self
            .expander
            .search_query_parser(&payload, Some(&parse_context))
            .map_err(|e| CallFailure::Thrown(e.into()))?;
        if !parsed.errors.is_empty() {
            let errors = JsValue::from(serde_json::to_value(&parsed.errors).unwrap_or_default());
            return Err(self.reject(
                operation,
                request_id,
                CONTEXT_ERRORS,
                "errors",
                errors,
                VALIDATION_ERROR,
            ));
        }

        let aggregation = if options.aggregate {
            self.aggregation.as_ref()
        } else {
            None
        };
        let sql = to_search_query(SearchArgs {
            client: self.db.dialect.client(),
            components: &parsed.components,
            context: &context,
            schema_resource: &self.schema_resource,
            subquery: options.subquery,
            aggregation,
            geo_fields: self.geo_fields.as_ref(),
            key_fields: &self.expander.meta.unique_key_components,
        })
        .map_err(|e| CallFailure::Thrown(ThrownError::plain(e)))?;
        let components = components_js(&parsed.components);
        // a subquery is part of its parent's SQL
        let include_sql = input.include_sql == Some(true) && !options.subquery_context;
        self.resolve(operation, request_id, sql, context, components, include_sql)
    }

    /// `transformRecords(records)`: PostGIS WKB -> GeoJSON on pg, 0/1 ->
    /// booleans on sqlite (P-151, P-152), knex's `ROWNUM_` paging column
    /// removed on oracledb. Node throws from the geometry parser for values
    /// that are not WKB (native pg geometry types).
    pub fn transform_records(&self, records: Vec<Row>) -> Result<Vec<Row>, ThrownError> {
        match self.db.dialect.client() {
            crate::config::Client::Pg => {
                transform_geo_records(&self.expander.report.search, records)
            }
            crate::config::Client::Sqlite3 => Ok(transform_boolean_records(
                &self.expander.report.search,
                records,
            )),
            crate::config::Client::Oracledb => Ok(transform_oracle_records(
                &self.expander.report.search,
                records,
            )),
            _ => Ok(records),
        }
    }
}

/// The components as JS sees them (`{ field, rawValue, operation, type,
/// value }`, `type`/`value` omitted when undefined).
fn components_js(components: &[SearchComponent]) -> JsValue {
    JsValue::from(serde_json::to_value(components).unwrap_or_default())
}

/// `transformGeoRecords(report, records)`: fields of the first record that
/// the report marks with a `geoqueryType`.
pub fn transform_geo_records(
    report: &crate::validation::Report,
    mut records: Vec<Row>,
) -> Result<Vec<Row>, ThrownError> {
    let Some(first) = records.first() else {
        return Ok(records);
    };
    let geo: Vec<String> = first
        .keys()
        .filter(|f| report.get(*f).is_some_and(|r| r.geoquery_type.is_some()))
        .cloned()
        .collect();
    for record in &mut records {
        for field in &geo {
            let value = record.get(field).cloned().unwrap_or_default();
            let converted = crate::geo::wkt_to_geojson(&value)?;
            record.insert(field.clone(), converted);
        }
    }
    Ok(records)
}

/// `transformBooleanRecords(report, records)`: numbers in boolean fields
/// become `value !== 0`.
pub fn transform_boolean_records(
    report: &crate::validation::Report,
    mut records: Vec<Row>,
) -> Vec<Row> {
    let Some(first) = records.first() else {
        return records;
    };
    let booleans: Vec<String> = first
        .keys()
        .filter(|f| {
            report
                .get(*f)
                .is_some_and(|r| r.field_type == SchemaKind::Boolean)
        })
        .cloned()
        .collect();
    for record in &mut records {
        for field in &booleans {
            if let Some(JsValue::Number(n)) = record.get(field) {
                let b = *n != 0.0;
                record.insert(field.clone(), JsValue::Bool(b));
            }
        }
    }
    records
}

/// The paging column knex's Oracle compiler adds to a query with an offset
/// (`select row_.*, ROWNUM rownum_ ...`).
const ORACLE_ROWNUM: &str = "ROWNUM_";

/// `transformOracleRecords(report, records)`: removes `ROWNUM_`, which is
/// paging machinery, not data. A resource that really has a `ROWNUM_`
/// column keeps it.
pub fn transform_oracle_records(
    report: &crate::validation::Report,
    mut records: Vec<Row>,
) -> Vec<Row> {
    let Some(first) = records.first() else {
        return records;
    };
    if report.contains_key(ORACLE_ROWNUM) || !first.contains_key(ORACLE_ROWNUM) {
        return records;
    }
    for record in &mut records {
        record.shift_remove(ORACLE_ROWNUM);
    }
    records
}

/// Resources by name, plain ones in survey order then complex ones (P-036).
pub type ResourceMap = IndexMap<String, Arc<Resource>>;

/// `callComplexResource(resourcesMap, resourceName, operation, payload,
/// subPayload)` (P-160): the subresource's search (with its own middleware,
/// as a subquery), then this resource's search over it. REST passes no
/// `sub_input`: the payload's `>x` keys become the sub payload and `]x` keys
/// the sub context. Complex resources only publish search.
pub async fn call_complex_resource(
    resources: &ResourceMap,
    resource_name: &str,
    input: &ResourceInput,
    sub_input: Option<ResourceInput>,
) -> CallResult {
    let mut top_input = input.clone();
    let sub_input = match sub_input {
        Some(sub) => sub,
        None => {
            let payload: Payload = match &input.payload {
                JsValue::Object(map) => map.clone(),
                _ => Payload::new(),
            };
            let split = split_complex_payload(&payload);
            top_input.payload = JsValue::Object(split.top_payload);
            ResourceInput {
                payload: JsValue::Object(split.sub_payload),
                context: Some(split.sub_context),
                ..input.clone()
            }
        }
    };
    let resource = &resources[resource_name];
    let sub_name = resource.sub_resource_name.clone().unwrap_or_default();
    let sub = resources[sub_name.as_str()]
        .search(
            &sub_input,
            SubqueryOptions {
                subquery_context: true,
                ..SubqueryOptions::default()
            },
        )
        .await?;
    resource
        .search(
            &top_input,
            SubqueryOptions {
                subquery_context: false,
                subquery: Some(sub.sql),
                aggregate: true,
            },
        )
        .await
}
