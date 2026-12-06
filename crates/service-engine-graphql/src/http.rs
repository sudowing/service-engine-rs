//! The GraphQL endpoint: `graphqlMiddleware` + `apolloKoaHandler`
//! (`src/graphql/index.ts:136-227`) over a port of Apollo Server 5.5's
//! HTTP handling (`executeHTTPGraphQLRequest`, `runHttpQuery`,
//! `processGraphQLRequest`): exact path match, `OPTIONS` -> 204, the health
//! check, the landing page for browsers, GET/POST rules and their 400 / 405
//! / 406 / 415 errors, automatic persisted queries, `cache-control:
//! no-store`, error enrichment (`code`, `stacktrace`) and
//! `formatLegacyError` (P-180..P-189).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::koa::{KoaBody, KoaRequest, KoaResponse, Middleware};
use service_engine_core::resource::ThrownError;
use service_engine_core::value::JsValue;

use crate::engine::ast::location;
use crate::engine::error::GqlError;
use crate::engine::execute::{execute, get_operation};
use crate::engine::parser::{parse, utf16};
use crate::engine::validation::validate;
use crate::service::GraphqlService;

/// `/.well-known/apollo/server-health` (P-180).
pub const APOLLO_HEALTH_CHECK_PATH: &str = "/.well-known/apollo/server-health";
const APOLLO_VERSION: &str = "5.5.2";

const APPLICATION_JSON: &str = "application/json; charset=utf-8";
const APPLICATION_GRAPHQL_RESPONSE_JSON: &str = "application/graphql-response+json; charset=utf-8";
const APPLICATION_JSON_GRAPHQL_CALLBACK: &str = "application/json; callbackSpec=1.0; charset=utf-8";
const MULTIPART_MIXED_NO_DEFER_SPEC: &str = "multipart/mixed";
const MULTIPART_MIXED_ALPHA_2: &str = "multipart/mixed; deferSpec=20220824";
const MULTIPART_MIXED_ALPHA_9: &str = "multipart/mixed; incrementalSpec=v0.2";
const TEXT_HTML: &str = "text/html";

/// An error with the Apollo `extensions.http` head it carries.
struct ApolloError {
    error: GqlError,
    status: Option<u16>,
    headers: Vec<(String, String)>,
}

fn with_code(mut error: GqlError, code: &str) -> GqlError {
    error.extensions.insert("code".into(), Value::from(code));
    error
}

fn bad_request(
    message: impl Into<String>,
    status: u16,
    headers: Vec<(String, String)>,
) -> ApolloError {
    ApolloError {
        error: with_code(GqlError::new(message), "BAD_REQUEST"),
        status: Some(status),
        headers,
    }
}

fn plain(error: GqlError) -> ApolloError {
    ApolloError {
        error,
        status: None,
        headers: Vec::new(),
    }
}

/// The Apollo pieces of the server configuration.
struct Options {
    include_stacktrace: bool,
    is_dev: bool,
}

/// The endpoint at `/<appName>/graphql/`.
pub struct GraphqlEndpoint {
    service: Arc<GraphqlService>,
    path: String,
    options: Options,
    /// automatic persisted queries (`InMemoryLRUCache`)
    persisted: Mutex<IndexMap<String, String>>,
}

impl GraphqlEndpoint {
    /// The endpoint serving `service` (the schema built once at startup, P21).
    pub fn new(service: impl Into<Arc<GraphqlService>>, path: String) -> Self {
        let node_env = std::env::var("NODE_ENV").unwrap_or_default();
        GraphqlEndpoint {
            service: service.into(),
            path,
            options: Options {
                include_stacktrace: node_env != "production" && node_env != "test",
                is_dev: node_env != "production",
            },
            persisted: Mutex::new(IndexMap::new()),
        }
    }

    pub fn sdl(&self) -> &str {
        &self.service.sdl
    }
}

// ------------------------------------------------------------- negotiator

struct MediaSpec {
    ty: String,
    subtype: String,
    params: IndexMap<String, String>,
    q: f64,
    i: usize,
}

fn split_quoted(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in s.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c == sep && !quoted {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    out.push(current);
    out
}

fn parse_media_type(s: &str, i: usize) -> Option<MediaSpec> {
    let mut parts = split_quoted(s, ';').into_iter();
    let full = parts.next()?.trim().to_owned();
    let (ty, subtype) = full.split_once('/')?;
    if ty.is_empty()
        || subtype.is_empty()
        || ty.contains(char::is_whitespace)
        || subtype.contains(char::is_whitespace)
    {
        return None;
    }
    let mut params = IndexMap::new();
    let mut q = 1.0;
    for p in parts {
        let p = p.trim();
        let (k, v) = match p.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
            None => (p.to_ascii_lowercase(), ""),
        };
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(v)
            .to_owned();
        if k == "q" {
            q = v.parse().unwrap_or(f64::NAN);
            break;
        }
        params.insert(k, v);
    }
    Some(MediaSpec {
        ty: ty.to_owned(),
        subtype: subtype.to_owned(),
        params,
        q,
        i,
    })
}

/// negotiator `mediaType(available)`
fn negotiate_media_type(accept: Option<&str>, provided: &[&str]) -> Option<String> {
    let accept = accept.unwrap_or("*/*");
    let accepts: Vec<MediaSpec> = split_quoted(accept, ',')
        .iter()
        .enumerate()
        .filter_map(|(i, s)| parse_media_type(s.trim(), i))
        .collect();
    struct Priority {
        index: usize,
        o: isize,
        q: f64,
        s: u8,
    }
    let mut priorities: Vec<Priority> = Vec::new();
    for (index, p) in provided.iter().enumerate() {
        let Some(p) = parse_media_type(p, index) else {
            continue;
        };
        let mut best = Priority {
            index,
            o: -1,
            q: 0.0,
            s: 0,
        };
        for spec in &accepts {
            let mut s = 0u8;
            if spec.ty.eq_ignore_ascii_case(&p.ty) {
                s |= 4;
            } else if spec.ty != "*" {
                continue;
            }
            if spec.subtype.eq_ignore_ascii_case(&p.subtype) {
                s |= 2;
            } else if spec.subtype != "*" {
                continue;
            }
            if !spec.params.is_empty() {
                let ok = spec.params.iter().all(|(k, v)| {
                    v == "*"
                        || v.to_ascii_lowercase()
                            == p.params
                                .get(k)
                                .map(|x| x.to_ascii_lowercase())
                                .unwrap_or_default()
                });
                if !ok {
                    continue;
                }
                s |= 1;
            }
            let cand = Priority {
                index,
                o: spec.i as isize,
                q: spec.q,
                s,
            };
            let ds = f64::from(best.s) - f64::from(cand.s);
            let dq = best.q - cand.q;
            let d = if ds != 0.0 {
                ds
            } else if dq != 0.0 && !dq.is_nan() {
                dq
            } else {
                (best.o - cand.o) as f64
            };
            if d < 0.0 {
                best = cand;
            }
        }
        priorities.push(best);
    }
    let mut accepted: Vec<&Priority> = priorities.iter().filter(|p| p.q > 0.0).collect();
    accepted.sort_by(|a, b| {
        b.q.partial_cmp(&a.q)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.s.cmp(&a.s))
            .then(a.o.cmp(&b.o))
            .then(a.index.cmp(&b.index))
    });
    accepted.first().map(|p| provided[p.index].to_owned())
}

/// `chooseContentTypeForSingleResultResponse`
fn choose_content_type(accept: Option<&str>) -> Option<String> {
    match accept {
        None => Some(APPLICATION_JSON.to_owned()),
        Some(a) => negotiate_media_type(
            Some(a),
            &[
                APPLICATION_JSON,
                APPLICATION_GRAPHQL_RESPONSE_JSON,
                APPLICATION_JSON_GRAPHQL_CALLBACK,
            ],
        ),
    }
}

// ------------------------------------------------------------------ sha256

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for (a, b) in h.iter_mut().zip(v) {
            *a = a.wrapping_add(b);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

// ------------------------------------------------------ URLSearchParams

fn url_search_params(search: &str) -> Vec<(String, String)> {
    let decode = |s: &str| {
        let bytes = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'+' {
                out.push(b' ');
            } else if b == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v)
                        if bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() =>
                    {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b),
                }
            } else {
                out.push(b);
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    search
        .trim_start_matches('?')
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (decode(k), decode(v)),
            None => (decode(p), String::new()),
        })
        .collect()
}

// ------------------------------------------------------------- formatting

/// `enrichError` + `formatLegacyError` for one error.
pub fn format_error(error: &GqlError, source: Option<&[u16]>, include_stacktrace: bool) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("message".into(), Value::from(error.message.clone()));
    if let Some(source) = source
        && !error.positions.is_empty()
    {
        let locations: Vec<Value> = error
            .positions
            .iter()
            .map(|p| {
                let (line, column) = location(source, *p);
                json!({ "line": line, "column": column })
            })
            .collect();
        out.insert("locations".into(), Value::Array(locations));
    }
    if let Some(path) = &error.path {
        out.insert(
            "path".into(),
            Value::Array(path.iter().map(|k| k.to_json()).collect()),
        );
    }
    // enrichError: `{ ...extensions, code }` (+ stacktrace)
    let mut rest = serde_json::Map::new();
    let mut code = Value::from("INTERNAL_SERVER_ERROR");
    for (k, v) in &error.extensions {
        if k == "code" {
            code = v.clone();
        } else {
            rest.insert(k.clone(), v.clone());
        }
    }
    // formatLegacyError: `{ ...rest, code, exception: { ...rest, stacktrace } }`
    let mut exception = rest.clone();
    if include_stacktrace {
        exception.insert(
            "stacktrace".into(),
            json!([
                format!("{}: {}", error.class, error.message),
                "    at service-engine (rust)"
            ]),
        );
    }
    let mut extensions = rest;
    extensions.insert("code".into(), code);
    extensions.insert("exception".into(), Value::Object(exception));
    out.insert("extensions".into(), Value::Object(extensions));
    Value::Object(out)
}

impl GraphqlEndpoint {
    /// `normalizeAndFormatErrors`: formatted errors and the merged HTTP head.
    fn format_errors(
        &self,
        errors: &[ApolloError],
        source: Option<&[u16]>,
    ) -> (Vec<Value>, Option<u16>, Vec<(String, String)>) {
        let mut status = None;
        let mut headers: Vec<(String, String)> = Vec::new();
        let formatted = errors
            .iter()
            .map(|e| {
                if e.status.is_some() {
                    status = e.status;
                }
                for (k, v) in &e.headers {
                    headers.retain(|(hk, _)| hk != k);
                    headers.push((k.clone(), v.clone()));
                }
                format_error(&e.error, source, self.options.include_stacktrace)
            })
            .collect();
        (formatted, status, headers)
    }
}

/// `query`, `operationName`, `variables` and `extensions` of a request.
type RequestParts = (
    Option<String>,
    Option<String>,
    Option<IndexMap<String, JsValue>>,
    Option<IndexMap<String, JsValue>>,
);

/// An HTTP response from Apollo.
struct ApolloResponse {
    status: Option<u16>,
    headers: Vec<(String, String)>,
    body: String,
}

fn header(headers: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

impl GraphqlEndpoint {
    /// `errorResponse(error, request)`: errors raised before the pipeline.
    fn error_response(&self, error: ApolloError, accept: Option<&str>) -> ApolloResponse {
        let (formatted, status, mut headers) =
            self.format_errors(std::slice::from_ref(&error), None);
        headers.push((
            "content-type".into(),
            choose_content_type(accept).unwrap_or_else(|| APPLICATION_JSON.to_owned()),
        ));
        ApolloResponse {
            status: Some(status.unwrap_or(500)),
            headers,
            body: format!("{}\n", json!({ "errors": formatted })),
        }
    }

    /// `prefersHTML(request)`
    fn prefers_html(method: &str, accept: Option<&str>) -> bool {
        method == "GET"
            && accept.is_some()
            && negotiate_media_type(
                accept,
                &[
                    APPLICATION_JSON,
                    APPLICATION_GRAPHQL_RESPONSE_JSON,
                    MULTIPART_MIXED_ALPHA_2,
                    MULTIPART_MIXED_ALPHA_9,
                    MULTIPART_MIXED_NO_DEFER_SPEC,
                    TEXT_HTML,
                ],
            )
            .as_deref()
                == Some(TEXT_HTML)
    }

    fn landing_page(&self) -> String {
        let nonce = sha256_hex(uuid::Uuid::new_v4().to_string().as_bytes());
        let script = "https://apollo-server-landing-page.cdn.apollographql.com https://embeddable-sandbox.cdn.apollographql.com https://embeddable-explorer.cdn.apollographql.com";
        let style = format!("{script} https://fonts.googleapis.com");
        let frame = "https://explorer.embed.apollographql.com https://sandbox.embed.apollographql.com https://embed.apollo.local:3000";
        let version = "_latest";
        let runtime = format!("@apollo/server@{APOLLO_VERSION}");
        let inner = if self.options.is_dev {
            let config = r##"{"target":"#embeddableSandbox","initialState":{},"hideCookieToggle":false,"endpointIsEditable":false,"runtime":"@apollo/server@5.5.2","runTelemetry":true,"allowDynamicStyles":false}"##;
            format!(
                "\n<div class=\"fallback\">\n  <h1>Welcome to Apollo Server</h1>\n  <p>Apollo Sandbox cannot be loaded; it appears that you might be offline.</p>\n</div>\n<style nonce={nonce}>\n  iframe {{\n    background-color: white;\n    height: 100%;\n    width: 100%;\n    border: none;\n  }}\n  #embeddableSandbox {{\n    width: 100vw;\n    height: 100vh;\n    position: absolute;\n    top: 0;\n  }}\n</style>\n<div id=\"embeddableSandbox\"></div>\n<script nonce=\"{nonce}\" src=\"https://embeddable-sandbox.cdn.apollographql.com/v2/embeddable-sandbox.umd.production.min.js?runtime=%40apollo%2Fserver%405.5.2\"></script>\n<script nonce=\"{nonce}\">\n  var initialEndpoint = window.location.href;\n  var embeddedSandboxConfig = {config};\n  new window.EmbeddedSandbox(\n    {{\n      ...embeddedSandboxConfig,\n      initialEndpoint,\n    }}\n  );\n</script>\n"
            )
        } else {
            let encoded = "\"%7B%22isProd%22%3Atrue%7D\"";
            format!(
                "\n <div class=\"fallback\">\n  <h1>Welcome to Apollo Server</h1>\n  <p>The full landing page cannot be loaded; it appears that you might be offline.</p>\n</div>\n<script nonce=\"{nonce}\">window.landingPage = {encoded};</script>\n<script nonce=\"{nonce}\" src=\"https://apollo-server-landing-page.cdn.apollographql.com/{version}/static/js/main.js?runtime={runtime}\"></script>"
            )
        };
        format!(
            "\n<!DOCTYPE html>\n<html lang=\"en\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'self' 'nonce-{nonce}' {script}; style-src 'nonce-{nonce}' {style}; img-src https://apollo-server-landing-page.cdn.apollographql.com; manifest-src https://apollo-server-landing-page.cdn.apollographql.com; frame-src {frame}\" />\n    <link\n      rel=\"icon\"\n      href=\"https://apollo-server-landing-page.cdn.apollographql.com/{version}/assets/favicon.png\"\n    />\n    <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\" />\n    <link rel=\"preconnect\" href=\"https://fonts.gstatic.com\" />\n    <link\n      href=\"https://fonts.googleapis.com/css2?family=Source+Sans+Pro&display=swap\"\n      rel=\"stylesheet\"\n    />\n    <meta name=\"theme-color\" content=\"#000000\" />\n    <meta name=\"description\" content=\"Apollo server landing page\" />\n    <link\n      rel=\"apple-touch-icon\"\n      href=\"https://apollo-server-landing-page.cdn.apollographql.com/{version}/assets/favicon.png\"\n    />\n    <link\n      rel=\"manifest\"\n      href=\"https://apollo-server-landing-page.cdn.apollographql.com/{version}/manifest.json\"\n    />\n    <title>Apollo Server</title>\n  </head>\n  <body>\n    <noscript>You need to enable JavaScript to run this app.</noscript>\n    <div id=\"react-root\">\n      <style nonce={nonce}>\n        body {{\n          margin: 0;\n          overflow-x: hidden;\n          overflow-y: hidden;\n        }}\n        .fallback {{\n          opacity: 0;\n          animation: fadeIn 1s 1s;\n          animation-iteration-count: 1;\n          animation-fill-mode: forwards;\n          padding: 1em;\n        }}\n        @keyframes fadeIn {{\n          0% {{opacity:0;}}\n          100% {{opacity:1; }}\n        }}\n      </style>\n    {inner}\n    </div>\n  </body>\n</html>\n          "
        )
    }

    /// `executeHTTPGraphQLRequest`
    async fn execute_http(&self, req: &KoaRequest) -> ApolloResponse {
        let headers: Vec<(String, String)> = req.headers.clone();
        let accept = header(&headers, "accept");
        if Self::prefers_html(&req.method, accept.as_deref()) {
            return ApolloResponse {
                status: None,
                headers: vec![("content-type".into(), "text/html".into())],
                body: self.landing_page(),
            };
        }
        match self.run_http_query(req, &headers, accept.as_deref()).await {
            Ok(response) => response,
            Err(e) => self.error_response(e, accept.as_deref()),
        }
    }

    /// `runPotentiallyBatchedHttpQuery` / `runHttpQuery`
    async fn run_http_query(
        &self,
        req: &KoaRequest,
        headers: &[(String, String)],
        accept: Option<&str>,
    ) -> Result<ApolloResponse, ApolloError> {
        let (query, operation_name, variables, extensions): RequestParts = match req.method.as_str()
        {
            "POST" => {
                if let JsValue::Array(_) = req.body {
                    return Err(bad_request("Operation batching disabled.", 400, Vec::new()));
                }
                let body = match &req.body {
                    JsValue::Object(m) if !m.is_empty() => m,
                    _ => {
                        return Err(bad_request(
                            "POST body missing, invalid Content-Type, or JSON object has no keys.",
                            400,
                            Vec::new(),
                        ));
                    }
                };
                let q = body.get("query");
                match q {
                    None | Some(JsValue::Null | JsValue::Undefined | JsValue::String(_)) => {}
                    Some(JsValue::Bool(false)) => {}
                    Some(JsValue::Number(n)) if *n == 0.0 || n.is_nan() => {}
                    Some(JsValue::Object(m))
                        if m.get("kind") == Some(&JsValue::from("Document")) =>
                    {
                        return Err(bad_request(
                            "GraphQL queries must be strings. It looks like you're sending the internal graphql-js representation of a parsed query in your request instead of a request in the GraphQL query language. You can convert an AST to a string using the `print` function from `graphql`, or use a client like `apollo-client` which converts the internal representation to a string for you.",
                            400,
                            Vec::new(),
                        ));
                    }
                    _ => {
                        return Err(bad_request(
                            "GraphQL queries must be strings.",
                            400,
                            Vec::new(),
                        ));
                    }
                }
                let is_record = |v: &JsValue| matches!(v, JsValue::Object(_));
                if let Some(JsValue::String(_)) = body.get("variables") {
                    return Err(bad_request(
                        "`variables` in a POST body should be provided as an object, not a recursively JSON-encoded string.",
                        400,
                        Vec::new(),
                    ));
                }
                if let Some(JsValue::String(_)) = body.get("extensions") {
                    return Err(bad_request(
                        "`extensions` in a POST body should be provided as an object, not a recursively JSON-encoded string.",
                        400,
                        Vec::new(),
                    ));
                }
                if let Some(e) = body.get("extensions")
                    && *e != JsValue::Null
                    && !is_record(e)
                {
                    return Err(bad_request(
                        "`extensions` in a POST body must be an object if provided.",
                        400,
                        Vec::new(),
                    ));
                }
                if let Some(v) = body.get("variables")
                    && *v != JsValue::Null
                    && !is_record(v)
                {
                    return Err(bad_request(
                        "`variables` in a POST body must be an object if provided.",
                        400,
                        Vec::new(),
                    ));
                }
                if let Some(o) = body.get("operationName")
                    && *o != JsValue::Null
                    && !matches!(o, JsValue::String(_))
                {
                    return Err(bad_request(
                        "`operationName` in a POST body must be a string if provided.",
                        400,
                        Vec::new(),
                    ));
                }
                let string = |k: &str| match body.get(k) {
                    Some(JsValue::String(s)) => Some(s.clone()),
                    _ => None,
                };
                let record = |k: &str| match body.get(k) {
                    Some(JsValue::Object(m)) => Some(m.clone()),
                    _ => None,
                };
                (
                    string("query"),
                    string("operationName"),
                    record("variables"),
                    record("extensions"),
                )
            }
            "GET" => {
                if let Some(ct) = header(headers, "content-type") {
                    let essence = ct
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if essence != "application/json" {
                        return Err(bad_request(
                            "GET requests may not have a content-type header other than application/json.",
                            415,
                            Vec::new(),
                        ));
                    }
                }
                let params = url_search_params(&req.querystring);
                let once = |name: &str| -> Result<Option<String>, ApolloError> {
                    let values: Vec<&String> = params
                        .iter()
                        .filter(|(k, _)| k == name)
                        .map(|(_, v)| v)
                        .collect();
                    match values.len() {
                        0 => Ok(None),
                        1 => Ok(Some(values[0].clone())),
                        _ => Err(bad_request(
                            format!("The '{name}' search parameter may only be specified once."),
                            400,
                            Vec::new(),
                        )),
                    }
                };
                let json_once =
                    |name: &str| -> Result<Option<IndexMap<String, JsValue>>, ApolloError> {
                        let Some(text) = once(name)? else {
                            return Ok(None);
                        };
                        let value: Value = serde_json::from_str(&text).map_err(|_| {
                            bad_request(
                                format!("The {name} search parameter contains invalid JSON."),
                                400,
                                Vec::new(),
                            )
                        })?;
                        match JsValue::from(value) {
                            JsValue::Object(m) => Ok(Some(m)),
                            _ => Err(bad_request(
                                format!(
                                    "The {name} search parameter should contain a JSON-encoded object."
                                ),
                                400,
                                Vec::new(),
                            )),
                        }
                    };
                (
                    once("query")?,
                    once("operationName")?,
                    json_once("variables")?,
                    json_once("extensions")?,
                )
            }
            _ => {
                return Err(bad_request(
                    "Apollo Server supports only GET/POST requests.",
                    405,
                    vec![("allow".into(), "GET, POST".into())],
                ));
            }
        };

        let mut response = self
            .process_request(req, query, operation_name.as_deref(), variables, extensions)
            .await;
        if header(&response.headers, "content-type").is_none() {
            let Some(ct) = choose_content_type(accept) else {
                return Err(bad_request(
                    format!(
                        "An 'accept' header was provided for this request which does not accept {APPLICATION_JSON} or {APPLICATION_GRAPHQL_RESPONSE_JSON}"
                    ),
                    406,
                    Vec::new(),
                ));
            };
            response.headers.push(("content-type".into(), ct));
        }
        Ok(response)
    }

    /// `processGraphQLRequest` (with the cache-control plugin's header).
    async fn process_request(
        &self,
        req: &KoaRequest,
        query: Option<String>,
        operation_name: Option<&str>,
        variables: Option<IndexMap<String, JsValue>>,
        extensions: Option<IndexMap<String, JsValue>>,
    ) -> ApolloResponse {
        let no_store = |mut r: ApolloResponse| {
            if header(&r.headers, "cache-control").is_none() {
                r.headers.push(("cache-control".into(), "no-store".into()));
            }
            r
        };
        let send_errors = |errors: Vec<ApolloError>, source: Option<&[u16]>| {
            let (formatted, status, headers) = self.format_errors(&errors, source);
            ApolloResponse {
                status: Some(status.unwrap_or(500)),
                headers,
                body: format!("{}\n", json!({ "errors": formatted })),
            }
        };

        let mut query = query;
        let mut register: Option<String> = None;
        if let Some(pq) = extensions
            .as_ref()
            .and_then(|e| e.get("persistedQuery"))
            .filter(|v| service_engine_core::js::truthy(v))
        {
            let version = match pq {
                JsValue::Object(m) => m.get("version").cloned(),
                _ => None,
            };
            if version != Some(JsValue::Number(1.0)) {
                return no_store(send_errors(
                    vec![ApolloError {
                        error: GqlError::new("Unsupported persisted query version"),
                        status: Some(400),
                        headers: Vec::new(),
                    }],
                    None,
                ));
            }
            let hash = match pq {
                JsValue::Object(m) => match m.get("sha256Hash") {
                    Some(JsValue::String(s)) => s.clone(),
                    Some(other) => service_engine_core::js::to_js_string(other),
                    None => "undefined".into(),
                },
                _ => String::new(),
            };
            match &query {
                None => match self
                    .persisted
                    .lock()
                    .ok()
                    .and_then(|c| c.get(&hash).cloned())
                {
                    Some(q) => query = Some(q),
                    None => {
                        let mut e = ApolloError {
                            error: with_code(
                                GqlError::new("PersistedQueryNotFound"),
                                "PERSISTED_QUERY_NOT_FOUND",
                            ),
                            status: Some(200),
                            headers: vec![(
                                "cache-control".into(),
                                "private, no-cache, must-revalidate".into(),
                            )],
                        };
                        e.status = Some(200);
                        return send_errors(vec![e], None);
                    }
                },
                Some(q) => {
                    if sha256_hex(q.as_bytes()) != hash {
                        return no_store(send_errors(
                            vec![ApolloError {
                                error: GqlError::new("provided sha does not match query"),
                                status: Some(400),
                                headers: Vec::new(),
                            }],
                            None,
                        ));
                    }
                    register = Some(hash);
                }
            }
        }
        let Some(query) = query.filter(|q| !q.is_empty()) else {
            return no_store(send_errors(
                vec![bad_request(
                    "GraphQL operations must contain a non-empty `query` or a `persistedQuery` extension.",
                    400,
                    Vec::new(),
                )],
                None,
            ));
        };

        let source = utf16(&query);
        let document = match parse(&source) {
            Ok(d) => d,
            Err(e) => {
                let error = with_code(
                    GqlError::new(e.message).at([e.position]),
                    "GRAPHQL_PARSE_FAILED",
                );
                return no_store(send_errors(
                    vec![ApolloError {
                        error,
                        status: Some(400),
                        headers: Vec::new(),
                    }],
                    Some(&source),
                ));
            }
        };
        let schema = &self.service.schema;
        let validation = validate(schema, &document, !self.options.is_dev);
        if !validation.is_empty() {
            let errors = validation
                .into_iter()
                .map(|e| ApolloError {
                    error: with_code(e, "GRAPHQL_VALIDATION_FAILED"),
                    status: Some(400),
                    headers: Vec::new(),
                })
                .collect();
            return no_store(send_errors(errors, Some(&source)));
        }

        let operation = get_operation(&document, operation_name);
        if req.method == "GET"
            && let Some(op) = operation
            && op.operation != crate::engine::ast::OperationType::Query
        {
            return no_store(send_errors(
                vec![bad_request(
                    format!(
                        "GET requests only support query operations, not {} operations",
                        op.operation.as_str()
                    ),
                    405,
                    vec![("allow".into(), "POST".into())],
                )],
                Some(&source),
            ));
        }
        if let Some(hash) = register
            && let Ok(mut cache) = self.persisted.lock()
        {
            cache.insert(hash, query.clone());
        }

        let req_id = if req.req_id.is_empty() {
            "uuidv4()"
        } else {
            req.req_id.as_str()
        };
        let resolver = self.service.root_resolver(req_id);
        let raw_variables = variables.unwrap_or_default();
        let result = execute(schema, &document, operation_name, &raw_variables, &resolver).await;

        if operation.is_none() {
            let first = result.errors.into_iter().next().unwrap_or_else(|| GqlError::new("Unexpected error: Apollo Server did not resolve an operation but execute did not return errors"));
            return no_store(send_errors(
                vec![ApolloError {
                    error: with_code(first, "OPERATION_RESOLUTION_FAILURE"),
                    status: Some(400),
                    headers: Vec::new(),
                }],
                Some(&source),
            ));
        }
        let errors: Vec<ApolloError> = result
            .errors
            .into_iter()
            .map(|e| {
                let bad_input = e.positions.len() == 1
                    && e.message.starts_with("Variable \"$")
                    && (e.message.contains("\" got invalid value ")
                        || e.message.contains("\" of required type ")
                        || e.message.contains("\" of non-null type ")
                        || e.message.contains("\" has invalid value"))
                    && !e.extensions.contains_key("code");
                if bad_input {
                    plain(with_code(e, "BAD_USER_INPUT"))
                } else {
                    plain(e)
                }
            })
            .collect();
        let (formatted, mut status, headers) = self.format_errors(&errors, Some(&source));
        if !errors.is_empty() && result.data.is_none() && status.is_none() {
            status = Some(400);
        }
        let mut body = serde_json::Map::new();
        if !errors.is_empty() {
            body.insert("errors".into(), Value::Array(formatted));
        }
        if let Some(data) = &result.data {
            body.insert("data".into(), data.to_json_value_lossless());
        }
        no_store(ApolloResponse {
            status,
            headers,
            body: format!("{}\n", Value::Object(body)),
        })
    }
}

trait LosslessJson {
    fn to_json_value_lossless(&self) -> Value;
}

impl LosslessJson for JsValue {
    /// `JSON.stringify` of the execution result's data, kept as text-exact
    /// JSON (numbers keep their JS formatting).
    fn to_json_value_lossless(&self) -> Value {
        match self.to_json_string() {
            Some(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
            None => Value::Null,
        }
    }
}

#[async_trait]
impl Middleware for GraphqlEndpoint {
    async fn handle(&self, req: &KoaRequest, res: &mut KoaResponse) -> Result<bool, ThrownError> {
        if req.path == APOLLO_HEALTH_CHECK_PATH {
            res.set_body(Some(KoaBody::Json("{\"status\":\"pass\"}".into())));
            return Ok(true);
        }
        if req.path != self.path {
            return Ok(false);
        }
        if req.method == "OPTIONS" {
            res.set_status(204);
            res.set_body(Some(KoaBody::Text(String::new())));
            return Ok(true);
        }
        let response = self.execute_http(req).await;
        res.set_body(Some(KoaBody::Text(response.body)));
        if let Some(status) = response.status {
            res.set_status(status);
        }
        for (k, v) in response.headers {
            res.set(&k, v);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_custom_extensions_under_exception() {
        let mut e = GqlError::new("HTTP_STATUS.BAD_REQUEST");
        e.extensions
            .insert("detail".into(), json!({ "errorType": "context_errors" }));
        e.extensions.insert("reqId".into(), json!("abc"));
        e.extensions.insert("code".into(), json!("BAD_USER_INPUT"));
        let formatted = format_error(&e, None, false);
        assert_eq!(
            formatted["extensions"],
            json!({
                "detail": { "errorType": "context_errors" },
                "reqId": "abc",
                "code": "BAD_USER_INPUT",
                "exception": { "detail": { "errorType": "context_errors" }, "reqId": "abc" },
            })
        );
        let with_stack = format_error(&e, None, true);
        assert!(with_stack["extensions"]["exception"]["stacktrace"].is_array());
    }

    #[test]
    fn produces_an_empty_exception_without_custom_extensions() {
        let e = with_code(GqlError::new("Syntax Error"), "GRAPHQL_PARSE_FAILED");
        assert_eq!(
            format_error(&e, None, false)["extensions"],
            json!({ "code": "GRAPHQL_PARSE_FAILED", "exception": {} })
        );
        // no code: INTERNAL_SERVER_ERROR
        assert_eq!(
            format_error(&GqlError::new("x"), None, false)["extensions"]["code"],
            "INTERNAL_SERVER_ERROR"
        );
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn negotiates_media_types() {
        assert_eq!(
            choose_content_type(Some("application/graphql-response+json")).as_deref(),
            Some(APPLICATION_GRAPHQL_RESPONSE_JSON)
        );
        assert_eq!(
            choose_content_type(Some("*/*")).as_deref(),
            Some(APPLICATION_JSON)
        );
        assert_eq!(choose_content_type(Some("text/plain")), None);
        assert!(GraphqlEndpoint::prefers_html(
            "GET",
            Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        ));
        assert!(!GraphqlEndpoint::prefers_html(
            "GET",
            Some("application/json")
        ));
    }
}
