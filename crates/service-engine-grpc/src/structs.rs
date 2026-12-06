//! protobufjs conversions between JS values and messages, as grpc-js with
//! `@grpc/proto-loader` (`keepCase`, `longs: String`, `enums: String`,
//! `bytes: Array`) applies them (P-207, P-209):
//!
//! - [`to_object`]: `Type.toObject(decoded)`, the request a method sees:
//!   present fields only, in field-number order, 64-bit integers as
//!   strings, bytes as arrays of numbers;
//! - [`encode_object`]: `Type.encode(Type.fromObject(response))`: JS
//!   coercions per field type (`Number()`, `x | 0`, `x >>> 0`,
//!   `Long.fromValue`, `Boolean()`, `String()`), `null` / `undefined` skipped,
//!   protobufjs' `TypeError`s for objects and arrays of the wrong kind, and
//!   map entries written in JS key order.

use prost_reflect::{
    DynamicMessage, FieldDescriptor, Kind, MapKey, MessageDescriptor, ReflectMessage, Value,
};
use service_engine_core::js::{js_ordered, to_js_string, to_number, truthy};
use service_engine_core::value::JsValue;

/// JS `ToInt32`
fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc().rem_euclid(4294967296.0);
    (m as u32) as i32
}

/// JS `ToUint32`
fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() {
        return 0;
    }
    n.trunc().rem_euclid(4294967296.0) as u32
}

/// `Long.fromNumber(value, unsigned)` as 64 bits.
fn long_from_number(n: f64, unsigned: bool) -> u64 {
    if n.is_nan() {
        return 0;
    }
    if unsigned {
        if n < 0.0 {
            return 0;
        }
        if n >= 18446744073709551616.0 {
            return u64::MAX;
        }
        return n.trunc() as u64;
    }
    if n <= -9223372036854775808.0 {
        return i64::MIN as u64;
    }
    if n + 1.0 >= 9223372036854775808.0 {
        return i64::MAX as u64;
    }
    (n.trunc() as i64) as u64
}

/// JS `parseInt(s, 10)` (NaN when no digits).
fn parse_int(s: &str) -> f64 {
    let t = s.trim_start();
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return f64::NAN;
    }
    let v: f64 = digits.parse().unwrap_or(f64::NAN);
    if neg { -v } else { v }
}

/// `Long.fromString(str, unsigned, 10)`; `Err` where it throws.
fn long_from_string(s: &str, unsigned: bool) -> Result<u64, String> {
    if s.is_empty() {
        return Err("empty string".into());
    }
    if matches!(s, "NaN" | "Infinity" | "+Infinity" | "-Infinity") {
        return Ok(0);
    }
    if let Some(p) = s.find('-') {
        if p > 0 {
            return Err("interior hyphen".into());
        }
        let v = long_from_string(&s[1..], unsigned)?;
        return Ok(v.wrapping_neg());
    }
    let mut result: u64 = 0;
    let units: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < units.len() {
        let size = (units.len() - i).min(8);
        let chunk: String = units[i..i + size].iter().collect();
        let value = long_from_number(parse_int(&chunk), unsigned);
        let power = 10u64.pow(size as u32);
        result = result.wrapping_mul(power).wrapping_add(value);
        i += 8;
    }
    Ok(result)
}

/// `Long.fromValue(value)` as 64 bits.
fn long_from_value(v: &JsValue, unsigned: bool) -> Result<u64, String> {
    match v {
        JsValue::Number(n) => Ok(long_from_number(*n, unsigned)),
        JsValue::String(s) => long_from_string(s, unsigned),
        _ => Ok(0),
    }
}

fn is_object(v: &JsValue) -> bool {
    // `typeof v === "object"` (null included)
    matches!(
        v,
        JsValue::Null
            | JsValue::Object(_)
            | JsValue::Array(_)
            | JsValue::Date(_)
            | JsValue::Buffer(_)
    )
}

fn type_error(field: &FieldDescriptor, expected: &str) -> String {
    format!(
        ".{}.{}: {expected} expected",
        field.parent_message().full_name(),
        field.name()
    )
}

/// The JS property name of a field: the proto name (`keepCase`), except
/// protobufjs' bundled `google.protobuf` types, which use camelCase.
pub fn js_name(field: &FieldDescriptor) -> String {
    if field.parent_message().package_name() == "google.protobuf" {
        field.json_name().to_owned()
    } else {
        field.name().to_owned()
    }
}

fn member<'a>(object: &'a JsValue, key: &str) -> Option<&'a JsValue> {
    match object {
        JsValue::Object(map) => map.get(key),
        _ => None,
    }
}

fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        if v < 0x80 {
            buf.push(v as u8);
            return;
        }
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

fn put_tag(buf: &mut Vec<u8>, number: u32, wire: u32) {
    put_varint(buf, (u64::from(number) << 3) | u64::from(wire));
}

fn put_bytes(buf: &mut Vec<u8>, number: u32, bytes: &[u8]) {
    put_tag(buf, number, 2);
    put_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

/// One converted scalar (or nested message) written with its tag; `Ok(false)`
/// when protobufjs leaves it unset (an unknown enum value).
fn put_value(buf: &mut Vec<u8>, number: u32, kind: &Kind, v: &JsValue) -> Result<bool, String> {
    match kind {
        Kind::Double => {
            put_tag(buf, number, 1);
            buf.extend_from_slice(&to_number(v).to_le_bytes());
        }
        Kind::Float => {
            put_tag(buf, number, 5);
            buf.extend_from_slice(&(to_number(v) as f32).to_le_bytes());
        }
        Kind::Int32 => {
            put_tag(buf, number, 0);
            put_varint(buf, i64::from(to_int32(to_number(v))) as u64);
        }
        Kind::Sint32 => {
            let n = to_int32(to_number(v));
            put_tag(buf, number, 0);
            put_varint(buf, u64::from(((n << 1) ^ (n >> 31)) as u32));
        }
        Kind::Sfixed32 => {
            put_tag(buf, number, 5);
            buf.extend_from_slice(&to_int32(to_number(v)).to_le_bytes());
        }
        Kind::Uint32 => {
            put_tag(buf, number, 0);
            put_varint(buf, u64::from(to_uint32(to_number(v))));
        }
        Kind::Fixed32 => {
            put_tag(buf, number, 5);
            buf.extend_from_slice(&to_uint32(to_number(v)).to_le_bytes());
        }
        Kind::Int64 | Kind::Uint64 => {
            put_tag(buf, number, 0);
            put_varint(buf, long_from_value(v, *kind == Kind::Uint64)?);
        }
        Kind::Sint64 => {
            let n = long_from_value(v, false)? as i64;
            put_tag(buf, number, 0);
            put_varint(buf, ((n << 1) ^ (n >> 63)) as u64);
        }
        Kind::Sfixed64 | Kind::Fixed64 => {
            put_tag(buf, number, 1);
            buf.extend_from_slice(&long_from_value(v, *kind == Kind::Fixed64)?.to_le_bytes());
        }
        Kind::Bool => {
            put_tag(buf, number, 0);
            put_varint(buf, u64::from(truthy(v)));
        }
        Kind::String => put_bytes(buf, number, to_js_string(v).as_bytes()),
        Kind::Bytes => {
            let bytes: Vec<u8> = match v {
                JsValue::Buffer(b) => b.clone(),
                JsValue::Array(items) => items
                    .iter()
                    .map(|i| to_uint32(to_number(i)) as u8)
                    .collect(),
                JsValue::String(s) => s.as_bytes().to_vec(),
                _ => Vec::new(),
            };
            put_bytes(buf, number, &bytes);
        }
        Kind::Enum(e) => {
            let n = match v {
                JsValue::String(name) => match e.get_value_by_name(name) {
                    Some(ev) => ev.number(),
                    None => return Ok(false),
                },
                JsValue::Number(n) => *n as i32,
                _ => return Ok(false),
            };
            put_tag(buf, number, 0);
            put_varint(buf, i64::from(n) as u64);
        }
        Kind::Message(m) => {
            let nested = encode_object(m, v)?;
            put_bytes(buf, number, &nested);
        }
    }
    Ok(true)
}

/// `Type.encode(Type.fromObject(object)).finish()`: protobufjs' coercions
/// and field presence (every non-null member is written), fields in number
/// order, map entries in JS key order. `Err` carries the thrown message.
pub fn encode_object(desc: &MessageDescriptor, object: &JsValue) -> Result<Vec<u8>, String> {
    if matches!(object, JsValue::Null | JsValue::Undefined) {
        return Err(format!(
            "Cannot read properties of {} (reading 'x')",
            to_js_string(object)
        ));
    }
    let mut fields: Vec<FieldDescriptor> = desc.fields().collect();
    fields.sort_by_key(FieldDescriptor::number);
    let mut buf = Vec::new();
    for field in fields {
        let Some(value) = member(object, &js_name(&field)) else {
            continue;
        };
        let number = field.number();
        if field.is_map() {
            if !truthy(value) {
                continue;
            }
            let JsValue::Object(map) = value else {
                return Err(type_error(&field, "object"));
            };
            let Kind::Message(entry) = field.kind() else {
                continue;
            };
            let key_field = entry.map_entry_key_field();
            let value_field = entry.map_entry_value_field();
            for (k, v) in js_ordered(map) {
                if let Kind::Message(_) = value_field.kind()
                    && !is_object(v)
                {
                    return Err(type_error(&field, "object"));
                }
                let mut entry_buf = Vec::new();
                put_value(
                    &mut entry_buf,
                    key_field.number(),
                    &key_field.kind(),
                    &JsValue::String(k.clone()),
                )?;
                put_value(&mut entry_buf, value_field.number(), &value_field.kind(), v)?;
                put_bytes(&mut buf, number, &entry_buf);
            }
        } else if field.is_list() {
            if !truthy(value) {
                continue;
            }
            let JsValue::Array(items) = value else {
                return Err(type_error(&field, "array"));
            };
            for item in items {
                if let Kind::Message(_) = field.kind()
                    && !is_object(item)
                {
                    return Err(type_error(&field, "object"));
                }
                put_value(&mut buf, number, &field.kind(), item)?;
            }
        } else {
            if matches!(value, JsValue::Null | JsValue::Undefined) {
                continue;
            }
            if let Kind::Message(_) = field.kind()
                && !is_object(value)
            {
                return Err(type_error(&field, "object"));
            }
            put_value(&mut buf, number, &field.kind(), value)?;
        }
    }
    Ok(buf)
}

fn value_to_js(v: &Value, field: &FieldDescriptor) -> JsValue {
    match v {
        Value::Bool(b) => JsValue::Bool(*b),
        Value::I32(n) => JsValue::Number(f64::from(*n)),
        Value::U32(n) => JsValue::Number(f64::from(*n)),
        Value::I64(n) => JsValue::String(n.to_string()),
        Value::U64(n) => JsValue::String(n.to_string()),
        Value::F32(n) => JsValue::Number(f64::from(*n)),
        Value::F64(n) => JsValue::Number(*n),
        Value::String(s) => JsValue::String(s.clone()),
        Value::Bytes(b) => {
            JsValue::Array(b.iter().map(|x| JsValue::Number(f64::from(*x))).collect())
        }
        Value::EnumNumber(n) => match field.kind() {
            Kind::Enum(e) => e
                .get_value(*n)
                .map_or(JsValue::Number(f64::from(*n)), |ev| {
                    JsValue::String(ev.name().to_owned())
                }),
            _ => JsValue::Number(f64::from(*n)),
        },
        Value::Message(m) => to_object(m),
        Value::List(items) => JsValue::Array(items.iter().map(|i| value_to_js(i, field)).collect()),
        Value::Map(map) => {
            let value_field = match field.kind() {
                Kind::Message(entry) => entry.map_entry_value_field(),
                _ => field.clone(),
            };
            JsValue::Object(
                map.iter()
                    .map(|(k, v)| {
                        let key = match k {
                            MapKey::String(s) => s.clone(),
                            MapKey::Bool(b) => b.to_string(),
                            MapKey::I32(n) => n.to_string(),
                            MapKey::I64(n) => n.to_string(),
                            MapKey::U32(n) => n.to_string(),
                            MapKey::U64(n) => n.to_string(),
                        };
                        (key, value_to_js(v, &value_field))
                    })
                    .collect(),
            )
        }
    }
}

/// `Type.toObject(message, { keepCase, longs: String, enums: String, bytes:
/// Array })`: present fields only, in field-number order.
pub fn to_object(msg: &DynamicMessage) -> JsValue {
    let desc = msg.descriptor();
    let mut fields: Vec<FieldDescriptor> = desc.fields().collect();
    fields.sort_by_key(FieldDescriptor::number);
    let mut out = indexmap::IndexMap::new();
    for field in fields {
        if !msg.has_field(&field) {
            continue;
        }
        let value = msg.get_field(&field);
        out.insert(js_name(&field), value_to_js(&value, &field));
    }
    JsValue::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_integer_coercions() {
        assert_eq!(to_int32(4294967295.0), -1);
        assert_eq!(to_uint32(4294967295.0), 4294967295);
        assert_eq!(to_int32(1234.56), 1234);
        assert_eq!(to_int32(f64::NAN), 0);
        assert_eq!(
            long_from_string("9007199254740993", false).unwrap() as i64,
            9007199254740993
        );
        assert_eq!(long_from_string("1234.56", false).unwrap(), 1234);
        assert_eq!(long_from_string("-5", false).unwrap() as i64, -5);
    }
}
