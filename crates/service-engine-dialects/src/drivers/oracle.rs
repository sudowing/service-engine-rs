//! Oracle driver on the `oracle` crate (ODPI-C; needs Oracle Instant Client
//! at runtime, see the README), behaving like node-oracledb 6 under knex:
//! - parameters: numbers bind as `NUMBER` (from their JS text), strings as
//!   `VARCHAR2`, booleans as `BOOLEAN`, Buffers as `RAW`, null
//! - values: `NUMBER`/`FLOAT` as JS numbers (`Number(text)`),
//!   `BINARY_FLOAT`/`BINARY_DOUBLE` as numbers, character types and LOBs as
//!   strings (knex reads CLOBs), `RAW`/`BLOB` as Buffers, `DATE`/`TIMESTAMP`
//!   as local Dates (`TZ=UTC`), `TIMESTAMP WITH TIME ZONE` at its instant
//! - errors: `{ offset, errorNum, isRecoverable, code: "ORA-00001" }`
//! - results: insert/update/delete resolve to `rowsAffected`, or `1` for a
//!   PL/SQL block (node-oracledb gives no `rowsAffected` there)
//!
//! The crate is synchronous: statements run on tokio's blocking pool.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use std::sync::Mutex;

use oracle::Connection as OraConnection;
use oracle::sql_type::{OracleType, Timestamp, ToSql};
use serde_json::json;
use service_engine_core::config::{ConnectionConfig, DbConfig};
use service_engine_core::dialect::{
    CompiledQuery, Connection, DriverError, PoolStats, QueryMethod, QueryOutput,
};
use service_engine_core::js::string_to_number;
use service_engine_core::value::{JsValue, Row, js_number_to_string};

/// knex's pool: idle connections are reused, at most `max` at once.
pub struct OracleConnection {
    settings: Arc<(String, String, String)>,
    idle: Arc<Mutex<Vec<OraConnection>>>,
    permits: Arc<tokio::sync::Semaphore>,
    /// `pool.max`
    max: u32,
    /// callers waiting for a permit
    pending: AtomicU32,
}

pub async fn connect(config: &DbConfig) -> Result<Arc<dyn Connection>, DriverError> {
    let ConnectionConfig::Oracle {
        connect_string,
        user,
        password,
    } = &config.connection
    else {
        return Err(plain_error(
            "oracledb needs an oracle connection config".to_owned(),
        ));
    };
    Ok(Arc::new(
        OracleConnection::open(
            user,
            password,
            connect_string,
            config.pool_max.unwrap_or(10),
        )
        .await?,
    ))
}

fn plain_error(message: String) -> DriverError {
    DriverError {
        message,
        js_object: json!({}),
    }
}

fn to_driver_error(e: &oracle::Error) -> DriverError {
    match e.db_error() {
        Some(db) => DriverError {
            message: db.message().to_owned(),
            js_object: json!({
                "offset": db.offset(),
                "errorNum": db.code(),
                "isRecoverable": db.is_recoverable(),
                "code": format!("ORA-{:05}", db.code()),
            }),
        },
        None => plain_error(e.to_string()),
    }
}

impl OracleConnection {
    pub async fn open(
        user: &str,
        password: &str,
        connect_string: &str,
        max: u32,
    ) -> Result<Self, DriverError> {
        let this = OracleConnection {
            settings: Arc::new((
                user.to_owned(),
                password.to_owned(),
                connect_string.to_owned(),
            )),
            idle: Arc::new(Mutex::new(Vec::new())),
            permits: Arc::new(tokio::sync::Semaphore::new(max.max(1) as usize)),
            max: max.max(1),
            pending: AtomicU32::new(0),
        };
        // connect once up front, so a bad config fails at startup
        let settings = Arc::clone(&this.settings);
        let conn = tokio::task::spawn_blocking(move || {
            OraConnection::connect(&settings.0, &settings.1, &settings.2)
        })
        .await
        .map_err(|e| plain_error(e.to_string()))?
        .map_err(|e| to_driver_error(&e))?;
        this.idle.lock().expect("pool lock").push(conn);
        Ok(this)
    }

    async fn run(
        &self,
        sql: String,
        bindings: Vec<JsValue>,
        select: Option<bool>,
    ) -> Result<Outcome, DriverError> {
        self.run_with(sql, bindings, select, None).await
    }

    /// [`run`](Self::run), setting `acquired` once it holds a connection.
    async fn run_with(
        &self,
        sql: String,
        bindings: Vec<JsValue>,
        select: Option<bool>,
        acquired: Option<Arc<AtomicBool>>,
    ) -> Result<Outcome, DriverError> {
        let _permit = {
            let _pending = super::Pending::new(&self.pending);
            Arc::clone(&self.permits)
                .acquire_owned()
                .await
                .expect("semaphore is never closed")
        };
        let (settings, idle) = (Arc::clone(&self.settings), Arc::clone(&self.idle));
        tokio::task::spawn_blocking(move || {
            let pooled = idle.lock().expect("pool lock").pop();
            let conn = match pooled {
                Some(c) => c,
                None => OraConnection::connect(&settings.0, &settings.1, &settings.2)
                    .map_err(|e| to_driver_error(&e))?,
            };
            if let Some(acquired) = acquired {
                acquired.store(true, Ordering::SeqCst);
            }
            let result = run_blocking(&conn, &sql, &bindings, select);
            idle.lock().expect("pool lock").push(conn);
            result
        })
        .await
        .map_err(|e| plain_error(e.to_string()))?
    }
}

enum Outcome {
    Rows(Vec<Row>),
    Affected(u64),
}

/// A parameter as node-oracledb binds it.
enum Param {
    Number(String),
    Text(String),
    Bool(bool),
    Bytes(Vec<u8>),
    Null,
}

fn param(value: &JsValue) -> Param {
    match value {
        JsValue::Undefined | JsValue::Null => Param::Null,
        JsValue::Number(n) => Param::Number(js_number_to_string(*n)),
        JsValue::Bool(b) => Param::Bool(*b),
        JsValue::Buffer(b) => Param::Bytes(b.clone()),
        JsValue::String(s) => Param::Text(s.clone()),
        other => Param::Text(service_engine_core::js::to_js_string(other)),
    }
}

const NUMBER: OracleType = OracleType::Number(0, -127);
const NULL_TEXT: OracleType = OracleType::Varchar2(1);

fn run_blocking(
    conn: &OraConnection,
    sql: &str,
    bindings: &[JsValue],
    select: Option<bool>,
) -> Result<Outcome, DriverError> {
    let params: Vec<Param> = bindings.iter().map(param).collect();
    let refs: Vec<Box<dyn ToSql + '_>> = params
        .iter()
        .map(|p| -> Box<dyn ToSql + '_> {
            match p {
                Param::Number(n) => Box::new((n, &NUMBER)),
                Param::Text(s) => Box::new(s.as_str()),
                Param::Bool(b) => Box::new(*b),
                Param::Bytes(b) => Box::new(b.as_slice()),
                Param::Null => Box::new(NULL_TEXT.clone()),
            }
        })
        .collect();
    let dyn_refs: Vec<&dyn ToSql> = refs.iter().map(|b| b.as_ref()).collect();
    // `raw()` runs anything: queries by statement type (DDL and PL/SQL
    // blocks execute), like node-oracledb's `execute`
    let select = match select {
        Some(select) => select,
        None => conn
            .statement(sql)
            .build()
            .map_err(|e| to_driver_error(&e))?
            .is_query(),
    };
    if select {
        let result = conn
            .query(sql, &dyn_refs)
            .map_err(|e| to_driver_error(&e))?;
        let names: Vec<String> = result
            .column_info()
            .iter()
            .map(|c| c.name().to_owned())
            .collect();
        let mut rows = Vec::new();
        for row in result {
            let row = row.map_err(|e| to_driver_error(&e))?;
            let mut out = Row::new();
            for (name, value) in names.iter().zip(row.sql_values()) {
                out.insert(name.clone(), to_js(value));
            }
            rows.push(out);
        }
        Ok(Outcome::Rows(rows))
    } else {
        let stmt = conn
            .execute(sql, &dyn_refs)
            .map_err(|e| to_driver_error(&e))?;
        let plsql = sql.trim_start().to_lowercase().starts_with("begin");
        let affected = if plsql {
            1
        } else {
            stmt.row_count().map_err(|e| to_driver_error(&e))?
        };
        conn.commit().map_err(|e| to_driver_error(&e))?;
        Ok(Outcome::Affected(affected))
    }
}

fn timestamp_ms(t: &Timestamp, with_zone: bool) -> f64 {
    let days = crate::drivers::days_from_civil(
        i64::from(t.year()),
        i64::from(t.month()) - 1,
        i64::from(t.day()),
    );
    let mut ms = days * 86_400_000
        + i64::from(t.hour()) * 3_600_000
        + i64::from(t.minute()) * 60_000
        + i64::from(t.second()) * 1000
        + i64::from(t.nanosecond() / 1_000_000);
    if with_zone {
        ms -= i64::from(t.tz_offset()) * 1000;
    }
    ms as f64
}

/// A node-oracledb value.
fn to_js(value: &oracle::SqlValue<'_>) -> JsValue {
    if value.is_null().unwrap_or(true) {
        return JsValue::Null;
    }
    let Ok(kind) = value.oracle_type() else {
        return JsValue::Null;
    };
    match kind {
        OracleType::Number(_, _)
        | OracleType::Float(_)
        | OracleType::Int64
        | OracleType::UInt64 => value
            .get::<String>()
            .map_or(JsValue::Null, |s| JsValue::Number(string_to_number(&s))),
        OracleType::BinaryFloat => value
            .get::<f32>()
            .map_or(JsValue::Null, |n| JsValue::Number(f64::from(n))),
        OracleType::BinaryDouble => value.get::<f64>().map_or(JsValue::Null, JsValue::Number),
        OracleType::Raw(_) | OracleType::LongRaw | OracleType::BLOB | OracleType::BFILE => value
            .get::<Vec<u8>>()
            .map_or(JsValue::Null, JsValue::Buffer),
        OracleType::Date | OracleType::Timestamp(_) | OracleType::TimestampLTZ(_) => value
            .get::<Timestamp>()
            .map_or(JsValue::Null, |t| JsValue::Date(timestamp_ms(&t, false))),
        OracleType::TimestampTZ(_) => value
            .get::<Timestamp>()
            .map_or(JsValue::Null, |t| JsValue::Date(timestamp_ms(&t, true))),
        OracleType::Boolean => value.get::<bool>().map_or(JsValue::Null, JsValue::Bool),
        _ => value.get::<String>().map_or(JsValue::Null, JsValue::String),
    }
}

#[async_trait]
impl Connection for OracleConnection {
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, DriverError> {
        match self.run(sql.to_owned(), Vec::new(), None).await? {
            Outcome::Rows(rows) => Ok(rows),
            Outcome::Affected(_) => Ok(Vec::new()),
        }
    }

    async fn execute(&self, query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        if query.native_sql.is_empty() {
            return Err(plain_error("The query is empty".to_owned()));
        }
        let select = matches!(query.method, QueryMethod::Select | QueryMethod::Raw);
        match self
            .run(
                query.native_sql.clone(),
                query.bindings.clone(),
                Some(select),
            )
            .await?
        {
            Outcome::Rows(rows) => Ok(QueryOutput::Rows(rows)),
            Outcome::Affected(n) => Ok(QueryOutput::Count(n)),
        }
    }

    async fn close(&self) {
        self.permits.close();
        self.idle.lock().expect("pool lock").clear();
    }

    async fn ping(&self, sql: &str, acquired: Arc<AtomicBool>) -> Result<(), DriverError> {
        self.run_with(sql.to_owned(), Vec::new(), None, Some(acquired))
            .await
            .map(drop)
    }

    /// `used` counts held permits (a connection being opened included),
    /// `free` the idle connections.
    async fn pool_stats(&self) -> Option<PoolStats> {
        let used = self
            .max
            .saturating_sub(self.permits.available_permits() as u32);
        Some(PoolStats {
            used,
            free: self.idle.lock().expect("pool lock").len() as u32,
            pending: self.pending.load(Ordering::SeqCst),
            max: self.max,
        })
    }

    fn is_closed(&self) -> bool {
        self.permits.is_closed()
    }
}

#[cfg(test)]
mod tests;
