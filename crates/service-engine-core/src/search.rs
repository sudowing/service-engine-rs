//! `field.operation=value` search parsing (`searchQueryParser` and its
//! helpers, `src/utils.ts:274-459`, PARITY §6.1-6.3).
//!
//! Order (P-112): Node parses the entries concurrently, but with Joi 18 on
//! Node 26 every entry settles after the same number of microtask ticks, so
//! the result is deterministic: arg-count errors (pushed synchronously)
//! come first in entry order, then each entry's validation/lookup error and
//! its component, in entry order. Checked against the real parser on
//! 20,000 random queries and pinned by the `searchQueryParser` goldens.

use indexmap::IndexMap;

use crate::constants::{COMMA, DEFINED_ARG_LENGTHS, EQUAL, NOT_NULL, NULL, SUPPORTED_OPERATIONS};
use crate::js::{JsThrow, is_nullish, js_trim, split, to_js_string, truthy};
use crate::typecast::typecast_fn;
use crate::validation::{Marker, ResourceValidator, SchemaKind};
use crate::value::JsValue;

/// `ISearchQueryComponent`: `{ field, rawValue, operation, type, value }`.
/// Echoed in debug output (`serviceResponse.result.query`). `type` is
/// omitted for unknown fields and `value` when validation produced none
/// (JS `undefined`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchComponent {
    pub field: String,
    #[serde(default, skip_serializing_if = "JsValue::is_undefined")]
    pub raw_value: JsValue,
    pub operation: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub field_type: Option<SchemaKind>,
    #[serde(default, skip_serializing_if = "JsValue::is_undefined")]
    pub value: JsValue,
}

/// `ISearchQueryError`: `{ field, error }`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchError {
    pub field: String,
    pub error: String,
}

/// `ISearchQueryResponse`: `{ errors, components }`.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct SearchParse {
    pub errors: Vec<SearchError>,
    pub components: Vec<SearchComponent>,
}

/// `IFieldAndOperation`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldAndOperation {
    pub field: String,
    pub operation: String,
}

/// `parseFieldAndOperation(key)` (P-100): `key.split(".")`, first two
/// segments; a missing or empty operation is `equal`.
pub fn parse_field_and_operation(key: &str) -> FieldAndOperation {
    let mut parts = key.split('.');
    let field = parts.next().unwrap_or_default().to_owned();
    let operation = match parts.next() {
        Some(op) if !op.is_empty() => op.to_owned(),
        _ => EQUAL.to_owned(),
    };
    FieldAndOperation { field, operation }
}

/// `errorMessageInvalidValue(field, message)`.
pub fn error_message_invalid_value(field: &str, message: &str) -> String {
    format!("'{field}': {message}")
}

/// `generateSearchQueryError({ error, field, type, operation })`: a
/// (truthy) validation error, else an unknown field, else an unsupported
/// operation (P-109).
pub fn generate_search_query_error(
    error: Option<&str>,
    field: &str,
    field_type: Option<SchemaKind>,
    operation: &str,
) -> String {
    match error {
        Some(e) if !e.is_empty() => error_message_invalid_value(field, e),
        _ if field_type.is_none() => {
            format!("'{field}' is not a supported property on this resource")
        }
        _ => format!("'{operation}' operation not supported"),
    }
}

fn defined_arg_length(operation: &str) -> Option<usize> {
    DEFINED_ARG_LENGTHS
        .iter()
        .find(|(op, _)| *op == operation)
        .map(|(_, n)| *n)
}

/// `badArgsLengthError(operation, values)`.
pub fn bad_args_length_error(operation: &str, count: usize) -> String {
    let required = defined_arg_length(operation).map_or("undefined".to_owned(), |n| n.to_string());
    format!("'{operation}' operation requires {required} args. {count} were provided.")
}

/// `defineValidationErrorMessage(field)(message, i)`.
pub fn define_validation_error_message(field: &str, message: &str, i: usize) -> String {
    format!("'{field}' argument #{i}: {message}")
}

/// `validArgsforOperation(operation, values)` (P-102).
pub fn valid_args_for_operation(operation: &str, count: usize) -> bool {
    defined_arg_length(operation).is_none_or(|n| n == count)
}

/// `supportMultipleValues(operation)` (P-101).
pub fn support_multiple_values(operation: &str) -> bool {
    SUPPORTED_OPERATIONS
        .iter()
        .any(|(op, multi)| *op == operation && *multi)
}

/// `supportedOperation(operation)` (P-101).
pub fn supported_operation(operation: &str) -> bool {
    SUPPORTED_OPERATIONS.iter().any(|(op, _)| *op == operation)
}

/// `searchQueryParser(validator, query, apiType, separator)` (P-104..P-112,
/// P9, P12).
///
/// `query` is iterated in JS enumeration order. A multi-value operation takes
/// an array (GraphQL / gRPC: each element is one value) or text (REST: split
/// on the separator). Errors and components settled before Node's first
/// `await` (geo operator on a non-geometry column, empty list items,
/// arg-count errors; `null` / `not_null` components) come first, in entry
/// order. The `Result` is kept for API stability: the parser no longer
/// throws.
pub fn search_query_parser(
    validator: &ResourceValidator,
    query: &IndexMap<String, JsValue>,
    separator: Option<&str>,
) -> Result<SearchParse, JsThrow> {
    let sep = separator.filter(|s| !s.is_empty()).unwrap_or(COMMA);
    let mut sync_errors = Vec::new();
    let mut sync_components = Vec::new();
    let mut errors = Vec::new();
    let mut components = Vec::new();

    for (key, raw_value) in JsValue::ordered_entries(query) {
        let FieldAndOperation { field, operation } = parse_field_and_operation(key);
        let schema = validator.get(&field);
        let field_type = schema.map(|s| s.kind);
        let typecast = typecast_fn(field_type);
        let component = |value: JsValue| SearchComponent {
            field: field.clone(),
            raw_value: raw_value.clone(),
            operation: operation.clone(),
            field_type,
            value,
        };

        if let Some(schema) = schema {
            // geo operators need a geometry column (they used to crash with a 500)
            if operation.starts_with("geo_") && !schema.has(Marker::GeoQuery) {
                sync_errors.push(SearchError {
                    field: field.clone(),
                    error: format!(
                        "'{operation}' operation not supported on '{field}' (not a geometry column)"
                    ),
                });
                continue;
            }
            // null / not_null take no value
            if operation == NULL || operation == NOT_NULL {
                sync_components.push(component(JsValue::Undefined));
                continue;
            }
        }

        match schema {
            Some(schema) if support_multiple_values(&operation) => {
                // typed arrays (GraphQL / gRPC) are already a list; text
                // (REST) is split on the separator
                let items: Vec<JsValue> = match raw_value {
                    JsValue::Array(items) => items.clone(),
                    other => split(&to_js_string(other), sep)
                        .into_iter()
                        .map(JsValue::String)
                        .collect(),
                };
                // an empty item (`1,,2`, or a range missing a bound) used to
                // become 0 for numbers and '' for strings
                if items
                    .iter()
                    .any(|item| is_nullish(item) || js_trim(&to_js_string(item)).is_empty())
                {
                    sync_errors.push(SearchError {
                        field: field.clone(),
                        error: format!("'{field}': '{operation}' values can't be empty"),
                    });
                    continue;
                }
                let values: Vec<JsValue> = items.iter().map(|v| typecast.apply(v)).collect();
                if !valid_args_for_operation(&operation, values.len()) {
                    sync_errors.push(SearchError {
                        field: field.clone(),
                        error: bad_args_length_error(&operation, values.len()),
                    });
                }
                let mut valid = Vec::new();
                let mut failed = Vec::new();
                for v in &values {
                    match schema.validate(v) {
                        Ok(value) => valid.push(value),
                        Err(e) => failed.push(e.original),
                    }
                }
                let error = failed
                    .iter()
                    .enumerate()
                    .map(|(i, original)| {
                        define_validation_error_message(&field, &to_js_string(original), i)
                    })
                    .collect::<Vec<_>>()
                    .join(COMMA);
                if !error.is_empty() {
                    errors.push(SearchError {
                        field: field.clone(),
                        error,
                    });
                }
                components.push(component(JsValue::Array(valid)));
            }
            _ => {
                // an unknown field resolves to `{}`; a failed validation
                // leaves `value` undefined and reports `_original`
                let (value, error) = match schema {
                    Some(schema) => match schema.validate(&typecast.apply(raw_value)) {
                        Ok(value) => (value, None),
                        Err(e) => (JsValue::Undefined, Some(e.original)),
                    },
                    None => (JsValue::Object(IndexMap::new()), None),
                };
                let error_text = error.as_ref().filter(|e| truthy(e)).map(to_js_string);
                if error_text.is_some() || field_type.is_none() || !supported_operation(&operation)
                {
                    errors.push(SearchError {
                        field: field.clone(),
                        error: generate_search_query_error(
                            error_text.as_deref(),
                            &field,
                            field_type,
                            &operation,
                        ),
                    });
                }
                components.push(component(value));
            }
        }
    }

    sync_errors.extend(errors);
    sync_components.extend(components);
    Ok(SearchParse {
        errors: sync_errors,
        components: sync_components,
    })
}
