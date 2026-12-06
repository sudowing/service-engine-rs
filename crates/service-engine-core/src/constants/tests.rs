//! `src/tests/const.spec.ts` only asserts the module exists; these tests pin
//! every export of the Node build's `lib/const.js` instead, using the golden
//! `parity/fixtures/constants.json` (`parity/tools/gen-core-goldens.mjs`).

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::validation::Marker;
use crate::value::JsValue;

fn golden() -> serde_json::Map<String, Value> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../parity/fixtures/constants.json");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).expect("constants.json")
}

fn s(v: &str) -> Value {
    json!({ "kind": "string", "value": v })
}
fn n(v: f64) -> Value {
    json!({ "kind": "number", "value": crate::value::js_number_json(v) })
}
fn pairs_object<V: Into<Value> + Clone>(entries: &[(&str, V)]) -> Value {
    let list: Vec<Value> = entries
        .iter()
        .map(|(k, v)| json!([k, v.clone().into()]))
        .collect();
    json!({ "kind": "object", "value": list })
}
fn js_object(map: &IndexMap<String, JsValue>) -> Value {
    let list: Vec<Value> = map
        .iter()
        .map(|(k, v)| match v {
            JsValue::Undefined => json!([k, { "$undefined": true }]),
            JsValue::String(x) => json!([k, x]),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    json!({ "kind": "object", "value": list })
}
fn json_object(v: Value) -> Value {
    let list: Vec<Value> = v
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, x)| json!([k, x]))
        .collect();
    json!({ "kind": "object", "value": list })
}
fn symbols(markers: [Marker; 2]) -> Value {
    let list: Vec<String> = markers
        .iter()
        .map(|m| format!("Symbol({})", m.description()))
        .collect();
    json!({ "kind": "array", "value": list })
}

/// Every Node export, described the way the golden describes it.
fn rust_exports() -> IndexMap<&'static str, Value> {
    let mut m: IndexMap<&'static str, Value> = IndexMap::new();
    for (name, value) in [
        ("ASC", ASC),
        ("BAD_CONFIG_COMPLEX_RESOURCE", BAD_CONFIG_COMPLEX_RESOURCE),
        ("BAD_GRPC_BIND", BAD_GRPC_BIND),
        ("BIT", BIT),
        ("BOOLEAN", BOOLEAN),
        ("CHILDREN", CHILDREN),
        ("COLON", COLON),
        ("COMMA", COMMA),
        ("COMPLEX_RESOLVER_SEPARATOR", COMPLEX_RESOLVER_SEPARATOR),
        ("CONTEXT_ERRORS", CONTEXT_ERRORS),
        ("CREATE", CREATE),
        ("DB_CALL_FAILED", DB_CALL_FAILED),
        ("DEBUG", DEBUG),
        (
            "DEFAULT_MIGRATION_SCRIPT_NAME",
            DEFAULT_MIGRATION_SCRIPT_NAME,
        ),
        ("DELETE", DELETE),
        ("DESC", DESC),
        ("DISTINCT", DISTINCT),
        ("DOT", DOT),
        ("EMPTY_STRING", EMPTY_STRING),
        ("EQUAL", EQUAL),
        ("FIELDS", FIELDS),
        ("GEOMETRY", GEOMETRY),
        ("GEOMETRYCOLLECTION", GEOMETRYCOLLECTION),
        ("GEO_BBOX", GEO_BBOX),
        ("GEO_POLYGON", GEO_POLYGON),
        ("GEO_RADIUS", GEO_RADIUS),
        ("GET", GET),
        ("HEADER_COUNT", HEADER_COUNT),
        ("HEADER_GET_COUNT", HEADER_GET_COUNT),
        ("HEADER_GET_SQL", HEADER_GET_SQL),
        ("HEADER_REQUEST_ID", HEADER_REQUEST_ID),
        ("HEADER_SERVED_BY", HEADER_SERVED_BY),
        ("HEADER_SQL", HEADER_SQL),
        ("HEADER_SQL_ENCODING", HEADER_SQL_ENCODING),
        ("IN", IN),
        ("INT", INT),
        ("INVALID_GRAPHQL_SCHEMA", INVALID_GRAPHQL_SCHEMA),
        ("INTEGER", INTEGER),
        ("JSON", JSON),
        ("JSONB", JSONB),
        ("LIMIT", LIMIT),
        ("LINESTRING", LINESTRING),
        ("MEDIUMINT", MEDIUMINT),
        ("MULTILINESTRING", MULTILINESTRING),
        ("MULTIPOINT", MULTIPOINT),
        ("MULTIPOLYGON", MULTIPOLYGON),
        ("NEW_LINE", NEW_LINE),
        ("NOTWHERE", NOTWHERE),
        ("NOT_IN", NOT_IN),
        ("NOT_NULL", NOT_NULL),
        ("NOT_RANGE", NOT_RANGE),
        ("NULL", NULL),
        ("NUMBER", NUMBER),
        ("ORDERBY", ORDERBY),
        ("PAGE", PAGE),
        ("PATCH", PATCH),
        ("PIPE", PIPE),
        ("PIPE_SEPARATOR", PIPE_SEPARATOR),
        ("POINT", POINT),
        ("POLYGON", POLYGON),
        ("POST", POST),
        ("PUT", PUT),
        ("QUOTED_VALUE", QUOTED_VALUE),
        ("RANGE", RANGE),
        ("READ", READ),
        ("REFUSED_UNKEYED_WRITE", REFUSED_UNKEYED_WRITE),
        ("RESOURCE_CALL", RESOURCE_CALL),
        ("RESOURCE_RESPONSE", RESOURCE_RESPONSE),
        ("SEARCH", SEARCH),
        ("SEPARATOR", SEPARATOR),
        ("SEPERATOR", LEGACY_SEPARATOR_KEY),
        ("SERVICE", SERVICE),
        ("SMALLINT", SMALLINT),
        ("SOFT_DELETE_REMOVED", SOFT_DELETE_REMOVED),
        ("STARTUP_FAILED", STARTUP_FAILED),
        ("STRING", STRING),
        ("SUBQUERY", SUBQUERY),
        ("TINYINT", TINYINT),
        ("UNDERSCORE_BYKEY", UNDERSCORE_BYKEY),
        ("UNDERSCORE_IDS", UNDERSCORE_IDS),
        ("UNDERSCORE_INNER", UNDERSCORE_INNER),
        (
            "UNIQUE_RECORD_NOT_FOUND_WITH_KEYS",
            UNIQUE_RECORD_NOT_FOUND_WITH_KEYS,
        ),
        ("UNSUPPORTED_CHARACTER_IN_DB", UNSUPPORTED_CHARACTER_IN_DB),
        ("UPDATE", UPDATE),
        ("URL_ROOT_SERVICE", URL_ROOT_SERVICE),
        ("VALIDATION_ERROR", VALIDATION_ERROR),
        ("YEAR", YEAR),
    ] {
        m.insert(name, s(value));
    }
    for (name, value) in [
        ("DEFAULT_GRPC_PORT", f64::from(DEFAULT_GRPC_PORT)),
        ("DEFAULT_PAGINATION_LIMIT", DEFAULT_PAGINATION_LIMIT),
        ("DEFAULT_REST_PORT", f64::from(DEFAULT_REST_PORT)),
        (
            "METERS_PER_DEGREE_LATITUDE_MIN",
            METERS_PER_DEGREE_LATITUDE_MIN,
        ),
        (
            "METERS_PER_DEGREE_LONGITUDE_EQUATOR",
            METERS_PER_DEGREE_LONGITUDE_EQUATOR,
        ),
        ("PERMIT_CREATE", f64::from(PERMIT_CREATE)),
        ("PERMIT_CRUD", f64::from(PERMIT_CRUD)),
        ("PERMIT_DELETE", f64::from(PERMIT_DELETE)),
        ("PERMIT_READ", f64::from(PERMIT_READ)),
        ("PERMIT_UPDATE", f64::from(PERMIT_UPDATE)),
        ("SRID", SRID as f64),
        ("SRID_WGS84", SRID_WGS84 as f64),
    ] {
        m.insert(name, n(value));
    }
    // the golden was generated without APP_VERSION / npm_package_version
    m.insert("SERVICE_VERSION", s(FALLBACK_SERVICE_VERSION));

    m.insert(
        "BASIC_QUERY_OPERATIONS",
        json!({ "kind": "map", "value": BASIC_QUERY_OPERATIONS }),
    );
    m.insert("CONTEXT_KEY_ALIASES", pairs_object(CONTEXT_KEY_ALIASES));
    m.insert("SUPPORTED_OPERATIONS", pairs_object(SUPPORTED_OPERATIONS));
    m.insert(
        "DEFAULT_READINESS",
        pairs_object(&[
            ("timeoutMs", DEFAULT_READINESS.timeout_ms),
            ("warnAfterMs", DEFAULT_READINESS.warn_after_ms),
            ("cacheMs", DEFAULT_READINESS.cache_ms),
        ]),
    );
    let lengths: Vec<(&str, Value)> = DEFINED_ARG_LENGTHS
        .iter()
        .map(|(k, v)| (*k, crate::value::js_number_json(*v as f64)))
        .collect();
    m.insert("DEFINED_ARG_LENGTHS", pairs_object(&lengths));
    m.insert("SEARCH_QUERY_CONTEXT", js_object(&search_query_context()));
    m.insert(
        "SEARCH_SUBQUERY_CONTEXT",
        js_object(&search_subquery_context()),
    );
    m.insert(
        "SEARCH_QUERY_CONTEXT_DESCRIPTION",
        pairs_object(SEARCH_QUERY_CONTEXT_DESCRIPTION),
    );
    m.insert(
        "SERVICE_RESOURCE_NOT_FOUND_BODY",
        json_object(service_resource_not_found_body()),
    );
    m.insert(
        "NON_RETURNING_SUCCESS_RESPONSE",
        json_object(non_returning_response(true)),
    );
    m.insert(
        "NON_RETURNING_FAILURE_RESPONSE",
        json_object(non_returning_response(false)),
    );
    m.insert(
        "DEFAULT_MIGRATION_CONTENT",
        json_object(default_migration_content()),
    );
    m.insert("REQUIRED_FLAG", pairs_object(&[REQUIRED_FLAG]));
    m.insert(
        "FALSEY_STRING_VALUES",
        json!({ "kind": "array", "value": FALSEY_STRING_VALUES }),
    );
    m.insert(
        "REGEX_CHAR",
        json!({ "kind": "regexp", "value": { "source": REGEX_CHAR_SOURCE, "flags": "" } }),
    );
    m.insert(
        "REGEX_NON_DIGIT",
        json!({ "kind": "regexp", "value": { "source": REGEX_NON_DIGIT_SOURCE, "flags": "g" } }),
    );
    for (name, markers) in [
        ("SYMBOLS_GEO_POINT", SYMBOLS_GEO_POINT),
        ("SYMBOLS_GEO_LINE", SYMBOLS_GEO_LINE),
        ("SYMBOLS_GEO_LSEG", SYMBOLS_GEO_LSEG),
        ("SYMBOLS_GEO_BOX", SYMBOLS_GEO_BOX),
        ("SYMBOLS_GEO_PATH", SYMBOLS_GEO_PATH),
        ("SYMBOLS_GEO_POLYGON", SYMBOLS_GEO_POLYGON),
        ("SYMBOLS_GEO_CIRCLE", SYMBOLS_GEO_CIRCLE),
    ] {
        m.insert(name, symbols(markers));
    }
    for marker in Marker::ALL {
        m.insert(
            marker.export_name(),
            json!({ "kind": "symbol", "value": marker.description() }),
        );
    }
    m
}

/// Deprecated Node aliases deliberately left out of the Rust API (P-007).
const NOT_PORTED: &[&str] = &["COMPLEX_RESOLVER_SEPERATOR", "DD_BASE", "PIPE_SEPERATOR"];

#[test]
fn every_node_export_matches_the_golden() {
    let golden = golden();
    let rust = rust_exports();
    let mut problems = Vec::new();
    for (name, expected) in &golden {
        match rust.get(name.as_str()) {
            None if NOT_PORTED.contains(&name.as_str()) => {}
            None => problems.push(format!("{name}: not ported")),
            Some(actual) if actual != expected => {
                problems.push(format!("{name}: expected {expected} got {actual}"))
            }
            Some(_) => {}
        }
    }
    for name in rust.keys() {
        if !golden.contains_key(*name) {
            problems.push(format!("{name}: not a Node export"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn regex_char_extracts_the_length() {
    let caps = REGEX_CHAR.captures("character varying(255)").unwrap();
    assert_eq!(&caps["len"], "255");
    assert!(REGEX_CHAR.captures("text").is_none());
    assert_eq!(
        REGEX_NON_DIGIT.replace_all("2024-01-02T03:04:05.000Z", ""),
        "20240102030405000"
    );
}

#[test]
fn lookups() {
    assert_eq!(basic_query_operation("not"), Some("<>"));
    assert_eq!(basic_query_operation("in"), None);
    assert_eq!(
        search_query_context_description("page"),
        Some("pagination page")
    );
}
