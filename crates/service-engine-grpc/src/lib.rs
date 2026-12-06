//! gRPC interface (`src/grpc/`, PARITY §16, §17).
//!
//! - [`proto`] — the `.proto` text published at `GET /proto`, byte-identical
//!   to Node's (P-202..P-206)
//! - [`service`] — compiles that text at runtime (`protox` ->
//!   `prost_reflect::DescriptorPool`) and serves it with one generic tonic
//!   unary handler routed by method path (P-207)
//! - [`health`] — `grpc.health.v1.Health` over the readiness check (P2)
//! - [`methods`] — per-operation handlers, status codes and `details` JSON
//!   (P-208..P-212)
//! - [`structs`] — protobufjs `toObject` / `fromObject` over
//!   `DynamicMessage`s (P-209)

pub mod health;
pub mod methods;
pub mod proto;
pub mod service;
pub mod structs;

pub use health::HealthService;
pub use service::{GrpcServer, GrpcService, RawCodec, ServeError, ServeOptions, serve, serve_with};
