//! Joi 18 scalar and object rules, as `lib/types/{string,number,boolean,
//! keys}.js` and `lib/validator.js` apply them with `convert: true` and
//! `abortEarly: true`. Order: coerce, presence, base type, rules. A
//! coercion or base error aborts at once. Pinned by the `joiScalar` goldens.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;

use super::{ErrorDetail, Label, PathSegment, ResourceValidator, Schema, SchemaKind};
use crate::js::{is_js_whitespace, js_trim, object_entries, string_to_number, utf16_len};
use crate::value::{JsValue, js_number_to_string};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn detail(
    code: &str,
    label: &Label,
    value: &JsValue,
    locals: IndexMap<String, JsValue>,
) -> Box<ErrorDetail> {
    let text = label.text();
    let quoted = format!("\"{text}\"");
    let message = match code {
        "any.required" => format!("{quoted} is required"),
        "string.base" => format!("{quoted} must be a string"),
        "string.empty" => format!("{quoted} is not allowed to be empty"),
        "string.max" => format!(
            "{quoted} length must be less than or equal to {} characters long",
            crate::js::to_js_string(locals.get("limit").unwrap_or(&JsValue::Undefined))
        ),
        "number.base" => format!("{quoted} must be a number"),
        "number.infinity" => format!("{quoted} cannot be infinity"),
        "number.unsafe" => format!("{quoted} must be a safe number"),
        "number.integer" => format!("{quoted} must be an integer"),
        "boolean.base" => format!("{quoted} must be a boolean"),
        "object.base" => format!("{quoted} must be of type object"),
        "object.unknown" => format!("{quoted} is not allowed"),
        "array.sparse" => format!("{quoted} must not be a sparse array item"),
        other => format!("{quoted} failed {other}"),
    };
    // Report: locals, then label, then value (unless a local named it, or
    // undefined), then key (the last path segment)
    let mut context = locals;
    context.insert("label".to_owned(), JsValue::String(text));
    if !value.is_undefined() && !context.contains_key("value") {
        context.insert("value".to_owned(), value.clone());
    }
    if let Some(key) = label.path.last() {
        context.insert("key".to_owned(), key.to_js());
    }
    Box::new(ErrorDetail {
        message,
        path: label.path.clone(),
        code: code.to_owned(),
        context,
    })
}

fn no_locals() -> IndexMap<String, JsValue> {
    IndexMap::new()
}

impl Schema {
    /// `exports.validate` for one value.
    pub(crate) fn check(
        &self,
        input: &JsValue,
        label: &Label,
    ) -> Result<JsValue, Box<ErrorDetail>> {
        // Type coercion
        let mut value = input.clone();
        match self.kind {
            SchemaKind::Number => {
                if let JsValue::String(s) = input
                    && let Some(coerced) = coerce_number(s)
                {
                    match coerced {
                        Ok(n) => value = JsValue::Number(n),
                        // the error is created before `value` is reassigned
                        Err(()) => {
                            return Err(detail("number.unsafe", label, input, no_locals()));
                        }
                    }
                }
            }
            SchemaKind::Boolean => value = self.coerce_boolean(input),
            SchemaKind::String => {}
        }

        // Presence
        if value.is_undefined() {
            return if self.required {
                Err(detail("any.required", label, &value, no_locals()))
            } else {
                Ok(value)
            };
        }

        // Base type (errors abort)
        match self.kind {
            SchemaKind::String => match &value {
                JsValue::String(s) if s.is_empty() => {
                    return Err(detail("string.empty", label, &value, no_locals()));
                }
                JsValue::String(_) => {}
                _ => return Err(detail("string.base", label, &value, no_locals())),
            },
            SchemaKind::Number => {
                let n = match &value {
                    JsValue::Number(n) if n.is_infinite() => {
                        return Err(detail("number.infinity", label, &value, no_locals()));
                    }
                    JsValue::Number(n) if !n.is_nan() => *n,
                    _ => return Err(detail("number.base", label, &value, no_locals())),
                };
                let n = if n == 0.0 { 0.0 } else { n }; // -0
                if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&n) {
                    return Err(detail(
                        "number.unsafe",
                        label,
                        &JsValue::Number(n),
                        no_locals(),
                    ));
                }
                value = JsValue::Number(n);
            }
            SchemaKind::Boolean => {
                if !matches!(value, JsValue::Bool(_)) {
                    return Err(detail("boolean.base", label, &value, no_locals()));
                }
            }
        }

        // Rules
        if let (Some(limit), JsValue::String(s)) = (self.max_length, &value)
            && utf16_len(s) > limit
        {
            let locals = IndexMap::from([
                ("limit".to_owned(), JsValue::Number(limit as f64)),
                ("value".to_owned(), value.clone()),
                ("encoding".to_owned(), JsValue::Undefined),
            ]);
            return Err(detail("string.max", label, &value, locals));
        }
        if self.integer
            && let JsValue::Number(n) = value
            && n.trunc() - n != 0.0
        {
            return Err(detail("number.integer", label, &value, no_locals()));
        }
        // `value.trim() !== "" && String(Number(value)) === value`
        if self.canonical_numbers
            && let JsValue::String(s) = &value
            && !js_trim(s).is_empty()
        {
            let n = string_to_number(s);
            if js_number_to_string(n) == *s {
                value = JsValue::Number(n);
            }
        }
        Ok(value)
    }

    /// boolean `coerce`: `"true"`/`"false"` (trimmed, case-insensitive),
    /// then the `truthy` / `falsy` sets (strings compared case-insensitively).
    fn coerce_boolean(&self, input: &JsValue) -> JsValue {
        let mut value = input.clone();
        if matches!(value, JsValue::Bool(_)) {
            return value;
        }
        if let JsValue::String(s) = input {
            match js_trim(s).to_lowercase().as_str() {
                "true" => value = JsValue::Bool(true),
                "false" => value = JsValue::Bool(false),
                _ => {}
            }
        }
        if !matches!(value, JsValue::Bool(_)) {
            if self
                .truthy
                .iter()
                .any(|t| same_value_insensitive(t, &value))
            {
                value = JsValue::Bool(true);
            } else if self.falsy.iter().any(|f| same_value_insensitive(f, &value)) {
                value = JsValue::Bool(false);
            }
        }
        value
    }
}

/// Joi `Values.has(value, ..., insensitive = true)`.
fn same_value_insensitive(a: &JsValue, b: &JsValue) -> bool {
    match (a, b) {
        (JsValue::String(x), JsValue::String(y)) => x.to_lowercase() == y.to_lowercase(),
        (JsValue::Number(x), JsValue::Number(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => a == b,
    }
}

/// number `coerce` from a string: `None` when the string is not a decimal
/// number (the base check then fails), `Err` for `number.unsafe`.
fn coerce_number(s: &str) -> Option<Result<f64, ()>> {
    if !matches_number_rx(s) {
        return None;
    }
    let trimmed = js_trim(s);
    let mut n: f64 = trimmed.parse().unwrap_or(f64::NAN);
    if n == 0.0 {
        n = 0.0;
    }
    if trimmed.contains(['e', 'E']) {
        if significant_digits(trimmed) != significant_digits(&js_number_to_string(n)) {
            return Some(Err(()));
        }
    } else {
        let text = js_number_to_string(n);
        if text.contains(['e', 'E']) {
            return Some(Ok(n));
        }
        if text != normalize_decimal(trimmed) {
            return Some(Err(()));
        }
    }
    Some(Ok(n))
}

/// `/^\s*[+-]?(?:(?:\d+(?:\.\d*)?)|(?:\.\d+))(?:e([+-]?\d+))?\s*$/i`
fn matches_number_rx(s: &str) -> bool {
    let t = s.trim_matches(is_js_whitespace);
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    if int_digits > 0 {
        if i < b.len() && b[i] == b'.' {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
    } else {
        if i >= b.len() || b[i] != b'.' {
            return false;
        }
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

static EXPONENTIAL_PART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[eE][+-]?[0-9]+$").expect("regex"));
static LEADING_SIGN_AND_ZEROS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[+-]?(0*)?").expect("regex"));
static TRAILING_ZEROS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0+$").expect("regex"));
static TRAILING_DOT_ZEROS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.0*$").expect("regex"));
static LEADING_DOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(-?)\.([^.]*)$").expect("regex"));
static LEADING_ZEROS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(-?)0+([0-9])").expect("regex"));

/// `extractSignificantDigits`.
fn significant_digits(value: &str) -> String {
    let s = EXPONENTIAL_PART.replace(value, "");
    let s = s.replacen('.', "", 1);
    let s = TRAILING_ZEROS.replace(&s, "");
    LEADING_SIGN_AND_ZEROS.replace(&s, "").into_owned()
}

/// `normalizeDecimal`.
fn normalize_decimal(input: &str) -> String {
    let s = input.strip_prefix('+').unwrap_or(input);
    let s = TRAILING_DOT_ZEROS.replace(s, "");
    let s = LEADING_DOT.replace(&s, "${1}0.${2}");
    let mut s = LEADING_ZEROS.replace(&s, "${1}${2}").into_owned();
    if s.contains('.') && s.ends_with('0') {
        s = TRAILING_ZEROS.replace(&s, "").into_owned();
    }
    if s == "-0" {
        return "0".to_owned();
    }
    s
}

/// Joi object validation (`keys` type): base check, then children in
/// schema order, then unknown keys in the value's (JS) order; the first
/// error aborts. The result is a shallow copy with converted children.
pub(super) fn validate_object(
    validator: &ResourceValidator,
    input: &JsValue,
    label: &Label,
) -> Result<JsValue, Box<ErrorDetail>> {
    let map = match input {
        JsValue::Undefined => return Ok(JsValue::Undefined),
        JsValue::Object(map) => map,
        other => {
            let locals = IndexMap::from([("type".to_owned(), JsValue::from("object"))]);
            return Err(detail("object.base", label, other, locals));
        }
    };
    let mut out = map.clone();
    for (key, schema) in &validator.fields {
        let child = map.get(key).cloned().unwrap_or_default();
        let result = schema.check(&child, &label.key(key))?;
        if !result.is_undefined() {
            out.insert(key.clone(), result);
        }
    }
    for (key, value) in object_entries(input).unwrap_or_default() {
        if !validator.allow_unknown && !validator.fields.contains_key(&key) {
            let locals = IndexMap::from([("child".to_owned(), JsValue::String(key.clone()))]);
            return Err(detail("object.unknown", &label.key(&key), &value, locals));
        }
    }
    Ok(JsValue::Object(out))
}

/// `Joi.array().items(validator)` over an array value.
pub(super) fn validate_items(
    validator: &ResourceValidator,
    items: &[JsValue],
) -> Result<JsValue, Box<ErrorDetail>> {
    let top = Label::top();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let label = top.child(PathSegment::Index(i));
        if item.is_undefined() {
            let locals = IndexMap::from([
                ("key".to_owned(), JsValue::Number(i as f64)),
                (
                    "path".to_owned(),
                    JsValue::Array(vec![JsValue::Number(i as f64)]),
                ),
                ("pos".to_owned(), JsValue::Number(i as f64)),
                ("value".to_owned(), JsValue::Undefined),
            ]);
            return Err(detail("array.sparse", &label, item, locals));
        }
        out.push(validate_object(validator, item, &label)?);
    }
    Ok(JsValue::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_decimal_matches_joi() {
        for (input, expected) in [
            ("+5", "5"),
            ("1.0", "1"),
            ("0.10", "0.1"),
            (".5", "0.5"),
            ("-.5", "-0.5"),
            ("007", "7"),
            ("000", "0"),
            ("-00", "0"),
            ("-0", "0"),
            ("5.", "5"),
            ("0012.50", "12.5"),
        ] {
            assert_eq!(normalize_decimal(input), expected, "{input}");
        }
    }

    #[test]
    fn significant_digits_matches_joi() {
        assert_eq!(significant_digits("1e3"), "1");
        assert_eq!(significant_digits("1.5e3"), "15");
        assert_eq!(significant_digits("-0.0012e-1"), "12");
        assert_eq!(significant_digits("1000"), "1");
    }
}
