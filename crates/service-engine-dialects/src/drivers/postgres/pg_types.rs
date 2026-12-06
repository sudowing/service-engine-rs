//! pg-types 2.2 text parsers (`lib/textParsers.js`) with postgres-date
//! 1.0.7, postgres-interval 1.2.0, postgres-bytea 1.0.1 and postgres-array
//! 2.0.0: a Postgres text value -> the JS value node-pg returns. Types
//! without a parser stay strings (`int8`, `numeric`, `money`, `time`, ranges,
//! PostGIS geometry as hex EWKB, ...). Times without a zone are local, and
//! local is UTC (the parity apps run with `TZ=UTC`).

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use service_engine_core::js::{parse_float, parse_int};
use service_engine_core::value::JsValue;

/// Parse a non-null text value of type `oid`.
pub fn parse(oid: u32, text: &str) -> JsValue {
    match oid {
        20 => parse_big_integer(text),
        21 | 23 | 26 => int(text),
        700 | 701 => float(text),
        16 => JsValue::Bool(parse_bool(text)),
        1082 | 1114 | 1184 => parse_date(text),
        600 => parse_point(text),
        718 => parse_circle(text),
        1000 => array(text, &|e| JsValue::Bool(parse_bool(e))),
        1001 => array(text, &|e| JsValue::Buffer(parse_bytea(e))),
        1005 | 1007 | 1028 => array(text, &int),
        1016 => array(text, &|e| match parse_big_integer(e) {
            JsValue::String(s) => JsValue::String(s.trim().to_owned()),
            other => other,
        }),
        1017 => array(text, &parse_point),
        1021 | 1022 | 1231 => array(text, &float),
        651 | 1014 | 1015 | 1008 | 1009 | 1040 | 1041 | 3907 | 2951 | 791 | 1183 | 1270 => {
            array(text, &|e| JsValue::from(e))
        }
        1115 | 1182 | 1185 => array(text, &parse_date),
        1186 => parse_interval(text),
        1187 => array(text, &parse_interval),
        17 => JsValue::Buffer(parse_bytea(text)),
        114 | 3802 => json(text),
        199 | 3807 => array(text, &json),
        _ => JsValue::from(text),
    }
}

fn int(text: &str) -> JsValue {
    JsValue::Number(parse_int(&JsValue::from(text)))
}

fn float(text: &str) -> JsValue {
    JsValue::Number(parse_float(&JsValue::from(text)))
}

/// `JSON.parse` (a syntax error would throw in node-pg; Postgres only sends
/// valid JSON).
fn json(text: &str) -> JsValue {
    serde_json::from_str::<serde_json::Value>(text)
        .map(JsValue::from)
        .unwrap_or(JsValue::Undefined)
}

fn parse_bool(value: &str) -> bool {
    matches!(value, "TRUE" | "t" | "true" | "y" | "yes" | "on" | "1")
}

/// `parseBigInteger`: digit strings stay strings (as does everything else).
fn parse_big_integer(value: &str) -> JsValue {
    JsValue::from(value)
}

fn parse_point(value: &str) -> JsValue {
    if !value.starts_with('(') {
        return JsValue::Null;
    }
    let inner = &value[1..value.len().saturating_sub(1)];
    let mut parts = inner.split(',');
    let x = parse_float(&JsValue::from(parts.next().unwrap_or("")));
    let y = parse_float(&JsValue::from(parts.next().unwrap_or("undefined")));
    JsValue::Object(IndexMap::from([
        ("x".to_owned(), JsValue::Number(x)),
        ("y".to_owned(), JsValue::Number(y)),
    ]))
}

fn parse_circle(value: &str) -> JsValue {
    let chars: Vec<char> = value.chars().collect();
    if chars.first() != Some(&'<') && chars.get(1) != Some(&'(') {
        return JsValue::Null;
    }
    let mut point = String::from("(");
    let mut radius = String::new();
    let mut point_parsed = false;
    for &c in chars.iter().take(chars.len().saturating_sub(1)).skip(2) {
        if !point_parsed {
            point.push(c);
        }
        if c == ')' {
            point_parsed = true;
            continue;
        } else if !point_parsed {
            continue;
        }
        if c == ',' {
            continue;
        }
        radius.push(c);
    }
    match parse_point(&point) {
        JsValue::Object(mut map) => {
            map.insert(
                "radius".to_owned(),
                JsValue::Number(parse_float(&JsValue::from(radius))),
            );
            JsValue::Object(map)
        }
        other => other,
    }
}

/// postgres-bytea: hex (`\x...`) or the escape format.
fn parse_bytea(input: &str) -> Vec<u8> {
    if let Some(hex) = input.strip_prefix("\\x") {
        return self::hex(hex);
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' {
            // Buffer.from(output, 'binary'): one byte per UTF-16 unit
            out.push(chars[i] as u32 as u8);
            i += 1;
        } else {
            let octal: String = chars.iter().skip(i + 1).take(3).collect();
            if octal.len() == 3 && octal.chars().all(|c| ('0'..='7').contains(&c)) {
                out.push(u32::from_str_radix(&octal, 8).unwrap_or(0) as u8);
                i += 4;
            } else {
                let mut backslashes = 1;
                while i + backslashes < chars.len() && chars[i + backslashes] == '\\' {
                    backslashes += 1;
                }
                out.extend(std::iter::repeat_n(b'\\', backslashes / 2));
                i += (backslashes / 2) * 2;
                if backslashes / 2 == 0 {
                    // a lone backslash: postgres-bytea loops without advancing;
                    // Postgres never sends one
                    i += 1;
                }
            }
        }
    }
    out
}

/// `Buffer.from(hex, 'hex')`.
pub fn hex(s: &str) -> Vec<u8> {
    service_engine_core::geo::buffer_from_hex(s)
}

static DATE_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([0-9]{1,})-([0-9]{2})-([0-9]{2}) ([0-9]{2}):([0-9]{2}):([0-9]{2})(\.[0-9]{1,})?.*?( BC)?$")
        .expect("regex")
});
static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{1,})-([0-9]{2})-([0-9]{2})( BC)?$").expect("regex"));
static TIME_ZONE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([Z+-])([0-9]{2})?:?([0-9]{2})?:?([0-9]{2})?").expect("regex"));

/// `Date.UTC(year, month, day, h, m, s, ms)` (years kept as given).
fn utc_ms(year: i64, month0: i64, day: i64, h: i64, mi: i64, s: i64, ms: f64) -> f64 {
    let days = crate::drivers::days_from_civil(year, month0, day);
    (days * 86_400_000 + h * 3_600_000 + mi * 60_000 + s * 1000) as f64 + ms.trunc()
}

fn num(s: Option<regex::Match<'_>>) -> i64 {
    s.and_then(|m| m.as_str().parse().ok()).unwrap_or(0)
}

/// postgres-date `parseDate`.
pub fn parse_date(iso: &str) -> JsValue {
    if iso == "infinity" {
        return JsValue::Number(f64::INFINITY);
    }
    if iso == "-infinity" {
        return JsValue::Number(f64::NEG_INFINITY);
    }
    let Some(m) = DATE_TIME.captures(iso) else {
        return match DATE.captures(iso) {
            Some(d) => {
                let mut year = num(d.get(1));
                if d.get(4).is_some() {
                    year = -(year - 1);
                }
                JsValue::Date(utc_ms(year, num(d.get(2)) - 1, num(d.get(3)), 0, 0, 0, 0.0))
            }
            None => JsValue::Null,
        };
    };
    let mut year = num(m.get(1));
    if m.get(8).is_some() {
        year = -(year - 1);
    }
    let ms = m
        .get(7)
        .map_or(0.0, |f| 1000.0 * parse_float(&JsValue::from(f.as_str())));
    let mut time = utc_ms(
        year,
        num(m.get(2)) - 1,
        num(m.get(3)),
        num(m.get(4)),
        num(m.get(5)),
        num(m.get(6)),
        ms,
    );
    // a zone offset applies; without one the time is local (= UTC here)
    if let Some(offset) = time_zone_offset(iso) {
        time -= offset as f64;
    }
    JsValue::Date(time)
}

fn time_zone_offset(iso: &str) -> Option<i64> {
    if iso.ends_with("+00") {
        return Some(0);
    }
    let time_part = iso.split(' ').nth(1)?;
    let zone = TIME_ZONE.captures(time_part)?;
    let kind = zone.get(1)?.as_str();
    if kind == "Z" {
        return Some(0);
    }
    let sign = if kind == "-" { -1 } else { 1 };
    // parseInt(undefined) is NaN: an hours-less zone gives NaN in Node
    let offset = num(zone.get(2)) * 3600 + num(zone.get(3)) * 60 + num(zone.get(4));
    Some(offset * sign * 1000)
}

static INTERVAL: LazyLock<Regex> = LazyLock::new(|| {
    let ws = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
    let number = r"([+-]?[0-9]+)";
    let parts = [
        format!("{number}{ws}+years?"),
        format!("{number}{ws}+mons?"),
        format!("{number}{ws}+days?"),
        r"([+-])?([0-9]*):([0-9][0-9]):([0-9][0-9])\.?([0-9]{1,6})?".to_owned(),
    ];
    let joined = parts
        .iter()
        .map(|p| format!("({p})?"))
        .collect::<Vec<_>>()
        .join(&format!("{ws}*"));
    Regex::new(&joined).expect("regex")
});

/// postgres-interval `parse`: non-zero parts only, in this order.
pub fn parse_interval(text: &str) -> JsValue {
    let mut out = IndexMap::new();
    if text.is_empty() {
        return JsValue::Object(out);
    }
    let Some(m) = INTERVAL.captures(text) else {
        return JsValue::Object(out);
    };
    let negative = m.get(8).map(|g| g.as_str()) == Some("-");
    for (name, position) in [
        ("years", 2),
        ("months", 4),
        ("days", 6),
        ("hours", 9),
        ("minutes", 10),
        ("seconds", 11),
        ("milliseconds", 12),
    ] {
        let Some(value) = m
            .get(position)
            .map(|g| g.as_str())
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let mut v = if name == "milliseconds" {
            let micro = format!("{value}{}", &"000000"[value.len().min(6)..]);
            micro.parse::<f64>().unwrap_or(f64::NAN) / 1000.0
        } else {
            parse_int(&JsValue::from(value))
        };
        if v == 0.0 || v.is_nan() {
            continue;
        }
        if negative && matches!(name, "hours" | "minutes" | "seconds" | "milliseconds") {
            v = -v;
        }
        out.insert(name.to_owned(), JsValue::Number(v));
    }
    JsValue::Object(out)
}

/// postgres-array `parse(source, transform)`.
pub fn array(source: &str, transform: &dyn Fn(&str) -> JsValue) -> JsValue {
    let units: Vec<u16> = source.encode_utf16().collect();
    let mut parser = ArrayParser {
        source: &units,
        position: 0,
    };
    JsValue::Array(parser.parse(false, transform))
}

struct ArrayParser<'a> {
    source: &'a [u16],
    position: usize,
}

impl ArrayParser<'_> {
    fn next_character(&mut self) -> (Option<u16>, bool) {
        let c = self.source.get(self.position).copied();
        self.position += 1;
        if c == Some(u16::from(b'\\')) {
            let v = self.source.get(self.position).copied();
            self.position += 1;
            return (v, true);
        }
        (c, false)
    }

    fn parse(&mut self, nested: bool, transform: &dyn Fn(&str) -> JsValue) -> Vec<JsValue> {
        let mut entries = Vec::new();
        let mut recorded: Vec<u16> = Vec::new();
        let mut dimension = 0;
        let mut quote = false;
        let new_entry =
            |recorded: &mut Vec<u16>, entries: &mut Vec<JsValue>, include_empty: bool| {
                if !recorded.is_empty() || include_empty {
                    let entry = String::from_utf16_lossy(recorded);
                    let value = if entry == "NULL" && !include_empty {
                        JsValue::Null
                    } else {
                        transform(&entry)
                    };
                    entries.push(value);
                    recorded.clear();
                }
            };
        // consumeDimensions
        if self.source.first() == Some(&u16::from(b'[')) {
            while self.position < self.source.len() {
                let (c, _) = self.next_character();
                if c == Some(u16::from(b'=')) {
                    break;
                }
            }
        }
        while self.position < self.source.len() {
            let (c, escaped) = self.next_character();
            let Some(c) = c else { break };
            match c {
                0x7B if !quote => {
                    dimension += 1;
                    if dimension > 1 {
                        let mut inner = ArrayParser {
                            source: &self.source[self.position - 1..],
                            position: 0,
                        };
                        entries.push(JsValue::Array(inner.parse(true, transform)));
                        self.position += inner.position.saturating_sub(2);
                    }
                }
                0x7D if !quote => {
                    dimension -= 1;
                    if dimension == 0 {
                        new_entry(&mut recorded, &mut entries, false);
                        if nested {
                            return entries;
                        }
                    }
                }
                0x22 if !escaped => {
                    if quote {
                        new_entry(&mut recorded, &mut entries, true);
                    }
                    quote = !quote;
                }
                0x2C if !quote => new_entry(&mut recorded, &mut entries, false),
                other => recorded.push(other),
            }
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_intervals() {
        assert_eq!(parse_date("2024-01-02"), JsValue::Date(1_704_153_600_000.0));
        assert_eq!(
            parse_date("2024-01-02 03:04:05"),
            JsValue::Date(1_704_164_645_000.0)
        );
        assert_eq!(
            parse_date("2024-01-02 03:04:05+00"),
            JsValue::Date(1_704_164_645_000.0)
        );
        assert_eq!(
            parse_date("2024-01-02 05:04:05.5+02"),
            JsValue::Date(1_704_164_645_500.0)
        );
        assert_eq!(
            parse_interval("1 day 02:03:04").to_json_string().unwrap(),
            r#"{"days":1,"hours":2,"minutes":3,"seconds":4}"#
        );
        assert_eq!(
            parse_interval("-01:00:00.25").to_json_string().unwrap(),
            r#"{"hours":-1,"milliseconds":-250}"#
        );
    }

    #[test]
    fn arrays() {
        let a = array(r#"{1,NULL,"x,y","a\"b",{2,3}}"#, &|e| JsValue::from(e));
        assert_eq!(
            a.to_json_string().unwrap(),
            r#"["1",null,"x,y","a\"b",["2","3"]]"#
        );
    }
}
