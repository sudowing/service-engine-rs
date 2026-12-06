//! `JsValue`: database values as the Node drivers hand them to JavaScript,
//! and their exact `JSON.stringify` output.
//!
//! Every interface's output is defined by the JS values the drivers produced
//! (P-154), so rows are modelled with JS value kinds rather than SQL types.
//! The fixtures (`parity/fixtures/<dialect>/typed.read.json`) show what each
//! database type becomes:
//!
//! | JS kind | produced for (driver) |
//! |---|---|
//! | `String` | pg `bigint`/`bigserial`/`numeric`/`decimal`/`money` (`"$12.34"`), `char` (padded), `varchar`, `text`, `name`, `uuid`, `xml`, `cidr`/`inet`/`macaddr`, `time`, `bit`/`varbit`, enum, range types, `tsvector`, PostGIS geometry (hex WKB, then converted to GeoJSON); mysql `decimal`, `time`, `enum`, `set`; mssql `bigint`, `uniqueidentifier` (upper-case), `char` (padded), `text`/`ntext`, `xml`; oracle `VARCHAR2`/`CHAR`/`CLOB`; sqlite `text` and untyped `date`/`datetime` strings |
//! | `Number` | integer and float types that fit a double: pg `smallint`/`integer`/`real`/`double`/`oid`; mysql integer types including **`bigint` (lossy)**, `float`, `double`, `year`; mssql `int`/`decimal`/`numeric`/`money`/`float`/`real`; oracle `NUMBER`/`FLOAT`/`BINARY_*`; sqlite integers and reals |
//! | `Bool` | pg/redshift `boolean`, mssql `bit`, sqlite `boolean` (after 0/1 conversion, P-152) |
//! | `Date` | pg `date`/`timestamp`/`timestamptz` (local time; recorded with TZ=UTC), mysql `date`/`datetime`/`timestamp`, mssql `date`/`datetime*`/`smalldatetime`/`datetimeoffset` and **`time` (a Date on 1970-01-01)**, oracle `DATE`/`TIMESTAMP*` |
//! | `Buffer` | pg `bytea`, mysql `binary`/`varbinary`/`blob`/**`bit`**, mssql `binary`/`varbinary`, oracle `RAW`, sqlite `blob` |
//! | `Array` | pg arrays (`integer[]` -> numbers, `text[]` -> strings); mysql `polygon`-like geometry (arrays of `{x, y}`) |
//! | `Object` | pg/mysql `json`/`jsonb` (parsed), pg `interval` (`{"days":1,"hours":2,...}`, zero parts omitted), mysql `point` (`{x, y}`), GeoJSON after PostGIS conversion |
//! | `Null` | SQL `NULL` |
//!
//! Serialization ([`JsValue::to_json_string`]) reproduces `JSON.stringify`
//! byte for byte, pinned by `parity/fixtures/js-json.json`
//! (`parity/tools/gen-core-goldens.mjs`):
//! - numbers use ECMAScript `Number::toString` (`1e+21`, `100000000000000000000`, `-0` -> `0`); `NaN`/`±Infinity` -> `null`
//! - `Date` -> `toISOString()` (extended years `+010000-…`); an invalid date -> `null`
//! - `Buffer` -> `{"type":"Buffer","data":[…]}`
//! - `Undefined` members are omitted from objects and become `null` in arrays; a top-level `Undefined` yields no JSON (`None`)
//! - object keys enumerate like JS: integer-index keys (`"0"`…`"4294967294"`, canonical form) first in ascending order, then the rest in insertion order
//!
//! gRPC sees the raw values (a `NaN` stays `NaN`, P-212).

use std::fmt::Write as _;

use chrono::{DateTime, Datelike, Timelike};
use indexmap::IndexMap;
use serde::ser::{SerializeMap, SerializeSeq};

/// A JavaScript value as the Node drivers and interfaces see it.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum JsValue {
    /// absent / `undefined` (omitted from JSON objects)
    #[default]
    Undefined,
    /// `null`
    Null,
    /// a boolean
    Bool(bool),
    /// every JS number is an f64 (mysql2 bigint loss included, P-154)
    Number(f64),
    /// a string
    String(String),
    /// JS `Date`: milliseconds since the epoch (UTC); `NaN` = invalid date
    Date(f64),
    /// Node `Buffer`
    Buffer(Vec<u8>),
    /// an array
    Array(Vec<JsValue>),
    /// object members in insertion order; JS enumeration order is applied
    /// when serializing (see module docs)
    Object(IndexMap<String, JsValue>),
}

/// One database row, keyed by column name.
pub type Row = IndexMap<String, JsValue>;

impl JsValue {
    /// `value === undefined`
    pub fn is_undefined(&self) -> bool {
        matches!(self, JsValue::Undefined)
    }

    /// `JSON.stringify(value)`; `None` where JS returns `undefined`.
    pub fn to_json_string(&self) -> Option<String> {
        if self.is_undefined() {
            return None;
        }
        let mut out = String::new();
        write_json(self, &mut out);
        Some(out)
    }

    /// The value `JSON.parse(JSON.stringify(value))` would give, as
    /// `serde_json::Value` (numbers become integers when JS prints them
    /// without a fraction or exponent).
    pub fn to_json_value(&self) -> serde_json::Value {
        match self.to_json_string() {
            Some(text) => serde_json::from_str(&text).expect("JsValue writes valid JSON"),
            None => serde_json::Value::Null,
        }
    }

    /// Object members in JS enumeration order.
    pub fn ordered_entries(map: &IndexMap<String, JsValue>) -> Vec<(&String, &JsValue)> {
        let mut index_keys: Vec<(u32, &String, &JsValue)> = Vec::new();
        let mut rest: Vec<(&String, &JsValue)> = Vec::new();
        for (k, v) in map {
            match array_index(k) {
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
}

/// `JSON.parse` semantics: numbers become f64, objects keep text order.
impl From<serde_json::Value> for JsValue {
    fn from(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => JsValue::Null,
            serde_json::Value::Bool(b) => JsValue::Bool(b),
            serde_json::Value::Number(n) => JsValue::Number(n.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(s) => JsValue::String(s),
            serde_json::Value::Array(items) => {
                JsValue::Array(items.into_iter().map(JsValue::from).collect())
            }
            serde_json::Value::Object(map) => JsValue::Object(
                map.into_iter()
                    .map(|(k, v)| (k, JsValue::from(v)))
                    .collect(),
            ),
        }
    }
}

impl From<&str> for JsValue {
    fn from(s: &str) -> Self {
        JsValue::String(s.to_owned())
    }
}
impl From<String> for JsValue {
    fn from(s: String) -> Self {
        JsValue::String(s)
    }
}
impl From<f64> for JsValue {
    fn from(n: f64) -> Self {
        JsValue::Number(n)
    }
}
impl From<bool> for JsValue {
    fn from(b: bool) -> Self {
        JsValue::Bool(b)
    }
}

/// Serializes as `JSON.stringify` would (via [`JsValue::to_json_value`]
/// semantics for numbers). A top-level `Undefined` serializes as `null`.
impl serde::Serialize for JsValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            JsValue::Undefined | JsValue::Null => serializer.serialize_unit(),
            JsValue::Bool(b) => serializer.serialize_bool(*b),
            JsValue::Number(n) => match js_number_json(*n) {
                serde_json::Value::Number(num) => num.serialize(serializer),
                _ => serializer.serialize_unit(),
            },
            JsValue::String(s) => serializer.serialize_str(s),
            JsValue::Date(ms) => match date_to_iso_string(*ms) {
                Some(iso) => serializer.serialize_str(&iso),
                None => serializer.serialize_unit(),
            },
            JsValue::Buffer(bytes) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "Buffer")?;
                map.serialize_entry("data", bytes)?;
                map.end()
            }
            JsValue::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            JsValue::Object(members) => {
                let entries: Vec<_> = JsValue::ordered_entries(members)
                    .into_iter()
                    .filter(|(_, v)| !v.is_undefined())
                    .collect();
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

/// `JSON.parse` semantics (see `From<serde_json::Value>`).
impl<'de> serde::Deserialize<'de> for JsValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde_json::Value::deserialize(deserializer).map(JsValue::from)
    }
}

/// `#[serde(with = "js_object")]` for `IndexMap<String, JsValue>` fields
/// that are JS objects: `undefined` members are omitted and keys enumerate
/// in JS order (a plain map would write `undefined` as `null`).
pub mod js_object {
    use indexmap::IndexMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::JsValue;

    /// Serialize the map as a JS object.
    pub fn serialize<S: Serializer>(
        map: &IndexMap<String, JsValue>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        JsValue::Object(map.clone()).serialize(serializer)
    }

    /// Deserialize a JS object into the map.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<IndexMap<String, JsValue>, D::Error> {
        match JsValue::deserialize(deserializer)? {
            JsValue::Object(map) => Ok(map),
            other => Err(serde::de::Error::custom(format!(
                "expected an object, got {other:?}"
            ))),
        }
    }

    /// The same for `Option<IndexMap<..>>` (`None` = absent / `undefined`).
    pub mod option {
        use super::*;

        /// Serialize an optional map.
        pub fn serialize<S: Serializer>(
            map: &Option<IndexMap<String, JsValue>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match map {
                Some(m) => super::serialize(m, serializer),
                None => serializer.serialize_unit(),
            }
        }

        /// Deserialize an optional map.
        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<IndexMap<String, JsValue>>, D::Error> {
            super::deserialize(deserializer).map(Some)
        }
    }
}

/// A JS number as `serde_json::Value`: `null` when not finite, otherwise a
/// number holding the exact `JSON.stringify` text (the workspace enables
/// serde_json's `arbitrary_precision`; plain serde_json would print
/// `1152921504606846976`, `1e20` and `1e-6` where JS prints
/// `1152921504606847000`, `100000000000000000000` and `0.000001`).
pub fn js_number_json(n: f64) -> serde_json::Value {
    if !n.is_finite() {
        return serde_json::Value::Null;
    }
    // `arbitrary_precision` keeps the text verbatim, so serde writes exactly
    // what JSON.stringify writes (`1e+21`, `100000000000000000000`,
    // `1152921504606847000`, `0.000001`)
    js_number_to_string(n)
        .parse::<serde_json::Number>()
        .map(serde_json::Value::Number)
        .expect("ECMAScript number text is valid JSON")
}

/// ECMAScript `Number::toString(10)` (`String(n)`).
pub fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_owned();
    }
    if n == 0.0 {
        return "0".to_owned();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // shortest round-trip digits: "d.ddddde<exp>"
    let sci = format!("{:e}", n.abs());
    let (mantissa, exp) = sci.split_once('e').expect("LowerExp has an exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32; // number of significant digits
    let e: i32 = exp.parse().expect("exponent"); // value = 0.d1d2.. * 10^(e+1)
    let point = e + 1; // ECMAScript "n": position of the decimal point
    let body = if k <= point && point <= 21 {
        // integer with trailing zeros
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let exp_sign = if point >= 1 { "+" } else { "-" };
        let exp_abs = (point - 1).abs();
        if k == 1 {
            format!("{digits}e{exp_sign}{exp_abs}")
        } else {
            format!("{}.{}e{exp_sign}{exp_abs}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// `Date.prototype.toISOString()`; `None` for an invalid date (where
/// `JSON.stringify` writes `null`). Valid JS dates span ±8.64e15 ms.
pub fn date_to_iso_string(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return None;
    }
    let ms = ms.trunc() as i64;
    let dt = DateTime::from_timestamp_millis(ms)?;
    let year = dt.year();
    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("+{year:06}")
    };
    Some(format!(
        "{year_text}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.timestamp_subsec_millis()
    ))
}

/// A canonical array-index key (`"0"`..`"4294967294"`, no leading zeros).
pub fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|i| *i != u32::MAX)
}

fn write_string(s: &str, out: &mut String) {
    // JSON.stringify and serde_json escape identically for Rust strings:
    // `"`, `\`, \b \f \n \r \t, other controls as \u00xx (lowercase hex)
    out.push_str(&serde_json::to_string(s).expect("string serializes"));
}

fn write_json(value: &JsValue, out: &mut String) {
    match value {
        JsValue::Undefined | JsValue::Null => out.push_str("null"),
        JsValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsValue::Number(n) => {
            if n.is_finite() {
                out.push_str(&js_number_to_string(*n));
            } else {
                out.push_str("null");
            }
        }
        JsValue::String(s) => write_string(s, out),
        JsValue::Date(ms) => match date_to_iso_string(*ms) {
            Some(iso) => write_string(&iso, out),
            None => out.push_str("null"),
        },
        JsValue::Buffer(bytes) => {
            out.push_str("{\"type\":\"Buffer\",\"data\":[");
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{b}");
            }
            out.push_str("]}");
        }
        JsValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        JsValue::Object(members) => {
            out.push('{');
            let mut first = true;
            for (k, v) in JsValue::ordered_entries(members) {
                if v.is_undefined() {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_string(k, out);
                out.push(':');
                write_json(v, out);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests;
