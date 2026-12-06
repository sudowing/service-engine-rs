//! # service-engine
//!
//! Auto-provisioned **REST**, **GraphQL** & **gRPC** services with validated
//! CRUD for the tables, views and materialized views of PostgreSQL (+PostGIS),
//! MySQL, SQLite, SQL Server, Redshift and Oracle. It serves the same
//! interfaces as the `service-engine` npm package.
//!
//! ```no_run
//! use service_engine::{ignite, permit, Client, ConnectionConfig, DbConfig, IgniteOptions, Metadata};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let db = DbConfig {
//!     client: Client::Pg,
//!     connection: ConnectionConfig::Network {
//!         host: "localhost".into(), port: 5432, user: "postgres".into(),
//!         password: "secret".into(), database: "app".into(), ssl: None,
//!     },
//!     migrations: None,
//!     pool_max: None,
//!     use_null_as_default: false,
//! };
//! let metadata = Metadata::new()
//!     .with("appShortName", "sample-app-name")
//!     .with("servers", serde_json::json!(["http://localhost:8080"]));
//! let mut options = IgniteOptions::new(db, metadata);
//! options.system_permissions = Some(permit().read());
//!
//! let ignited = ignite(options).await?;
//! ignited.listen(8080).await?;
//! # Ok(()) }
//! ```

#![deny(missing_docs)]

pub mod migrate;
pub mod migrations;
pub mod server;
pub mod setup;

pub use service_engine_core::config::search_middleware;
pub use service_engine_core::health::{HOSTNAME, ReadinessReport, ReadinessStatus};
pub use service_engine_core::log::{Level, LogFormat};
pub use service_engine_core::permissions::extract_permissions;
pub use service_engine_core::typecast::cast_boolean;
pub use service_engine_core::{
    Client, ComplexResourceConfig, ConnectionConfig, DbConfig, IgniteError, IgniteOptions, JsValue,
    Logger, Metadata, MigrationsConfig, NumberLike, Permission, ReadinessOptions, SearchMiddleware,
    SearchPayload, SslConfig, StartupError, StartupErrorCode, permit,
};
pub use service_engine_grpc::GrpcServer;

pub use migrations::{ModularMigration, gen_next_migration_name, modular_migration};

/// The README's examples, compiled as doctests.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
pub struct ReadmeDoctests;

/// What `ignite()` resolves to (`{ App, logger, apolloServer, AppShortName,
/// grpcService }`, P-001).
pub struct Ignited {
    /// The HTTP application (REST + GraphQL), not yet listening (P-020).
    pub app: axum::Router,
    /// The bunyan-compatible logger the service writes to
    /// (`logger.set_level(..)` affects the running service).
    pub logger: Logger,
    /// Stand-in for `apolloServer`; carries `graphqlPath` (P-022).
    pub apollo_server: GraphqlServer,
    /// `pascalCase(metadata.appShortName)`, the gRPC service name.
    pub app_short_name: String,
    /// Already bound and serving (P-021).
    pub grpc_service: GrpcServer,
    /// The `metadata` option after `ignite()` filled in `appName`,
    /// `routerPrefix` and `db_info` (Node mutates the caller's object).
    pub metadata: Metadata,
}

/// The GraphQL server handle (`apolloServer`).
#[derive(Debug, Clone)]
pub struct GraphqlServer {
    /// `/<appName>/graphql/`
    pub graphql_path: String,
}

impl Ignited {
    /// Serve `app` on `port` the way `App.listen(port)` does: Node listens
    /// on `::` with IPv6-only off (IPv4 and IPv6), falling back to
    /// `0.0.0.0` when IPv6 is unavailable, with a backlog of 511.
    pub async fn listen(self, port: u16) -> std::io::Result<()> {
        let listener = match bind_dual_stack(port) {
            Ok(listener) => listener,
            Err(_) => tokio::net::TcpListener::bind(("0.0.0.0", port)).await?,
        };
        axum::serve(listener, self.app).await
    }
}

/// libuv's listen on `[::]:port`: `SO_REUSEADDR`, `IPV6_V6ONLY` off.
fn bind_dual_stack(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    let addr = std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port));
    socket.bind(&addr.into())?;
    socket.listen(511)?;
    tokio::net::TcpListener::from_std(socket.into())
}

/// `ignite(options)` (P-001, P-010..P-023, P-030..P-042).
pub async fn ignite(options: IgniteOptions) -> Result<Ignited, IgniteError> {
    setup::ignite(options).await
}

/// `initPostProcessing(knexConfig)` (P-004). The Rust mysql driver already
/// returns plain rows, so this is the identity; kept for API parity.
pub fn init_post_processing(config: DbConfig) -> DbConfig {
    config
}

#[cfg(test)]
mod tests {
    /// `App.listen(port)` serves IPv4 and IPv6 clients on one socket.
    #[tokio::test]
    async fn listens_on_both_address_families() {
        let listener = super::bind_dual_stack(0).expect("IPv6 available");
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { while let Ok((_socket, _)) = listener.accept().await {} });
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        tokio::net::TcpStream::connect(("::1", port)).await.unwrap();
    }
}
