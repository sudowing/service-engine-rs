//! `sql-escaper` 1.9 `format(sql, values, stringifyObjects=false,
//! timezone='local')` with the default SQL mode, as mysql2 3.24's
//! `connection.query(sql, values)` uses it: values are formatted into the
//! SQL on the client; `?` inside quotes, backtick identifiers and comments
//! is not a placeholder; `??` is an identifier; three or more `?` are left
//! alone.

use service_engine_core::js::to_js_string;
use service_engine_core::value::{JsValue, js_number_to_string};

/// `escapeString`: backslash escapes, single quotes.
pub fn escape_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{1a}' => out.push_str("\\Z"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// `escapeId`.
pub fn escape_id(value: &JsValue) -> String {
    if let JsValue::Array(items) = value {
        return items.iter().map(escape_id).collect::<Vec<_>>().join(", ");
    }
    let identifier = to_js_string(value);
    let quoted = identifier.replace('`', "``");
    if identifier.contains("->") {
        return format!("`{quoted}`");
    }
    format!("`{}`", quoted.replace('.', "`.`"))
}

/// `writeDate` in local time (`TZ=UTC`): `'YYYY-MM-DD HH:mm:ss.sss'`.
fn write_date(ms: f64) -> String {
    match service_engine_core::value::date_to_iso_string(ms) {
        None => "NULL".to_owned(),
        Some(iso) => escape_string(iso.replace('T', " ").trim_end_matches('Z')),
    }
}

/// `writeList`: nested arrays in parentheses, elements with
/// `stringifyObjects = true`.
fn write_list(items: &[JsValue]) -> String {
    items
        .iter()
        .map(|v| match v {
            JsValue::Array(inner) => format!("({})", write_list(inner)),
            other => escape_value(other, true),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `writeAssignments` for a plain object: `` `k` = v, ...``.
fn write_assignments(value: &JsValue) -> String {
    service_engine_core::js::object_entries(value)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| {
            format!(
                "{} = {}",
                escape_id(&JsValue::String(k)),
                escape_value(&v, true)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `escapeValue(value, stringifyObjects)`.
pub fn escape_value(value: &JsValue, stringify_objects: bool) -> String {
    match value {
        JsValue::Undefined | JsValue::Null => "NULL".to_owned(),
        JsValue::Bool(b) => b.to_string(),
        JsValue::Number(n) => js_number_to_string(*n),
        JsValue::Date(ms) => write_date(*ms),
        JsValue::Array(items) => write_list(items),
        JsValue::Buffer(bytes) => {
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            format!("X{}", escape_string(&hex))
        }
        JsValue::Object(_) if stringify_objects => escape_string(&to_js_string(value)),
        JsValue::Object(_) => write_assignments(value),
        JsValue::String(s) => escape_string(s),
    }
}

/// `skipSqlContext`: the end of a quoted string / identifier / comment
/// starting at `i`, or `None` if nothing starts there.
fn skip_context(b: &[u16], i: usize) -> Option<usize> {
    let c = b[i];
    let at = |k: usize| b.get(k).copied();
    match c {
        // ' and ": backslash escapes (default SQL mode)
        0x27 | 0x22 => {
            let mut k = i + 1;
            while k < b.len() {
                if b[k] == 0x5C {
                    k += 1;
                } else if b[k] == c {
                    return Some(k + 1);
                }
                k += 1;
            }
            Some(b.len())
        }
        // `: doubled backticks
        0x60 => {
            let mut k = i + 1;
            while k < b.len() {
                if b[k] == c {
                    if at(k + 1) != Some(c) {
                        return Some(k + 1);
                    }
                    k += 1;
                }
                k += 1;
            }
            Some(b.len())
        }
        // # line comment
        0x23 => Some(line_end(b, i + 1)),
        // -- line comment (followed by whitespace/control or the end)
        0x2D if at(i + 1) == Some(0x2D) => match at(i + 2) {
            None => Some(line_end(b, i + 2)),
            Some(n) if n <= 0x20 => Some(line_end(b, i + 2)),
            _ => None,
        },
        // /* comment */ (not /*! or /*+)
        0x2F if at(i + 1) == Some(0x2A) => match at(i + 2) {
            Some(0x21) | Some(0x2B) => None,
            _ => {
                let mut k = i + 2;
                while k + 1 < b.len() {
                    if b[k] == 0x2A && b[k + 1] == 0x2F {
                        return Some(k + 2);
                    }
                    k += 1;
                }
                Some(b.len())
            }
        },
        _ => None,
    }
}

fn line_end(b: &[u16], start: usize) -> usize {
    b[start.min(b.len())..]
        .iter()
        .position(|&c| c == 0x0A)
        .map_or(b.len(), |p| start + p + 1)
}

/// `findNextPlaceholder`.
fn next_placeholder(b: &[u16], start: usize) -> Option<usize> {
    let mut i = start;
    while i < b.len() {
        if b[i] == 0x3F {
            return Some(i);
        }
        if let Some(end) = skip_context(b, i) {
            i = end;
            continue;
        }
        i += 1;
    }
    None
}

/// `format(sql, values)`.
pub fn format(sql: &str, values: &[JsValue]) -> String {
    let b: Vec<u16> = sql.encode_utf16().collect();
    let mut result: Vec<u16> = Vec::new();
    let mut chunk = 0;
    let mut index = 0;
    let mut position = next_placeholder(&b, 0);
    while index < values.len() {
        let Some(p) = position else { break };
        let mut end = p + 1;
        while b.get(end) == Some(&0x3F) {
            end += 1;
        }
        if end - p > 2 {
            position = next_placeholder(&b, end);
            continue;
        }
        let value = &values[index];
        let escaped = if end - p == 2 {
            escape_id(value)
        } else {
            match value {
                JsValue::Number(n) => js_number_to_string(*n),
                // plain objects outside a SET list: escapeValue(value, true)
                JsValue::Object(_) => escape_value(value, true),
                JsValue::Array(_) | JsValue::Buffer(_) | JsValue::Date(_) => {
                    escape_value(value, true)
                }
                other => escape_value(other, false),
            }
        };
        result.extend_from_slice(&b[chunk..p]);
        result.extend(escaped.encode_utf16());
        chunk = end;
        index += 1;
        position = next_placeholder(&b, end);
    }
    if chunk == 0 {
        return sql.to_owned();
    }
    result.extend_from_slice(&b[chunk..]);
    String::from_utf16_lossy(&result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_mysql2() {
        let v = |x: serde_json::Value| JsValue::from(x);
        assert_eq!(
            format(
                "select ? from t where a = ? and b in (?, ?)",
                &[v("x".into()), v(1.into()), v("it's".into()), v(true.into())]
            ),
            "select 'x' from t where a = 1 and b in ('it\\'s', true)"
        );
        // placeholders inside quotes and comments are text
        assert_eq!(
            format("select '?' , `?`, ? -- ?\n", &[v(2.into())]),
            "select '?' , `?`, 2 -- ?\n"
        );
        assert_eq!(format("a ??? ?", &[v(3.into())]), "a ??? 3");
        assert_eq!(format("select ?", &[]), "select ?");
    }
}
