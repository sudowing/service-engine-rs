//! MySQL driver on sqlx-mysql, behaving like mysql2 3.24 under knex:
//! - `connection.query(sql, bindings)`: values are formatted into the SQL
//!   on the client ([`mod@format`], sql-escaper) and sent as a plain text query
//! - text-protocol values parsed like mysql2's text parser (`readCodeFor`):
//!   integers by digit accumulation, `BIGINT` lossy, `DECIMAL` strings,
//!   `DATE`/`DATETIME`/`TIMESTAMP` local Dates (`TZ=UTC`), `TIME` strings,
//!   `JSON` parsed, `GEOMETRY` as `{x, y}` objects and arrays, binary
//!   charset (63) and `BIT` as Buffers
//! - errors: `{ code, errno, sqlState, sqlMessage, sql }`
//! - sqlx's session changes (`PIPES_AS_CONCAT`, `NO_ENGINE_SUBSTITUTION`,
//!   time zone `+00:00`, `SET NAMES`) are off, and `FOUND_ROWS` is on, as
//!   with mysql2
//! - results (knex `processResponse`): insert -> `[insertId]`,
//!   update/delete -> `affectedRows`

pub mod errors;
pub mod format;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::json;
use service_engine_core::config::{ConnectionConfig, DbConfig, SslConfig};
use service_engine_core::dialect::{
    CompiledQuery, Connection, DriverError, PoolStats, QueryMethod, QueryOutput,
};
use service_engine_core::value::{JsValue, Row};
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow, MySqlSslMode};
use sqlx::{Column, Decode, Row as _, TypeInfo, ValueRef};

pub struct MysqlConnection {
    pool: MySqlPool,
    /// callers waiting for a connection (sqlx does not count them)
    pending: AtomicU32,
    /// connections handed out ([`super::Leased`])
    in_use: Arc<AtomicU32>,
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
            message: "mysql needs a network connection config".to_owned(),
            js_object: serde_json::Value::Null,
        });
    };
    Ok(Arc::new(
        MysqlConnection::open(
            host,
            *port,
            user,
            password,
            database,
            ssl.as_ref(),
            config.pool_max.unwrap_or(10),
        )
        .await?,
    ))
}

impl MysqlConnection {
    pub async fn open(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        database: &str,
        ssl: Option<&SslConfig>,
        max: u32,
    ) -> Result<Self, DriverError> {
        let mut options = MySqlConnectOptions::new()
            .host(host)
            .port(port)
            .username(user)
            .password(password)
            .database(database)
            .pipes_as_concat(false)
            .no_engine_substitution(false)
            .timezone(None)
            .set_names(false)
            .found_rows(true);
        // mysql2's `ssl`: no key → no TLS; `rejectUnauthorized` (default
        // true) → verify the certificate and host name; `ca` → extra roots.
        options = match ssl {
            None => options.ssl_mode(MySqlSslMode::Disabled),
            Some(ssl) => {
                let mode = if ssl.reject_unauthorized {
                    MySqlSslMode::VerifyIdentity
                } else {
                    MySqlSslMode::Required
                };
                let options = options.ssl_mode(mode);
                match &ssl.ca {
                    Some(pem) => options.ssl_ca_from_pem(pem.as_bytes().to_vec()),
                    None => options,
                }
            }
        };
        let pool = MySqlPoolOptions::new()
            .max_connections(max.max(1))
            .connect_with(options)
            .await
            .map_err(|e| to_driver_error(e, ""))?;
        Ok(MysqlConnection {
            pool,
            pending: AtomicU32::new(0),
            in_use: Arc::new(AtomicU32::new(0)),
        })
    }

    /// A pooled connection, counted as pending while it is awaited. A
    /// failure is reported for `sql`, as when sqlx acquires it itself.
    async fn acquire(&self, sql: &str) -> Result<super::Leased<sqlx::MySql>, DriverError> {
        let _pending = super::Pending::new(&self.pending);
        let conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| to_driver_error(e, sql))?;
        Ok(super::Leased::new(conn, &self.in_use))
    }

    async fn fetch(&self, sql: &str) -> Result<Vec<Row>, DriverError> {
        let mut conn = self.acquire(sql).await?;
        let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| to_driver_error(e, sql))?;
        Ok(rows.iter().map(to_row).collect())
    }
}

/// The column's character set is binary (63)? sqlx keeps the collation id
/// private; its `Debug` form shows it (`collation: Collation(63)`).
fn is_binary_charset(type_info: &sqlx::mysql::MySqlTypeInfo) -> bool {
    let debug = format!("{type_info:?}");
    match debug
        .split("Collation(")
        .nth(1)
        .and_then(|r| r.split(')').next())
    {
        Some(id) => id == "63",
        None => type_info.name().contains("BINARY") || type_info.name().contains("BLOB"),
    }
}

/// mysql2 `parseIntNoBigCheck`: digits accumulated in doubles.
fn accumulate_int(text: &str) -> f64 {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut sign = 1.0;
    if bytes.first() == Some(&b'-') {
        i += 1;
        sign = -1.0;
    }
    if bytes.get(i) == Some(&b'+') {
        i += 1;
    }
    let mut result = 0.0;
    for &c in &bytes[i..] {
        result = result * 10.0 + f64::from(c) - 48.0;
    }
    result * sign
}

/// mysql2 `parseFloat(len)`.
fn mysql_float(text: &str) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    if text.len() > 17 || text.contains(['e', 'E']) {
        return service_engine_core::js::parse_float(&JsValue::from(text));
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut factor = 1.0;
    if bytes.first() == Some(&b'-') {
        i += 1;
        factor = -1.0;
    }
    if bytes.get(i) == Some(&b'+') {
        i += 1;
    }
    let mut result = 0.0;
    let mut past_dot = false;
    for &c in &bytes[i..] {
        if c == b'.' {
            past_dot = true;
        } else {
            result = result * 10.0 + f64::from(c) - 48.0;
            if past_dot {
                factor *= 10.0;
            }
        }
    }
    result / factor
}

/// `new Date(y, m - 1, d, h, mi, s, ms)` in local time (`TZ=UTC`).
fn local_date(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64, ms: i64) -> JsValue {
    let y = if (0..=99).contains(&y) { y + 1900 } else { y };
    let days = crate::drivers::days_from_civil(y, m - 1, d);
    JsValue::Date((days * 86_400_000 + h * 3_600_000 + mi * 60_000 + s * 1000 + ms) as f64)
}

fn digits(b: &[u8], from: usize, n: usize) -> i64 {
    b[from..from + n]
        .iter()
        .fold(0, |acc, c| acc * 10 + i64::from(*c) - 48)
}

/// mysql2 `parseDate`.
fn parse_date(text: &str) -> JsValue {
    let b = text.as_bytes();
    if b.len() != 10 {
        return JsValue::Date(f64::NAN);
    }
    local_date(
        digits(b, 0, 4),
        digits(b, 5, 2),
        digits(b, 8, 2),
        0,
        0,
        0,
        0,
    )
}

/// mysql2 `parseDateTime` (the `YYYY-MM-DD HH:MM:SS[.ffffff]` wire format).
fn parse_date_time(text: &str) -> JsValue {
    let b = text.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        // mysql2 falls back to `new Date(string)`, which MySQL never needs
        return JsValue::Date(f64::NAN);
    }
    let (mo, d) = (digits(b, 5, 2), digits(b, 8, 2));
    if mo == 0 || d == 0 || mo > 12 || d > 31 {
        return JsValue::Date(f64::NAN);
    }
    let mut ms = 0;
    let mut scale = 100;
    for &c in b.iter().skip(20) {
        if scale < 1 {
            break;
        }
        ms += (i64::from(c) - 48) * scale;
        scale /= 10;
    }
    local_date(
        digits(b, 0, 4),
        mo,
        d,
        digits(b, 11, 2),
        digits(b, 14, 2),
        digits(b, 17, 2),
        ms,
    )
}

/// mysql2 `parseGeometryValue`: the SRID (4 bytes), then WKB.
fn parse_geometry(buffer: &[u8]) -> JsValue {
    if buffer.is_empty() {
        return JsValue::Null;
    }
    let mut offset = 4;
    parse_wkb(buffer, &mut offset)
}

fn parse_wkb(b: &[u8], offset: &mut usize) -> JsValue {
    let len = b.len();
    if *offset + 5 > len {
        return JsValue::Null;
    }
    let little = b[*offset] != 0;
    *offset += 1;
    let u32_at = |o: usize| {
        let bytes = [b[o], b[o + 1], b[o + 2], b[o + 3]];
        if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let f64_at = |o: usize| {
        let bytes: [u8; 8] = b[o..o + 8].try_into().expect("8 bytes");
        if little {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        }
    };
    let point = |o: &mut usize| {
        let x = f64_at(*o);
        let y = f64_at(*o + 8);
        *o += 16;
        JsValue::Object(IndexMap::from([
            ("x".to_owned(), JsValue::Number(x)),
            ("y".to_owned(), JsValue::Number(y)),
        ]))
    };
    let wkb_type = u32_at(*offset);
    *offset += 4;
    match wkb_type {
        1 => {
            if *offset + 16 > len {
                return JsValue::Null;
            }
            point(offset)
        }
        2 => {
            if *offset + 4 > len {
                return JsValue::Null;
            }
            let n = u32_at(*offset) as usize;
            *offset += 4;
            if n > (len - *offset) / 16 {
                return JsValue::Null;
            }
            let mut out = Vec::new();
            for _ in 0..n {
                if *offset + 16 > len {
                    break;
                }
                out.push(point(offset));
            }
            JsValue::Array(out)
        }
        3 => {
            if *offset + 4 > len {
                return JsValue::Null;
            }
            let rings = u32_at(*offset) as usize;
            *offset += 4;
            if rings > (len - *offset) / 4 {
                return JsValue::Null;
            }
            let mut out = Vec::new();
            for _ in 0..rings {
                if *offset + 4 > len {
                    break;
                }
                let n = u32_at(*offset) as usize;
                *offset += 4;
                let mut line = Vec::new();
                for _ in 0..n {
                    if *offset + 16 > len {
                        break;
                    }
                    line.push(point(offset));
                }
                out.push(JsValue::Array(line));
            }
            JsValue::Array(out)
        }
        4..=7 => {
            if *offset + 4 > len {
                return JsValue::Null;
            }
            let n = u32_at(*offset) as usize;
            *offset += 4;
            if n > (len - *offset) / 9 {
                return JsValue::Null;
            }
            JsValue::Array((0..n).map(|_| parse_wkb(b, offset)).collect())
        }
        _ => JsValue::Null,
    }
}

/// mysql2 `readCodeFor`: a text-protocol value by column type.
fn parse_value(type_name: &str, binary: bool, bytes: &[u8]) -> JsValue {
    let text = || String::from_utf8_lossy(bytes).into_owned();
    match type_name {
        "TINYINT" | "SMALLINT" | "INT" | "MEDIUMINT" | "YEAR" | "BOOLEAN" | "TINYINT UNSIGNED"
        | "SMALLINT UNSIGNED" | "INT UNSIGNED" | "MEDIUMINT UNSIGNED" => {
            JsValue::Number(if bytes.is_empty() {
                0.0
            } else {
                accumulate_int(&text())
            })
        }
        "BIGINT" | "BIGINT UNSIGNED" => {
            let t = text();
            JsValue::Number(if t.len() >= 14 {
                service_engine_core::js::string_to_number(&t)
            } else if t.is_empty() {
                0.0
            } else {
                accumulate_int(&t)
            })
        }
        "FLOAT" | "DOUBLE" => JsValue::Number(mysql_float(&text())),
        "NULL" => JsValue::Null,
        "DECIMAL" | "TIME" => JsValue::String(text()),
        "DATE" => parse_date(&text()),
        "DATETIME" | "TIMESTAMP" => parse_date_time(&text()),
        "GEOMETRY" => parse_geometry(bytes),
        "JSON" => serde_json::from_slice::<serde_json::Value>(bytes)
            .map(JsValue::from)
            .unwrap_or(JsValue::Undefined),
        _ if binary || type_name == "BIT" => JsValue::Buffer(bytes.to_vec()),
        _ => JsValue::String(text()),
    }
}

fn to_row(row: &MySqlRow) -> Row {
    let mut out = Row::new();
    for (i, column) in row.columns().iter().enumerate() {
        let value = match row.try_get_raw(i) {
            Ok(raw) if raw.is_null() => JsValue::Null,
            Ok(raw) => {
                let info = raw.type_info().into_owned();
                let binary = is_binary_charset(&info);
                match <&[u8] as Decode<sqlx::MySql>>::decode(raw) {
                    Ok(bytes) => parse_value(info.name(), binary, bytes),
                    Err(_) => JsValue::Null,
                }
            }
            Err(_) => JsValue::Null,
        };
        out.insert(column.name().to_owned(), value);
    }
    out
}

fn to_driver_error(e: sqlx::Error, sql: &str) -> DriverError {
    match &e {
        sqlx::Error::Database(db) => {
            let mysql = db.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>();
            let errno = mysql.map_or(0, |m| m.number());
            let sql_state = mysql.and_then(|m| m.code()).unwrap_or("").to_owned();
            let message = db.message().to_owned();
            let mut object = serde_json::Map::new();
            if let Some(code) = errors::error_name(errno) {
                object.insert("code".into(), json!(code));
            }
            object.insert("errno".into(), json!(errno));
            object.insert("sqlState".into(), json!(sql_state));
            object.insert("sqlMessage".into(), json!(message));
            object.insert("sql".into(), json!(sql));
            DriverError {
                message,
                js_object: serde_json::Value::Object(object),
            }
        }
        other => DriverError {
            message: other.to_string(),
            js_object: json!({}),
        },
    }
}

#[async_trait]
impl Connection for MysqlConnection {
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, DriverError> {
        self.fetch(sql).await
    }

    async fn execute(&self, query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        if query.native_sql.is_empty() {
            return Err(DriverError {
                message: "The query is empty".to_owned(),
                js_object: json!({}),
            });
        }
        let sql = format::format(&query.native_sql, &query.bindings);
        match query.method {
            QueryMethod::Select | QueryMethod::Returning | QueryMethod::Raw => {
                Ok(QueryOutput::Rows(self.fetch(&sql).await?))
            }
            method => {
                let mut conn = self.acquire(&sql).await?;
                let done = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| to_driver_error(e, &sql))?;
                Ok(match method {
                    QueryMethod::Insert => {
                        QueryOutput::Value(JsValue::Array(vec![JsValue::Number(
                            done.last_insert_id() as f64,
                        )]))
                    }
                    _ => QueryOutput::Count(done.rows_affected()),
                })
            }
        }
    }

    async fn close(&self) {
        self.pool.close().await;
    }

    async fn ping(&self, sql: &str, acquired: Arc<AtomicBool>) -> Result<(), DriverError> {
        let mut conn = self.acquire(sql).await?;
        acquired.store(true, Ordering::SeqCst);
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut *conn)
            .await
            .map(drop)
            .map_err(|e| to_driver_error(e, sql))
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
