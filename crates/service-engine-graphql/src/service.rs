//! Port of `src/graphql/index.ts` (`gqlModule`) and
//! `src/graphql/resolvers.ts` (`makeServiceResolver`): the executable
//! schema, the `service_healthz` resolver and one resolver per published
//! operation (P-183..P-189).

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::constants::{non_returning_response, service_version};
use service_engine_core::context::{context_transformer, normalize_context_aliases};
use service_engine_core::database::gen_count_query;
use service_engine_core::dialect::QueryOutput;
use service_engine_core::interop::{
    Fragments, SelectionKind, SelectionNode, extract_selected_fields,
};
use service_engine_core::js::truthy;
use service_engine_core::log::Fields;
use service_engine_core::payload::gql_parse_payload;
use service_engine_core::query::Query;
use service_engine_core::resource::{
    ApiType, CallFailure, Resource, ResourceInput, SubqueryOptions, ThrownError,
    call_complex_resource,
};
use service_engine_core::service::ServiceState;
use service_engine_core::value::JsValue;

use crate::engine::ast::{Directive, Field, Selection, Value as AstValue};
use crate::engine::error::GqlError;
use crate::engine::execute::{ResolveInfo, RootResolver};
use crate::engine::schema::Schema;
use crate::engine::values::Variables;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Search,
    Read,
    Create,
    Update,
    Delete,
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Operation::Search => "search",
            Operation::Read => "read",
            Operation::Create => "create",
            Operation::Update => "update",
            Operation::Delete => "delete",
        }
    }
}

/// `gqlSchema`'s parse failure: the generated SDL did not parse (P26).
/// `setup` turns it into `StartupError("INVALID_GRAPHQL_SCHEMA")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSchema {
    /// the parse error's message (`Syntax Error: ...`)
    pub message: String,
    /// the generated SDL that failed to parse
    pub sdl: String,
}

/// `gqlModule(...)`: the SDL, the schema and the resolver map, built once at
/// startup; `/schema` serves this `sdl` (P21).
pub struct GraphqlService {
    pub state: Arc<ServiceState>,
    /// `typeDefsString` (`GET /schema`)
    pub sdl: String,
    pub schema: Schema,
    /// `Query` / `Mutation` field -> (resource, operation)
    resolvers: HashMap<(String, String), (String, Operation)>,
}

impl GraphqlService {
    /// Generate the SDL, parse it and map the resolvers. SDL that does not
    /// parse (e.g. a column named `1col`) is an [`InvalidSchema`] carrying
    /// the SDL; nothing is written to disk (P26).
    pub fn new(state: Arc<ServiceState>) -> Result<Self, InvalidSchema> {
        let dialect = state
            .resources
            .values()
            .next()
            .map(|r| r.db.dialect.clone());
        let to_scalar = move |t: &str| dialect.as_ref().map_or("String", |d| d.to_schema_scalar(t));
        let sdl = crate::sdl::type_defs(&state, &to_scalar);
        let schema = match Schema::try_from_sdl(&sdl, Some("JSONB")) {
            Ok(schema) => schema,
            Err(e) => {
                return Err(InvalidSchema {
                    message: e.message,
                    sdl,
                });
            }
        };
        let mut resolvers = HashMap::new();
        for name in state.resources.keys() {
            let published = state.publication(name);
            let rn = service_engine_core::naming::transform_name_for_resolver(name);
            let mut add = |parent: &str, prefix: &str, op: Operation, on: bool| {
                if on {
                    resolvers.insert(
                        (parent.to_owned(), format!("{prefix}{rn}")),
                        (name.clone(), op),
                    );
                }
            };
            add("Query", "Read", Operation::Read, published.read);
            add("Query", "Search", Operation::Search, published.search);
            add("Mutation", "Create", Operation::Create, published.create);
            add("Mutation", "Update", Operation::Update, published.update);
            add("Mutation", "Delete", Operation::Delete, published.delete);
        }
        Ok(GraphqlService {
            state,
            sdl,
            schema,
            resolvers,
        })
    }

    /// The root resolver for one request (`context: { reqId }`).
    pub fn root_resolver<'a>(&'a self, req_id: &'a str) -> RequestResolver<'a> {
        RequestResolver {
            service: self,
            req_id,
        }
    }
}

pub struct RequestResolver<'a> {
    service: &'a GraphqlService,
    req_id: &'a str,
}

fn obj(pairs: Vec<(&str, JsValue)>) -> JsValue {
    JsValue::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn object_of(value: &JsValue) -> IndexMap<String, JsValue> {
    match value {
        JsValue::Object(m) => m.clone(),
        _ => IndexMap::new(),
    }
}

/// `getDirectiveValues(@skip / @include, node, variableValues)?.if` for one
/// directive: the literal or the variable's (coerced) value.
fn directive_if(directives: &[Directive], name: &str, variables: &Variables) -> Option<bool> {
    let directive = directives.iter().find(|d| d.name.value == name)?;
    let argument = directive.arguments.iter().find(|a| a.name.value == "if")?;
    match &argument.value {
        AstValue::Boolean(b, _) => Some(*b),
        AstValue::Variable(v) => match variables.get(&v.name.value) {
            Some(JsValue::Bool(b)) => Some(*b),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `@skip` / `@include` keep the node (P5).
fn included(directives: &[Directive], variables: &Variables) -> bool {
    directive_if(directives, "skip", variables) != Some(true)
        && directive_if(directives, "include", variables) != Some(false)
}

/// The selection nodes `extractSelectedFields` reads.
fn selection_node(field: &Field, variables: &Variables) -> SelectionNode {
    SelectionNode {
        kind: SelectionKind::Field,
        name: Some(field.name.value.clone()),
        selections: field.selection_set.as_ref().map(|s| {
            s.selections
                .iter()
                .map(|sel| selection(sel, variables))
                .collect()
        }),
        included: included(&field.directives, variables),
    }
}

fn selection(sel: &Selection, variables: &Variables) -> SelectionNode {
    match sel {
        Selection::Field(f) => selection_node(f, variables),
        Selection::FragmentSpread(s) => SelectionNode {
            kind: SelectionKind::FragmentSpread,
            name: Some(s.name.value.clone()),
            selections: None,
            included: included(&s.directives, variables),
        },
        Selection::InlineFragment(i) => SelectionNode {
            kind: SelectionKind::InlineFragment,
            name: None,
            selections: Some(
                i.selection_set
                    .selections
                    .iter()
                    .map(|sel| selection(sel, variables))
                    .collect(),
            ),
            included: included(&i.directives, variables),
        },
    }
}

fn thrown(message: impl Into<String>) -> GqlError {
    GqlError::new(message).with_class("Error")
}

/// A `GraphQLError` with `{ ...extensions, code }`.
fn service_error(message: String, detail: Value, req_id: &str, code: &str) -> GqlError {
    let mut e = GqlError::new(message);
    e.extensions.insert("detail".into(), detail);
    e.extensions.insert("reqId".into(), Value::from(req_id));
    e.extensions.insert("code".into(), Value::from(code));
    e
}

/// `serviceResponse` after `delete serviceResponse.result.sql`.
fn service_response_json(operation: Operation, context: &JsValue, query: &JsValue) -> JsValue {
    let result = if operation == Operation::Search {
        obj(vec![("query", query.clone()), ("context", context.clone())])
    } else {
        obj(vec![("context", context.clone()), ("query", query.clone())])
    };
    obj(vec![("result", result)])
}

/// A failure inside the resolver's `try`: the message and the error's
/// enumerable properties (what bunyan logs as `err`).
type Failure = (String, Value);

fn plain(message: impl Into<String>) -> Failure {
    (message.into(), json!({}))
}

async fn run(resource: &Resource, sql: &Query) -> Result<JsValue, Failure> {
    let compiled = resource.db.dialect.compile(sql).map_err(|e| plain(e.0))?;
    let output = resource
        .db
        .connection
        .execute(&compiled)
        .await
        .map_err(|e| (e.message, e.js_object))?;
    Ok(match output {
        QueryOutput::Rows(rows) => {
            let rows = resource
                .transform_records(rows)
                .map_err(|e: ThrownError| (e.message, e.js_object))?;
            JsValue::Array(rows.into_iter().map(JsValue::Object).collect())
        }
        QueryOutput::Count(n) => JsValue::Number(n as f64),
        QueryOutput::Value(v) => v,
    })
}

/// `await countQuery`: `countRows[0].count` (a TypeError without rows).
async fn count(resource: &Resource, query: &Query) -> Result<JsValue, Failure> {
    let compiled = resource.db.dialect.compile(query).map_err(|e| plain(e.0))?;
    let output = resource
        .db
        .connection
        .execute(&compiled)
        .await
        .map_err(|e| (e.message, e.js_object))?;
    match output {
        QueryOutput::Rows(rows) => rows
            .into_iter()
            .next()
            .map(|row| row.get("count").cloned().unwrap_or_default())
            .ok_or_else(|| plain("Cannot read properties of undefined (reading 'count')")),
        _ => Err(plain(
            "Cannot read properties of undefined (reading 'count')",
        )),
    }
}

impl RequestResolver<'_> {
    fn healthz(&self) -> JsValue {
        let mut metadata = self.service.state.metadata.0.clone();
        let db_info = metadata.shift_remove("db_info");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_millis() as f64);
        let mut out = vec![
            ("serviceVersion", JsValue::from(service_version())),
            ("timestamp", JsValue::Number(now)),
            (
                "metadata",
                JsValue::from(Value::Object(metadata.into_iter().collect())),
            ),
        ];
        if let Some(info) = db_info {
            out.push(("db_info", JsValue::from(info)));
        }
        obj(out)
    }

    async fn call(
        &self,
        resource: &Resource,
        operation: Operation,
        input: &ResourceInput,
        sub: Option<ResourceInput>,
    ) -> Result<service_engine_core::resource::ResolvedCall, CallFailure> {
        let state = &self.service.state;
        if resource.has_subquery() {
            return call_complex_resource(&state.resources, &resource.name, input, sub).await;
        }
        match operation {
            Operation::Create => resource.create(input).await,
            Operation::Read => resource.read(input).await,
            Operation::Update => resource.update(input).await,
            Operation::Delete => resource.delete(input).await,
            Operation::Search => resource.search(input, SubqueryOptions::default()).await,
        }
    }

    /// `makeServiceResolver(resourcesMap)(resource, hardDelete, supportsReturn)(operation)`
    async fn service_resolver(
        &self,
        name: &str,
        operation: Operation,
        args: IndexMap<String, JsValue>,
        info: &ResolveInfo<'_>,
    ) -> Result<JsValue, GqlError> {
        let state = &self.service.state;
        let resource = state.resources[name].clone();
        let req_id = if self.req_id.is_empty() {
            "reqId no issued"
        } else {
            self.req_id
        };
        let supports_return = resource.supports_return;
        let get = |k: &str, default: JsValue| args.get(k).cloned().unwrap_or(default);
        let empty = || JsValue::Object(IndexMap::new());
        let payload = get("payload", empty());
        let options = get("options", empty());
        let keys = get("keys", JsValue::Undefined);
        let subquery = get("subquery", empty());
        let context_arg = get("context", empty());

        let nodes: Vec<SelectionNode> = info
            .field_nodes
            .iter()
            .map(|f| selection_node(f, info.variables))
            .collect();
        let fragments: Fragments = info
            .fragments
            .iter()
            .map(|(name, fragment)| {
                let selections = fragment
                    .selection_set
                    .selections
                    .iter()
                    .map(|sel| selection(sel, info.variables))
                    .collect();
                (name.clone(), selections)
            })
            .collect();
        let selected = extract_selected_fields(&nodes, &fragments);
        // mutations always write; a read or search runs its records query
        // only when `data` is selected (P6: a mutation selecting only `sql`
        // returned the SQL and reported success without writing)
        let mutation = matches!(
            operation,
            Operation::Create | Operation::Update | Operation::Delete
        );
        let call_database = mutation || selected.props.iter().any(|p| p == "data");
        let selected_props = selected.props;
        let mut fields = selected.fields;
        let non_returning =
            !supports_return && matches!(operation, Operation::Create | Operation::Update);
        if non_returning {
            fields.clear();
        }
        // no columns selected (e.g. only `__typename`, or no `data`): leave
        // `fields` out so the resource's default fields apply, never an
        // empty select list (P5)
        let set_fields = !fields.is_empty() || (!supports_return && mutation);
        // `context.fields = fields` / `context.orderBy` on `context: null`
        if matches!(context_arg, JsValue::Null) {
            let message = if set_fields {
                "Cannot set properties of null (setting 'fields')"
            } else {
                "Cannot read properties of null (reading 'orderBy')"
            };
            return Err(thrown(message).with_class("TypeError"));
        }
        let mut context = normalize_context_aliases(&object_of(&context_arg));
        if set_fields {
            context.insert(
                "fields".into(),
                JsValue::Array(fields.into_iter().map(JsValue::String).collect()),
            );
        }
        if let Some(order_by) = context.get("orderBy").cloned()
            && truthy(&order_by)
        {
            let parsed = context_transformer("orderBy", &order_by)
                .map_err(|e| thrown(e.0).with_class("TypeError"))?;
            context.insert("orderBy".into(), parsed);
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
                JsValue::Object(
                    gql_parse_payload(&payload, separator.as_deref())
                        .map_err(|e| thrown(e.0).with_class("TypeError"))?,
                )
            }
            _ => payload.clone(),
        };
        let query = ResourceInput {
            payload: query_payload,
            context: Some(context.clone()),
            request_id: req_id.to_owned(),
            api_type: ApiType::Graphql,
            hard_delete: Some(state.hard_delete),
            // render the SQL only when the `sql` field is selected (P18)
            include_sql: Some(selected_props.iter().any(|p| p == "sql")),
        };
        let subquery_map = object_of(&subquery);
        let sub_input = ResourceInput {
            payload: subquery_map
                .get("payload")
                .cloned()
                .unwrap_or(JsValue::Undefined),
            context: match subquery_map.get("context") {
                Some(JsValue::Object(c)) => Some(c.clone()),
                _ => None,
            },
            request_id: req_id.to_owned(),
            api_type: ApiType::Graphql,
            hard_delete: None,
            include_sql: None,
        };
        let mut sub_payload = subquery_map.clone();
        sub_payload.insert("requestId".into(), JsValue::from(req_id));
        sub_payload.insert("apiType".into(), JsValue::from("GRAPHQL"));

        let result = match self
            .call(&resource, operation, &query, Some(sub_input))
            .await
        {
            Ok(r) => r,
            Err(CallFailure::Rejected(rejection)) => {
                let detail = serde_json::to_value(&rejection).unwrap_or(Value::Null);
                return Err(service_error(
                    format!("Bad request: {}", rejection.error_type),
                    detail,
                    req_id,
                    "BAD_USER_INPUT",
                ));
            }
            Err(CallFailure::Thrown(e)) => return Err(thrown(e.message)),
        };
        let service_response = service_response_json(
            operation,
            &JsValue::Object(result.context.clone()),
            &result.query,
        );

        let attempt: Result<JsValue, Failure> = async {
            let sql = result
                .sql_string
                .clone()
                .map_or(JsValue::Undefined, JsValue::String);
            // the count is built from the validated search query itself and
            // runs alongside it on a second pool connection (P19); it used to
            // re-run the whole search pipeline afterwards.
            // `options.count` on `options: null` throws inside the `try`
            if operation == Operation::Search && matches!(options, JsValue::Null) {
                return Err(plain("Cannot read properties of null (reading 'count')"));
            }
            // a requested count runs whether or not `data` is selected (P6)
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
            let records = async {
                if call_database {
                    run(&resource, &result.sql).await
                } else {
                    Ok(JsValue::Array(Vec::new()))
                }
            };
            let counted = async {
                match &count_query {
                    Some(query) => count(&resource, query).await.map(Some),
                    None => Ok(None),
                }
            };
            let (records, count_value) = tokio::try_join!(records, counted)?;
            let data = if non_returning {
                if operation == Operation::Update {
                    // success is whether a row was updated (P7: it was
                    // always true, also for a missing row)
                    let updated = matches!(records, JsValue::Number(n) if n > 0.0);
                    JsValue::Array(vec![JsValue::from(non_returning_response(updated))])
                } else {
                    JsValue::from(non_returning_response(true))
                }
            } else {
                records
            };
            let single = matches!(operation, Operation::Read | Operation::Update);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_millis() as f64);
            let mut input = vec![
                ("payload", payload.clone()),
                ("context", JsValue::Object(context.clone())),
                ("options", options.clone()),
            ];
            // `if (subquery)`: an explicit `subquery: null` leaves it out
            if !matches!(subquery, JsValue::Null) {
                input.push(("subPayload", JsValue::Object(sub_payload.clone())));
            }
            let debug = obj(vec![
                ("now", JsValue::Number(now)),
                ("reqId", JsValue::from(req_id)),
                ("input", obj(input)),
                ("serviceResponse", service_response.clone()),
            ]);
            let data = if single {
                match &data {
                    JsValue::Array(items) if !items.is_empty() => items[0].clone(),
                    _ => JsValue::Null,
                }
            } else {
                data
            };
            let mut response = vec![("data", data), ("sql", sql), ("debug", debug)];

            if let Some(count_value) = count_value {
                response.push(("count", count_value));
            }
            Ok(obj(response))
        }
        .await;

        attempt.map_err(|(_message, err)| {
            let mut fields = Fields::new();
            fields.insert("reqId".into(), Value::from(req_id));
            fields.insert("resource".into(), Value::from(name));
            fields.insert("operation".into(), Value::from(operation.as_str()));
            // bunyan without serializers: `JSON.stringify(err)`
            fields.insert("err".into(), err);
            state.logger.error(fields, "graphql resolver error");
            // the `try` failed before `delete result.sqlString`: a rendered
            // statement is still on the response (P18)
            let mut detail = service_response.to_json_value();
            if let (Some(sql_string), Some(result)) = (
                &result.sql_string,
                detail.get_mut("result").and_then(Value::as_object_mut),
            ) {
                result.insert("sqlString".into(), Value::from(sql_string.clone()));
            }
            service_error(
                "Internal server error".into(),
                detail,
                req_id,
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
}

#[async_trait]
impl RootResolver for RequestResolver<'_> {
    async fn resolve(
        &self,
        args: IndexMap<String, JsValue>,
        info: &ResolveInfo<'_>,
    ) -> Option<Result<JsValue, GqlError>> {
        if info.parent_type == "Query" && info.field_name == "service_healthz" {
            return Some(Ok(self.healthz()));
        }
        let (name, operation) = self
            .service
            .resolvers
            .get(&(info.parent_type.to_owned(), info.field_name.to_owned()))?
            .clone();
        // P3: a panic (e.g. in a `resourceSearchMiddleware`) is an exception
        // thrown from the resolver: Apollo answers it as a plain `Error`
        // (`INTERNAL_SERVER_ERROR`)
        Some(
            service_engine_core::unwind::catch_panic(
                self.service_resolver(&name, operation, args, info),
            )
            .await
            .unwrap_or_else(|message| Err(GqlError::new(message).with_class("Error"))),
        )
    }
}
