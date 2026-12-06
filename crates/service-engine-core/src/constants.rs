//! Port of `src/const.ts` (PARITY §21, P-240, P-241).
//!
//! Plain strings and numbers are `const`s with the Node export's name.
//! Structured exports (objects, `Map`s, `RegExp`s) are functions returning
//! ordered data. JS `Symbol`s become [`Marker`] variants. Every export is
//! checked against `parity/fixtures/constants.json`, which is generated from
//! the Node build by `parity/tools/gen-core-goldens.mjs`.
//!
//! `SERVICE_VERSION` reads the environment, as Node does at module load
//! (P-017): see [`service_version`].

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Value, json};

use crate::validation::Marker;
use crate::value::JsValue;

pub const DEFAULT_GRPC_PORT: u16 = 50051;
pub const DEFAULT_REST_PORT: u16 = 8080;

pub const CREATE: &str = "create";
pub const READ: &str = "read";
pub const UPDATE: &str = "update";
pub const DELETE: &str = "delete";
pub const SEARCH: &str = "search";
pub const SUBQUERY: &str = "subquery";

pub const GET: &str = "GET";
pub const POST: &str = "POST";
pub const PUT: &str = "PUT";
pub const PATCH: &str = "PATCH";

pub const UNDERSCORE_IDS: &str = "_ids";
pub const UNDERSCORE_BYKEY: &str = "_byKey";
pub const UNDERSCORE_INNER: &str = "_inner";
pub const CHILDREN: &str = "children";

pub const DOT: &str = ".";
pub const PIPE: &str = "|";
pub const EMPTY_STRING: &str = "";
pub const COMMA: &str = ",";
pub const COLON: &str = ":";

pub const STRING: &str = "string";
pub const NUMBER: &str = "number";
pub const BOOLEAN: &str = "boolean";
pub const EQUAL: &str = "equal";
pub const QUOTED_VALUE: &str = "\"value\"";

pub const FIELDS: &str = "fields";
pub const ORDERBY: &str = "orderBy";
pub const DISTINCT: &str = "distinct";
pub const PAGE: &str = "page";
pub const LIMIT: &str = "limit";
pub const NOTWHERE: &str = "notWhere";

pub const DESC: &str = "desc";
pub const ASC: &str = "asc";

pub const POINT: &str = "point";
pub const POLYGON: &str = "polygon";

pub const RANGE: &str = "range";
pub const NOT_RANGE: &str = "not_range";
pub const IN: &str = "in";
pub const NOT_IN: &str = "not_in";
pub const NULL: &str = "null";
pub const NOT_NULL: &str = "not_null";
pub const GEO_BBOX: &str = "geo_bbox";
pub const GEO_RADIUS: &str = "geo_radius";
pub const GEO_POLYGON: &str = "geo_polygon";

pub const JSON: &str = "json";
pub const JSONB: &str = "jsonb";
pub const BIT: &str = "bit";
pub const TINYINT: &str = "tinyint";
pub const SMALLINT: &str = "smallint";
pub const MEDIUMINT: &str = "mediumint";
pub const INT: &str = "int";
pub const INTEGER: &str = "integer";
pub const YEAR: &str = "year";
pub const GEOMETRY: &str = "geometry";
pub const LINESTRING: &str = "linestring";
pub const MULTIPOINT: &str = "multipoint";
pub const MULTILINESTRING: &str = "multilinestring";
pub const MULTIPOLYGON: &str = "multipolygon";
pub const GEOMETRYCOLLECTION: &str = "geometrycollection";

pub const SEPARATOR: &str = "separator";
pub const PIPE_SEPARATOR: &str = "|separator";
/// The misspelled context key `seperator` (Node's `SEPERATOR`). REST
/// (`|seperator`) and GraphQL (`context: { seperator }`) still accept it as
/// an alias of `separator` (P-115). The misspelled Rust name is not kept
/// (P-007).
pub const LEGACY_SEPARATOR_KEY: &str = "seperator";

/// `CONTEXT_KEY_ALIASES`: legacy context key -> canonical key.
pub const CONTEXT_KEY_ALIASES: &[(&str, &str)] = &[(LEGACY_SEPARATOR_KEY, SEPARATOR)];

/// `SUPPORTED_OPERATIONS`: operation -> accepts separated multiple values
/// (P-101). Order is the Node object's.
pub const SUPPORTED_OPERATIONS: &[(&str, bool)] = &[
    (EQUAL, false),
    ("gt", false),
    ("gte", false),
    ("lt", false),
    ("lte", false),
    ("not", false),
    ("like", false),
    ("null", false),
    ("not_null", false),
    ("in", true),
    ("not_in", true),
    ("range", true),
    ("not_range", true),
    ("geo_bbox", true),
    ("geo_radius", true),
    ("geo_polygon", false),
];

/// `DEFINED_ARG_LENGTHS` (P-102).
pub const DEFINED_ARG_LENGTHS: &[(&str, usize)] = &[
    ("range", 2),
    ("not_range", 2),
    ("geo_bbox", 4),
    ("geo_radius", 3),
];

/// `SYMBOLS_GEO_*`: the marker pairs dialect validators carry.
pub const SYMBOLS_GEO_POINT: [Marker; 2] = [Marker::GeoQuery, Marker::GeoPoint];
pub const SYMBOLS_GEO_LINE: [Marker; 2] = [Marker::GeoQuery, Marker::GeoLine];
pub const SYMBOLS_GEO_LSEG: [Marker; 2] = [Marker::GeoQuery, Marker::GeoLseg];
pub const SYMBOLS_GEO_BOX: [Marker; 2] = [Marker::GeoQuery, Marker::GeoBox];
pub const SYMBOLS_GEO_PATH: [Marker; 2] = [Marker::GeoQuery, Marker::GeoPath];
pub const SYMBOLS_GEO_POLYGON: [Marker; 2] = [Marker::GeoQuery, Marker::GeoPolygon];
pub const SYMBOLS_GEO_CIRCLE: [Marker; 2] = [Marker::GeoQuery, Marker::GeoCircle];

/// `FALSEY_STRING_VALUES` (`castBoolean`, P-105).
pub const FALSEY_STRING_VALUES: [&str; 4] = ["", "f", "false", "0"];

/// `REQUIRED_FLAG` (Joi `{ presence: "required" }`).
pub const REQUIRED_FLAG: (&str, &str) = ("presence", "required");

/// `SEARCH_QUERY_CONTEXT` (P-114): keys in Node order; `undefined` members
/// are present as [`JsValue::Undefined`] (they count for `hasOwnProperty`).
pub fn search_query_context() -> IndexMap<String, JsValue> {
    let u = || JsValue::Undefined;
    IndexMap::from([
        ("fields".to_owned(), u()),
        ("separator".to_owned(), JsValue::String(COMMA.to_owned())),
        ("notWhere".to_owned(), u()),
        (
            "statementContext".to_owned(),
            JsValue::String("and".to_owned()),
        ),
        ("orderBy".to_owned(), u()),
        ("distinct".to_owned(), u()),
        ("page".to_owned(), u()),
        ("limit".to_owned(), u()),
    ])
}

/// `SEARCH_SUBQUERY_CONTEXT`.
pub fn search_subquery_context() -> IndexMap<String, JsValue> {
    IndexMap::from([
        ("separator".to_owned(), JsValue::String(COMMA.to_owned())),
        ("notWhere".to_owned(), JsValue::Undefined),
        (
            "statementContext".to_owned(),
            JsValue::String("and".to_owned()),
        ),
    ])
}

/// `SEARCH_QUERY_CONTEXT_DESCRIPTION` (OpenAPI parameter descriptions).
pub const SEARCH_QUERY_CONTEXT_DESCRIPTION: &[(&str, &str)] = &[
    ("fields", "record fields to return in results"),
    (
        "separator",
        "character used to separate multiple values in context & operation values. default is comma `,`",
    ),
    (
        "notWhere",
        "SQL query context. Apply query components to where OR get the inverse. Default is false.",
    ),
    (
        "statementContext",
        "SQL query context. Apply query components all together (and each) OR select any matching (OR).",
    ),
    (
        "orderBy",
        "comma separated list of orderBy fields + direction (field desc || field asc). acs is default.",
    ),
    ("distinct", "return distinct records from result set"),
    ("page", "pagination page"),
    ("limit", "pagination limit"),
    (
        "x-get-count",
        "Request Search Query count(*) be sent back in a response header.",
    ),
    (
        "x-get-sql",
        "Request plaintext SQL be sent back in a response header.",
    ),
];

/// Look up a `SEARCH_QUERY_CONTEXT_DESCRIPTION` entry.
pub fn search_query_context_description(key: &str) -> Option<&'static str> {
    SEARCH_QUERY_CONTEXT_DESCRIPTION
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
}

pub const SRID: i64 = 4326;
pub const METERS_PER_DEGREE_LATITUDE_MIN: f64 = 110_574.0;
pub const METERS_PER_DEGREE_LONGITUDE_EQUATOR: f64 = 111_320.0;
pub const SRID_WGS84: i64 = 4326;

/// `BASIC_QUERY_OPERATIONS` (a `Map`, P-103), in insertion order.
pub const BASIC_QUERY_OPERATIONS: &[(&str, &str)] = &[
    ("gt", ">"),
    ("gte", ">="),
    ("lt", "<"),
    ("lte", "<="),
    ("equal", "="),
    ("like", "like"),
    ("not", "<>"),
];

/// `BASIC_QUERY_OPERATIONS.get(op)`.
pub fn basic_query_operation(operation: &str) -> Option<&'static str> {
    BASIC_QUERY_OPERATIONS
        .iter()
        .find(|(k, _)| *k == operation)
        .map(|(_, v)| *v)
}

pub const CONTEXT_ERRORS: &str = "context_errors";
pub const VALIDATION_ERROR: &str = "validation_error";
pub const RESOURCE_RESPONSE: &str = "resource_response";
pub const RESOURCE_CALL: &str = "resource_call";
pub const DB_CALL_FAILED: &str = "db_call_failed";

pub const STARTUP_FAILED: &str = "startup_failed";

pub const URL_ROOT_SERVICE: &str = "/service";
pub const DEBUG: &str = "debug";
pub const SERVICE: &str = "service";

pub const HEADER_REQUEST_ID: &str = "x-request-id";
pub const HEADER_GET_SQL: &str = "x-get-sql";
pub const HEADER_SQL: &str = "x-sql";
/// `x-sql-encoding: uri-component`: sent with `x-sql` when the SQL isn't
/// plain ASCII, which is then percent-encoded like JS `encodeURIComponent`
/// (P12).
pub const HEADER_SQL_ENCODING: &str = "x-sql-encoding";
pub const HEADER_GET_COUNT: &str = "x-get-count";
pub const HEADER_COUNT: &str = "x-count";
/// `x-served-by: <hostname>` on every HTTP response and as gRPC initial
/// metadata (P23).
pub const HEADER_SERVED_BY: &str = "x-served-by";

/// `DEFAULT_READINESS` (`/readyz`, `grpc.health.v1`, P2): no answer within
/// `timeoutMs` is not ready, slower than `warnAfterMs` is degraded, probes
/// within `cacheMs` share one database check.
pub const DEFAULT_READINESS: crate::config::ReadinessOptions = crate::config::ReadinessOptions {
    timeout_ms: 2000,
    warn_after_ms: 500,
    cache_ms: 1000,
};

/// `REGEX_CHAR` source; the named group `len` holds the length.
pub const REGEX_CHAR_SOURCE: &str = r"(character|varchar|nchar|varying)\((?<len>\d+)\)";
/// `REGEX_CHAR` (no flags: first match, unanchored).
pub static REGEX_CHAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&REGEX_CHAR_SOURCE.replace(r"\d", "[0-9]")).expect("REGEX_CHAR")); // JS `\d` is ASCII
/// `REGEX_NON_DIGIT` source (`/\D/g`).
pub const REGEX_NON_DIGIT_SOURCE: &str = r"\D";
pub static REGEX_NON_DIGIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[^0-9]").expect("REGEX_NON_DIGIT")); // JS `\D`

pub const DEFAULT_PAGINATION_LIMIT: f64 = 250.0;

/// `SERVICE_VERSION` fallback when neither `APP_VERSION` nor
/// `npm_package_version` is set.
pub const FALLBACK_SERVICE_VERSION: &str = "99.98.976";

/// `SERVICE_VERSION`: `APP_VERSION || npm_package_version || "99.98.976"`.
/// JS `||` treats empty strings as unset (P-017).
/// Read once, on first use, as Node reads it once when `const.ts` loads.
pub fn service_version() -> String {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            ["APP_VERSION", "npm_package_version"]
                .iter()
                .filter_map(|key| std::env::var(key).ok())
                .find(|v| !v.is_empty())
                .unwrap_or_else(|| FALLBACK_SERVICE_VERSION.to_owned())
        })
        .clone()
}

/// `SERVICE_RESOURCE_NOT_FOUND_BODY` (P-072, P-073).
pub fn service_resource_not_found_body() -> Value {
    json!({
        "message": "use the checklist below to determine why you have received this response",
        "checklist": [
            "db resource (table, view, matView) must exist",
            "db resources are enabled via configured permissions: check systemPermissions & resourcePermissions",
            "category must be \"debug\" or \"service\"",
            "url structure \"/:category/:resource/record\" does not have a trailing slash",
            "HTTP method does not map to supported db CRUD operation for this resource",
        ]
    })
}

pub const COMPLEX_RESOLVER_SEPARATOR: &str = "_subquery_";

/// `NON_RETURNING_SUCCESS_RESPONSE` / `NON_RETURNING_FAILURE_RESPONSE`.
pub fn non_returning_response(success: bool) -> Value {
    json!({ "success": success })
}
pub const UNIQUE_RECORD_NOT_FOUND_WITH_KEYS: &str = "Unique Record Not Found with those keys";

pub const UNSUPPORTED_CHARACTER_IN_DB: &str = "DB resource name or field contains character unsupported in GraphQL SDL (schema definition language). Supported characters are limited to `[0-9a-zA-Z_]` in all three `fieldsOfConcern`. Review each field within the `problemResources` records. Solutions would include updating the DDL to a name that is supported of omitting the resource from this service via a startup config";

pub const BAD_CONFIG_COMPLEX_RESOURCE: &str = "one of the resources provided for a complexResource does not exist. Make sure both are reflected in the DB as tables, views or materialized views. They must exist at boot so this system can auto generate the appropriate JOI validators -- which drive all of the REST & GraphQL interfaces (and auto documentation)";

pub const BAD_GRPC_BIND: &str = "gRPC Service not bound to ports";
pub const INVALID_GRAPHQL_SCHEMA: &str = "the GraphQL schema generated from the database could not be parsed. The generated SDL and the parse error are in the fatal log entry.";

pub const REFUSED_UNKEYED_WRITE: &str =
    "refusing to build an update/delete without key conditions: it would apply to every row";

pub const SOFT_DELETE_REMOVED: &str = "ENABLE_HARD_DELETE=false (soft delete) was removed in 2.0: DELETE always removes records. To keep records, remove delete permission for the resource (resourcePermissions: permit().create().read().update()) and flag records with an update instead (e.g. PUT { active: false }). Unset ENABLE_HARD_DELETE to start.";

pub use crate::permissions::{
    PERMIT_CREATE, PERMIT_CRUD, PERMIT_DELETE, PERMIT_READ, PERMIT_UPDATE,
};

/// `NEW_LINE`: a newline plus 8 spaces, used to join generated SDL / proto
/// lines (P-190).
pub const NEW_LINE: &str = "\n        ";

pub const DEFAULT_MIGRATION_SCRIPT_NAME: &str = "migration_by_sql_dir";

/// `DEFAULT_MIGRATION_CONTENT`.
pub fn default_migration_content() -> Value {
    json!({ "up": [], "down": [] })
}

// ---- not exported by Node, used across the port

/// `metadata.appShortName || "service-engine-app"` (P-011).
pub const DEFAULT_APP_NAME: &str = "service-engine-app";

#[cfg(test)]
mod tests;
