//! REST interface (`src/rest/`, PARITY §4, §5, §12).
//!
//! - [`routers`] — `/proto`, `/schema`, `/healthz`, `/readyz`, `/openapi`,
//!   `/db_resources`, `/db_resources/raw`, `/resources` (unprefixed) and the
//!   `/<app>/:category/:resource[/record]` routes, with koa-router's
//!   HEAD / 405 / OPTIONS behavior (P-055)
//! - [`views`] — the resource view (P-070..P-089)
//! - [`openapi`] — OpenAPI 3 documents, normal and debug (P-170..P-179)
//! - [`querystring`] — Koa's query parsing; [`qs`] — qs 6.17.1 form bodies
//!
//! The HTTP pipeline around them (CORS, body parser, request id,
//! compression, Koa's response conventions) is `service_engine::server`.

pub mod openapi;
pub mod qs;
pub mod querystring;
pub mod routers;
pub mod views;

pub use routers::{RestArtifacts, RestRouter, Routed, allowed_methods};
