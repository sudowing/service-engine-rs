//! Driver connections. Each maps result values to `JsValue` exactly as the
//! JS driver does (P-154; pinned per type by `parity/fixtures/*/typed.*`).

use std::sync::Arc;

use service_engine_core::config::{Client, DbConfig};
use service_engine_core::dialect::{Connection, DriverError};

#[cfg(feature = "mssql")]
pub mod mssql;
#[cfg(feature = "mysql")]
pub mod mysql;
#[cfg(feature = "oracle")]
pub mod oracle;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(feature = "tls")]
pub mod tls;

#[cfg(test)]
mod tls_live_tests;

/// A client whose driver feature is not compiled in.
fn disabled(client: Client, feature: &str) -> DriverError {
    DriverError {
        message: format!(
            "{} support is not compiled in: enable the `{feature}` feature of service-engine",
            client.knex_name()
        ),
        js_object: serde_json::Value::Null,
    }
}

pub async fn connect(config: &DbConfig) -> Result<Arc<dyn Connection>, DriverError> {
    match config.client {
        #[cfg(feature = "postgres")]
        Client::Pg | Client::Redshift => postgres::connect(config).await,
        #[cfg(feature = "mysql")]
        Client::Mysql | Client::Mysql2 => mysql::connect(config).await,
        #[cfg(feature = "sqlite")]
        Client::Sqlite3 => sqlite::connect(config).await,
        #[cfg(feature = "mssql")]
        Client::Mssql => mssql::connect(config).await,
        #[cfg(feature = "oracle")]
        Client::Oracledb => oracle::connect(config).await,
        #[allow(unreachable_patterns)]
        other => Err(disabled(other, feature_for(other))),
    }
}

fn feature_for(client: Client) -> &'static str {
    match client {
        Client::Pg | Client::Redshift => "postgres",
        Client::Mysql | Client::Mysql2 => "mysql",
        Client::Sqlite3 => "sqlite",
        Client::Mssql => "mssql",
        Client::Oracledb => "oracle",
    }
}

/// A pooled sqlx connection, counted as in use (tarn's `numUsed()`, P2) for
/// exactly as long as it lives. sqlx returns a dropped connection to its idle
/// queue in a task of its own, so `size - num_idle` right after a query still
/// counts it; tarn counts it free as soon as it is released.
#[cfg(any(feature = "sqlite", feature = "mysql"))]
pub(crate) struct Leased<DB: sqlx::Database> {
    conn: sqlx::pool::PoolConnection<DB>,
    in_use: Arc<std::sync::atomic::AtomicU32>,
}

#[cfg(any(feature = "sqlite", feature = "mysql"))]
impl<DB: sqlx::Database> Leased<DB> {
    pub(crate) fn new(
        conn: sqlx::pool::PoolConnection<DB>,
        in_use: &Arc<std::sync::atomic::AtomicU32>,
    ) -> Self {
        in_use.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Leased {
            conn,
            in_use: Arc::clone(in_use),
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "mysql"))]
impl<DB: sqlx::Database> std::ops::Deref for Leased<DB> {
    type Target = DB::Connection;
    fn deref(&self) -> &DB::Connection {
        &self.conn
    }
}

#[cfg(any(feature = "sqlite", feature = "mysql"))]
impl<DB: sqlx::Database> std::ops::DerefMut for Leased<DB> {
    fn deref_mut(&mut self) -> &mut DB::Connection {
        &mut self.conn
    }
}

#[cfg(any(feature = "sqlite", feature = "mysql"))]
impl<DB: sqlx::Database> Drop for Leased<DB> {
    fn drop(&mut self) {
        self.in_use
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// tarn's numbers for an sqlx pool: in use as counted by [`Leased`], every
/// other open connection free (including one sqlx is still handing back).
#[cfg(any(feature = "sqlite", feature = "mysql"))]
pub(crate) fn sqlx_pool_stats<DB: sqlx::Database>(
    pool: &sqlx::Pool<DB>,
    in_use: &std::sync::atomic::AtomicU32,
    pending: &std::sync::atomic::AtomicU32,
) -> service_engine_core::dialect::PoolStats {
    use std::sync::atomic::Ordering;
    let used = in_use.load(Ordering::SeqCst);
    service_engine_core::dialect::PoolStats {
        used,
        free: pool.size().saturating_sub(used),
        pending: pending.load(Ordering::SeqCst),
        max: pool.options().get_max_connections(),
    }
}

/// Counts a caller waiting for a pooled connection (tarn's
/// `numPendingAcquires()`, P2) for as long as it lives, so a cancelled
/// acquire is uncounted too.
#[allow(dead_code)] // unused when no driver feature is enabled
pub(crate) struct Pending<'a>(&'a std::sync::atomic::AtomicU32);

#[allow(dead_code)]
impl<'a> Pending<'a> {
    pub(crate) fn new(counter: &'a std::sync::atomic::AtomicU32) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Pending(counter)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Days from 1970-01-01 to a proleptic Gregorian date (month may overflow).
#[allow(dead_code)] // used by the postgres and mysql drivers
pub(crate) fn days_from_civil(year: i64, month0: i64, day: i64) -> i64 {
    let y = year + month0.div_euclid(12);
    let m = month0.rem_euclid(12) + 1;
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
