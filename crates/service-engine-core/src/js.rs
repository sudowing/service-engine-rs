//! JavaScript conversion semantics the Node code relies on implicitly:
//! `Number(x)`, `String(x)`, truthiness, `Object.entries`, `Array.join`,
//! `String.prototype.trim`, and the `TypeError`s V8 throws when the code
//! calls a method on the wrong kind of value.
//!
//! Pinned by `parity/fixtures/utils.json` (`jsNumber`, `jsString`), generated
//! by `parity/tools/gen-utils-goldens.mjs`. Dates format in UTC: the parity
//! apps run with `TZ=UTC`.

use std::fmt;

use chrono::{DateTime, Datelike, Timelike};

use crate::value::{JsValue, date_to_iso_string, js_number_to_string};

/// A JS exception the Node code would throw (almost always a `TypeError`
/// from calling a method on the wrong kind of value). The message is V8's.
/// Callers map it to what Node does with the exception (REST 500 etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsThrow(pub String);

impl JsThrow {
    /// `x.method is not a function`
    pub fn not_a_function(expr: &str) -> Self {
        JsThrow(format!("{expr} is not a function"))
    }

    /// `Cannot read properties of null (reading 'prop')`
    pub fn cannot_read(target: &JsValue, prop: &str) -> Self {
        let kind = if matches!(target, JsValue::Null) {
            "null"
        } else {
            "undefined"
        };
        JsThrow(format!(
            "Cannot read properties of {kind} (reading '{prop}')"
        ))
    }

    /// `expr.method(...)` on `target`: the V8 error for a missing method.
    pub fn bad_call(target: &JsValue, expr: &str, method: &str) -> Self {
        if is_nullish(target) {
            Self::cannot_read(target, method)
        } else {
            Self::not_a_function(&format!("{expr}.{method}"))
        }
    }

    /// `Object.entries(null)` / `Object.keys(undefined)`
    pub fn to_object() -> Self {
        JsThrow("Cannot convert undefined or null to object".to_owned())
    }
}

impl fmt::Display for JsThrow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JsThrow {}

pub fn is_nullish(v: &JsValue) -> bool {
    matches!(v, JsValue::Undefined | JsValue::Null)
}

/// JS truthiness (`Boolean(x)`, `!!x`).
pub fn truthy(v: &JsValue) -> bool {
    match v {
        JsValue::Undefined | JsValue::Null => false,
        JsValue::Bool(b) => *b,
        JsValue::Number(n) => !(*n == 0.0 || n.is_nan()),
        JsValue::String(s) => !s.is_empty(),
        JsValue::Date(_) | JsValue::Buffer(_) | JsValue::Array(_) | JsValue::Object(_) => true,
    }
}

/// ECMAScript WhiteSpace + LineTerminator (what `trim()`, `Number()` and
/// regex `\s` strip). Not Rust's `char::is_whitespace` (which includes
/// U+0085 and excludes U+FEFF).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim()`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// `str.length` (UTF-16 code units).
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `Number(string)` (ECMAScript StringToNumber).
pub fn string_to_number(input: &str) -> f64 {
    let s = js_trim(input);
    if s.is_empty() {
        return 0.0;
    }
    match s {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let bytes = s.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'0' {
        let radix_bits = match bytes[1] {
            b'x' | b'X' => Some(4),
            b'o' | b'O' => Some(3),
            b'b' | b'B' => Some(1),
            _ => None,
        };
        if let Some(bits) = radix_bits {
            return parse_power_of_two_radix(&s[2..], bits);
        }
    }
    if is_decimal_literal(s) {
        // Rust's parser is correctly rounded, like V8's
        s.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// `StrDecimalLiteral` without `Infinity`: `[+-]? (digits [. digits?] | . digits) ([eE] [+-]? digits)?`
fn is_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - frac_start;
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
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

/// Correctly rounded value of a hex/octal/binary digit string (no sign, no
/// prefix); NaN on an invalid digit.
fn parse_power_of_two_radix(digits: &str, bits_per_digit: u32) -> f64 {
    let radix = 1u32 << bits_per_digit;
    let mut bits: Vec<bool> = Vec::new();
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else {
            return f64::NAN;
        };
        for k in (0..bits_per_digit).rev() {
            bits.push((d >> k) & 1 == 1);
        }
    }
    // drop leading zeros
    let first = match bits.iter().position(|&b| b) {
        Some(p) => p,
        None => return 0.0,
    };
    let bits = &bits[first..];
    if bits.len() <= 53 {
        return bits
            .iter()
            .fold(0.0, |acc, &b| acc * 2.0 + f64::from(u8::from(b)));
    }
    // round half to even at 53 significant bits
    let mut mantissa: u64 = bits[..53]
        .iter()
        .fold(0, |acc, &b| (acc << 1) | u64::from(b));
    let half = bits[53];
    let sticky = bits[54..].iter().any(|&b| b);
    if half && (sticky || mantissa & 1 == 1) {
        mantissa += 1;
    }
    let exponent = (bits.len() - 53) as i32;
    (mantissa as f64) * 2f64.powi(exponent)
}

/// `Number(x)` (ToNumber).
pub fn to_number(v: &JsValue) -> f64 {
    match v {
        JsValue::Undefined => f64::NAN,
        JsValue::Null => 0.0,
        JsValue::Bool(b) => f64::from(u8::from(*b)),
        JsValue::Number(n) => *n,
        JsValue::String(s) => string_to_number(s),
        JsValue::Date(ms) => *ms,
        // ToPrimitive: valueOf is the object itself, so toString() is used
        JsValue::Buffer(_) | JsValue::Array(_) | JsValue::Object(_) => {
            string_to_number(&to_js_string(v))
        }
    }
}

/// `String(x)` (ToString; template literal interpolation).
pub fn to_js_string(v: &JsValue) -> String {
    match v {
        JsValue::Undefined => "undefined".to_owned(),
        JsValue::Null => "null".to_owned(),
        JsValue::Bool(b) => b.to_string(),
        JsValue::Number(n) => js_number_to_string(*n),
        JsValue::String(s) => s.clone(),
        JsValue::Date(ms) => date_to_string(*ms),
        JsValue::Buffer(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        JsValue::Array(items) => array_join(items, ","),
        JsValue::Object(_) => "[object Object]".to_owned(),
    }
}

/// `Array.prototype.join(sep)`: `null`/`undefined` elements become `""`.
pub fn array_join(items: &[JsValue], sep: &str) -> String {
    items
        .iter()
        .map(|item| {
            if is_nullish(item) {
                String::new()
            } else {
                to_js_string(item)
            }
        })
        .collect::<Vec<_>>()
        .join(sep)
}

/// `Date.prototype.toString()` in UTC (`TZ=UTC`).
pub fn date_to_string(ms: f64) -> String {
    if date_to_iso_string(ms).is_none() {
        return "Invalid Date".to_owned();
    }
    let dt = DateTime::from_timestamp_millis(ms.trunc() as i64).expect("valid JS date");
    let year = dt.year();
    let year_text = if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("{year:04}")
    };
    format!(
        "{} {} {:02} {year_text} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        dt.format("%a"),
        dt.format("%b"),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

/// knex `dateToString` (`util/string.js`) in local time with `TZ=UTC`:
/// `YYYY-MM-DD HH:mm:ss.mmm`.
pub fn date_to_string_utc_knex(ms: f64) -> String {
    match DateTime::from_timestamp_millis(ms.trunc() as i64) {
        Some(dt) if ms.is_finite() => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.timestamp_subsec_millis()
        ),
        _ => "NaN-NaN-NaN NaN:NaN:NaN.NaN".to_owned(),
    }
}

/// `Date.prototype.toJSON()`: ISO string, or `null` for an invalid date.
pub fn date_to_json(ms: f64) -> JsValue {
    date_to_iso_string(ms).map_or(JsValue::Null, JsValue::String)
}

/// `Object.entries(x)` / `Object.keys(x)` with their values, in JS
/// enumeration order. Strings enumerate UTF-16 code units, arrays and
/// Buffers their indices; numbers, booleans and Dates have no own
/// enumerable keys. `null`/`undefined` throw.
pub fn object_entries(v: &JsValue) -> Result<Vec<(String, JsValue)>, JsThrow> {
    Ok(match v {
        JsValue::Undefined | JsValue::Null => return Err(JsThrow::to_object()),
        JsValue::Bool(_) | JsValue::Number(_) | JsValue::Date(_) => Vec::new(),
        JsValue::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, unit)| {
                (
                    i.to_string(),
                    JsValue::String(String::from_utf16_lossy(&[unit])),
                )
            })
            .collect(),
        JsValue::Buffer(bytes) => bytes
            .iter()
            .enumerate()
            .map(|(i, b)| (i.to_string(), JsValue::Number(f64::from(*b))))
            .collect(),
        JsValue::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| (i.to_string(), item.clone()))
            .collect(),
        JsValue::Object(map) => JsValue::ordered_entries(map)
            .into_iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    })
}

/// Property read `target[prop]` / `target.prop`: objects and arrays yield
/// their member (or `undefined`); other primitives `undefined`;
/// `null`/`undefined` throw.
pub fn get_property(target: &JsValue, prop: &str) -> Result<JsValue, JsThrow> {
    match target {
        JsValue::Undefined | JsValue::Null => Err(JsThrow::cannot_read(target, prop)),
        JsValue::Object(map) => Ok(map.get(prop).cloned().unwrap_or_default()),
        JsValue::Array(items) => Ok(match prop {
            "length" => JsValue::Number(items.len() as f64),
            _ => prop
                .parse::<usize>()
                .ok()
                .filter(|i| i.to_string() == prop)
                .and_then(|i| items.get(i).cloned())
                .unwrap_or_default(),
        }),
        _ => Ok(JsValue::Undefined),
    }
}

/// `String.prototype.split(sep)` for a non-empty separator, on a value that
/// must be a string (`expr` names it in the `TypeError`).
pub fn split_string(v: &JsValue, expr: &str, sep: &str) -> Result<Vec<String>, JsThrow> {
    match v {
        JsValue::String(s) => Ok(split(s, sep)),
        other => Err(JsThrow::bad_call(other, expr, "split")),
    }
}

/// `str.split(sep)`; an empty separator splits into UTF-16 code units.
pub fn split(s: &str, sep: &str) -> Vec<String> {
    if sep.is_empty() {
        return s
            .encode_utf16()
            .map(|unit| String::from_utf16_lossy(&[unit]))
            .collect();
    }
    s.split(sep).map(str::to_owned).collect()
}

/// `str.substring(1)`: drop the first UTF-16 code unit.
pub fn drop_first_unit(s: &str) -> String {
    let units: Vec<u16> = s.encode_utf16().skip(1).collect();
    String::from_utf16_lossy(&units)
}

/// `parseInt(String(v), 10)`: optional sign and leading decimal digits
/// after leading whitespace; NaN without digits.
pub fn parse_int(v: &JsValue) -> f64 {
    let text = to_js_string(v);
    let s = text.trim_start_matches(is_js_whitespace);
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => (-1.0, &s[1..]),
        Some(b'+') => (1.0, &s[1..]),
        _ => (1.0, s),
    };
    let digits: &str = &rest[..rest.bytes().take_while(u8::is_ascii_digit).count()];
    if digits.is_empty() {
        return f64::NAN;
    }
    sign * digits.parse::<f64>().unwrap_or(f64::NAN)
}

/// `parseFloat(String(v))`: the longest decimal (or `Infinity`) prefix
/// after leading whitespace; NaN without one.
pub fn parse_float(v: &JsValue) -> f64 {
    let text = to_js_string(v);
    let s = text.trim_start_matches(is_js_whitespace);
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    if s[i..].starts_with("Infinity") {
        return if b.first() == Some(&b'-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - int_start;
    if i < b.len() && b[i] == b'.' {
        let dot = i;
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        digits += i - frac_start;
        if digits == 0 {
            i = dot;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    s[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// lodash `isEmpty`: nullish, numbers and booleans are empty; strings,
/// arrays and Buffers by length; objects by their keys.
pub fn lodash_is_empty(v: &JsValue) -> bool {
    match v {
        JsValue::Undefined | JsValue::Null | JsValue::Bool(_) | JsValue::Number(_) => true,
        JsValue::String(s) => s.is_empty(),
        JsValue::Array(items) => items.is_empty(),
        JsValue::Buffer(bytes) => bytes.is_empty(),
        JsValue::Object(map) => map.is_empty(),
        JsValue::Date(_) => true,
    }
}

/// knex `helpers.containsUndefined`: `undefined` anywhere in arrays and
/// plain objects.
pub fn contains_undefined(v: &JsValue) -> bool {
    match v {
        JsValue::Undefined => true,
        JsValue::Array(items) => items.iter().any(contains_undefined),
        JsValue::Object(map) => map.values().any(contains_undefined),
        _ => false,
    }
}

/// Map entries in JS enumeration order (integer-index keys first).
pub fn js_ordered<V>(map: &indexmap::IndexMap<String, V>) -> Vec<(&String, &V)> {
    let mut index_keys: Vec<(u32, &String, &V)> = Vec::new();
    let mut rest = Vec::new();
    for (k, v) in map {
        match crate::value::array_index(k) {
            Some(i) => index_keys.push((i, k, v)),
            None => rest.push((k, v)),
        }
    }
    index_keys.sort_by_key(|(i, _, _)| *i);
    index_keys
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// Reorder map keys the way JS enumerates an object built by inserting them
/// in this order (integer-index keys first, ascending).
pub fn js_key_order<V>(map: indexmap::IndexMap<String, V>) -> indexmap::IndexMap<String, V> {
    let mut index_keys: Vec<(u32, String, V)> = Vec::new();
    let mut rest = Vec::new();
    for (k, v) in map {
        match crate::value::array_index(&k) {
            Some(i) => index_keys.push((i, k, v)),
            None => rest.push((k, v)),
        }
    }
    index_keys.sort_by_key(|(i, _, _)| *i);
    index_keys
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_rounding_is_correct() {
        assert_eq!(string_to_number("0x1fffffffffffff"), 9007199254740991.0);
        assert_eq!(string_to_number("0x20000000000001"), 9007199254740992.0);
        assert_eq!(string_to_number("0x20000000000003"), 9007199254740996.0);
        assert!(string_to_number("-0x10").is_nan());
    }

    #[test]
    fn date_strings_are_utc() {
        assert_eq!(
            date_to_string(0.0),
            "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)"
        );
        assert_eq!(date_to_string(f64::NAN), "Invalid Date");
    }
}
