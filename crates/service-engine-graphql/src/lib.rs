//! GraphQL interface (`src/graphql/`, PARITY §14, §15).
//!
//! - [`sdl`] — the SDL text published at `GET /schema`, byte-identical to
//!   Node's template output (P-190..P-200)
//! - [`engine`] — a graphql-js 16.15-compatible engine (parser, schema,
//!   validation, execution, introspection)
//! - [`service`] — `gqlModule`: the executable schema and the resolvers
//!   (P-183..P-189)
//! - [`http`] — the endpoint at exactly `/<appName>/graphql/`, emulating
//!   Apollo Server 5 HTTP semantics and the legacy error shape (P-180,
//!   P-181, P-189)

// `GqlError` carries its extensions and positions by value, as
// graphql-js errors do; errors are the cold path.
#![allow(clippy::result_large_err)]

pub mod engine;
pub mod http;
pub mod sdl;
pub mod service;

pub use http::{APOLLO_HEALTH_CHECK_PATH, GraphqlEndpoint};
pub use service::{GraphqlService, InvalidSchema};

/// `/<appName>/graphql/` (P-022).
pub fn graphql_path(app_name: &str) -> String {
    format!("/{app_name}/graphql/")
}
