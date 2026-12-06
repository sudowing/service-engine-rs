//! Port of `src/tests/health.spec.ts` (`readinessError`, `checkDatabase`,
//! `readinessCheck`), against a stand-in connection.

use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;

use super::*;
use crate::dialect::{CompiledQuery, DriverError, QueryOutput};
use crate::log::{Captured, Level};
use crate::value::Row;

/// What the stand-in's ping does.
#[derive(Clone)]
enum Outcome {
    /// answer after `delay_ms`
    Ok { delay_ms: u64 },
    /// fail with this JS error object
    Fail(Value),
    /// never answer
    Hang,
    /// the driver panics
    Panic,
}

/// A connection stand-in: `ping` answers with `outcome` and the pool
/// reports the given numbers (`None`: closed).
struct FakeDb {
    outcome: Mutex<Outcome>,
    acquire: bool,
    pool: Option<PoolStats>,
    pings: AtomicUsize,
    sql: Mutex<String>,
}

fn fake(outcome: Outcome) -> FakeDb {
    FakeDb {
        outcome: Mutex::new(outcome),
        acquire: true,
        pool: Some(PoolStats {
            used: 1,
            free: 1,
            pending: 0,
            max: 2,
        }),
        pings: AtomicUsize::new(0),
        sql: Mutex::new(String::new()),
    }
}

#[async_trait]
impl Connection for FakeDb {
    async fn raw(&self, _sql: &str) -> Result<Vec<Row>, DriverError> {
        unreachable!("the probe pings")
    }
    async fn execute(&self, _query: &CompiledQuery) -> Result<QueryOutput, DriverError> {
        unreachable!("the probe pings")
    }
    async fn close(&self) {}

    async fn ping(&self, sql: &str, acquired: Arc<AtomicBool>) -> Result<(), DriverError> {
        self.pings.fetch_add(1, Ordering::SeqCst);
        *self.sql.lock().unwrap() = sql.to_owned();
        let outcome = self.outcome.lock().unwrap().clone();
        if self.acquire {
            acquired.store(true, Ordering::SeqCst);
        }
        if matches!(outcome, Outcome::Hang) {
            return std::future::pending().await;
        }
        match outcome {
            Outcome::Ok { delay_ms } => {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                Ok(())
            }
            Outcome::Fail(js_object) => Err(DriverError {
                message: "connect ECONNREFUSED 10.0.0.5:5432".to_owned(),
                js_object,
            }),
            Outcome::Panic => panic!("builder exploded"),
            Outcome::Hang => unreachable!(),
        }
    }

    async fn pool_stats(&self) -> Option<PoolStats> {
        self.pool
    }

    fn is_closed(&self) -> bool {
        self.pool.is_none()
    }
}

const OK: Outcome = Outcome::Ok { delay_ms: 0 };

async fn check_db(db: &FakeDb) -> DatabaseResult {
    check_database(db, "pg", 50, 500).await
}

fn readiness(db: FakeDb, logger: Option<Logger>, grpc: Option<Arc<GrpcState>>) -> ReadinessCheck {
    let options = ReadinessOptions {
        timeout_ms: 50,
        warn_after_ms: 500,
        cache_ms: 0,
    };
    ReadinessCheck::new(Arc::new(db), "pg", options, logger, grpc)
}

#[test]
fn known_driver_codes_get_a_fixed_message_never_the_driver_message() {
    let error = readiness_error(Some(&json!({
        "code": "ECONNREFUSED",
        "message": "connect ECONNREFUSED 10.0.0.5:5432 (user admin)",
    })));
    let text = serde_json::to_string(&error).unwrap();
    assert_eq!(
        text,
        r#"{"code":"DB_UNREACHABLE","message":"connection refused","driverCode":"ECONNREFUSED"}"#
    );
    assert!(!text.contains("10.0.0.5"));
}

#[test]
fn keeps_safe_driver_codes_without_a_message_drops_unsafe_ones() {
    let to_json = |e: ReadinessError| serde_json::to_value(e).unwrap();
    assert_eq!(
        to_json(readiness_error(Some(&json!({ "code": "28P01" })))),
        json!({ "code": "DB_UNREACHABLE", "message": "database query failed", "driverCode": "28P01" })
    );
    let generic = json!({ "code": "DB_UNREACHABLE", "message": "database query failed" });
    assert_eq!(
        to_json(readiness_error(Some(
            &json!({ "code": "has spaces: host" })
        ))),
        generic
    );
    assert_eq!(to_json(readiness_error(None)), generic);
    // `ORA-00942`, a number, one character, 41 characters
    for code in [
        json!("ORA-00942"),
        json!(1062),
        json!("x"),
        json!("a".repeat(41)),
    ] {
        assert_eq!(
            to_json(readiness_error(Some(&json!({ "code": code })))),
            generic
        );
    }
    assert_eq!(
        readiness_error(Some(&json!({ "code": "a".repeat(40) }))).driver_code,
        Some("a".repeat(40))
    );
}

#[tokio::test]
async fn reports_up_with_latency_and_pool_numbers() {
    let result = check_db(&fake(OK)).await;
    assert_eq!(result.database.status, DatabaseStatus::Up);
    assert_eq!(result.database.dialect, "pg");
    assert_eq!(
        serde_json::to_value(&result.pool).unwrap(),
        json!({ "status": "up", "used": 1, "free": 1, "pending": 0, "max": 2 })
    );
}

#[tokio::test]
async fn pings_oracle_with_from_dual() {
    let db = fake(OK);
    check_database(&db, "oracledb", 50, 500).await;
    assert_eq!(*db.sql.lock().unwrap(), "select 1 from dual");
    check_database(&db, "mssql", 50, 500).await;
    assert_eq!(*db.sql.lock().unwrap(), "select 1");
}

#[tokio::test]
async fn reports_slow_above_warn_after_ms() {
    let result = check_database(&fake(Outcome::Ok { delay_ms: 20 }), "pg", 1000, 5).await;
    assert_eq!(result.database.status, DatabaseStatus::Slow);
    assert_eq!(result.database.warn_after_ms, Some(5));
    // field order: status, latencyMs, warnAfterMs, dialect
    let text = serde_json::to_string(&result.database).unwrap();
    let keys: Vec<String> = serde_json::from_str::<serde_json::Map<String, Value>>(&text)
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys, ["status", "latencyMs", "warnAfterMs", "dialect"]);
}

#[tokio::test]
async fn reports_down_with_a_cleaned_up_error_when_the_query_fails() {
    let js = json!({ "errno": -111, "code": "ECONNREFUSED", "address": "10.0.0.5" });
    let result = check_db(&fake(Outcome::Fail(js.clone()))).await;
    assert_eq!(result.database.status, DatabaseStatus::Down);
    let error = result.database.error.unwrap();
    assert_eq!(error.code, "DB_UNREACHABLE");
    assert_eq!(error.message, "connection refused");
    assert_eq!(result.error, Some(js)); // for the log only
}

#[tokio::test]
async fn reports_db_timeout_when_the_database_does_not_answer() {
    let result = check_db(&fake(Outcome::Hang)).await;
    assert_eq!(result.database.status, DatabaseStatus::Down);
    let error = result.database.error.unwrap();
    assert_eq!(error.code, "DB_TIMEOUT");
    assert_eq!(error.message, "no answer within 50 ms");
}

#[tokio::test]
async fn reports_a_saturated_pool_not_a_dead_database_when_no_connection_was_free() {
    let mut db = fake(Outcome::Hang);
    db.acquire = false;
    db.pool = Some(PoolStats {
        used: 2,
        free: 0,
        pending: 7,
        max: 2,
    });
    let result = check_db(&db).await;
    assert_eq!(result.database.status, DatabaseStatus::Unknown);
    let error = result.database.error.unwrap();
    assert_eq!(error.code, "POOL_SATURATED");
    assert_eq!(error.message, "no free connection within 50 ms");
    assert_eq!(result.pool.unwrap().status, PoolStatus::Saturated);

    // a timeout that got a connection is the database's
    let mut db = fake(Outcome::Hang);
    db.pool = Some(PoolStats {
        used: 2,
        free: 0,
        pending: 0,
        max: 2,
    });
    let result = check_db(&db).await;
    assert_eq!(result.database.error.unwrap().code, "DB_TIMEOUT");
    // a full pool with nobody queued that answered is not saturated
    let mut db = fake(OK);
    db.pool = Some(PoolStats {
        used: 2,
        free: 0,
        pending: 0,
        max: 2,
    });
    assert_eq!(check_db(&db).await.pool.unwrap().status, PoolStatus::Up);
}

#[tokio::test]
async fn reports_a_closed_pool_as_down() {
    let mut db = fake(OK);
    db.pool = None;
    let result = check_db(&db).await;
    assert_eq!(
        serde_json::to_value(&result.database).unwrap(),
        json!({
            "status": "down",
            "latencyMs": 0,
            "dialect": "pg",
            "error": { "code": "DB_UNREACHABLE", "message": "connection pool closed" },
        })
    );
    assert!(result.pool.is_none());
    assert_eq!(db.pings.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn is_ready_with_hostname_version_and_uptime() {
    let report = readiness(fake(OK), None, None).check().await;
    assert_eq!(report.status, ReadinessStatus::Ready);
    assert_eq!(report.hostname, *HOSTNAME);
    assert_ne!(report.hostname, "");
    assert!(report.checks.grpc.is_none());
    let value = serde_json::to_value(report.as_ref()).unwrap();
    let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "status",
            "hostname",
            "serviceVersion",
            "timestamp",
            "uptimeMs",
            "checks"
        ]
    );
    assert_eq!(value["serviceVersion"], json!(service_version()));
    assert!(value["uptimeMs"].is_u64());
    assert_eq!(
        value["checks"]["pool"],
        json!({ "status": "up", "used": 1, "free": 1, "pending": 0, "max": 2 })
    );
}

#[tokio::test]
async fn is_degraded_when_slow_or_saturated_not_ready_when_down() {
    let slow = ReadinessCheck::new(
        Arc::new(fake(Outcome::Ok { delay_ms: 20 })),
        "pg",
        ReadinessOptions {
            timeout_ms: 1000,
            warn_after_ms: 5,
            cache_ms: 0,
        },
        None,
        None,
    );
    assert_eq!(slow.check().await.status, ReadinessStatus::Degraded);
    let mut saturated = fake(OK);
    saturated.pool = Some(PoolStats {
        used: 2,
        free: 0,
        pending: 3,
        max: 2,
    });
    assert_eq!(
        readiness(saturated, None, None).check().await.status,
        ReadinessStatus::Degraded
    );
    let down = readiness(fake(Outcome::Fail(json!({}))), None, None);
    let report = down.check().await;
    assert_eq!(report.status, ReadinessStatus::NotReady);
    assert_eq!(ReadinessCheck::http_status(&report), 503);
}

#[tokio::test]
async fn is_not_ready_when_grpc_stopped_serving() {
    let grpc = Arc::new(GrpcState::new(json!(50051)));
    let probe = readiness(fake(OK), None, Some(Arc::clone(&grpc)));
    // before the bind: down on the configured port
    assert_eq!(probe.check().await.status, ReadinessStatus::NotReady);
    grpc.bound(50051);
    assert_eq!(
        serde_json::to_value(&probe.check().await.checks.grpc).unwrap(),
        json!({ "status": "up", "port": 50051 })
    );
    grpc.set_serving(false);
    let report = probe.check().await;
    assert_eq!(report.status, ReadinessStatus::NotReady);
    assert_eq!(
        report.checks.grpc.as_ref().unwrap().status,
        GrpcStatus::Down
    );
}

#[tokio::test]
async fn never_fails() {
    let report = readiness(fake(Outcome::Panic), None, None).check().await;
    assert_eq!(report.status, ReadinessStatus::NotReady);
    assert_eq!(
        serde_json::to_value(&report.checks.database).unwrap(),
        json!({
            "status": "down",
            "latencyMs": 0,
            "dialect": "pg",
            "error": { "code": "CHECK_FAILED", "message": "readiness check failed" },
        })
    );
}

#[tokio::test]
async fn caches_for_cache_ms_and_shares_one_check_between_concurrent_probes() {
    let db = Arc::new(fake(Outcome::Ok { delay_ms: 10 }));
    let options = ReadinessOptions {
        timeout_ms: 50,
        warn_after_ms: 500,
        cache_ms: 60_000,
    };
    let probe = ReadinessCheck::new(db.clone(), "pg", options, None, None);
    let (a, b) = tokio::join!(probe.check(), probe.check());
    probe.check().await;
    assert_eq!(db.pings.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&a, &b));

    // with no cache, concurrent probes still share the check in flight
    let db = Arc::new(fake(Outcome::Ok { delay_ms: 10 }));
    let options = ReadinessOptions {
        cache_ms: 0,
        ..options
    };
    let probe = ReadinessCheck::new(db.clone(), "pg", options, None, None);
    let (a, b) = tokio::join!(probe.check(), probe.check());
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(db.pings.load(Ordering::SeqCst), 1);
    probe.check().await;
    assert_eq!(db.pings.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn logs_transitions_with_the_driver_error_not_every_probe() {
    let capture = Captured::default();
    let db = Arc::new(fake(OK));
    let options = ReadinessOptions {
        timeout_ms: 50,
        warn_after_ms: 500,
        cache_ms: 0,
    };
    let probe = ReadinessCheck::new(db.clone(), "pg", options, Some(capture.logger("app")), None);
    probe.check().await;
    probe.check().await;
    *db.outcome.lock().unwrap() = Outcome::Fail(json!({ "code": "ECONNREFUSED", "errno": -111 }));
    probe.check().await;
    probe.check().await;
    let records = capture.records();
    let summary: Vec<(Level, Value)> = records
        .iter()
        .map(|(level, rec)| (*level, rec["readiness"].clone()))
        .collect();
    assert_eq!(
        summary,
        [
            (Level::Info, json!("ready")),
            (Level::Warn, json!("not_ready"))
        ]
    );
    assert_eq!(records[1].1["msg"], "readiness changed");
    assert_eq!(
        records[1].1["err"],
        json!({ "code": "ECONNREFUSED", "errno": -111 })
    );
    assert_eq!(records[1].1["checks"]["database"]["status"], "down");
}
