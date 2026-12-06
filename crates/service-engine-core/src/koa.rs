//! The slice of Koa's `ctx` the interfaces use (PARITY §3), shared by the
//! REST routers and the GraphQL endpoint. The HTTP pipeline in the facade
//! (`service_engine::server`) builds a [`KoaRequest`] after CORS, body
//! parsing and the request id, lets the middleware fill a [`KoaResponse`],
//! and then responds with Koa's conventions (P-053).

use indexmap::IndexMap;

use crate::value::JsValue;

/// `ctx.request` after the body parser and the request id middleware.
#[derive(Debug, Clone, Default)]
pub struct KoaRequest {
    /// `ctx.method`, as sent (upper case for every method Node accepts)
    pub method: String,
    /// `ctx.request.url`: the request target as received
    pub url: String,
    /// `ctx.path`: the raw (still percent-encoded) path
    pub path: String,
    /// `ctx.querystring`
    pub querystring: String,
    /// `ctx.request.query` (Node `querystring.parse`)
    pub query: IndexMap<String, JsValue>,
    /// request headers, names lower-cased, in arrival order
    pub headers: Vec<(String, String)>,
    /// `ctx.request.body` (`Undefined` when the body parser skipped it)
    pub body: JsValue,
    /// `ctx.state.reqId`
    pub req_id: String,
}

impl KoaRequest {
    /// `ctx.get(name)`: the header value, `""` when absent. Repeated headers
    /// are joined like Node's `IncomingMessage` does for most headers.
    pub fn get(&self, name: &str) -> String {
        let name = name.to_ascii_lowercase();
        let values: Vec<&str> = self
            .headers
            .iter()
            .filter(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
            .collect();
        values.join(", ")
    }
}

/// `ctx.body`.
#[derive(Debug, Clone, PartialEq)]
pub enum KoaBody {
    /// a string body (`text/plain`, or `text/html` when it starts with `<`)
    Text(String),
    /// an object / array body, already `JSON.stringify`-ed
    Json(String),
}

impl KoaBody {
    /// `ctx.body = value` for a JS value (`undefined` -> no body).
    pub fn json(value: &JsValue) -> Option<KoaBody> {
        value.to_json_string().map(KoaBody::Json)
    }

    pub fn len(&self) -> usize {
        match self {
            KoaBody::Text(s) | KoaBody::Json(s) => s.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// `ctx.response` as the middleware leaves it.
#[derive(Debug, Clone, Default)]
pub struct KoaResponse {
    /// an explicitly set status (`ctx.status = n`); Koa's default is 404
    pub status: Option<u16>,
    pub body: Option<KoaBody>,
    /// headers set by middleware (names lower-cased), in set order
    pub headers: IndexMap<String, String>,
}

impl KoaResponse {
    /// `ctx.status = status`
    pub fn set_status(&mut self, status: u16) {
        self.status = Some(status);
    }

    /// `ctx.body = body`: a body makes the status 200 unless one was set.
    pub fn set_body(&mut self, body: Option<KoaBody>) {
        if body.is_some() && self.status.is_none() {
            self.status = Some(200);
        }
        self.body = body;
    }

    /// `ctx.set(name, value)`
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.headers.insert(name.to_ascii_lowercase(), value.into());
    }

    /// `ctx.status` as Koa reports it (404 until something is set)
    pub fn effective_status(&self) -> u16 {
        self.status.unwrap_or(404)
    }
}

/// A Koa middleware placed after the routers (the GraphQL endpoint):
/// `Ok(true)` when it answered, `Ok(false)` to fall through to the 404.
#[async_trait::async_trait]
pub trait Middleware: Send + Sync {
    async fn handle(
        &self,
        req: &KoaRequest,
        res: &mut KoaResponse,
    ) -> Result<bool, crate::resource::ThrownError>;
}
