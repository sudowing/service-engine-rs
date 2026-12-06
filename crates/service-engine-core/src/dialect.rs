//! What the engine needs from a database dialect (`src/dialects/*.ts`) and a
//! driver connection (knex). Implementations live in
//! `service-engine-dialects`.

use async_trait::async_trait;

use crate::config::Client;
use crate::query::Query;
use crate::validation::Schema;
use crate::value::{JsValue, Row};

/// Per-dialect introspection SQL, type maps and SQL compilation.
pub trait Dialect: Send + Sync {
    fn client(&self) -> Client;

    /// Survey SQL with the migration table interpolated verbatim (P-220).
    fn survey_query(&self, migration_table: &str) -> String;
    /// `select version() as db_version;` etc. (P-224)
    fn version_query(&self) -> &'static str;
    /// PostGIS `geometry_columns` query; `Some` on pg only (P-035).
    fn geometry_columns_query(&self) -> Option<&'static str>;

    /// `joiBase(type)` (P-225).
    fn joi_base(&self, db_type: &str) -> Schema;
    /// `joiBase(type, resource_type)` as the survey calls it (P29): only
    /// SQLite uses the resource type (`table`, `view`, ...).
    fn joi_base_for(&self, db_type: &str, _resource_type: &str) -> Schema {
        self.joi_base(db_type)
    }
    /// `toSchemaScalar(type)` (P-225).
    fn to_schema_scalar(&self, db_type: &str) -> &'static str;
    /// `toProtoScalar(type)` (P-225).
    fn to_proto_scalar(&self, db_type: &str) -> &'static str;

    /// knex `toSQL()` (with `toNative()` placeholders for the driver).
    fn compile(&self, query: &Query) -> Result<CompiledQuery, KnexError>;
    /// knex `toString()`: SQL with values inlined, as logged and sent in
    /// `x-sql` / debug output (P-080).
    fn to_sql_string(&self, query: &Query) -> Result<String, KnexError>;
}

/// knex `toSQL()` output.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledQuery {
    /// knex's SQL with `?` placeholders (`toSQL().sql`)
    pub sql: String,
    /// the same with the driver's placeholders (`toSQL().toNative().sql`, `$1` on pg)
    pub native_sql: String,
    pub bindings: Vec<JsValue>,
    /// what the driver result should be turned into (rows, affected count, ...)
    pub method: QueryMethod,
}

/// An `Error` knex throws while compiling (undefined bindings, an empty
/// update, a JS exception from a `where` callback); the message is knex's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct KnexError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMethod {
    Select,
    /// insert without RETURNING
    Insert,
    /// insert/update with RETURNING
    Returning,
    Update,
    Delete,
    Raw,
}

/// What executing a query yields, shaped like knex's resolved value.
#[derive(Debug, Clone, PartialEq)]
pub enum QueryOutput {
    Rows(Vec<Row>),
    /// update/delete affected row count
    Count(u64),
    /// dialect-specific insert results (e.g. sqlite `[lastId]`, mysql `[insertId]`)
    Value(JsValue),
}

/// A driver error, serialized the way the JS driver's error object is
/// (P-081, AMBIGUOUS: pinned by fixtures).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct DriverError {
    pub message: String,
    /// enumerable properties of the JS error object, in order
    pub js_object: serde_json::Value,
}

/// A pooled connection to one database (the knex instance).
#[async_trait]
pub trait Connection: Send + Sync {
    /// `db.raw(sql)` returning rows (survey, version, geometry columns).
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, DriverError>;
    /// Execute a compiled query.
    async fn execute(&self, query: &CompiledQuery) -> Result<QueryOutput, DriverError>;
    /// Close the pool (knex `destroy()`).
    async fn close(&self);

    /// The readiness probe (`db.raw("select 1")`, P2): run `sql`, setting
    /// `acquired` once a pooled connection was obtained (knex's `query`
    /// event), so a timeout can tell a full pool from a silent database.
    /// The default marks the connection acquired before running [`raw`].
    ///
    /// [`raw`]: Connection::raw
    async fn ping(
        &self,
        sql: &str,
        acquired: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), DriverError> {
        acquired.store(true, std::sync::atomic::Ordering::SeqCst);
        self.raw(sql).await.map(drop)
    }

    /// The pool's numbers (tarn's `numUsed()`, `numFree()`,
    /// `numPendingAcquires()`, `max`), `None` when the driver cannot
    /// report them.
    async fn pool_stats(&self) -> Option<PoolStats> {
        None
    }

    /// `true` once [`close`](Connection::close) ran (knex `destroy()`
    /// leaves `db.client.pool` undefined).
    fn is_closed(&self) -> bool {
        false
    }
}

/// A connection pool's numbers, as tarn reports them (P2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PoolStats {
    /// connections handed out (`numUsed()`)
    pub used: u32,
    /// idle open connections (`numFree()`)
    pub free: u32,
    /// callers waiting for a connection (`numPendingAcquires()`)
    pub pending: u32,
    /// the pool's size limit (`max`)
    pub max: u32,
}
