//! Geometry helpers (`src/utils.ts:552`): `wktToGeoJSON`, which despite its
//! name reads hex WKB/EWKB as PostGIS returns it (P-151). Node's deprecated
//! `metersToDecimalDegrees` is not ported (P-007).
//!
//! The WKB reader follows `wkx` 0.5 exactly rather than `geozero`: wkx's
//! GeoJSON keeps NaN coordinates for `POINT EMPTY`, drops M values, never
//! writes a CRS member, and decides between ISO (`1000`-style) and EWKB
//! (flag bits) type codes exactly like wkx (`parse_geometry`). Pinned by
//! the `wktToGeoJSON` goldens in `parity/fixtures/utils.json`.

use indexmap::IndexMap;

use crate::js::{JsThrow, to_js_string, truthy};
use crate::value::JsValue;

/// `Buffer.from(hex, "hex")`: decodes pairs up to the first invalid one;
/// a trailing odd digit is ignored.
pub fn buffer_from_hex(hex: &str) -> Vec<u8> {
    let digits: Vec<Option<u8>> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect();
    let mut out = Vec::with_capacity(digits.len() / 2);
    for pair in digits.as_chunks::<2>().0 {
        match (pair[0], pair[1]) {
            (Some(hi), Some(lo)) => out.push(hi << 4 | lo),
            _ => break,
        }
    }
    out
}

/// `wktToGeoJSON(value)`: falsy -> `null`; otherwise
/// `wkx.Geometry.parse(Buffer.from(value, "hex")).toGeoJSON()`.
pub fn wkt_to_geojson(value: &JsValue) -> Result<JsValue, JsThrow> {
    if !truthy(value) {
        return Ok(JsValue::Null);
    }
    let bytes = buffer_from_hex(&to_js_string(value));
    let mut reader = Reader {
        bytes: &bytes,
        pos: 0,
        big_endian: false,
    };
    parse_geometry(&mut reader, false)
}

/// Node's `ERR_BUFFER_OUT_OF_BOUNDS` message.
pub const BUFFER_OUT_OF_BOUNDS: &str = "Attempt to access memory outside buffer bounds";

/// The enumerable properties of the Node error a geometry read throws
/// (`{ code }`; `JSON.stringify` of other errors is `{}`).
pub fn node_error_object(message: &str) -> serde_json::Value {
    if message == BUFFER_OUT_OF_BOUNDS {
        serde_json::json!({ "code": "ERR_BUFFER_OUT_OF_BOUNDS" })
    } else if message.starts_with("The value of \"offset\" is out of range") {
        serde_json::json!({ "code": "ERR_OUT_OF_RANGE" })
    } else {
        serde_json::json!({})
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], JsThrow> {
        let end = self.pos + N;
        let Some(slice) = self.bytes.get(self.pos..end) else {
            // Node `boundsError(offset, buf.length - byteLength)`
            if self.bytes.len() < N {
                return Err(JsThrow(BUFFER_OUT_OF_BOUNDS.to_owned()));
            }
            return Err(JsThrow(format!(
                "The value of \"offset\" is out of range. It must be >= 0 and <= {}. Received {}",
                self.bytes.len() - N,
                self.pos
            )));
        };
        self.pos = end;
        Ok(slice.try_into().expect("slice of N bytes"))
    }
    fn u8(&mut self) -> Result<u8, JsThrow> {
        Ok(self.take::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32, JsThrow> {
        let b = self.take::<4>()?;
        Ok(if self.big_endian {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }
    fn f64(&mut self) -> Result<f64, JsThrow> {
        let b = self.take::<8>()?;
        Ok(if self.big_endian {
            f64::from_be_bytes(b)
        } else {
            f64::from_le_bytes(b)
        })
    }
}

#[derive(Clone, Copy)]
struct Dims {
    has_z: bool,
    has_m: bool,
}

fn geojson(kind: &str, member: &str, value: JsValue) -> JsValue {
    JsValue::Object(IndexMap::from([
        ("type".to_owned(), JsValue::from(kind)),
        (member.to_owned(), value),
    ]))
}

fn read_point(r: &mut Reader<'_>, dims: Dims) -> Result<JsValue, JsThrow> {
    let x = r.f64()?;
    let y = r.f64()?;
    let mut coords = vec![JsValue::Number(x), JsValue::Number(y)];
    if dims.has_z {
        coords.push(JsValue::Number(r.f64()?));
    }
    if dims.has_m {
        r.f64()?; // M is read and dropped
    }
    Ok(JsValue::Array(coords))
}

fn read_points(r: &mut Reader<'_>, dims: Dims) -> Result<JsValue, JsThrow> {
    let n = r.u32()?;
    Ok(JsValue::Array(
        (0..n)
            .map(|_| read_point(r, dims))
            .collect::<Result<_, _>>()?,
    ))
}

/// Polygon coordinates: the exterior ring only when it has points, then
/// every interior ring.
fn read_rings(r: &mut Reader<'_>, dims: Dims) -> Result<JsValue, JsThrow> {
    let ring_count = r.u32()?;
    let mut rings = Vec::new();
    for i in 0..ring_count {
        let ring = read_points(r, dims)?;
        let empty_exterior = i == 0 && matches!(&ring, JsValue::Array(points) if points.is_empty());
        if !empty_exterior {
            rings.push(ring);
        }
    }
    Ok(JsValue::Array(rings))
}

fn coordinates(geometry: JsValue) -> JsValue {
    match geometry {
        JsValue::Object(mut map) => map.shift_remove("coordinates").unwrap_or_default(),
        other => other,
    }
}

/// `Geometry._parseWkb` followed by `toGeoJSON()`.
fn parse_geometry(r: &mut Reader<'_>, parent_is_ewkb: bool) -> Result<JsValue, JsThrow> {
    r.big_endian = r.u8()? == 0;
    let wkb_type = r.u32()?;
    let has_srid = wkb_type & 0x2000_0000 != 0;
    let is_ewkb = wkb_type & 0xE000_0000 != 0;
    if has_srid {
        r.u32()?;
    }
    let (geometry_type, dims) = if !is_ewkb && !parent_is_ewkb {
        match wkb_type {
            1000..=1999 => (
                wkb_type - 1000,
                Dims {
                    has_z: true,
                    has_m: false,
                },
            ),
            2000..=2999 => (
                wkb_type - 2000,
                Dims {
                    has_z: false,
                    has_m: true,
                },
            ),
            3000..=3999 => (
                wkb_type - 3000,
                Dims {
                    has_z: true,
                    has_m: true,
                },
            ),
            other => (
                other,
                Dims {
                    has_z: false,
                    has_m: false,
                },
            ),
        }
    } else {
        (
            wkb_type & 0xF,
            Dims {
                has_z: wkb_type & 0x8000_0000 != 0,
                has_m: wkb_type & 0x4000_0000 != 0,
            },
        )
    };
    let collect = |r: &mut Reader<'_>| -> Result<Vec<JsValue>, JsThrow> {
        let n = r.u32()?;
        (0..n).map(|_| parse_geometry(r, is_ewkb)).collect()
    };
    Ok(match geometry_type {
        1 => geojson("Point", "coordinates", read_point(r, dims)?),
        2 => geojson("LineString", "coordinates", read_points(r, dims)?),
        3 => geojson("Polygon", "coordinates", read_rings(r, dims)?),
        4..=6 => {
            let kind =
                ["MultiPoint", "MultiLineString", "MultiPolygon"][geometry_type as usize - 4];
            let children = collect(r)?.into_iter().map(coordinates).collect();
            geojson(kind, "coordinates", JsValue::Array(children))
        }
        7 => geojson(
            "GeometryCollection",
            "geometries",
            JsValue::Array(collect(r)?),
        ),
        other => return Err(JsThrow(format!("GeometryType {other} not supported"))),
    })
}
