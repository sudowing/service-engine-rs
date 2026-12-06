//! Port of `src/health.ts` (P2, P23): the readiness check behind
//! `GET /readyz` and `grpc.health.v1`, and the instance's hostname (sent as
//! `x-served-by` and in the health bodies).
//!
//! Readiness fails only for problems local to this instance that waiting
//! can fix: an unreachable or unanswering database, or a gRPC server that
//! stopped. A slow database or a saturated pool is `degraded` and stays in
//! rotation, so a traffic spike can't take every instance out at once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::config::ReadinessOptions;
use crate::constants::service_version;
use crate::dialect::{Connection, PoolStats};
use crate::log::{Fields, Logger};

/// The host this instance runs on: the pod name in Kubernetes, the
/// container id in Docker. Read once; sent as `x-served-by` and in the
/// health responses.
pub static HOSTNAME: LazyLock<String> =
    LazyLock::new(|| gethostname::gethostname().to_string_lossy().into_owned());

/// When this process started, as far as the engine can tell: the first
/// call to [`init`] (made by `ignite()`), the base of `uptimeMs`.
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Read the hostname and note the start time (`ignite()` calls this first).
pub fn init() {
    LazyLock::force(&HOSTNAME);
    LazyLock::force(&STARTED);
}

/// `Math.round(process.uptime() * 1000)`: ms since [`init`].
pub fn uptime_ms() -> u64 {
    STARTED.elapsed().as_millis() as u64
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `TReadinessStatus`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    /// every check passed
    Ready,
    /// the database is slow or the pool saturated: still in rotation
    Degraded,
    /// the database errors or does not answer, or gRPC stopped
    NotReady,
}

impl ReadinessStatus {
    /// The JSON name (`"ready"`, `"degraded"`, `"not_ready"`).
    pub fn as_str(self) -> &'static str {
        match self {
            ReadinessStatus::Ready => "ready",
            ReadinessStatus::Degraded => "degraded",
            ReadinessStatus::NotReady => "not_ready",
        }
    }
}

/// `checks.database.status`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DatabaseStatus {
    /// answered within `warnAfterMs`
    Up,
    /// answered, slower than `warnAfterMs`
    Slow,
    /// errored, timed out or the pool is closed
    Down,
    /// the probe never got a connection from a full pool
    Unknown,
}

/// The error in a readiness response: a stable `code`, a message without
/// connection details and the driver's own code when it is safe to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessError {
    /// `DB_UNREACHABLE`, `DB_TIMEOUT`, `POOL_SATURATED` or `CHECK_FAILED`
    pub code: String,
    /// a fixed message
    pub message: String,
    /// the driver's error code, when it matches `^[A-Za-z0-9_]{2,40}$`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_code: Option<String>,
}

impl ReadinessError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            driver_code: None,
        }
    }
}

/// `checks.database`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseCheck {
    pub status: DatabaseStatus,
    pub latency_ms: u64,
    /// present when `slow`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warn_after_ms: Option<u64>,
    /// the knex client name (`pg`, `sqlite3`, ...)
    pub dialect: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ReadinessError>,
}

/// `checks.pool.status`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolStatus {
    Up,
    Saturated,
}

/// `checks.pool`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PoolCheck {
    pub status: PoolStatus,
    pub used: u32,
    pub free: u32,
    pub pending: u32,
    pub max: u32,
}

/// `checks.grpc.status`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GrpcStatus {
    Up,
    Down,
}

/// `checks.grpc`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrpcCheck {
    pub status: GrpcStatus,
    /// the bound port (the configured `grpcPort` until bound)
    pub port: Value,
}

/// `report.checks`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadinessChecks {
    pub database: DatabaseCheck,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<PoolCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grpc: Option<GrpcCheck>,
}

/// `IReadinessReport`: the `/readyz` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessReport {
    pub status: ReadinessStatus,
    pub hostname: String,
    pub service_version: String,
    pub timestamp: u64,
    pub uptime_ms: u64,
    pub checks: ReadinessChecks,
}

impl ReadinessReport {
    /// `JSON.stringify(report)`
    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// `IGrpcState`: the gRPC server as readiness sees it. `serving` is set
/// once the port is bound and cleared when the server shuts down.
#[derive(Debug)]
pub struct GrpcState {
    port: Mutex<Value>,
    serving: AtomicBool,
}

impl GrpcState {
    /// Not serving yet, reporting `port` (the configured `grpcPort`).
    pub fn new(port: Value) -> Self {
        Self {
            port: Mutex::new(port),
            serving: AtomicBool::new(false),
        }
    }

    /// The port is bound: serving on `port`.
    pub fn bound(&self, port: u16) {
        *self.port.lock().expect("grpc state lock") = json!(port);
        self.serving.store(true, Ordering::SeqCst);
    }

    /// Set whether the server serves.
    pub fn set_serving(&self, serving: bool) {
        self.serving.store(serving, Ordering::SeqCst);
    }

    /// Whether the server serves.
    pub fn serving(&self) -> bool {
        self.serving.load(Ordering::SeqCst)
    }

    /// The reported port.
    pub fn port(&self) -> Value {
        self.port.lock().expect("grpc state lock").clone()
    }
}

// driver error codes are safe to return; driver messages are not (they can
// carry hosts, users and database names), so known codes get a fixed message
fn driver_message(code: &str) -> Option<&'static str> {
    Some(match code {
        "ECONNREFUSED" => "connection refused",
        "ECONNRESET" => "connection reset",
        "ENOTFOUND" => "host not found",
        "EHOSTUNREACH" => "host unreachable",
        "ETIMEDOUT" => "connection timed out",
        _ => return None,
    })
}

/// `SAFE_DRIVER_CODE`: `^[A-Za-z0-9_]{2,40}$`
fn safe_driver_code(code: &str) -> bool {
    (2..=40).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `readinessError(err)`: the error for a failed query, from the driver
/// error's JS object (`err.code`). The full driver error is logged, never
/// returned.
pub fn readiness_error(err: Option<&Value>) -> ReadinessError {
    let driver_code = err
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .filter(|c| safe_driver_code(c))
        .map(str::to_owned);
    ReadinessError {
        code: "DB_UNREACHABLE".to_owned(),
        message: driver_code
            .as_deref()
            .and_then(driver_message)
            .unwrap_or("database query failed")
            .to_owned(),
        driver_code,
    }
}

/// `pingSql(client)`
pub fn ping_sql(client: &str) -> &'static str {
    if client == "oracledb" {
        "select 1 from dual"
    } else {
        "select 1"
    }
}

/// What [`check_database`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct DatabaseResult {
    pub database: DatabaseCheck,
    pub pool: Option<PoolCheck>,
    /// the driver error (its JS object), for the log only
    pub error: Option<Value>,
}

/// `checkDatabase(db, { timeoutMs, warnAfterMs })`: run `select 1` with a
/// timeout. A probe that times out before it got a connection from a full
/// pool is a saturated pool (degraded), not a dead database: the database
/// is busy serving this instance's own traffic.
pub async fn check_database(
    connection: &dyn Connection,
    client: &str,
    timeout_ms: u64,
    warn_after_ms: u64,
) -> DatabaseResult {
    let started = Instant::now();
    let check = |status, latency_ms, error| DatabaseCheck {
        status,
        latency_ms,
        warn_after_ms: None,
        dialect: client.to_owned(),
        error,
    };

    if connection.is_closed() {
        return DatabaseResult {
            database: check(
                DatabaseStatus::Down,
                0,
                Some(ReadinessError::new(
                    "DB_UNREACHABLE",
                    "connection pool closed",
                )),
            ),
            pool: None,
            error: None,
        };
    }

    let acquired = Arc::new(AtomicBool::new(false));
    let result = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        connection.ping(ping_sql(client), Arc::clone(&acquired)),
    )
    .await;

    let latency_ms = (started.elapsed().as_secs_f64() * 1000.0).round() as u64;
    let stats: Option<PoolStats> = connection.pool_stats().await;
    let saturated = stats.is_some_and(|s| s.free == 0 && s.used >= s.max);
    let pool = stats.map(|s| PoolCheck {
        status: if saturated && (s.pending > 0 || result.is_err()) {
            PoolStatus::Saturated
        } else {
            PoolStatus::Up
        },
        used: s.used,
        free: s.free,
        pending: s.pending,
        max: s.max,
    });

    match result {
        Err(_) if !acquired.load(Ordering::SeqCst) && saturated => DatabaseResult {
            database: check(
                DatabaseStatus::Unknown,
                latency_ms,
                Some(ReadinessError::new(
                    "POOL_SATURATED",
                    format!("no free connection within {timeout_ms} ms"),
                )),
            ),
            pool,
            error: None,
        },
        Err(_) => DatabaseResult {
            database: check(
                DatabaseStatus::Down,
                latency_ms,
                Some(ReadinessError::new(
                    "DB_TIMEOUT",
                    format!("no answer within {timeout_ms} ms"),
                )),
            ),
            pool,
            error: None,
        },
        Ok(Err(error)) => DatabaseResult {
            database: check(
                DatabaseStatus::Down,
                latency_ms,
                Some(readiness_error(Some(&error.js_object))),
            ),
            pool,
            error: Some(error.js_object),
        },
        Ok(Ok(())) if latency_ms > warn_after_ms => DatabaseResult {
            database: DatabaseCheck {
                warn_after_ms: Some(warn_after_ms),
                ..check(DatabaseStatus::Slow, latency_ms, None)
            },
            pool,
            error: None,
        },
        Ok(Ok(())) => DatabaseResult {
            database: check(DatabaseStatus::Up, latency_ms, None),
            pool,
            error: None,
        },
    }
}

type Shared = tokio::sync::watch::Receiver<Option<Arc<ReadinessReport>>>;

struct Inner {
    connection: Arc<dyn Connection>,
    client: String,
    logger: Option<Logger>,
    grpc: Option<Arc<GrpcState>>,
    options: ReadinessOptions,
    cached: Mutex<Option<(Instant, Arc<ReadinessReport>)>>,
    inflight: Mutex<Option<Shared>>,
    last_status: Mutex<Option<ReadinessStatus>>,
}

/// `readinessCheck({ db, logger, grpcState, options })`: the check used by
/// `GET /readyz` and the gRPC health service. Results are cached for
/// `cacheMs` and concurrent probes share one check. It never fails.
#[derive(Clone)]
pub struct ReadinessCheck(Arc<Inner>);

impl std::fmt::Debug for ReadinessCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadinessCheck")
            .field("client", &self.0.client)
            .field("options", &self.0.options)
            .finish()
    }
}

impl ReadinessCheck {
    /// A check of `connection` (knex client name `client`), logging
    /// transitions to `logger` and reporting `grpc` when given.
    pub fn new(
        connection: Arc<dyn Connection>,
        client: impl Into<String>,
        options: ReadinessOptions,
        logger: Option<Logger>,
        grpc: Option<Arc<GrpcState>>,
    ) -> Self {
        Self(Arc::new(Inner {
            connection,
            client: client.into(),
            logger,
            grpc,
            options,
            cached: Mutex::new(None),
            inflight: Mutex::new(None),
            last_status: Mutex::new(None),
        }))
    }

    /// The current report: cached within `cacheMs`, shared with a check
    /// already in flight, otherwise a new check.
    pub async fn check(&self) -> Arc<ReadinessReport> {
        let mut shared = {
            let mut inflight = self.0.inflight.lock().expect("readiness lock");
            if let Some((at, report)) = &*self.0.cached.lock().expect("readiness lock")
                && at.elapsed() < Duration::from_millis(self.0.options.cache_ms)
            {
                return Arc::clone(report);
            }
            match &*inflight {
                Some(shared) => shared.clone(),
                None => {
                    let (tx, rx) = tokio::sync::watch::channel(None);
                    *inflight = Some(rx.clone());
                    // its own task: a probe that goes away does not strand
                    // the others waiting on this check
                    let this = self.clone();
                    tokio::spawn(async move {
                        let report = Arc::new(this.evaluate().await);
                        *this.0.cached.lock().expect("readiness lock") =
                            Some((Instant::now(), Arc::clone(&report)));
                        *this.0.inflight.lock().expect("readiness lock") = None;
                        let _ = tx.send(Some(report));
                    });
                    rx
                }
            }
        };
        match shared.wait_for(Option::is_some).await {
            Ok(report) => Arc::clone(report.as_ref().expect("waited for a report")),
            // unreachable: `evaluate` does not panic
            Err(_) => Arc::new(self.report(
                ReadinessStatus::NotReady,
                ReadinessChecks {
                    database: self.check_failed(),
                    pool: None,
                    grpc: None,
                },
            )),
        }
    }

    /// The `/readyz` status a report maps to: 503 for `not_ready`.
    pub fn http_status(report: &ReadinessReport) -> u16 {
        if report.status == ReadinessStatus::NotReady {
            503
        } else {
            200
        }
    }

    fn check_failed(&self) -> DatabaseCheck {
        DatabaseCheck {
            status: DatabaseStatus::Down,
            latency_ms: 0,
            warn_after_ms: None,
            dialect: self.0.client.clone(),
            error: Some(ReadinessError::new(
                "CHECK_FAILED",
                "readiness check failed",
            )),
        }
    }

    fn report(&self, status: ReadinessStatus, checks: ReadinessChecks) -> ReadinessReport {
        ReadinessReport {
            status,
            hostname: HOSTNAME.clone(),
            service_version: service_version(),
            timestamp: now_ms(),
            uptime_ms: uptime_ms(),
            checks,
        }
    }

    async fn evaluate(&self) -> ReadinessReport {
        let inner = &self.0;
        // a panic inside the driver is `CHECK_FAILED`, never a failed probe
        let connection = Arc::clone(&inner.connection);
        let client = inner.client.clone();
        let (timeout_ms, warn_after_ms) = (inner.options.timeout_ms, inner.options.warn_after_ms);
        let outcome = tokio::spawn(async move {
            check_database(connection.as_ref(), &client, timeout_ms, warn_after_ms).await
        })
        .await;
        let (mut checks, error) = match outcome {
            Ok(result) => (
                ReadinessChecks {
                    database: result.database,
                    pool: result.pool,
                    grpc: None,
                },
                result.error,
            ),
            Err(_) => (
                ReadinessChecks {
                    database: self.check_failed(),
                    pool: None,
                    grpc: None,
                },
                // bunyan (no serializers) writes an `Error` as `{}`
                Some(json!({})),
            ),
        };
        if let Some(grpc) = &inner.grpc {
            checks.grpc = Some(GrpcCheck {
                status: if grpc.serving() {
                    GrpcStatus::Up
                } else {
                    GrpcStatus::Down
                },
                port: grpc.port(),
            });
        }

        let grpc_down = checks
            .grpc
            .as_ref()
            .is_some_and(|g| g.status == GrpcStatus::Down);
        let status = if checks.database.status == DatabaseStatus::Down || grpc_down {
            ReadinessStatus::NotReady
        } else if checks.database.status != DatabaseStatus::Up
            || checks
                .pool
                .as_ref()
                .is_some_and(|p| p.status == PoolStatus::Saturated)
        {
            ReadinessStatus::Degraded
        } else {
            ReadinessStatus::Ready
        };

        // log transitions (with the full driver error), not every probe
        let mut last = inner.last_status.lock().expect("readiness lock");
        if let Some(logger) = &inner.logger
            && *last != Some(status)
        {
            let mut fields = Fields::new();
            fields.insert("readiness".into(), json!(status.as_str()));
            fields.insert(
                "checks".into(),
                serde_json::to_value(&checks).unwrap_or(Value::Null),
            );
            if let Some(error) = &error {
                fields.insert("err".into(), error.clone());
            }
            if status == ReadinessStatus::Ready {
                logger.info(fields, "readiness changed");
            } else {
                logger.warn(fields, "readiness changed");
            }
        }
        *last = Some(status);
        drop(last);

        self.report(status, checks)
    }
}

#[cfg(test)]
mod tests;
