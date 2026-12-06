//! Query strings and form bodies as Node parses them.
//!
//! - [`parse`]: Koa 3's `ctx.request.query` (P-074), built from
//!   `URLSearchParams` (`koa/lib/search-params.js`): `&` / `=` split, `+` ->
//!   space, per-byte percent-decoding (a malformed escape stays literal,
//!   invalid UTF-8 becomes U+FFFD), repeated keys collect into arrays, and
//!   no limit on the number of pairs.
//! - [`parse_form`]: `qs` 6.17.1 with the options co-body uses for
//!   `application/x-www-form-urlencoded` bodies (see [`crate::qs`]).

use indexmap::IndexMap;
use service_engine_core::value::JsValue;

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `querystring.unescape`: `+` -> space, `%XX` decoded byte-wise, the
/// result read as UTF-8 with replacement characters.
fn unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn push_value(map: &mut IndexMap<String, JsValue>, key: String, value: JsValue) {
    match map.get_mut(&key) {
        None => {
            map.insert(key, value);
        }
        Some(JsValue::Array(items)) => items.push(value),
        Some(existing) => {
            let first = std::mem::take(existing);
            *existing = JsValue::Array(vec![first, value]);
        }
    }
}

/// koa `searchParams.parse(text)`.
pub fn parse(text: &str) -> IndexMap<String, JsValue> {
    let mut out = IndexMap::new();
    if text.is_empty() {
        return out;
    }
    for pair in text.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.find('=') {
            Some(i) => (&pair[..i], &pair[i + 1..]),
            None => (pair, ""),
        };
        push_value(&mut out, unescape(key), JsValue::String(unescape(value)));
    }
    out
}

/// JS `decodeURIComponent`; `None` when it would throw.
pub fn decode_uri_component(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let h = bytes.get(i + 1).copied().and_then(hex)?;
            let l = bytes.get(i + 2).copied().and_then(hex)?;
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `qs.parse(text)` as co-body calls it for form bodies ([`crate::qs`]).
pub fn parse_form(text: &str) -> IndexMap<String, JsValue> {
    crate::qs::parse(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(map: IndexMap<String, JsValue>) -> String {
        JsValue::Object(map).to_json_string().unwrap()
    }

    #[test]
    fn node_querystring_parse() {
        // outputs from Node 24 `querystring.parse`
        let cases = [
            ("a=1&a=2&a=3", r#"{"a":["1","2","3"]}"#),
            ("=x", r#"{"":"x"}"#),
            ("a", r#"{"a":""}"#),
            ("&", "{}"),
            ("a=%zz&b=%E4%B8", r#"{"a":"%zz","b":"�"}"#),
            ("a+b=c+d", r#"{"a b":"c d"}"#),
            ("1=x&b=y&0=z", r#"{"0":"z","1":"x","b":"y"}"#),
            ("a=1&&b", r#"{"a":"1","b":""}"#),
            ("a==b", r#"{"a":"=b"}"#),
            ("%7Ca=1", r#"{"|a":"1"}"#),
            ("a=%F0%9F%98%80", r#"{"a":"😀"}"#),
            ("a=%", r#"{"a":"%"}"#),
            ("a=%4", r#"{"a":"%4"}"#),
        ];
        for (input, expected) in cases {
            let got = json(parse(input));
            let expected: serde_json::Value = serde_json::from_str(expected).unwrap();
            let got: serde_json::Value = serde_json::from_str(&got).unwrap();
            assert_eq!(got, expected, "{input}");
        }
    }

    /// Every input in `parity/fixtures/querystring.json` (recorded from
    /// Koa 3's `searchParams.parse` and co-body's `qs.parse`).
    #[test]
    fn matches_node_goldens() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../parity/fixtures/querystring.json"
        );
        let goldens: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = goldens["cases"].as_array().unwrap();
        assert!(cases.len() > 1000);
        let mut failures = Vec::new();
        for case in cases {
            let input = case["input"].as_str().unwrap();
            for (kind, got) in [
                ("query", json(parse(input))),
                ("form", json(parse_form(input))),
            ] {
                let expected = case[kind]["json"].as_str().unwrap();
                if got != expected {
                    failures.push(format!(
                        "{kind} {input:?}\n  node: {expected}\n  rust: {got}"
                    ));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} mismatches:\n{}",
            failures.len(),
            failures[..failures.len().min(15)].join("\n")
        );
    }
}
