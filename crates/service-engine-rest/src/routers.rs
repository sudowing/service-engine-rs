//! Port of `src/rest/routers.ts` with `@koa/router` 15 matching (P-055,
//! P-056, P-060..P-066): paths are matched case-insensitively against the
//! raw path, a single trailing slash is allowed, parameters are
//! `decodeURIComponent`-ed (kept raw when that throws), `HEAD` is served by
//! `GET` routes, and `allowedMethods()` answers `OPTIONS` / 405 / 501 for
//! paths that matched without a route for the method.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Value, json};
use service_engine_core::constants::service_version;
use service_engine_core::health::{HOSTNAME, ReadinessCheck};
use service_engine_core::js::{js_ordered, to_js_string, truthy};
use service_engine_core::koa::{KoaBody, KoaRequest, KoaResponse};
use service_engine_core::resource::ThrownError;
use service_engine_core::service::ServiceState;
use service_engine_core::value::JsValue;

use crate::querystring::decode_uri_component;
use crate::views::service_view;

/// Texts and documents computed once at startup.
#[derive(Debug, Clone, Default)]
pub struct RestArtifacts {
    /// `GET /proto`
    pub proto: String,
    /// `GET /schema`
    pub graphql_sdl: String,
    /// `GET /openapi`
    pub openapi: Value,
    /// `GET /openapi?debug=<non-empty>`
    pub openapi_debug: Value,
}

/// `router.methods`: what `allowedMethods()` treats as implemented.
const IMPLEMENTED: [&str; 7] = ["HEAD", "OPTIONS", "GET", "PUT", "PATCH", "POST", "DELETE"];

/// What a router did with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routed {
    /// a route ran (it does not call `next()`)
    Handled,
    /// the path matched routes without one for this method: their methods
    /// (`ctx.matched`), in registration order
    PathMatched(Vec<&'static str>),
    /// no route path matched
    NoMatch,
}

/// koa-router's path test: case-insensitive, one optional trailing `/`.
fn path_eq(path: &str, route: &str) -> bool {
    let path = path.as_bytes();
    let route = route.as_bytes();
    path.eq_ignore_ascii_case(route)
        || (path.len() == route.len() + 1
            && path.ends_with(b"/")
            && path[..route.len()].eq_ignore_ascii_case(route))
}

/// `safeDecodeURIComponent`
fn decode_param(raw: &str) -> String {
    decode_uri_component(raw).unwrap_or_else(|| raw.to_owned())
}

/// `/:category/:resource` (`record: false`) or `/:category/:resource/record`
/// under the prefix: `(category, resource, record)`.
fn match_service(prefix: &str, path: &str) -> Option<(String, String, bool)> {
    let bytes = path.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        return None;
    }
    let rest = &path[prefix.len()..];
    let rest = rest.strip_prefix('/')?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    match parts.as_slice() {
        [category, resource] => Some((decode_param(category), decode_param(resource), false)),
        [category, resource, literal] if literal.eq_ignore_ascii_case("record") => {
            Some((decode_param(category), decode_param(resource), true))
        }
        _ => None,
    }
}

const APP_ROUTES: [&str; 8] = [
    "/proto",
    "/schema",
    "/healthz",
    "/readyz",
    "/openapi",
    "/db_resources",
    "/db_resources/raw",
    "/resources",
];

/// The app router (unprefixed) and the service router (`/<appName>`).
pub struct RestRouter {
    state: Arc<ServiceState>,
    artifacts: RestArtifacts,
    openapi: String,
    openapi_debug: String,
    /// `resourcesReports`: published resources' reports
    resources_reports: String,
    /// `dbResources` entries of published resources, JS key order
    published_db_resources: IndexMap<String, JsValue>,
    /// `publishedRawRows`
    published_raw_rows: String,
    prefix: String,
    /// `checkReadiness` (`GET /readyz`, P2); without it `/readyz` is not
    /// a route
    readiness: Option<ReadinessCheck>,
}

impl RestRouter {
    pub fn new(state: Arc<ServiceState>, artifacts: RestArtifacts) -> Self {
        let published = |name: &str| state.publication(name).any;

        let mut reports = serde_json::Map::new();
        for (name, resource) in &state.resources {
            if !published(name) {
                continue;
            }
            let report = &resource.expander.report;
            let mut ops = serde_json::Map::new();
            for (op, fields) in [
                ("create", &report.create),
                ("read", &report.read),
                ("update", &report.update),
                ("delete", &report.delete),
                ("search", &report.search),
            ] {
                let fields: serde_json::Map<String, Value> = js_ordered(fields)
                    .into_iter()
                    .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or(Value::Null)))
                    .collect();
                ops.insert(op.to_owned(), Value::Object(fields));
            }
            reports.insert(name.clone(), Value::Object(ops));
        }

        let published_db_resources: IndexMap<String, JsValue> = js_ordered(&state.db_resources)
            .into_iter()
            .filter(|(name, _)| published(name))
            .map(|(name, columns)| {
                let columns: IndexMap<String, JsValue> = columns
                    .iter()
                    .map(|(c, row)| (c.clone(), JsValue::Object(row.clone())))
                    .collect();
                (name.clone(), JsValue::Object(columns))
            })
            .collect();

        let raw_rows: Vec<JsValue> = state
            .survey_rows
            .iter()
            .filter(|row| {
                let get = |k: &str| to_js_string(row.get(k).unwrap_or(&JsValue::Undefined));
                published(&format!(
                    "{}_{}",
                    get("resource_schema"),
                    get("resource_name")
                ))
            })
            .map(|row| JsValue::Object(row.clone()))
            .collect();

        let prefix = state
            .metadata
            .0
            .get("routerPrefix")
            .and_then(Value::as_str)
            .unwrap_or("undefined")
            .to_owned();

        Self {
            openapi: artifacts.openapi.to_string(),
            openapi_debug: artifacts.openapi_debug.to_string(),
            resources_reports: Value::Object(reports).to_string(),
            published_db_resources,
            published_raw_rows: JsValue::Array(raw_rows)
                .to_json_string()
                .unwrap_or_default(),
            prefix,
            artifacts,
            state,
            readiness: None,
        }
    }

    /// Serve `GET /readyz` from `check` (P2).
    pub fn with_readiness(mut self, check: ReadinessCheck) -> Self {
        self.readiness = Some(check);
        self
    }

    /// `appRouter.routes()`
    pub async fn app_routes(&self, req: &KoaRequest, res: &mut KoaResponse) -> Routed {
        let Some(route) = APP_ROUTES
            .iter()
            .filter(|r| **r != "/readyz" || self.readiness.is_some())
            .find(|r| path_eq(&req.path, r))
        else {
            return Routed::NoMatch;
        };
        if req.method != "GET" && req.method != "HEAD" {
            return Routed::PathMatched(vec!["HEAD", "GET"]);
        }
        let body = match *route {
            "/proto" => KoaBody::Text(self.artifacts.proto.clone()),
            "/schema" => KoaBody::Text(self.artifacts.graphql_sdl.clone()),
            "/healthz" => KoaBody::Json(self.healthz()),
            // readiness: 200 for ready / degraded, 503 for not_ready
            "/readyz" => {
                let Some(check) = &self.readiness else {
                    return Routed::NoMatch;
                };
                let report = check.check().await;
                res.set("Cache-Control", "no-store");
                res.set_status(ReadinessCheck::http_status(&report));
                KoaBody::Json(report.to_json_string())
            }
            "/openapi" => {
                let debug = req.query.get("debug").is_some_and(truthy);
                KoaBody::Json(if debug {
                    self.openapi_debug.clone()
                } else {
                    self.openapi.clone()
                })
            }
            "/db_resources" => KoaBody::Json(self.db_resources(req)),
            "/db_resources/raw" => KoaBody::Json(self.published_raw_rows.clone()),
            _ => KoaBody::Json(self.resources_reports.clone()),
        };
        res.set_body(Some(body));
        Routed::Handled
    }

    /// Liveness: the process is up. Never checks the database, so an
    /// outage takes instances out of rotation (`/readyz`) instead of
    /// restarting them.
    fn healthz(&self) -> String {
        let mut metadata = self.state.metadata.0.clone();
        let db_info = metadata.shift_remove("db_info");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let mut body = serde_json::Map::new();
        body.insert("serviceVersion".into(), Value::from(service_version()));
        body.insert("hostname".into(), Value::from(HOSTNAME.as_str()));
        body.insert("timestamp".into(), json!(now));
        body.insert(
            "metadata".into(),
            Value::Object(metadata.into_iter().collect()),
        );
        if let Some(db_info) = db_info {
            body.insert("db_info".into(), db_info);
        }
        Value::Object(body).to_string()
    }

    fn db_resources(&self, req: &KoaRequest) -> String {
        let resource = req
            .query
            .get("resource")
            .filter(|v| truthy(v))
            .map(to_js_string);
        // `publishedResources[resource]` on a plain object also finds
        // `Object.prototype`'s members: the methods serialize to nothing,
        // `__proto__` (a computed key, so an own property) to `{}`
        match resource.as_deref() {
            Some("__proto__") => return r#"{"__proto__":{}}"#.to_owned(),
            Some(r) if OBJECT_PROTOTYPE_METHODS.contains(&r) => return "{}".to_owned(),
            _ => {}
        }
        let body = match resource.and_then(|r| self.published_db_resources.get(&r).map(|v| (r, v)))
        {
            Some((name, columns)) => JsValue::Object(IndexMap::from([(name, columns.clone())])),
            None => JsValue::Object(self.published_db_resources.clone()),
        };
        body.to_json_string().unwrap_or_default()
    }

    /// `serviceRouter.routes()`
    pub async fn service_routes(
        &self,
        req: &KoaRequest,
        res: &mut KoaResponse,
    ) -> Result<Routed, ThrownError> {
        let Some((category, resource, record)) = match_service(&self.prefix, &req.path) else {
            return Ok(Routed::NoMatch);
        };
        let methods: &[&'static str] = if record {
            &["HEAD", "GET", "POST", "PUT", "DELETE"]
        } else {
            &["HEAD", "GET", "POST"]
        };
        if !methods.contains(&req.method.as_str()) {
            return Ok(Routed::PathMatched(methods.to_vec()));
        }
        service_view(&self.state, req, &category, &resource, res).await?;
        Ok(Routed::Handled)
    }
}

/// The function-valued properties every plain JS object inherits.
const OBJECT_PROTOTYPE_METHODS: [&str; 11] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "toLocaleString",
];

/// `allowedMethods()` after the downstream middleware returned with no
/// response (`ctx.status` unset or 404); `matched` is `ctx.matched`'s
/// methods across both routers.
pub fn allowed_methods(req: &KoaRequest, res: &mut KoaResponse, matched: &[&'static str]) {
    if res.effective_status() != 404 {
        return;
    }
    let mut allowed: Vec<&str> = Vec::new();
    for method in matched {
        if !allowed.contains(method) {
            allowed.push(method);
        }
    }
    let allow = allowed.join(", ");
    if !IMPLEMENTED.contains(&req.method.as_str()) {
        res.set_status(501);
        res.set("allow", allow);
    } else if !allowed.is_empty() {
        if req.method == "OPTIONS" {
            res.set_status(200);
            res.set_body(Some(KoaBody::Text(String::new())));
            res.set("allow", allow);
        } else if !allowed.contains(&req.method.as_str()) {
            res.set_status(405);
            res.set("allow", allow);
        }
    }
}
