//! knex-postgis 0.14 (`lib/index.js`, `lib/functions.js`): the functions
//! `toSearchQuery` calls. Each returns `knex.raw("NAME(?, ...)", args)`
//! whose arguments are values or nested raws (`??` identifiers).

use std::sync::LazyLock;

use regex::Regex;

use crate::js::{JsThrow, parse_float, to_number};
use crate::query::{Raw, RawBinding};
use crate::value::JsValue;

/// `utils.isWKT` (case-insensitive; `\s` and `\d` as in JS).
static WKT: LazyLock<Regex> = LazyLock::new(|| {
    let ws = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
    Regex::new(&format!(
        r"(?i)^(srid=[0-9]+;)?(geometry(collection)?|curvepolygon|((multi)?(point|polygon|curve|surface|linestring))|triangle|circularstring|CompoundCurve|PolyhedralSurface|TIN)[{ws}]*\([0-9,{ws}.()+-]*\)"
    ))
    .expect("WKT regex")
});

pub fn is_wkt(value: &str) -> bool {
    WKT.is_match(value)
}

/// `knex.raw('??', [value])`
fn identifier(value: &JsValue) -> RawBinding {
    RawBinding::Raw(Raw::with_bindings(
        "??",
        vec![RawBinding::Value(value.clone())],
    ))
}

/// `formatter.wrapWKT`: a WKT string is a value, anything else an identifier.
pub fn wrap_wkt(value: &JsValue) -> RawBinding {
    match value {
        JsValue::String(s) if is_wkt(s) => RawBinding::Value(value.clone()),
        other => identifier(other),
    }
}

/// `utils.isNumber`: `!isNaN(parseFloat(n)) && isFinite(n)`.
fn is_number(value: &JsValue) -> bool {
    !parse_float(value).is_nan() && to_number(value).is_finite()
}

/// `formatter.wrapNumber`: numbers (and numeric strings) are values, other
/// strings identifiers; anything else throws.
pub fn wrap_number(value: &JsValue) -> Result<RawBinding, JsThrow> {
    if is_number(value) {
        Ok(RawBinding::Value(value.clone()))
    } else if matches!(value, JsValue::String(_)) {
        Ok(identifier(value))
    } else {
        Err(JsThrow("Invalid number provided".to_owned()))
    }
}

/// `postgisFn(name, ...args)`: trailing `undefined` arguments are dropped.
fn postgis_fn(name: &str, args: Vec<RawBinding>) -> Raw {
    let placeholders = vec!["?"; args.len()].join(", ");
    Raw::with_bindings(format!("{name}({placeholders})"), args)
}

/// `st.intersects(geom1, geom2)` with `geom2` already a raw.
pub fn intersects(geom1: &JsValue, geom2: RawBinding) -> Raw {
    postgis_fn("ST_intersects", vec![wrap_wkt(geom1), geom2])
}

/// `st.makeEnvelope(minlon, minlat, maxlon, maxlat, srid)`.
pub fn make_envelope(
    min_lon: &JsValue,
    min_lat: &JsValue,
    max_lon: &JsValue,
    max_lat: &JsValue,
    srid: &JsValue,
) -> Result<Raw, JsThrow> {
    let mut args = vec![
        wrap_number(min_lon)?,
        wrap_number(min_lat)?,
        wrap_number(max_lon)?,
        wrap_number(max_lat)?,
    ];
    if !srid.is_undefined() {
        args.push(wrap_number(srid)?);
    }
    Ok(postgis_fn("ST_MakeEnvelope", args))
}

/// `st.geomFromText(geom, srid)`.
pub fn geom_from_text(geom: &JsValue, srid: &JsValue) -> Result<Raw, JsThrow> {
    let mut args = vec![wrap_wkt(geom)];
    if !srid.is_undefined() {
        args.push(wrap_number(srid)?);
    }
    Ok(postgis_fn("ST_geomFromText", args))
}
