//! Startup configuration: the Rust form of `ignite()`'s options
//! (`src/index.ts:43-63`, PARITY §1.2).

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::permissions::Permission;
use crate::value::JsValue;

/// Search payload as REST sees it after normalization: `field.op` keys,
/// values joined with the separator (P-161).
pub type SearchPayload = IndexMap<String, JsValue>;

/// `resourceSearchMiddleware[name]`: `(payload) => payload`, applied to search
/// payloads only (P-161).
pub type SearchMiddleware = Arc<dyn Fn(SearchPayload) -> SearchPayload + Send + Sync>;

/// Wrap a closure as a [`SearchMiddleware`].
pub fn search_middleware<F>(f: F) -> SearchMiddleware
where
    F: Fn(SearchPayload) -> SearchPayload + Send + Sync + 'static,
{
    Arc::new(f)
}

/// knex client names supported by the Node package (P-018). `Mysql` and
/// `Mysql2` behave the same; both names are accepted for config parity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Client {
    /// PostgreSQL (`pg`), with PostGIS support
    Pg,
    /// Amazon Redshift (`redshift`), over the Postgres protocol
    Redshift,
    /// SQLite 3 (`sqlite3`)
    Sqlite3,
    /// MySQL (`mysql`); behaves like `Mysql2`
    Mysql,
    /// MySQL / MariaDB (`mysql2`)
    Mysql2,
    /// Microsoft SQL Server (`mssql`)
    Mssql,
    /// Oracle (`oracledb`); needs Oracle Instant Client at runtime
    Oracledb,
}

impl Client {
    /// The knex client name, as reported in `db_info.dialect` (P-014).
    pub fn knex_name(self) -> &'static str {
        match self {
            Client::Pg => "pg",
            Client::Redshift => "redshift",
            Client::Sqlite3 => "sqlite3",
            Client::Mysql => "mysql",
            Client::Mysql2 => "mysql2",
            Client::Mssql => "mssql",
            Client::Oracledb => "oracledb",
        }
    }

    /// The client for a knex `client` name, as `getDatabaseResources` looks
    /// it up; any other name is Node's "unsupported db engine" error.
    pub fn from_knex_name(name: &str) -> Result<Self, String> {
        Ok(match name {
            "pg" => Client::Pg,
            "redshift" => Client::Redshift,
            "sqlite3" => Client::Sqlite3,
            "mysql" => Client::Mysql,
            "mysql2" => Client::Mysql2,
            "mssql" => Client::Mssql,
            "oracledb" => Client::Oracledb,
            _ => {
                return Err(
                    "unsupported db engine: postgres, mysql, mssql, redshift, sqlite3, oracledb only"
                        .into(),
                );
            }
        })
    }

    /// Dialects whose DML can return rows (P-019).
    pub fn supports_return(self) -> bool {
        matches!(self, Client::Pg | Client::Mssql)
    }
}

/// Driver connection settings (the `connection` key of a knex config).
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionConfig {
    /// pg, redshift, mysql, mysql2
    Network {
        /// server host name or address
        host: String,
        /// server port
        port: u16,
        /// user name
        user: String,
        /// password
        password: String,
        /// database name
        database: String,
        /// `ssl`: TLS to the server. `None` is a plain TCP connection
        /// (node-pg's and mysql2's default).
        ssl: Option<SslConfig>,
    },
    /// sqlite3
    Sqlite {
        /// path of the database file
        filename: String,
    },
    /// mssql (tedious-style)
    Mssql {
        /// server host name or address
        server: String,
        /// server port
        port: u16,
        /// user name
        user: String,
        /// password
        password: String,
        /// database name
        database: String,
        /// `options.encrypt`: require TLS (tedious' default is `true`).
        /// `false` connects without TLS.
        encrypt: bool,
        /// `options.trustServerCertificate`: with `encrypt`, accept any
        /// server certificate without verifying it.
        trust_server_certificate: bool,
    },
    /// oracledb
    Oracle {
        /// `host:port/service` (`connectString`)
        connect_string: String,
        /// user name
        user: String,
        /// password
        password: String,
    },
}

/// TLS settings for pg, redshift, mysql and mysql2: the `ssl` key of the
/// knex connection config, as node-pg and mysql2 read it.
///
/// | knex config | Rust |
/// |---|---|
/// | `ssl: true` | `SslConfig::default()` |
/// | `ssl: { rejectUnauthorized: false }` | `SslConfig::no_verify()` |
/// | `ssl: { ca: fs.readFileSync("ca.pem") }` | `SslConfig::default().with_ca(pem)` |
///
/// Server certificates are checked against Mozilla's root certificates
/// (the set Node trusts), plus `ca` if given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SslConfig {
    /// `rejectUnauthorized` (default `true`): verify the server certificate
    /// and that it names the host. `false` still encrypts but accepts any
    /// certificate.
    pub reject_unauthorized: bool,
    /// `ca`: PEM-encoded CA certificates to trust in addition to the roots,
    /// e.g. the AWS RDS bundle or a self-signed server's certificate.
    pub ca: Option<String>,
}

impl Default for SslConfig {
    fn default() -> Self {
        SslConfig {
            reject_unauthorized: true,
            ca: None,
        }
    }
}

impl SslConfig {
    /// `ssl: { rejectUnauthorized: false }`: encrypt, but don't verify the
    /// server certificate.
    pub fn no_verify() -> Self {
        SslConfig {
            reject_unauthorized: false,
            ca: None,
        }
    }

    /// Also trust the CA certificates in `pem`.
    pub fn with_ca(mut self, pem: impl Into<String>) -> Self {
        self.ca = Some(pem.into());
        self
    }
}

/// `migrations` key of a knex config. Its `table_name` is interpolated into
/// the survey queries (P-220; Oracle depends on it, P-251).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MigrationsConfig {
    /// `migrations.tableName`
    pub table_name: Option<String>,
}

/// The Rust stand-in for the knex instance passed as `db`.
#[derive(Debug, Clone, PartialEq)]
pub struct DbConfig {
    /// the knex `client`
    pub client: Client,
    /// the knex `connection`
    pub connection: ConnectionConfig,
    /// the knex `migrations` settings
    pub migrations: Option<MigrationsConfig>,
    /// Maximum pool size (knex `pool.max`; knex's default is 10).
    pub pool_max: Option<u32>,
    /// knex `useNullAsDefault`: values missing from some rows of a
    /// multi-row insert are written as `NULL` instead of `DEFAULT`
    /// (usually set for sqlite).
    pub use_null_as_default: bool,
}

/// User metadata. Kept as an ordered JSON object because it is echoed back
/// key-for-key (healthz, OpenAPI `info`) and the engine adds `appName`,
/// `routerPrefix` and `db_info` to it (P-011, P-014, P-062, P-171).
/// Known keys: `appShortName`, `title`, `description`, `termsOfService`,
/// `name`, `email`, `url`, `servers` (optional: a list of URLs or a single
/// URL string; absent, OpenAPI keeps its default server, P22).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Metadata(pub IndexMap<String, serde_json::Value>);

impl Metadata {
    /// Empty metadata.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder: set a key (insertion order is preserved).
    pub fn with(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
        self.0.insert(key.to_owned(), value.into());
        self
    }

    /// A string value, if `key` holds one.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|v| v.as_str())
    }
}

/// JS `string | number` options coerced with `Number(x)` (P-010).
#[derive(Debug, Clone, PartialEq)]
pub enum NumberLike {
    /// a JS number
    Number(f64),
    /// a JS string (coerced with `Number()`)
    Text(String),
}

impl From<f64> for NumberLike {
    fn from(n: f64) -> Self {
        NumberLike::Number(n)
    }
}
impl From<i64> for NumberLike {
    fn from(n: i64) -> Self {
        NumberLike::Number(n as f64)
    }
}
impl From<u16> for NumberLike {
    fn from(n: u16) -> Self {
        NumberLike::Number(f64::from(n))
    }
}
impl From<&str> for NumberLike {
    fn from(s: &str) -> Self {
        NumberLike::Text(s.to_owned())
    }
}
impl From<String> for NumberLike {
    fn from(s: String) -> Self {
        NumberLike::Text(s)
    }
}

/// `IComplexResourceConfig` (`complexResources[]`, P-037, P-136, P-137).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplexResourceConfig {
    /// the resource whose columns the result has (often a view made for it)
    pub top_resource_name: String,
    /// the resource that is queried
    pub sub_resource_name: String,
    /// column -> raw SQL expression, in insertion order
    pub calculated_fields: IndexMap<String, String>,
    /// `GROUP BY` columns
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<Vec<String>>,
}

/// Everything `ignite()` accepts (`src/index.ts:43-63`).
#[derive(Clone)]
pub struct IgniteOptions {
    /// the database (`db`)
    pub db: DbConfig,
    /// `metadata`: `appShortName`, optional `servers` (URLs, or one URL) and
    /// optional descriptive keys
    pub metadata: Metadata,
    /// `resourceSearchMiddleware`: resource name -> search payload transform
    pub resource_search_middleware: IndexMap<String, SearchMiddleware>,
    /// `complexResources`
    pub complex_resources: Vec<ComplexResourceConfig>,
    /// `None` means `PERMIT_CRUD` (P-010).
    pub system_permissions: Option<Permission>,
    /// `resourcePermissions`: resource name -> permission (replaces the
    /// system permission for that resource)
    pub resource_permissions: IndexMap<String, Permission>,
    /// `None` means 250 (P-010).
    pub pagination_limit: Option<NumberLike>,
    /// `None` means 50051 (P-010).
    pub grpc_port: Option<NumberLike>,
    /// `redactedFields`: resource name -> columns never returned or published
    pub redacted_fields: IndexMap<String, Vec<String>>,
    /// Where the service logger writes: `tracing` events (default), or the
    /// Node package's bunyan JSON lines on stdout. Not a Node option: Node
    /// always writes bunyan lines.
    pub log_format: crate::log::LogFormat,
    /// `readiness`: the `/readyz` and `grpc.health.v1` thresholds (P2).
    /// Defaults to [`DEFAULT_READINESS`](crate::constants::DEFAULT_READINESS).
    pub readiness: ReadinessOptions,
    /// `servedByHeader`: send `x-served-by: <hostname>` on every HTTP
    /// response and as initial metadata on every gRPC method (P23).
    /// Default `true`.
    pub served_by_header: bool,
}

/// `ignite({ readiness })`: the readiness check's thresholds (P2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadinessOptions {
    /// no database answer within this many ms: not ready (default 2000)
    pub timeout_ms: u64,
    /// a database answer slower than this many ms: degraded (default 500)
    pub warn_after_ms: u64,
    /// probes within this many ms share one database check (default 1000)
    pub cache_ms: u64,
}

impl Default for ReadinessOptions {
    fn default() -> Self {
        crate::constants::DEFAULT_READINESS
    }
}

impl IgniteOptions {
    /// Required options only; everything else takes the Node defaults.
    pub fn new(db: DbConfig, metadata: Metadata) -> Self {
        Self {
            db,
            metadata,
            resource_search_middleware: IndexMap::new(),
            complex_resources: Vec::new(),
            system_permissions: None,
            resource_permissions: IndexMap::new(),
            pagination_limit: None,
            grpc_port: None,
            redacted_fields: IndexMap::new(),
            log_format: crate::log::LogFormat::default(),
            readiness: ReadinessOptions::default(),
            served_by_header: true,
        }
    }
}

impl fmt::Debug for IgniteOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IgniteOptions")
            .field("db", &self.db)
            .field("metadata", &self.metadata)
            .field(
                "resource_search_middleware",
                &self.resource_search_middleware.keys().collect::<Vec<_>>(),
            )
            .field("complex_resources", &self.complex_resources)
            .field("system_permissions", &self.system_permissions)
            .field("resource_permissions", &self.resource_permissions)
            .field("pagination_limit", &self.pagination_limit)
            .field("grpc_port", &self.grpc_port)
            .field("redacted_fields", &self.redacted_fields)
            .field("log_format", &self.log_format)
            .field("readiness", &self.readiness)
            .field("served_by_header", &self.served_by_header)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_knex_client_names_node_supports() {
        for client in [
            Client::Pg,
            Client::Redshift,
            Client::Sqlite3,
            Client::Mysql,
            Client::Mysql2,
            Client::Mssql,
            Client::Oracledb,
        ] {
            assert_eq!(Client::from_knex_name(client.knex_name()), Ok(client));
        }
        // knex aliases are not service-engine dialects
        for name in [
            "postgresql",
            "postgres",
            "sqlite",
            "better-sqlite3",
            "constructor",
        ] {
            assert_eq!(
                Client::from_knex_name(name),
                Err("unsupported db engine: postgres, mysql, mssql, redshift, sqlite3, oracledb only".into())
            );
        }
    }
}
