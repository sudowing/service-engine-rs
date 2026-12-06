//! Payload helpers shared by the interfaces (`src/utils.ts:741-827,
//! 1149-1157, 1337-1369`): key-prefix separation for complex resources,
//! `stringValues`, `gqlParsePayload`. Pinned by the `gqlParsePayload` and
//! `stringValues` goldens in `parity/fixtures/utils.json`.

use indexmap::IndexMap;

use crate::constants::COMMA;
use crate::js::{JsThrow, array_join, drop_first_unit, get_property, object_entries, truthy};
use crate::value::JsValue;

pub type Payload = IndexMap<String, JsValue>;

/// `separateByKeyPrefix(payload, prefix)` -> `(with prefix, rest)`. Keys
/// starting with `prefix` lose their **first character** (one UTF-16 code
/// unit, whatever the prefix length). Keys are visited in JS order.
pub fn separate_by_key_prefix(payload: &Payload, prefix: &str) -> (Payload, Payload) {
    let mut with_prefix = Payload::new();
    let mut without_prefix = Payload::new();
    for (key, value) in JsValue::ordered_entries(payload) {
        if key.starts_with(prefix) {
            with_prefix.insert(drop_first_unit(key), value.clone());
        } else {
            without_prefix.insert(key.clone(), value.clone());
        }
    }
    (with_prefix, without_prefix)
}

/// The REST payload split `callComplexResource` performs when no
/// subpayload is given (P-160): `>x` keys -> subresource payload, `]x` keys
/// -> subresource context, the rest -> top payload.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComplexPayload {
    pub sub_payload: Payload,
    pub sub_context: Payload,
    pub top_payload: Payload,
}

pub fn split_complex_payload(payload: &Payload) -> ComplexPayload {
    let (sub_payload, rest) = separate_by_key_prefix(payload, ">");
    let (sub_context, top_payload) = separate_by_key_prefix(&rest, "]");
    ComplexPayload {
        sub_payload,
        sub_context,
        top_payload,
    }
}

/// `stringValues(sep)(obj)` (P-161): array values joined with the
/// separator (`sep || ","`); `obj || {}`.
pub fn string_values(payload: &JsValue, separator: Option<&str>) -> Result<Payload, JsThrow> {
    let sep = separator.filter(|s| !s.is_empty()).unwrap_or(COMMA);
    let entries = if truthy(payload) {
        object_entries(payload)?
    } else {
        Vec::new()
    };
    Ok(entries
        .into_iter()
        .map(|(key, value)| match value {
            JsValue::Array(items) => (key, JsValue::String(array_join(&items, sep))),
            other => (key, other),
        })
        .collect())
}

/// `parseGraphQLInput(field, op, value, separator)` (P-188, P9): one GraphQL
/// / gRPC search input as a `field.op` entry. List values stay typed arrays
/// (each element is one value, whatever characters it holds), and a polygon
/// is its one WKT string. The separator is no longer used (kept for the
/// Node signature).
pub fn parse_graphql_input(
    field: &str,
    op: &str,
    value: &JsValue,
    _separator: &str,
) -> Result<(String, JsValue), JsThrow> {
    if op == "geo" {
        let mut parts = field.split('_');
        let geo_op = parts.next().unwrap_or_default();
        let column = parts.collect::<Vec<_>>().join("_");
        let key = format!("{column}.geo_{geo_op}");
        let props: &[&str] = match geo_op {
            // one WKT string (a single-value operation)
            "polygon" => return Ok((key, value.clone())),
            "radius" => &["long", "lat", "meters"],
            _ => &["xMin", "yMin", "xMax", "yMax"],
        };
        let geo_value = props
            .iter()
            .map(|p| get_property(value, p))
            .collect::<Result<_, _>>()?;
        return Ok((key, JsValue::Array(geo_value)));
    }
    let key = format!("{field}.{op}");
    match op {
        // GraphQL sends { min, max }; gRPC's generated proto sends [min, max]
        "not_range" | "range" => match value {
            JsValue::Array(_) => Ok((key, value.clone())),
            other => Ok((
                key,
                JsValue::Array(vec![
                    get_property(other, "min")?,
                    get_property(other, "max")?,
                ]),
            )),
        },
        // `in` / `not_in` are kept as given (P9)
        _ => Ok((key, value.clone())),
    }
}

/// `gqlParsePayload(userQuery, separator)` (P-188): `op -> field -> value`
/// to REST `field.op` keys.
pub fn gql_parse_payload(input: &JsValue, separator: Option<&str>) -> Result<Payload, JsThrow> {
    let sep = separator.filter(|s| !s.is_empty()).unwrap_or(COMMA);
    let mut out = Payload::new();
    for (op, values) in object_entries(input)? {
        for (field, value) in object_entries(&values)? {
            let (key, value) = parse_graphql_input(&field, &op, &value, sep)?;
            out.insert(key, value);
        }
    }
    Ok(out)
}
