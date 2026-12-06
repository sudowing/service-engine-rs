//! Core of service-engine: everything that does not depend on a
//! database driver or a wire protocol.
//!
//! The behavior contract is `PARITY.md` at the repository root; module docs
//! cite the `P-xxx` items they implement.

pub mod config;
pub mod constants;
pub mod context;
pub mod credit;
pub mod database;
pub mod dialect;
pub mod error;
pub mod geo;
pub mod health;
pub mod interfaces;
pub mod interop;
pub mod js;
pub mod koa;
pub mod log;
pub mod middleware;
pub mod naming;
pub mod payload;
pub mod permissions;
pub mod query;
pub mod resource;
pub mod search;
pub mod service;
pub mod setup;
pub mod typecast;
pub mod unwind;
pub mod validation;
pub mod value;

pub use config::{
    Client, ComplexResourceConfig, ConnectionConfig, DbConfig, IgniteOptions, Metadata,
    MigrationsConfig, NumberLike, ReadinessOptions, SearchMiddleware, SearchPayload, SslConfig,
};
pub use error::{IgniteError, StartupError, StartupErrorCode};
pub use log::Logger;
pub use permissions::{Permission, permit};
pub use value::JsValue;

#[cfg(test)]
mod tests;
