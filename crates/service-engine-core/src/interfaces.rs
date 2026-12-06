//! Port of `src/interfaces.ts`.
//!
//! Data-shaped interfaces are serde types whose JSON field names and key
//! order match what Node puts on the wire. Most live next to the code that
//! uses them; this module defines the rest and records where each one went.
//!
//! | `interfaces.ts` | Rust |
//! |---|---|
//! | `IParamsToQueryString` | [`ParamsToQueryString`] (declared, unused in Node) |
//! | `IParamsSearchQueryParser` | `IndexMap<String, JsValue>` (search payload) |
//! | `IDefaultTypeCast`, `ITypeCast*` | functions in [`crate::typecast`] |
//! | `IValidatorInspectorReport` | [`crate::validation::Report`] / [`FieldReport`](crate::validation::FieldReport) |
//! | `IParamsGenerateSearchQueryError` | arguments of the search error helpers ([`crate::search`]) |
//! | `IFieldAndOperation` | [`FieldAndOperation`] |
//! | `ISearchQueryComponent` | [`crate::search::SearchComponent`] |
//! | `ISearchQueryError` | [`crate::search::SearchError`] |
//! | `ISearchQueryContext` | [`crate::context::Context`]: an ordered `JsValue` map, because Node's key order and `undefined` members vary by interface (GraphQL passes the caller's object through, count queries rebuild it); `orderBy` items are [`crate::query::OrderBy`] |
//! | `IQueryContextResponse` | [`QueryContextResponse`] |
//! | `ISearchQueryResponse` | [`crate::search::SearchParse`] |
//! | `IParamsGenerateOperations`, `IParamsQueryCore`, `IParamsToQueryBase`, `IParamsToQueryWithSearch`, `IParamsToDeleteQueryWithSearch`, `IParamsToSearchQuery` | arguments of the query builders in [`crate::resource`] (knex/knex-postgis handles become [`crate::resource::Db`]) |
//! | `IParamsProcessBase`, `IParamsProcessWithSearch`, `IParamsProcessDelete` | [`crate::resource::ResourceInput`] |
//! | `IServiceResource`, `IServiceConfig`, `IResourceQueryBase`, `IParamsControllerSpecs`, `IServiceOperationsResult`, `I*Operation`, `IServiceOperations`, `TResponseGeneric*`, `TResponseGenerics`, `TAsyncResourceResponse` | methods of [`crate::resource::Resource`] returning [`crate::resource::CallResult`] |
//! | `IValidationExpanderSchema`, `IValidationExpanderReport`, `IValidationExpanderMeta`, `IValidationExpander` | [`crate::validation::ValidationExpander`] |
//! | `IObjectTransformer`, `IObjectTransformerMap` | [`crate::config::SearchMiddleware`], `IndexMap<String, SearchMiddleware>` |
//! | `IClassResourceMap` | [`crate::service::ResourceMap`] |
//! | `IClassResourceConstructor`, `IClassResource` | [`crate::resource::Resource`] |
//! | `ISubqueryOptions`, `TKnexSubQuery` | [`crate::resource::SubqueryOptions`] (the aggregation is data: calculated fields + group by) |
//! | `IComplexResourceConfig` | [`crate::config::ComplexResourceConfig`] |
//! | `IRejectResource` | [`crate::error::ServiceRejection`] |
//! | `IResolveResource`, `IResourceContextParserResponse` | [`crate::resource::ResolvedCall`], `Result<_, ServiceRejection>` |
//! | `IDatabaseBootstrap`, `IDatabaseBootstrapRaw`, `TDatabaseResources` | startup internals (`service-engine::setup`), survey rows are [`crate::service::SurveyRow`] |
//! | `IServiceResolverResponseBase` | [`ServiceResolverResponseBase`] (gRPC) |
//! | `IServiceResolverResponse` | [`ServiceResolverResponse`] (GraphQL), with [`ResolverDebug`] |
//! | `ISchemaResource` | [`crate::resource::SchemaResource`] |
//! | `IObjectStringByString`, `IObjectStringByNumber`, `IObjectStringByGeneric<T>` | `IndexMap<String, _>` |
//! | `IObjectGeoFields` | `IndexMap<String, `[`GeoField`](crate::resource::GeoField)`>` |
//! | `IServicePermission` | [`crate::permissions::Permission`] |
//! | `IConfigServicePermission` | [`crate::permissions::ServicePermissions`] |

use indexmap::IndexMap;

use crate::search::SearchError;
use crate::value::{JsValue, js_object};

/// `IParamsToQueryString` (declared in Node but never used).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParamsToQueryString {
    pub field: String,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// `IFieldAndOperation`: a parsed `field.operation` key (P-100).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldAndOperation {
    pub field: String,
    pub operation: String,
}

/// `IQueryContextResponse`: `{ errors, context }`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct QueryContextResponse {
    pub errors: Vec<SearchError>,
    #[serde(with = "js_object")]
    pub context: IndexMap<String, JsValue>,
}

/// `IServiceResolverResponseBase`: what gRPC methods build, `{ data, count? }`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ServiceResolverResponseBase {
    pub data: JsValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<JsValue>,
}

/// `IServiceResolverResponse`: the GraphQL `res<Op><Resource>` payload.
/// Node builds `{ data, sql, debug }` and appends `count` when requested
/// (`src/graphql/resolvers.ts:121-165`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ServiceResolverResponse {
    pub data: JsValue,
    pub sql: String,
    pub debug: ResolverDebug,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<JsValue>,
}

/// `IServiceResolverResponse.debug` (the `debug: JSONB` GraphQL field).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolverDebug {
    /// `Date.now()` (a JS number, so it serializes without `.0`)
    pub now: JsValue,
    pub req_id: String,
    pub input: ResolverDebugInput,
    /// `{ result: { context, query } }` (the knex query removed)
    pub service_response: JsValue,
}

/// `debug.input`: the resolver's arguments; `subPayload` is always added by
/// the GraphQL resolver (P-187).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolverDebugInput {
    pub payload: JsValue,
    pub context: JsValue,
    pub options: JsValue,
    #[serde(default, skip_serializing_if = "JsValue::is_undefined")]
    pub sub_payload: JsValue,
}

#[cfg(test)]
mod tests;
