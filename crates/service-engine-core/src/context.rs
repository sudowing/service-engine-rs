//! Query context (`|fields`, `|orderBy`, ...): `queryContextParser`,
//! `contextTransformer`, `normalizeContextAliases`, `removeContextKeys`
//! (`src/utils.ts:361-517,614-620,768-780`, PARITY §6.4). Pinned by the
//! `queryContextParser`, `contextTransformer` and `normalizeContextAliases`
//! goldens in `parity/fixtures/utils.json`.

use indexmap::IndexMap;

use crate::constants::{
    ASC, COLON, COMMA, CONTEXT_KEY_ALIASES, DESC, DISTINCT, FIELDS, LEGACY_SEPARATOR_KEY, LIMIT,
    NOTWHERE, ORDERBY, PAGE, SEPARATOR, search_query_context,
};
use crate::js::{
    JsThrow, array_join, get_property, is_nullish, split, to_js_string, to_number, truthy,
};
use crate::resource::ApiType;
use crate::search::SearchError;
use crate::typecast::cast_boolean;
use crate::validation::ResourceValidator;
use crate::value::{JsValue, js_number_to_string};

pub type Context = IndexMap<String, JsValue>;

/// `SEARCH_QUERY_CONTEXT` defaults, in Node key order (P-114).
pub fn default_context() -> Context {
    search_query_context()
}

/// `normalizeContextAliases(context)` (P-115): `seperator` becomes
/// `separator` unless that is already set (not `undefined`); the legacy
/// key is removed. Returns a new map.
pub fn normalize_context_aliases(context: &Context) -> Context {
    let mut normalized = context.clone();
    for (legacy, canonical) in CONTEXT_KEY_ALIASES {
        if let Some(value) = normalized.get(*legacy).cloned() {
            if normalized.get(*canonical).is_none_or(JsValue::is_undefined) {
                normalized.insert((*canonical).to_owned(), value);
            }
            normalized.shift_remove(*legacy);
        }
    }
    normalized
}

/// `contextTransformer(attribute, input)` (P-116): REST string values to
/// context values.
pub fn context_transformer(attribute: &str, input: &JsValue) -> Result<JsValue, JsThrow> {
    Ok(match attribute {
        SEPARATOR | LEGACY_SEPARATOR_KEY => {
            if is_nullish(input) {
                return Err(JsThrow::cannot_read(input, "toString"));
            }
            JsValue::String(to_js_string(input))
        }
        // a repeated REST key (`|fields=a&|fields=b`) arrives as an array:
        // lists combine (P12)
        FIELDS => JsValue::Array(
            split(&flat_join(input), COMMA)
                .into_iter()
                .map(JsValue::String)
                .collect(),
        ),
        ORDERBY => JsValue::Array(
            split(&flat_join(input), COMMA)
                .into_iter()
                .map(|field_and_direction| {
                    let mut parts = split(&field_and_direction, COLON).into_iter();
                    let column = parts.next().unwrap_or_default();
                    // `desc` / `DESC`; anything but asc / desc is rejected by
                    // the context parser (P12)
                    let order = match parts.next() {
                        Some(d) if !d.is_empty() => d.to_lowercase(),
                        _ => ASC.to_owned(),
                    };
                    JsValue::Object(IndexMap::from([
                        ("column".to_owned(), JsValue::String(column)),
                        ("order".to_owned(), JsValue::String(order)),
                    ]))
                })
                .collect(),
        ),
        DISTINCT => JsValue::Bool(cast_boolean(input)),
        PAGE | LIMIT => JsValue::Number(to_number(input)),
        // castBoolean is inverted: notWhere defaults to the opposite
        NOTWHERE => JsValue::Bool(!cast_boolean(input)),
        _ => JsValue::Bool(false),
    })
}

/// `[input].flat().join(",")`: an array's elements (or the value itself)
/// joined; `null` / `undefined` become `""`.
fn flat_join(input: &JsValue) -> String {
    match input {
        JsValue::Array(items) => array_join(items, COMMA),
        other => array_join(std::slice::from_ref(other), COMMA),
    }
}

/// `paginationError(key, received, pageLimit)` (P8): the 400 message for an
/// invalid `page` or `limit`, naming the rule, the value as sent
/// (JSON-encoded) and, for `limit`, the cap.
pub fn pagination_error(key: &str, received: &JsValue, page_limit: Option<f64>) -> String {
    let received = received
        .to_json_string()
        .unwrap_or_else(|| "undefined".to_owned());
    let rule = if key == LIMIT {
        match page_limit.filter(|n| *n != 0.0 && !n.is_nan()) {
            Some(n) => {
                let n = js_number_to_string(n);
                format!("Values above {n} are capped at {n}.")
            }
            None => "Values above the service's page limit are capped.".to_owned(),
        }
    } else {
        "Pages start at 1.".to_owned()
    };
    format!("'{key}' must be a whole number of 1 or more (received {received}). {rule}")
}

/// `TypeError` of destructuring `({ prop })` from `null` / `undefined`.
fn destructure_error(item: &JsValue, prop: &str) -> JsThrow {
    JsThrow(format!(
        "Cannot destructure property '{prop}' of '{}' as it is {}.",
        if matches!(item, JsValue::Null) {
            "object null"
        } else {
            "undefined"
        },
        to_js_string(item)
    ))
}

/// The `'column:order'` entries of an `orderBy` value whose direction is
/// neither `asc` nor `desc` (P12).
fn bad_directions(value: &JsValue) -> Result<Vec<String>, JsThrow> {
    let JsValue::Array(items) = value else {
        return Err(JsThrow::bad_call(value, "value", "filter"));
    };
    let mut bad = Vec::new();
    for item in items {
        if is_nullish(item) {
            return Err(destructure_error(item, "order"));
        }
        let order = get_property(item, "order")?;
        if !matches!(&order, JsValue::String(o) if o == ASC || o == DESC) {
            let column = get_property(item, "column")?;
            bad.push(format!(
                "'{}:{}'",
                to_js_string(&column),
                to_js_string(&order)
            ));
        }
    }
    Ok(bad)
}

/// The column names a `fields` / `orderBy` value refers to.
pub(crate) fn context_columns(key: &str, value: &JsValue) -> Result<Vec<JsValue>, JsThrow> {
    let list = match (key, value) {
        (FIELDS, JsValue::Array(items)) => items.clone(),
        (FIELDS, other) => return Err(JsThrow::bad_call(other, "values", "filter")),
        (_, JsValue::Array(items)) => items
            .iter()
            .map(|item| match item {
                // `({ column }) => column`
                JsValue::Undefined | JsValue::Null => Err(destructure_error(item, "column")),
                other => get_property(other, "column"),
            })
            .collect::<Result<_, _>>()?,
        (_, other) => return Err(JsThrow::bad_call(other, "value", "map")),
    };
    Ok(list)
}

/// `queryContextParser(validator, query, apiType, redactedFields, pageLimit)`
/// (P-114..P-117, P4, P5, P8, P12): the context with defaults, and errors for
/// unknown `fields`/`orderBy` columns. Only REST values are transformed;
/// GraphQL and gRPC values are used as given. Columns are looked up in
/// `_ids`. Redacted fields are never rendered, so `fields` can't select them
/// (the same error as an unknown column); they stay usable in `orderBy`.
///
/// A key sent as `undefined` / `null` is absent. A REST key sent twice (an
/// array) combines for `fields` / `orderBy` and is an error otherwise.
/// `page` / `limit` must be whole numbers of 1 or more on every interface
/// (`page_limit` only words the `limit` error; the cap is applied by the
/// caller). An `orderBy` direction must be `asc` or `desc`.
pub fn query_context_parser(
    validator: &ResourceValidator,
    query: &Context,
    api_type: ApiType,
    redacted_fields: &[String],
    page_limit: Option<f64>,
) -> Result<(Vec<SearchError>, Context), JsThrow> {
    let mut errors = Vec::new();
    let query = normalize_context_aliases(query);
    let mut context = default_context();

    if let Some(separator) = query.get(SEPARATOR).filter(|v| truthy(v)) {
        context.insert(SEPARATOR.to_owned(), separator.clone());
    }

    for (key, raw_value) in JsValue::ordered_entries(&query) {
        // a key sent without a value (`undefined` / `null`) is the same as absent
        if is_nullish(raw_value) || !context.contains_key(key) {
            continue;
        }
        // a REST key sent twice arrives as an array: lists combine,
        // single values are ambiguous
        if api_type == ApiType::Rest
            && matches!(raw_value, JsValue::Array(_))
            && key != FIELDS
            && key != ORDERBY
        {
            errors.push(SearchError {
                field: key.clone(),
                error: format!("'{key}' was sent more than once; it takes a single value"),
            });
            continue;
        }
        let value = if api_type == ApiType::Rest {
            context_transformer(key, raw_value)?
        } else {
            raw_value.clone()
        };
        // pagination is strict: a whole number of 1 or more, on every
        // interface; a limit above the maximum is capped by the caller
        if key == PAGE || key == LIMIT {
            let number = to_number(&value);
            if number.is_finite() && number.trunc() == number && number >= 1.0 {
                context.insert(key.clone(), JsValue::Number(number));
            } else {
                errors.push(SearchError {
                    field: key.clone(),
                    error: pagination_error(key, raw_value, page_limit),
                });
            }
            continue;
        }
        if key == ORDERBY {
            let bad = bad_directions(&value)?;
            if !bad.is_empty() {
                errors.push(SearchError {
                    field: key.clone(),
                    error: format!(
                        "'orderBy' direction must be 'asc' or 'desc' (received {})",
                        bad.join(", ")
                    ),
                });
                continue;
            }
        }
        if key == FIELDS || key == ORDERBY {
            let unsupported: Vec<JsValue> = context_columns(key, &value)?
                .into_iter()
                .filter(|column| match column {
                    JsValue::String(name) => {
                        (key == FIELDS && redacted_fields.contains(name))
                            || validator.get(name).is_none()
                    }
                    _ => true,
                })
                .collect();
            if unsupported.is_empty() {
                context.insert(key.clone(), value);
            } else {
                errors.push(SearchError {
                    field: key.clone(),
                    error: format!(
                        "'{key}' in context does not support submitted fields: {}",
                        array_join(&unsupported, ", ")
                    ),
                });
            }
        } else {
            context.insert(key.clone(), value);
        }
    }
    Ok((errors, context))
}

/// `removeContextKeys(context, payload)`: the payload without the
/// context's keys.
pub fn remove_context_keys(
    context: &Context,
    payload: &IndexMap<String, JsValue>,
) -> IndexMap<String, JsValue> {
    let mut out = payload.clone();
    for key in context.keys() {
        out.shift_remove(key);
    }
    out
}
