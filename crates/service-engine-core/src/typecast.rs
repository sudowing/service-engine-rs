//! Typecasting of query-string input with JS semantics (`src/utils.ts:43-97`,
//! P-105): values are cast to the field's Joi type before validation.

use crate::constants::FALSEY_STRING_VALUES;
use crate::js::{js_trim, to_js_string, to_number, truthy};
use crate::validation::SchemaKind;
use crate::value::JsValue;

/// JS `Number(x)` for a string.
pub fn js_number(input: &str) -> f64 {
    crate::js::string_to_number(input)
}

/// `castString`: JS `String(x)`.
pub fn cast_string(input: &JsValue) -> String {
    to_js_string(input)
}

/// `castNumber`: `Number(x)`, or the explanatory string when that is NaN
/// (which then fails validation and is echoed back to the caller). An empty
/// (or all-whitespace) string is not 0 (P12: `id=` used to search for id 0).
pub fn cast_number(input: &JsValue) -> JsValue {
    let n = match input {
        JsValue::String(s) if js_trim(s).is_empty() => f64::NAN,
        other => to_number(other),
    };
    if n.is_nan() {
        JsValue::String(format!(
            "number conversion failed to provide meaningful value ({} = NaN)",
            to_js_string(input)
        ))
    } else {
        JsValue::Number(n)
    }
}

/// `castBoolean`: `""`, `"f"`, `"false"`, `"0"` (strings only) are false;
/// anything else is its JS truthiness (so `"no"` and `"FALSE"` are true).
pub fn cast_boolean(input: &JsValue) -> bool {
    match input {
        JsValue::String(s) if FALSEY_STRING_VALUES.contains(&s.as_str()) => false,
        other => truthy(other),
    }
}

/// The cast `typecastFn(type)` returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typecast {
    String,
    Number,
    Boolean,
    /// `castOther`: the identity
    Other,
}

/// `typecastFn(type)`: `None` (no such field) and unknown types cast with
/// the identity.
pub fn typecast_fn(kind: Option<SchemaKind>) -> Typecast {
    match kind {
        Some(SchemaKind::String) => Typecast::String,
        Some(SchemaKind::Number) => Typecast::Number,
        Some(SchemaKind::Boolean) => Typecast::Boolean,
        None => Typecast::Other,
    }
}

impl Typecast {
    pub fn apply(self, input: &JsValue) -> JsValue {
        match self {
            Typecast::String => JsValue::String(cast_string(input)),
            Typecast::Number => cast_number(input),
            Typecast::Boolean => JsValue::Bool(cast_boolean(input)),
            Typecast::Other => input.clone(),
        }
    }
}
