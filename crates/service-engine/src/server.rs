//! The HTTP pipeline of `src/index.ts:135-173` (PARITY §3), as one axum
//! fallback service that reproduces the Koa app, in order:
//!
//! 0. `servedBy` (P23, first, when `servedByHeader` is on):
//!    `x-served-by: <hostname>` on every response, errors included (Koa
//!    re-applies it from `err.headers`, after the CORS error headers).
//! 1. `@koa/cors` 5 defaults: `Vary: Origin`; `Access-Control-Allow-Origin:
//!    *` on every non-`OPTIONS` request (kept on errors); a preflight
//!    (`OPTIONS` + `Access-Control-Request-Method`) answers 204 at once.
//! 2. `@koa/bodyparser` 6 for every method: JSON (strict, 1mb) and
//!    urlencoded forms (`qs`, 56kb), gzip / deflate / br bodies inflated
//!    (inflation 2.1); anything else is `{}`; a parse error
//!    logs `body parse error` and answers 422 text (P-050).
//! 3. the request id (`x-request-id`, `service_call` log, P-051).
//! 4. `koa-compress` 5.3: `Vary: Accept-Encoding`; bodies of 1kb or more
//!    are compressed with the encoding `negotiator` picks (zstd, br, gzip,
//!    deflate; no `Accept-Encoding` means identity) and sent chunked.
//! 5. the app router, the service router, the GraphQL middleware, then
//!    `allowedMethods()` (P-055).
//! 6. Koa's `respond()` (P-052, P-053) and `ctx.onerror` for exceptions
//!    (500 text, headers reset to the CORS error headers, P-054).
//!
//! tower-http's CORS and compression layers are not used: their preflight
//! status, `Vary` values, header-on-error behavior and size threshold differ
//! from the Koa middleware, and every one of those is pinned by fixtures.

use std::io::Write as _;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use http::{HeaderName, HeaderValue, StatusCode};
use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::Logger;
use service_engine_core::constants::HEADER_SERVED_BY;
use service_engine_core::koa::{KoaBody, KoaRequest, KoaResponse, Middleware};
use service_engine_core::log::Fields;
use service_engine_core::middleware::prep_request_for_service;
use service_engine_core::resource::ThrownError;
use service_engine_core::value::JsValue;
use service_engine_rest::querystring;
use service_engine_rest::{RestRouter, Routed, allowed_methods};

/// `@koa/cors` default `allowMethods`.
const CORS_ALLOW_METHODS: &str = "GET,HEAD,PUT,POST,DELETE,PATCH";
/// The methods the body parser is configured for (`src/index.ts:141-149`).
const PARSED_METHODS: [&str; 7] = ["POST", "PUT", "PATCH", "DELETE", "GET", "HEAD", "OPTIONS"];
/// @koa/bodyparser 6's JSON types (`getMimeTypes`).
const JSON_TYPES: [&str; 6] = [
    "application/json",
    "application/json-patch+json",
    "application/vnd.api+json",
    "application/csp-report",
    "application/reports+json",
    "application/scim+json",
];
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
const JSON_LIMIT: usize = 1024 * 1024;
const FORM_LIMIT: usize = 56 * 1024;
/// koa-compress `threshold`
const COMPRESS_THRESHOLD: usize = 1024;
/// koa-compress `encodingDefaultPreference` (zstd is kept: Node >= 24's
/// zlib has `createZstdCompress`)
const ENCODING_PREFERENCE: [&str; 5] = ["zstd", "br", "gzip", "deflate", "identity"];
/// zlib's default `chunkSize`: inflated data reaches raw-body in pieces of this size
const ZLIB_CHUNK: usize = 16 * 1024;
/// The methods Node's HTTP parser accepts (`http.METHODS`); anything else
/// is answered `400 Bad Request` before the app runs.
const NODE_METHODS: [&str; 34] = [
    "ACL",
    "BIND",
    "CHECKOUT",
    "CONNECT",
    "COPY",
    "DELETE",
    "GET",
    "HEAD",
    "LINK",
    "LOCK",
    "M-SEARCH",
    "MERGE",
    "MKACTIVITY",
    "MKCALENDAR",
    "MKCOL",
    "MOVE",
    "NOTIFY",
    "OPTIONS",
    "PATCH",
    "POST",
    "PROPFIND",
    "PROPPATCH",
    "PURGE",
    "PUT",
    "QUERY",
    "REBIND",
    "REPORT",
    "SEARCH",
    "SOURCE",
    "SUBSCRIBE",
    "TRACE",
    "UNBIND",
    "UNLINK",
    "UNLOCK",
];

/// The Koa application.
pub struct KoaApp {
    logger: Logger,
    rest: RestRouter,
    graphql: Option<Arc<dyn Middleware>>,
    /// `x-served-by` (`None` when `servedByHeader: false`)
    served_by: Option<String>,
}

/// Assemble the full HTTP app.
pub fn build_app(logger: Logger, rest: RestRouter, graphql: Option<Arc<dyn Middleware>>) -> Router {
    build_app_with(logger, rest, graphql, None)
}

/// [`build_app`] sending `x-served-by: <served_by>` on every response
/// when given (P23).
pub fn build_app_with(
    logger: Logger,
    rest: RestRouter,
    graphql: Option<Arc<dyn Middleware>>,
    served_by: Option<String>,
) -> Router {
    let app = Arc::new(KoaApp {
        logger,
        rest,
        graphql,
        served_by,
    });
    Router::new().fallback(move |req: Request| {
        let app = Arc::clone(&app);
        async move { app.handle(req).await }
    })
}

/// A Koa `HttpError` / exception on its way to `ctx.onerror`.
struct KoaError {
    status: u16,
    /// `err.expose ? err.message : statuses[status]`
    message: String,
}

impl KoaError {
    fn internal(message: &str) -> Self {
        // Koa's default `error` listener
        eprintln!("\n  {message}\n");
        Self {
            status: 500,
            message: "Internal Server Error".into(),
        }
    }
}

fn reason(status: u16) -> String {
    StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("")
        .to_owned()
}

fn header_pairs(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect()
}

fn build(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let map = response.headers_mut();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            map.append(name, value);
        }
    }
    response
}

/// `ctx.onerror(err)`: every header is dropped except `err.headers`, the
/// body is the (exposed) message as text.
fn error_response(error: KoaError, error_headers: Vec<(String, String)>) -> Response {
    let mut headers = error_headers;
    headers.push(("content-type".into(), "text/plain; charset=utf-8".into()));
    headers.push(("content-length".into(), error.message.len().to_string()));
    build(error.status, headers, error.message.into_bytes())
}

/// type-is: the media type of `content-type`, when the request has a body.
fn body_media_type(req: &KoaRequest) -> Option<String> {
    let has_body = req.headers.iter().any(|(k, _)| k == "transfer-encoding")
        || req
            .headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .is_some_and(|(_, v)| {
                let t = v.trim();
                t.is_empty() || t.parse::<f64>().is_ok()
            });
    if !has_body {
        return None;
    }
    let content_type = req.get("content-type");
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    (!media.is_empty()).then_some(media)
}

/// What the body parser rejects with, as bunyan logs it: the error's
/// enumerable properties (`JSON.stringify(err)`).
type BodyError = Value;

/// raw-body's 413 when the declared length is over the limit.
fn too_large_declared(length: usize, limit: usize) -> BodyError {
    json!({
        "message": "request entity too large",
        "expected": length,
        "length": length,
        "limit": limit,
        "type": "entity.too.large",
    })
}

/// raw-body's 413 when the data read so far passes the limit.
fn too_large_received(limit: usize, received: usize) -> BodyError {
    json!({
        "message": "request entity too large",
        "limit": limit,
        "received": received,
        "type": "entity.too.large",
    })
}

/// zlib's stream errors (`errno`, `code` are the enumerable properties).
fn zlib_error(truncated: bool) -> BodyError {
    if truncated {
        json!({ "errno": -5, "code": "Z_BUF_ERROR" })
    } else {
        json!({ "errno": -3, "code": "Z_DATA_ERROR" })
    }
}

/// `zlib.Unzip()` (what inflation pipes gzip and deflate bodies through):
/// gzip or zlib by the magic bytes, output read in zlib-sized chunks so a
/// limit error reports the same `received` as raw-body.
fn unzip(bytes: &[u8], limit: usize) -> Result<Vec<u8>, BodyError> {
    use std::io::Read as _;
    if bytes.is_empty() {
        return Err(zlib_error(true));
    }
    let mut reader: Box<dyn std::io::Read + '_> = if bytes.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(bytes))
    } else {
        Box::new(flate2::read::ZlibDecoder::new(bytes))
    };
    let mut out = Vec::new();
    let mut chunk = vec![0u8; ZLIB_CHUNK];
    loop {
        // fill a whole zlib chunk before raw-body sees it
        let mut filled = 0;
        while filled < ZLIB_CHUNK {
            match reader.read(&mut chunk[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) => return Err(zlib_error(e.kind() == std::io::ErrorKind::UnexpectedEof)),
            }
        }
        if filled == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&chunk[..filled]);
        if out.len() > limit {
            return Err(too_large_received(limit, out.len()));
        }
    }
}

/// `zlib.createBrotliDecompress()` (inflation >= 2.1 pipes `br` bodies
/// through it), output in zlib-sized chunks like [`unzip`]. Bytes after the
/// end of the brotli stream are ignored, as in Node. A truncated stream logs
/// Node's `Z_BUF_ERROR`; a corrupt one logs `Decompression failed`, without
/// Node's per-cause `ERR__ERROR_FORMAT_*` code (the error is only logged).
fn unbrotli(bytes: &[u8], limit: usize) -> Result<Vec<u8>, BodyError> {
    use brotli::{BrotliDecompressStream, BrotliResult, BrotliState, HeapAlloc, HuffmanCode};
    let mut state = BrotliState::new(
        HeapAlloc::<u8>::default(),
        HeapAlloc::<u32>::default(),
        HeapAlloc::<HuffmanCode>::default(),
    );
    let (mut available_in, mut input_offset, mut total_out) = (bytes.len(), 0, 0);
    let mut out = Vec::new();
    let mut chunk = vec![0u8; ZLIB_CHUNK];
    loop {
        let (mut available_out, mut output_offset) = (ZLIB_CHUNK, 0);
        let result = BrotliDecompressStream(
            &mut available_in,
            &mut input_offset,
            bytes,
            &mut available_out,
            &mut output_offset,
            &mut chunk,
            &mut total_out,
            &mut state,
        );
        out.extend_from_slice(&chunk[..output_offset]);
        if out.len() > limit {
            return Err(too_large_received(limit, out.len()));
        }
        match result {
            BrotliResult::ResultSuccess => return Ok(out),
            // the chunk is full
            BrotliResult::NeedsMoreOutput => {}
            BrotliResult::NeedsMoreInput => return Err(zlib_error(true)),
            BrotliResult::ResultFailure => {
                return Err(json!({ "message": "Decompression failed" }));
            }
        }
    }
}

/// raw-body over the request stream: the data as it arrives, failing once
/// more than `limit` bytes were received.
async fn read_limited(body: Body, limit: Option<usize>) -> Result<Vec<u8>, BodyError> {
    use http_body_util::BodyExt as _;
    let mut body = body;
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return Err(json!({ "code": "ECONNABORTED" }));
        };
        if let Ok(data) = frame.into_data() {
            out.extend_from_slice(&data);
            if let Some(limit) = limit
                && out.len() > limit
            {
                return Err(too_large_received(limit, out.len()));
            }
        }
    }
    Ok(out)
}

/// bourne's `protoAction: "error"`: an own `__proto__` key anywhere.
fn has_proto_key(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.contains_key("__proto__") || map.values().any(has_proto_key),
        Value::Array(items) => items.iter().any(has_proto_key),
        _ => false,
    }
}

/// `@koa/bodyparser`: `ctx.request.body` (co-body's json / form parsers).
async fn parse_body(req: &KoaRequest, body: Body) -> Result<JsValue, BodyError> {
    if !PARSED_METHODS.contains(&req.method.as_str()) {
        return Ok(JsValue::Undefined);
    }
    let media = body_media_type(req);
    let (is_json, limit) = match media.as_deref() {
        Some(m) if JSON_TYPES.contains(&m) => (true, JSON_LIMIT),
        Some(FORM_TYPE) => (false, FORM_LIMIT),
        _ => return Ok(JsValue::Object(IndexMap::new())),
    };
    // `req.headers['content-encoding'] || 'identity'`, matched exactly by inflation
    let encoding = match req.get("content-encoding") {
        e if e.is_empty() => "identity".to_owned(),
        e => e,
    };
    let bytes = match encoding.as_str() {
        "identity" => {
            // `if (len && encoding === 'identity') opts.length = ~~len`
            let declared = req.get("content-length").trim().parse::<usize>().ok();
            if let Some(length) = declared.filter(|&n| n > limit) {
                return Err(too_large_declared(length, limit));
            }
            read_limited(body, Some(limit)).await?
        }
        "gzip" | "deflate" => {
            let raw = read_limited(body, None).await?;
            unzip(&raw, limit)?
        }
        "br" => {
            let raw = read_limited(body, None).await?;
            unbrotli(&raw, limit)?
        }
        // inflation: `Unsupported Content-Encoding`, `err.status = 415`
        _ => return Err(json!({ "status": 415 })),
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // a parse failure: `err.status = 400; err.body = str`
    let rejected = || json!({ "status": 400, "body": text });
    if is_json {
        // co-body strict mode: empty -> {}, otherwise an object or array
        if text.is_empty() {
            return Ok(JsValue::Object(IndexMap::new()));
        }
        let first = text
            .trim_start_matches([' ', '\t', '\n', '\r'])
            .chars()
            .next();
        if !matches!(first, Some('{' | '[')) {
            return Err(rejected());
        }
        let value: Value = serde_json::from_str(text).map_err(|_| rejected())?;
        if has_proto_key(&value) {
            return Err(rejected());
        }
        Ok(JsValue::from(value))
    } else {
        Ok(JsValue::Object(querystring::parse_form(text)))
    }
}

struct EncodingSpec {
    encoding: String,
    q: f64,
    i: usize,
}

/// negotiator 1.1 `parseAcceptEncoding`
fn parse_accept_encoding(accept: &str) -> Vec<EncodingSpec> {
    let mut specs = Vec::new();
    let mut has_identity = false;
    let mut min_quality: f64 = 1.0;
    let parts: Vec<&str> = accept.split(',').collect();
    for (i, part) in parts.iter().enumerate() {
        let part = part.trim();
        let (name, params) = match part.split_once(';') {
            Some((n, p)) => (n.trim(), Some(p)),
            None => (part, None),
        };
        if name.is_empty() || name.contains(char::is_whitespace) {
            continue;
        }
        let mut q = 1.0;
        if let Some(params) = params {
            for p in params.split(';') {
                let kv: Vec<&str> = p.trim().split('=').collect();
                if kv[0] == "q" {
                    q = js_parse_float(kv.get(1).copied().unwrap_or(""));
                    break;
                }
            }
        }
        has_identity |= name.eq_ignore_ascii_case("identity") || name == "*";
        min_quality = min_quality.min(if q == 0.0 || q.is_nan() { 1.0 } else { q });
        specs.push(EncodingSpec {
            encoding: name.to_owned(),
            q,
            i,
        });
    }
    if !has_identity {
        specs.push(EncodingSpec {
            encoding: "identity".into(),
            q: min_quality,
            i: parts.len(),
        });
    }
    specs
}

/// JS `parseFloat` (leading numeric prefix, NaN otherwise).
fn js_parse_float(s: &str) -> f64 {
    let s = s.trim_start();
    let mut end = 0;
    let bytes = s.as_bytes();
    let mut seen_dot = false;
    let mut seen_digit = false;
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    while end < bytes.len() {
        match bytes[end] {
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot => seen_dot = true,
            _ => break,
        }
        end += 1;
    }
    if !seen_digit {
        return f64::NAN;
    }
    s[..end].parse().unwrap_or(f64::NAN)
}

/// koa-compress: the negotiated encoding, `None` for identity.
fn negotiate(accept: &str) -> Option<&'static str> {
    let accept = match accept {
        "*" => "gzip",
        "" => "identity",
        other => other,
    };
    let specs = parse_accept_encoding(accept);
    struct Priority {
        index: usize,
        o: isize,
        q: f64,
        s: u8,
    }
    let mut priorities: Vec<Priority> = Vec::new();
    for (index, encoding) in ENCODING_PREFERENCE.iter().enumerate() {
        let mut priority = Priority {
            index,
            o: -1,
            q: 0.0,
            s: 0,
        };
        for spec in &specs {
            let s = if spec.encoding.eq_ignore_ascii_case(encoding) {
                1
            } else if spec.encoding == "*" {
                0
            } else {
                continue;
            };
            let candidate = Priority {
                index,
                o: spec.i as isize,
                q: spec.q,
                s,
            };
            // `(priority.s - spec.s || priority.q - spec.q || priority.o - spec.o) < 0`
            let ds = f64::from(priority.s) - f64::from(candidate.s);
            let dq = priority.q - candidate.q;
            let d = if ds != 0.0 {
                ds
            } else if dq != 0.0 && !dq.is_nan() {
                dq
            } else {
                (priority.o - candidate.o) as f64
            };
            if d < 0.0 {
                priority = candidate;
            }
        }
        priorities.push(priority);
    }
    let mut accepted: Vec<&Priority> = priorities.iter().filter(|p| p.q > 0.0).collect();
    accepted.sort_by(|a, b| {
        b.q.partial_cmp(&a.q)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.index.cmp(&b.index))
    });
    match accepted.first().map(|p| ENCODING_PREFERENCE[p.index]) {
        Some("identity") | None => None,
        Some(encoding) => Some(encoding),
    }
}

fn compress(encoding: &str, body: &[u8]) -> Vec<u8> {
    let result = match encoding {
        "zstd" => zstd::encode_all(body, zstd::DEFAULT_COMPRESSION_LEVEL),
        "gzip" => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(body).and_then(|()| e.finish())
        }
        "deflate" => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(body).and_then(|()| e.finish())
        }
        _ => {
            let mut out = Vec::new();
            {
                let mut e = brotli::CompressorWriter::new(&mut out, 4096, 4, 22);
                let _ = e.write_all(body);
            }
            Ok(out)
        }
    };
    result.unwrap_or_default()
}

impl KoaApp {
    /// `servedBy`'s header, set first: on every response the middleware
    /// lets through.
    fn served_first(&self, mut headers: Vec<(String, String)>) -> Vec<(String, String)> {
        if let Some(value) = &self.served_by {
            headers.insert(0, (HEADER_SERVED_BY.to_owned(), value.clone()));
        }
        headers
    }

    async fn handle(&self, req: Request) -> Response {
        let (parts, body) = req.into_parts();
        // Node's HTTP parser rejects other (and lowercase) methods itself,
        // before the app (and `servedBy`) runs
        if !NODE_METHODS.contains(&parts.method.as_str()) {
            return build(400, vec![("connection".into(), "close".into())], Vec::new());
        }
        let path = parts.uri.path().to_owned();
        let querystring = parts.uri.query().unwrap_or("").to_owned();
        let url = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.to_string(), |pq| pq.as_str().to_owned());
        let mut kreq = KoaRequest {
            method: parts.method.as_str().to_owned(),
            url,
            path,
            query: querystring::parse(&querystring),
            querystring,
            headers: header_pairs(&parts.headers),
            body: JsValue::Undefined,
            req_id: String::new(),
        };

        // 1. CORS
        let is_options = kreq.method == "OPTIONS";
        if is_options && !kreq.get("access-control-request-method").is_empty() {
            let mut headers = vec![
                ("vary".to_owned(), "Origin".to_owned()),
                ("access-control-allow-origin".to_owned(), "*".to_owned()),
                (
                    "access-control-allow-methods".to_owned(),
                    CORS_ALLOW_METHODS.to_owned(),
                ),
            ];
            let request_headers = kreq.get("access-control-request-headers");
            if !request_headers.is_empty() {
                headers.push(("access-control-allow-headers".to_owned(), request_headers));
            }
            return build(204, self.served_first(headers), Vec::new());
        }
        // headers @koa/cors restores on an error (`keepHeadersOnError`),
        // then `servedBy`'s (it wraps @koa/cors)
        let mut error_headers: Vec<(String, String)> = if is_options {
            Vec::new()
        } else {
            vec![
                ("access-control-allow-origin".into(), "*".into()),
                ("vary".into(), "Origin".into()),
            ]
        };
        if let Some(value) = &self.served_by {
            error_headers.push((HEADER_SERVED_BY.to_owned(), value.clone()));
        }

        // 2. body parser
        match parse_body(&kreq, body).await {
            Ok(value) => kreq.body = value,
            Err(err) => {
                let mut fields = Fields::new();
                fields.insert("err".into(), err);
                self.logger.error(fields, "body parse error");
                return error_response(
                    KoaError {
                        status: 422,
                        message: "body parse error".into(),
                    },
                    error_headers,
                );
            }
        }

        // 3. request id
        kreq.req_id = prep_request_for_service(&self.logger, &kreq.method, &kreq.url);

        // 5. routers, GraphQL, allowedMethods
        let mut res = KoaResponse::default();
        // a panic is an exception thrown by a middleware (P3): Koa's
        // `ctx.onerror` answers 500 and the server keeps serving
        match service_engine_core::unwind::catch_panic(self.route(&kreq, &mut res)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return error_response(KoaError::internal(&e.message), error_headers),
            Err(message) => return error_response(KoaError::internal(&message), error_headers),
        }

        // 4. (after next) compression, then 6. respond
        let mut headers: Vec<(String, String)> =
            self.served_first(vec![("vary".into(), "Origin, Accept-Encoding".into())]);
        if !is_options {
            headers.push(("access-control-allow-origin".into(), "*".into()));
        }
        headers.push(("x-request-id".into(), kreq.req_id.clone()));
        for (name, value) in &res.headers {
            headers.push((name.clone(), value.clone()));
        }
        let status = res.effective_status();
        if matches!(status, 204 | 205 | 304) {
            return build(status, headers, Vec::new());
        }
        let is_head = kreq.method == "HEAD";
        let (content_type, bytes) = match &res.body {
            Some(KoaBody::Json(text)) => {
                ("application/json; charset=utf-8", text.clone().into_bytes())
            }
            Some(KoaBody::Text(text)) => {
                let html = text.trim_start().starts_with('<');
                (
                    if html {
                        "text/html; charset=utf-8"
                    } else {
                        "text/plain; charset=utf-8"
                    },
                    text.clone().into_bytes(),
                )
            }
            None if is_head => return build(status, headers, Vec::new()),
            None => {
                let text = reason(status);
                headers.push(("content-type".into(), "text/plain; charset=utf-8".into()));
                headers.push(("content-length".into(), text.len().to_string()));
                return build(status, headers, text.into_bytes());
            }
        };
        // a middleware's `ctx.set("content-type", …)` after `ctx.body = …` wins
        if !res.headers.contains_key("content-type") {
            headers.push(("content-type".into(), content_type.into()));
        }
        let encoding = (!bytes.is_empty() && !is_head && bytes.len() >= COMPRESS_THRESHOLD)
            .then(|| negotiate(&kreq.get("accept-encoding")))
            .flatten();
        match encoding {
            Some(encoding) => {
                headers.push(("content-encoding".into(), encoding.into()));
                // koa-compress removes Content-Length and pipes a stream:
                // the response is chunked
                let mut response = build(status, headers, Vec::new());
                let compressed = bytes::Bytes::from(compress(encoding, &bytes));
                *response.body_mut() = Body::from_stream(futures_util::stream::once(async move {
                    Ok::<_, std::convert::Infallible>(compressed)
                }));
                response
            }
            None => {
                headers.push(("content-length".into(), bytes.len().to_string()));
                if is_head {
                    build(status, headers, Vec::new())
                } else {
                    build(status, headers, bytes)
                }
            }
        }
    }

    async fn route(&self, req: &KoaRequest, res: &mut KoaResponse) -> Result<(), ThrownError> {
        let mut matched: Vec<&'static str> = Vec::new();
        match self.rest.app_routes(req, res).await {
            Routed::Handled => return Ok(()),
            Routed::PathMatched(methods) => matched.extend(methods),
            Routed::NoMatch => {}
        }
        match self.rest.service_routes(req, res).await? {
            Routed::Handled => return Ok(()),
            Routed::PathMatched(methods) => matched.extend(methods),
            Routed::NoMatch => {}
        }
        if let Some(graphql) = &self.graphql {
            graphql.handle(req, res).await?;
        }
        allowed_methods(req, res, &matched);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn brotli_compress(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            e.write_all(data).unwrap();
        }
        out
    }

    /// What `zlib.createBrotliDecompress` gave inflation in Node 26.
    #[test]
    fn unbrotlis_like_node() {
        let body = br#"{"handle":"zz"}"#;
        let packed = brotli_compress(body);
        assert_eq!(unbrotli(&packed, 1024).unwrap(), body);
        // bytes after the brotli stream are ignored
        let trailing = [packed.as_slice(), b"xx"].concat();
        assert_eq!(unbrotli(&trailing, 1024).unwrap(), body);
        // truncated or empty: Z_BUF_ERROR
        assert_eq!(
            unbrotli(&packed[..packed.len() - 3], 1024).unwrap_err(),
            zlib_error(true)
        );
        assert_eq!(unbrotli(b"", 1024).unwrap_err(), zlib_error(true));
        assert_eq!(
            unbrotli(b"notbrotli", 1024).unwrap_err(),
            serde_json::json!({ "message": "Decompression failed" })
        );
        // 40000 bytes come out in 16384 + 16384 + 7232: the limit is per chunk
        let big = brotli_compress(&[b' '; 40_000]);
        assert_eq!(unbrotli(&big, 40_000).unwrap().len(), 40_000);
        assert_eq!(
            unbrotli(&big, 20_000).unwrap_err(),
            too_large_received(20_000, 32_768)
        );
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn request(headers: &[(&str, &str)], body_len: usize) -> KoaRequest {
        let mut headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        headers.push(("content-length".into(), body_len.to_string()));
        KoaRequest {
            method: "POST".into(),
            url: "/x".into(),
            path: "/x".into(),
            query: IndexMap::new(),
            querystring: String::new(),
            headers,
            body: JsValue::Undefined,
            req_id: String::new(),
        }
    }

    async fn parse(headers: &[(&str, &str)], body: Vec<u8>) -> Result<JsValue, BodyError> {
        let req = request(headers, body.len());
        parse_body(&req, Body::from(body)).await
    }

    /// The `err` the "body parse error" record carries, as Node 26 logged it.
    #[tokio::test]
    async fn rejects_bodies_with_nodes_error_objects() {
        let json = ("content-type", "application/json");
        assert_eq!(
            parse(&[json], b"{bad".to_vec()).await.unwrap_err(),
            serde_json::json!({ "status": 400, "body": "{bad" })
        );
        assert_eq!(
            parse(&[json], b"123".to_vec()).await.unwrap_err(),
            serde_json::json!({ "status": 400, "body": "123" })
        );
        // bourne's protoAction "error", at any depth
        assert_eq!(
            parse(&[json], br#"{"a":[{"__proto__":1}]}"#.to_vec())
                .await
                .unwrap_err(),
            serde_json::json!({ "status": 400, "body": r#"{"a":[{"__proto__":1}]}"# })
        );
        assert!(
            parse(&[json], br#"{"constructor":{"prototype":1}}"#.to_vec())
                .await
                .is_ok()
        );
        // inflation 2.1: brotli bodies are decoded
        assert_eq!(
            parse(
                &[json, ("content-encoding", "br")],
                brotli_compress(br#"{"a":1}"#)
            )
            .await
            .unwrap()
            .to_json_value(),
            serde_json::json!({ "a": 1 })
        );
        // inflation: only gzip / deflate / br (exactly), anything else is a 415
        for encoding in ["BR", "GZIP", "zstd"] {
            assert_eq!(
                parse(&[json, ("content-encoding", encoding)], gzip(b"{}"))
                    .await
                    .unwrap_err(),
                serde_json::json!({ "status": 415 })
            );
        }
        assert_eq!(
            parse(&[json, ("content-encoding", "gzip")], b"notgzip".to_vec())
                .await
                .unwrap_err(),
            zlib_error(false)
        );
        // an over-limit identity body fails on its declared length
        let big = vec![b' '; JSON_LIMIT + 7];
        assert_eq!(
            parse(&[json], big).await.unwrap_err(),
            too_large_declared(JSON_LIMIT + 7, JSON_LIMIT)
        );
        // application/reports+json is JSON
        assert_eq!(
            parse(
                &[("content-type", "application/reports+json")],
                br#"{"a":1}"#.to_vec()
            )
            .await
            .unwrap()
            .to_json_value(),
            serde_json::json!({ "a": 1 })
        );
    }

    /// What `zlib.Unzip` gave inflation in Node 26 for each input.
    #[test]
    fn unzips_like_node() {
        let body = br#"{"handle":"zz"}"#;
        assert_eq!(unzip(&gzip(body), 1024).unwrap(), body);
        // the header names the encoding, the magic bytes pick the decoder
        assert_eq!(unzip(&zlib(body), 1024).unwrap(), body);
        assert_eq!(unzip(b"notgzip", 1024).unwrap_err(), zlib_error(false));
        assert_eq!(
            unzip(&gzip(body)[..10], 1024).unwrap_err(),
            zlib_error(true)
        );
        assert_eq!(unzip(&zlib(body)[..6], 1024).unwrap_err(), zlib_error(true));
        assert_eq!(unzip(b"", 1024).unwrap_err(), zlib_error(true));
        // the limit is checked per 16 KiB zlib chunk
        let big = vec![b'a'; 100_000];
        assert_eq!(
            unzip(&gzip(&big), 57344).unwrap_err(),
            too_large_received(57344, 65536)
        );
    }

    #[test]
    fn negotiates_like_koa_compress() {
        assert_eq!(negotiate(""), None);
        assert_eq!(negotiate("gzip"), Some("gzip"));
        assert_eq!(negotiate("br"), Some("br"));
        assert_eq!(negotiate("gzip, br"), Some("br"));
        assert_eq!(negotiate("gzip, deflate, br, zstd"), Some("zstd"));
        assert_eq!(negotiate("zstd"), Some("zstd"));
        assert_eq!(negotiate("gzip, deflate"), Some("gzip"));
        assert_eq!(negotiate("*"), Some("gzip"));
        assert_eq!(negotiate("gzip;q=0.5, identity"), None);
        assert_eq!(negotiate("gzip;q=0"), None);
        assert_eq!(negotiate("deflate;q=0.5, gzip;q=0.8"), Some("gzip"));
        assert_eq!(negotiate("compress"), None);
    }
}
