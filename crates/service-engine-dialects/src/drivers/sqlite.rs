//! SQLite driver on sqlx-sqlite, behaving like node-sqlite3 5 under knex:
//! - parameters: integral numbers in the int32 range bind as INTEGER, other
//!   numbers as REAL; booleans as 1/0; Buffers as BLOBs; Dates as their
//!   millisecond number
//! - values by storage class: INTEGER/REAL -> number, TEXT -> string,
//!   BLOB -> Buffer, NULL -> null
//! - errors: `{ errno, code }` with the primary result code
//!   (`19`, `"SQLITE_CONSTRAINT"`), message `"SQLITE_CONSTRAINT: ..."`
//! - knex's sqlite pool holds one connection; foreign keys stay off (the
//!   SQLite default node-sqlite3 keeps; sqlx would turn them on)
//! - results (knex `processResponse`): select -> rows, insert -> `[lastID]`,
//!   update/delete -> `changes`

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use serde_json::json;
use service_engine_core::config::{ConnectionConfig, DbConfig};
use service_engine_core::dialect::{
    CompiledQuery, Connection, DriverError, PoolStats, QueryMethod, QueryOutput,
};
use service_engine_core::value::{JsValue, Row};
use sqlx::sqlite::{
    SqliteArguments, SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow,
};
use sqlx::{Arguments, Column, Decode, Row as _, TypeInfo, ValueRef};

pub struct SqliteConnection {
    pool: SqlitePool,
    /// callers waiting for a connection (sqlx does not count them)
    pending: AtomicU32,
    /// connections handed out ([`super::Leased`])
    in_use: Arc<AtomicU32>,
}

pub async fn connect(config: &DbConfig) -> Result<Arc<dyn Connection>, DriverError> {
    let ConnectionConfig::Sqlite { filename } = &config.connection else {
        return Err(DriverError {
            message: "sqlite3 needs a filename connection config".to_owned(),
            js_object: serde_json::Value::Null,
        });
    };
    Ok(Arc::new(
        SqliteConnection::open(filename, config.pool_max.unwrap_or(1)).await?,
    ))
}

impl SqliteConnection {
    pub async fn open(filename: &str, max: u32) -> Result<Self, DriverError> {
        let options = SqliteConnectOptions::new()
            .filename(filename)
            .create_if_missing(true)
            .foreign_keys(false);
        let pool = SqlitePoolOptions::new()
            .max_connections(max.max(1))
            .connect_with(options)
            .await
            .map_err(to_driver_error)?;
        Ok(SqliteConnection {
            pool,
            pending: AtomicU32::new(0),
            in_use: Arc::new(AtomicU32::new(0)),
        })
    }

    /// A pooled connection, counted as pending while it is awaited.
    async fn acquire(&self) -> Result<super::Leased<sqlx::Sqlite>, DriverError> {
        let _pending = super::Pending::new(&self.pending);
        let conn = self.pool.acquire().await.map_err(to_driver_error)?;
        Ok(super::Leased::new(conn, &self.in_use))
    }
}

/// node-sqlite3 `Statement::BindParameter`.
fn bind(args: &mut SqliteArguments, value: &JsValue) {
    let result = match value {
        JsValue::Undefined | JsValue::Null => args.add(Option::<i64>::None),
        JsValue::Bool(b) => args.add(i64::from(*b)),
        JsValue::Number(n)
            if n.fract() == 0.0 && *n >= f64::from(i32::MIN) && *n <= f64::from(i32::MAX) =>
        {
            args.add(*n as i64)
        }
        JsValue::Number(n) => args.add(*n),
        JsValue::Date(ms) => args.add(*ms),
        JsValue::String(s) => args.add(s.clone()),
        JsValue::Buffer(b) => args.add(b.clone()),
        other => args.add(other.to_json_string().unwrap_or_default()),
    };
    result.expect("sqlite arguments accept these types");
}

/// A row as node-sqlite3 builds it: by storage class, later duplicate
/// column names overwrite earlier ones in place.
fn to_row(row: &SqliteRow) -> Row {
    let mut out = Row::new();
    for (i, column) in row.columns().iter().enumerate() {
        let value = match row.try_get_raw(i) {
            Ok(raw) if raw.is_null() => JsValue::Null,
            Ok(raw) => {
                let kind = raw.type_info().name().to_owned();
                match kind.as_str() {
                    "INTEGER" => <i64 as Decode<sqlx::Sqlite>>::decode(raw)
                        .map_or(JsValue::Null, |n| JsValue::Number(n as f64)),
                    "REAL" => <f64 as Decode<sqlx::Sqlite>>::decode(raw)
                        .map_or(JsValue::Null, JsValue::Number),
                    "BLOB" => <Vec<u8> as Decode<sqlx::Sqlite>>::decode(raw)
                        .map_or(JsValue::Null, JsValue::Buffer),
                    _ => <String as Decode<sqlx::Sqlite>>::decode(raw)
                        .map_or(JsValue::Null, JsValue::String),
                }
            }
            Err(_) => JsValue::Null,
        };
        out.insert(column.name().to_owned(), value);
    }
    out
}

const CODES: [&str; 29] = [
    "OK",
    "ERROR",
    "INTERNAL",
    "PERM",
    "ABORT",
    "BUSY",
    "LOCKED",
    "NOMEM",
    "READONLY",
    "INTERRUPT",
    "IOERR",
    "CORRUPT",
    "NOTFOUND",
    "FULL",
    "CANTOPEN",
    "PROTOCOL",
    "EMPTY",
    "SCHEMA",
    "TOOBIG",
    "CONSTRAINT",
    "MISMATCH",
    "MISUSE",
    "NOLFS",
    "AUTH",
    "FORMAT",
    "RANGE",
    "NOTADB",
    "NOTICE",
    "WARNING",
];

fn to_driver_error(e: sqlx::Error) -> DriverError {
    match &e {
        sqlx::Error::Database(db) => {
            let extended: i64 = db.code().and_then(|c| c.parse().ok()).unwrap_or(1);
            let errno = extended & 0xff;
            let code = format!(
                "SQLITE_{}",
                CODES.get(errno as usize).copied().unwrap_or("ERROR")
            );
            DriverError {
                message: format!("{code}: {}", db.message()),
                js_object: json!({ "errno": errno, "code": code }),
            }
        }
        other => DriverError {
            message: other.to_string(),
            js_object: json!({}),
        },
    }
}

fn empty_query() -> DriverError {
    DriverError {
        message: "The query is empty".to_owned(),
        js_object: json!({}),
    }
}

#[async_trait]
impl Connection for SqliteConnection {
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, DriverError> {
        let mut conn = self.acquire().await?;
        let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_all(&mut *conn)
            .await
            .map_err(to_driver_error)?;
        Ok(rows.iter().map(to_row).collect())
    }

    async fn execute(&self, query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        if query.native_sql.is_empty() {
            return Err(empty_query());
        }
        let mut args = SqliteArguments::default();
        for value in &query.bindings {
            bind(&mut args, value);
        }
        // the SQL comes from the knex compiler; values are bound parameters
        let q = sqlx::query_with(sqlx::AssertSqlSafe(query.native_sql.clone()), args);
        let mut conn = self.acquire().await?;
        match query.method {
            QueryMethod::Select | QueryMethod::Returning | QueryMethod::Raw => {
                let rows = q.fetch_all(&mut *conn).await.map_err(to_driver_error)?;
                Ok(QueryOutput::Rows(rows.iter().map(to_row).collect()))
            }
            QueryMethod::Insert => {
                let done = q.execute(&mut *conn).await.map_err(to_driver_error)?;
                Ok(QueryOutput::Value(JsValue::Array(vec![JsValue::Number(
                    done.last_insert_rowid() as f64,
                )])))
            }
            QueryMethod::Update | QueryMethod::Delete => {
                let done = q.execute(&mut *conn).await.map_err(to_driver_error)?;
                Ok(QueryOutput::Count(done.rows_affected()))
            }
        }
    }

    async fn close(&self) {
        self.pool.close().await;
    }

    async fn ping(&self, sql: &str, acquired: Arc<AtomicBool>) -> Result<(), DriverError> {
        let mut conn = self.acquire().await?;
        acquired.store(true, Ordering::SeqCst);
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut *conn)
            .await
            .map(drop)
            .map_err(to_driver_error)
    }

    async fn pool_stats(&self) -> Option<PoolStats> {
        Some(super::sqlx_pool_stats(
            &self.pool,
            &self.in_use,
            &self.pending,
        ))
    }

    fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }
}

#[cfg(test)]
mod tests;
