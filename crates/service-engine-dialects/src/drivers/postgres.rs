//! Postgres / Redshift driver: a small client for the Postgres wire
//! protocol (on `postgres-protocol`) that behaves like node-pg 8.
//!
//! Why not sqlx or tokio-postgres: both bind parameters and read results in
//! binary. node-pg sends every parameter as text (so Postgres infers
//! types, e.g. `'1.5'` for an `integer` column fails with 22P02), reads
//! every result as text, and parses it with pg-types 2. Its error objects
//! appear verbatim in REST 500 bodies. Matching all of that over binary
//! formats is not practical, so this client speaks text like node-pg:
//! - no bindings: simple `Query` (node-pg skips preparation then)
//! - bindings: unnamed `Parse` / `Bind` (text, Buffers binary) /
//!   `Describe` / `Execute` / `Sync`
//! - results: [`pg_types`] ports the pg-types text parsers by type OID
//! - errors: [`DriverError::js_object`] is pg-protocol's `DatabaseError`
//!
//! TLS: node-pg's `ssl` option ([`SslConfig`]) sends `SSLRequest` and
//! continues over rustls. Auth: trust, cleartext, MD5, SCRAM-SHA-256
//! (without channel binding, node-pg's default).

pub mod pg_types;
mod wire;

#[cfg(test)]
mod tls_tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use service_engine_core::config::{Client, ConnectionConfig, DbConfig, SslConfig};
use service_engine_core::dialect::{
    CompiledQuery, Connection, DriverError, PoolStats, QueryMethod, QueryOutput,
};
use service_engine_core::value::{JsValue, Row};
use tokio::sync::{Mutex, Semaphore};

pub use wire::{PgError, PgResult};

/// Connection settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgSettings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    /// `None`: plain TCP
    pub ssl: Option<SslConfig>,
}

/// knex's pool for one database: up to `pool.max` (default 10) connections.
pub struct PgPool {
    /// `pg` or `redshift` (their knex clients shape insert results differently)
    client: Client,
    settings: PgSettings,
    idle: Mutex<Vec<wire::PgConn>>,
    permits: Semaphore,
    /// `pool.max`
    max: u32,
    /// callers waiting for a permit
    pending: AtomicU32,
}

pub async fn connect(config: &DbConfig) -> Result<Arc<dyn Connection>, DriverError> {
    let ConnectionConfig::Network {
        host,
        port,
        user,
        password,
        database,
        ssl,
    } = &config.connection
    else {
        return Err(DriverError {
            message: "pg needs a network connection config".to_owned(),
            js_object: serde_json::Value::Null,
        });
    };
    let settings = PgSettings {
        host: host.clone(),
        port: *port,
        user: user.clone(),
        password: password.clone(),
        database: database.clone(),
        ssl: ssl.clone(),
    };
    Ok(Arc::new(PgPool::new(
        config.client,
        settings,
        config.pool_max.unwrap_or(10),
    )))
}

impl PgPool {
    pub fn new(client: Client, settings: PgSettings, max: u32) -> Self {
        PgPool {
            client,
            settings,
            idle: Mutex::new(Vec::new()),
            permits: Semaphore::new(max.max(1) as usize),
            max: max.max(1),
            pending: AtomicU32::new(0),
        }
    }

    /// Run one statement on a pooled connection.
    pub async fn run(
        &self,
        sql: &str,
        params: Option<Vec<JsValue>>,
    ) -> Result<Vec<PgResult>, DriverError> {
        self.run_with(sql, params, None).await
    }

    /// [`run`](Self::run), setting `acquired` once it holds a connection.
    async fn run_with(
        &self,
        sql: &str,
        params: Option<Vec<JsValue>>,
        acquired: Option<&AtomicBool>,
    ) -> Result<Vec<PgResult>, DriverError> {
        let _permit = {
            let _pending = super::Pending::new(&self.pending);
            self.permits
                .acquire()
                .await
                .expect("semaphore is never closed")
        };
        let conn = self.idle.lock().await.pop();
        let mut conn = match conn {
            Some(c) => c,
            None => wire::PgConn::connect(&self.settings)
                .await
                .map_err(to_driver_error)?,
        };
        if let Some(acquired) = acquired {
            acquired.store(true, Ordering::SeqCst);
        }
        let result = match params {
            None => conn.simple_query(sql).await,
            Some(values) => {
                let encoded = values.iter().map(prepare_value).collect();
                conn.extended_query(sql, encoded).await.map(|r| vec![r])
            }
        };
        // a database error leaves the connection usable; an I/O error does not
        if !matches!(&result, Err(PgError::Io(_))) {
            self.idle.lock().await.push(conn);
        }
        result.map_err(to_driver_error)
    }
}

#[async_trait]
impl Connection for PgPool {
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, DriverError> {
        let results = self.run(sql, None).await?;
        Ok(results
            .into_iter()
            .last()
            .map(|r| r.rows())
            .unwrap_or_default())
    }

    async fn execute(&self, query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        if query.native_sql.is_empty() {
            // knex `_query`: `throw new Error('The query is empty')`
            return Err(DriverError {
                message: "The query is empty".to_owned(),
                js_object: serde_json::json!({}),
            });
        }
        // node-pg prepares only when there are values
        let params = (!query.bindings.is_empty()).then(|| query.bindings.clone());
        let mut results = self.run(&query.native_sql, params).await?;
        let result = results.pop().unwrap_or_default();
        // knex `processResponse` (pg)
        Ok(match query.method {
            QueryMethod::Select | QueryMethod::Returning | QueryMethod::Raw => {
                QueryOutput::Rows(result.rows())
            }
            QueryMethod::Update | QueryMethod::Delete => QueryOutput::Count(result.row_count()),
            // pg resolves the driver result object; redshift its rowCount
            QueryMethod::Insert if self.client == Client::Redshift => {
                QueryOutput::Count(result.row_count())
            }
            QueryMethod::Insert => QueryOutput::Value(JsValue::Object(Default::default())),
        })
    }

    async fn close(&self) {
        self.permits.close();
        self.idle.lock().await.clear();
    }

    async fn ping(&self, sql: &str, acquired: Arc<AtomicBool>) -> Result<(), DriverError> {
        self.run_with(sql, None, Some(&acquired)).await.map(drop)
    }

    /// `used` counts held permits (a connection being opened included),
    /// `free` the idle connections.
    async fn pool_stats(&self) -> Option<PoolStats> {
        let used = self
            .max
            .saturating_sub(self.permits.available_permits() as u32);
        Some(PoolStats {
            used,
            free: self.idle.lock().await.len() as u32,
            pending: self.pending.load(Ordering::SeqCst),
            max: self.max,
        })
    }

    fn is_closed(&self) -> bool {
        self.permits.is_closed()
    }
}

/// node-pg `utils.prepareValue`: the text (or, for Buffers, binary) form
/// of a parameter.
pub fn prepare_value(value: &JsValue) -> wire::Param {
    match value {
        JsValue::Undefined | JsValue::Null => wire::Param::Null,
        JsValue::Buffer(bytes) => wire::Param::Binary(bytes.clone()),
        JsValue::Date(ms) => wire::Param::Text(date_to_string(*ms)),
        JsValue::Array(items) => wire::Param::Text(array_string(items)),
        JsValue::Object(_) => wire::Param::Text(value.to_json_string().unwrap_or_default()),
        other => wire::Param::Text(service_engine_core::js::to_js_string(other)),
    }
}

/// node-pg `utils.arrayString`.
fn array_string(items: &[JsValue]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|item| match item {
            JsValue::Undefined | JsValue::Null => "NULL".to_owned(),
            JsValue::Array(inner) => array_string(inner),
            JsValue::Buffer(bytes) => {
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                format!("\\\\x{hex}")
            }
            other => {
                let text = match prepare_value(other) {
                    wire::Param::Text(t) => t,
                    _ => String::new(),
                };
                format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// node-pg `utils.dateToString` in local time (`TZ=UTC`).
fn date_to_string(ms: f64) -> String {
    let iso = service_engine_core::value::date_to_iso_string(ms).unwrap_or_default();
    // "YYYY-MM-DDTHH:mm:ss.sssZ" -> "YYYY-MM-DDTHH:mm:ss.sss+00:00"
    format!("{}+00:00", iso.trim_end_matches('Z'))
}

fn to_driver_error(e: PgError) -> DriverError {
    match e {
        PgError::Db(db) => DriverError {
            message: db.message.clone(),
            js_object: db.js_object(),
        },
        PgError::Io(message) | PgError::Protocol(message) => DriverError {
            message: message.clone(),
            js_object: serde_json::json!({}),
        },
    }
}

#[cfg(test)]
mod tests;
