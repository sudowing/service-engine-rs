//! MSSQL driver on tiberius, behaving like tedious 20 under knex's mssql
//! client:
//! - parameters as knex `_typeForBinding` types them: strings `NVarChar`,
//!   booleans `Bit`, fractional numbers `Float`, int32 `Int`, other safe
//!   integers `BigInt` (unsafe ones are knex's error), Buffers `VarBinary`,
//!   null `NVarChar`. tiberius names parameters `@P1...`; knex's
//!   positional `?` are numbered that way instead of knex's `@p0...`.
//! - values as tedious returns them (`useUTC: true`): `bigint` strings,
//!   `decimal`/`numeric`/`money` numbers, upper-case GUIDs, dates as UTC
//!   Dates (`time` on 1970-01-01), binary as Buffers
//! - rows: a repeated column name collects its values into an array when the
//!   first one is truthy (knex `processResponse`)
//! - errors: tedious `RequestError` `{ code: "EREQUEST", number, state,
//!   class, serverName, procName, lineNumber }`
//! - results: update/delete read `;select @@rowcount`; inserts without
//!   `output` resolve to the (empty) rows
//!
//! TLS: tedious' `encrypt` and `trustServerCertificate`. `encrypt: true`
//! requires TLS (rustls, Mozilla's roots); `trustServerCertificate` skips
//! certificate verification. `encrypt: false` is a plain connection.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use serde_json::json;
use service_engine_core::config::{ConnectionConfig, DbConfig};
use service_engine_core::dialect::{
    CompiledQuery, Connection, DriverError, PoolStats, QueryMethod, QueryOutput,
};
use service_engine_core::js::{to_js_string, truthy};
use service_engine_core::value::{JsValue, Row};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, Query};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Semaphore};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::knex::client::mssql_position_bindings;

type TdsClient = Client<Compat<TcpStream>>;

pub struct MssqlConnection {
    config: Config,
    idle: Mutex<Vec<TdsClient>>,
    permits: Semaphore,
    /// `pool.max`
    max: u32,
    /// callers waiting for a permit
    pending: AtomicU32,
}

/// tedious' `options.encrypt` / `options.trustServerCertificate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MssqlTls {
    pub encrypt: bool,
    pub trust_server_certificate: bool,
}

pub async fn connect(config: &DbConfig) -> Result<Arc<dyn Connection>, DriverError> {
    let ConnectionConfig::Mssql {
        server,
        port,
        user,
        password,
        database,
        encrypt,
        trust_server_certificate,
    } = &config.connection
    else {
        return Err(DriverError {
            message: "mssql needs an mssql connection config".to_owned(),
            js_object: serde_json::Value::Null,
        });
    };
    Ok(Arc::new(MssqlConnection::new(
        server,
        *port,
        user,
        password,
        database,
        MssqlTls {
            encrypt: *encrypt,
            trust_server_certificate: *trust_server_certificate,
        },
        config.pool_max.unwrap_or(10),
    )))
}

impl MssqlConnection {
    pub fn new(
        server: &str,
        port: u16,
        user: &str,
        password: &str,
        database: &str,
        tls: MssqlTls,
        max: u32,
    ) -> Self {
        let mut config = Config::new();
        config.host(server);
        config.port(port);
        config.authentication(AuthMethod::sql_server(user, password));
        config.database(database);
        if tls.encrypt {
            // tiberius builds its rustls config with the process default
            // provider (see drivers::tls)
            crate::drivers::tls::install_default_provider();
            config.encryption(EncryptionLevel::Required);
            if tls.trust_server_certificate {
                config.trust_cert();
            }
        } else {
            config.encryption(EncryptionLevel::NotSupported);
        }
        MssqlConnection {
            config,
            idle: Mutex::new(Vec::new()),
            permits: Semaphore::new(max.max(1) as usize),
            max: max.max(1),
            pending: AtomicU32::new(0),
        }
    }

    async fn open(&self) -> Result<TdsClient, DriverError> {
        let tcp = TcpStream::connect(self.config.get_addr())
            .await
            .map_err(|e| plain_error(e.to_string()))?;
        tcp.set_nodelay(true)
            .map_err(|e| plain_error(e.to_string()))?;
        Client::connect(self.config.clone(), tcp.compat_write())
            .await
            .map_err(to_driver_error)
    }

    /// Run a statement and collect the rows of every result set.
    async fn run(&self, sql: &str, bindings: &[JsValue]) -> Result<Vec<Row>, DriverError> {
        self.run_with(sql, bindings, None).await
    }

    /// [`run`](Self::run), setting `acquired` once it holds a connection.
    async fn run_with(
        &self,
        sql: &str,
        bindings: &[JsValue],
        acquired: Option<&AtomicBool>,
    ) -> Result<Vec<Row>, DriverError> {
        let _permit = {
            let _pending = super::Pending::new(&self.pending);
            self.permits
                .acquire()
                .await
                .expect("semaphore is never closed")
        };
        let client = self.idle.lock().await.pop();
        let mut client = match client {
            Some(c) => c,
            None => self.open().await?,
        };
        if let Some(acquired) = acquired {
            acquired.store(true, Ordering::SeqCst);
        }
        let result = async {
            // tedious sends a statement without parameters to `sp_executesql`
            // without a `@params` argument; tiberius always declares one,
            // and SQL Server then rejects batch-only statements such as
            // `CREATE VIEW`. A plain batch accepts them, like tedious.
            let stream = if bindings.is_empty() {
                client
                    .simple_query(sql.to_owned())
                    .await
                    .map_err(to_driver_error)?
            } else {
                let mut query = Query::new(sql.to_owned());
                for value in bindings {
                    bind(&mut query, value)?;
                }
                query.query(&mut client).await.map_err(to_driver_error)?
            };
            let results = stream.into_results().await.map_err(to_driver_error)?;
            Ok::<_, DriverError>(results.iter().flatten().map(to_row).collect::<Vec<_>>())
        }
        .await;
        self.idle.lock().await.push(client);
        result
    }
}

fn plain_error(message: String) -> DriverError {
    DriverError {
        message,
        js_object: json!({}),
    }
}

/// knex `_typeForBinding` -> tiberius.
fn bind(query: &mut Query<'_>, value: &JsValue) -> Result<(), DriverError> {
    match value {
        JsValue::String(s) => query.bind(s.clone()),
        JsValue::Bool(b) => query.bind(*b),
        JsValue::Number(n) if n.fract() != 0.0 || !n.is_finite() => query.bind(*n),
        JsValue::Number(n) if *n >= f64::from(i32::MIN) && *n <= f64::from(i32::MAX) => {
            query.bind(*n as i32)
        }
        JsValue::Number(n) if n.abs() <= 9_007_199_254_740_991.0 => query.bind(*n as i64),
        JsValue::Number(n) => {
            return Err(plain_error(format!(
                "Bigint must be safe integer or must be passed as string, saw {}",
                service_engine_core::value::js_number_to_string(*n)
            )));
        }
        JsValue::Buffer(b) => query.bind(b.clone()),
        JsValue::Undefined | JsValue::Null => query.bind(Option::<String>::None),
        // Dates are knex `DateTime`s; tiberius has no chrono support here,
        // so they are sent as ISO text (no recorded request binds a Date)
        JsValue::Date(ms) => query.bind(service_engine_core::value::date_to_iso_string(*ms)),
        other => query.bind(to_js_string(other)),
    }
    Ok(())
}

const UTC_EPOCH_1900: i64 = -2_208_988_800_000;
const UTC_EPOCH_2000: i64 = 946_684_800_000;
const MS_PER_DAY: i64 = 86_400_000;

/// tedious `readTimeValue`: 100ns units since midnight.
fn time_units(t: tiberius::time::Time) -> f64 {
    let mut value = t.increments() as f64;
    for _ in t.scale()..7 {
        value *= 10.0;
    }
    value
}

fn date_time2(dt: tiberius::time::DateTime2) -> JsValue {
    let days = i64::from(dt.date().days());
    let ms = UTC_EPOCH_2000
        + (days - 730_119) * MS_PER_DAY
        + (time_units(dt.time()) / 10_000.0).trunc() as i64;
    JsValue::Date(ms as f64)
}

/// A tedious value.
fn to_js(data: &ColumnData<'_>) -> JsValue {
    match data {
        ColumnData::U8(v) => v.map_or(JsValue::Null, |n| JsValue::Number(f64::from(n))),
        ColumnData::I16(v) => v.map_or(JsValue::Null, |n| JsValue::Number(f64::from(n))),
        ColumnData::I32(v) => v.map_or(JsValue::Null, |n| JsValue::Number(f64::from(n))),
        ColumnData::I64(v) => v.map_or(JsValue::Null, |n| JsValue::String(n.to_string())),
        ColumnData::F32(v) => v.map_or(JsValue::Null, |n| JsValue::Number(f64::from(n))),
        ColumnData::F64(v) => v.map_or(JsValue::Null, JsValue::Number),
        ColumnData::Bit(v) => v.map_or(JsValue::Null, JsValue::Bool),
        ColumnData::String(v) => v
            .as_ref()
            .map_or(JsValue::Null, |s| JsValue::String(s.to_string())),
        ColumnData::Guid(v) => v.map_or(JsValue::Null, |g| {
            JsValue::String(g.to_string().to_uppercase())
        }),
        ColumnData::Binary(v) => v
            .as_ref()
            .map_or(JsValue::Null, |b| JsValue::Buffer(b.to_vec())),
        ColumnData::Numeric(v) => v.map_or(JsValue::Null, |n| {
            let magnitude = n.value().unsigned_abs() as f64;
            let sign = if n.value() < 0 { -1.0 } else { 1.0 };
            JsValue::Number(magnitude * sign / 10f64.powi(i32::from(n.scale())))
        }),
        ColumnData::Xml(v) => v
            .as_ref()
            .map_or(JsValue::Null, |x| JsValue::String(x.to_string())),
        ColumnData::DateTime(v) => v.map_or(JsValue::Null, |dt| {
            let ms = (f64::from(dt.seconds_fragments()) * (3.0 + 1.0 / 3.0)).round() as i64;
            JsValue::Date((UTC_EPOCH_1900 + i64::from(dt.days()) * MS_PER_DAY + ms) as f64)
        }),
        ColumnData::SmallDateTime(v) => v.map_or(JsValue::Null, |dt| {
            let ms = UTC_EPOCH_1900
                + i64::from(dt.days()) * MS_PER_DAY
                + i64::from(dt.seconds_fragments()) * 60_000;
            JsValue::Date(ms as f64)
        }),
        ColumnData::Time(v) => v.map_or(JsValue::Null, |t| {
            JsValue::Date((time_units(t) / 10_000.0).trunc())
        }),
        ColumnData::Date(v) => v.map_or(JsValue::Null, |d| {
            JsValue::Date((UTC_EPOCH_2000 + (i64::from(d.days()) - 730_119) * MS_PER_DAY) as f64)
        }),
        ColumnData::DateTime2(v) => v.map_or(JsValue::Null, date_time2),
        ColumnData::DateTimeOffset(v) => v.map_or(JsValue::Null, |dto| date_time2(dto.datetime2())),
    }
}

/// knex mssql `processResponse` row reduction.
fn to_row(row: &tiberius::Row) -> Row {
    let mut out = Row::new();
    for (column, data) in row.cells() {
        let name = column.name().to_owned();
        let value = to_js(data);
        match out.get_mut(&name) {
            Some(existing) if truthy(existing) => match existing {
                JsValue::Array(items) => items.push(value),
                other => *other = JsValue::Array(vec![other.clone(), value]),
            },
            _ => {
                out.insert(name, value);
            }
        }
    }
    out
}

fn to_driver_error(e: tiberius::error::Error) -> DriverError {
    match &e {
        tiberius::error::Error::Server(token) => DriverError {
            message: token.message().to_owned(),
            js_object: json!({
                "code": "EREQUEST",
                "number": token.code(),
                "state": token.state(),
                "class": token.class(),
                "serverName": token.server(),
                "procName": token.procedure(),
                "lineNumber": token.line(),
            }),
        },
        other => plain_error(other.to_string()),
    }
}

#[async_trait]
impl Connection for MssqlConnection {
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, DriverError> {
        self.run(sql, &[]).await
    }

    async fn execute(&self, query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        if query.sql.is_empty() {
            return Err(plain_error("The query is empty".to_owned()));
        }
        let sql = mssql_position_bindings(&query.sql, 1, "@P");
        let rows = self.run(&sql, &query.bindings).await?;
        Ok(match query.method {
            QueryMethod::Update | QueryMethod::Delete => {
                // `response[0]['']` of `;select @@rowcount`
                let count = rows.first().and_then(|r| r.get("")).and_then(|v| match v {
                    JsValue::Number(n) => Some(*n as u64),
                    _ => None,
                });
                QueryOutput::Count(count.unwrap_or(0))
            }
            QueryMethod::Insert => QueryOutput::Value(JsValue::Array(
                rows.into_iter().map(JsValue::Object).collect(),
            )),
            _ => QueryOutput::Rows(rows),
        })
    }

    async fn close(&self) {
        self.permits.close();
        self.idle.lock().await.clear();
    }

    async fn ping(&self, sql: &str, acquired: Arc<AtomicBool>) -> Result<(), DriverError> {
        self.run_with(sql, &[], Some(&acquired)).await.map(drop)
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

#[cfg(test)]
mod tests;
