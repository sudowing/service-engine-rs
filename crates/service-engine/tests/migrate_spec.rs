//! The migrator (`service_engine::migrate`) on every dialect: table
//! creation, batches, the lock, and a failing migration's rollback.
//!
//! sqlite3 always runs. Other dialects run when listed in
//! `SE_TEST_DIALECTS` (comma separated, or `all`), against the same
//! containers and `SE_TEST_<DIALECT>_*` overrides as `integration_spec.rs`.
//! Oracle needs Instant Client (`DYLD_LIBRARY_PATH`).

use std::path::PathBuf;
use std::time::Duration;

use service_engine::migrate::{MigrateError, Migrator};
use service_engine::{Client, ConnectionConfig, DbConfig, JsValue, MigrationsConfig};

const ALL: [&str; 6] = ["sqlite3", "pg", "redshift", "mysql2", "mssql", "oracledb"];
const TABLE: &str = "se_mig_spec";
const M1: &str = "20260101000000_0001_create_t1";
const M2: &str = "20260102000000_0002_create_rows";
const M3: &str = "20260103000000_0003_insert_row";

fn env(dialect: &str, key: &str, fallback: &str) -> String {
    std::env::var(format!("SE_TEST_{}_{key}", dialect.to_uppercase()))
        .unwrap_or_else(|_| fallback.to_owned())
}

fn connection(dialect: &str, sqlite_file: &str) -> DbConfig {
    let network =
        |port: &str, user: &str, password: &str, database: &str| ConnectionConfig::Network {
            host: env(dialect, "HOST", "127.0.0.1"),
            port: env(dialect, "PORT", port).parse().unwrap(),
            user: env(dialect, "USER", user),
            password: env(dialect, "PASSWORD", password),
            database: env(dialect, "DATABASE", database),
            ssl: None,
        };
    let (client, connection) = match dialect {
        "sqlite3" => (
            Client::Sqlite3,
            ConnectionConfig::Sqlite {
                filename: sqlite_file.to_owned(),
            },
        ),
        "pg" => (
            Client::Pg,
            network("15432", "postgres", "sepass", "se_test"),
        ),
        "redshift" => (
            Client::Redshift,
            network("15432", "postgres", "sepass", "se_redshift"),
        ),
        "mysql2" => (Client::Mysql2, network("13306", "root", "sepass", "se")),
        "mssql" => (
            Client::Mssql,
            ConnectionConfig::Mssql {
                server: env(dialect, "HOST", "127.0.0.1"),
                port: env(dialect, "PORT", "11433").parse().unwrap(),
                user: env(dialect, "USER", "sa"),
                password: env(dialect, "PASSWORD", "Se_Pass_2026!"),
                database: env(dialect, "DATABASE", "se"),
                encrypt: false,
                trust_server_certificate: true,
            },
        ),
        _ => (
            Client::Oracledb,
            ConnectionConfig::Oracle {
                connect_string: format!(
                    "{}:{}/{}",
                    env(dialect, "HOST", "127.0.0.1"),
                    env(dialect, "PORT", "11521"),
                    env(dialect, "DATABASE", "FREEPDB1")
                ),
                user: env(dialect, "USER", "se"),
                password: env(dialect, "PASSWORD", "sepass"),
            },
        ),
    };
    DbConfig {
        client,
        connection,
        migrations: Some(MigrationsConfig {
            table_name: Some(TABLE.into()),
        }),
        pool_max: None,
        use_null_as_default: client == Client::Sqlite3,
    }
}

fn dialects() -> Vec<&'static str> {
    let wanted = std::env::var("SE_TEST_DIALECTS").unwrap_or_default();
    ALL.into_iter()
        .filter(|d| *d == "sqlite3" || wanted == "all" || wanted.split(',').any(|w| w.trim() == *d))
        .collect()
}

fn write(root: &std::path::Path, name: &str, direction: &str, file: &str, sql: &str) {
    let dir = root.join(name).join(direction);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), sql).unwrap();
}

async fn raw(db: &DbConfig, sql: &str) -> Vec<service_engine_core::value::Row> {
    let conn = service_engine_dialects::connect(db).await.unwrap();
    let rows = conn.raw(sql).await;
    conn.close().await;
    rows.unwrap_or_else(|e| panic!("{sql}: {}", e.message))
}

async fn count_rows(db: &DbConfig) -> i64 {
    let rows = raw(db, "select count(*) as n from mig_spec_rows").await;
    match rows[0].values().next().unwrap() {
        JsValue::Number(n) => *n as i64,
        JsValue::String(s) => s.parse().unwrap(),
        other => panic!("{other:?}"),
    }
}

async fn drop_all(db: &DbConfig) {
    for table in ["mig_spec_rows", "mig_spec_t1", "se_mig_spec_lock", TABLE] {
        raw(db, &format!("drop table if exists {table}")).await;
    }
}

async fn run(dialect: &str) {
    let root =
        std::env::temp_dir().join(format!("se-migrate-spec-{}-{dialect}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("migrations");
    std::fs::create_dir_all(&dir).unwrap();
    let db = connection(dialect, &root.join("db.sqlite3").to_string_lossy());
    drop_all(&db).await;

    write(
        &dir,
        M1,
        "up",
        "001.sql",
        "create table mig_spec_t1 (a int)",
    );
    write(&dir, M1, "down", "001.sql", "drop table mig_spec_t1");
    write(
        &dir,
        M2,
        "up",
        "001.sql",
        "create table mig_spec_rows (a int)",
    );
    write(
        &dir,
        M2,
        "up",
        "002.sql",
        "insert into mig_spec_rows (a) values (1)",
    );
    write(&dir, M2, "down", "001.sql", "drop table mig_spec_rows");
    write(
        &dir,
        M3,
        "up",
        "001.sql",
        "insert into mig_spec_rows (a) values (2)",
    );
    write(&dir, M3, "up", "002.sql", "create tabel oops");
    write(
        &dir,
        M3,
        "down",
        "001.sql",
        "delete from mig_spec_rows where a = 2",
    );

    let m = Migrator::new(&db, &dir)
        .unwrap()
        .with_lock_timeout(Some(Duration::ZERO));
    assert_eq!(m.status().await.unwrap(), 3, "{dialect}");

    // M3 fails on its second file: M1 and M2 stay applied, M3 is pending
    let err = m.latest().await.unwrap_err();
    assert!(err.to_string().contains(M3), "{dialect}: {err}");
    let list = m.list().await.unwrap();
    let done: Vec<_> = list
        .completed
        .iter()
        .map(|a| (a.name.as_str(), a.batch))
        .collect();
    assert_eq!(done, [(M1, 1), (M2, 1)], "{dialect}");
    assert_eq!(list.pending, [M3], "{dialect}");
    // M3's insert was rolled back, except on Oracle (no transaction)
    let expected = if dialect == "oracledb" { 2 } else { 1 };
    assert_eq!(count_rows(&db).await, expected, "{dialect}");
    if dialect == "oracledb" {
        raw(&db, "delete from mig_spec_rows where a = 2").await;
    }

    // fixed, it applies as batch 2
    write(
        &dir,
        M3,
        "up",
        "002.sql",
        "insert into mig_spec_rows (a) values (3)",
    );
    assert_eq!(m.latest().await.unwrap(), [M3], "{dialect}");
    assert_eq!(count_rows(&db).await, 3, "{dialect}");
    assert_eq!(m.status().await.unwrap(), 0, "{dialect}");

    // a held lock blocks changes until unlocked, and says who holds it
    raw(
        &db,
        "update se_mig_spec_lock set is_locked = 1, locked_by = 'host-a (pid 1)', \
         locked_at = current_timestamp",
    )
    .await;
    let err = m.rollback().await.unwrap_err();
    assert!(
        matches!(err, MigrateError::Locked { .. }),
        "{dialect}: {err}"
    );
    assert!(
        err.to_string().contains("by `host-a (pid 1)` since 20"),
        "{dialect}: {err}"
    );
    let lock = m.list().await.unwrap().lock.expect(dialect);
    assert_eq!(lock.locked_by, "host-a (pid 1)", "{dialect}");
    m.unlock().await.unwrap();
    assert!(m.list().await.unwrap().lock.is_none(), "{dialect}");

    // rollback: the last batch; down / up: one at a time
    assert_eq!(m.rollback().await.unwrap(), [M3], "{dialect}");
    assert_eq!(count_rows(&db).await, 2, "{dialect}");
    assert_eq!(
        m.down(None).await.unwrap().as_deref(),
        Some(M2),
        "{dialect}"
    );
    assert_eq!(m.up(None).await.unwrap().as_deref(), Some(M2), "{dialect}");
    assert_eq!(count_rows(&db).await, 1, "{dialect}");

    // rollback-all: everything, newest first
    assert_eq!(m.rollback_all().await.unwrap(), [M2, M1], "{dialect}");
    let list = m.list().await.unwrap();
    assert!(list.completed.is_empty(), "{dialect}");
    assert_eq!(list.pending, [M1, M2, M3], "{dialect}");

    // two replicas starting together: one migrates, the other waits for it
    // and then finds nothing pending
    let a = m
        .clone()
        .with_lock_timeout(None)
        .with_lock_poll(Duration::from_millis(50));
    let b = a.clone();
    let (ra, rb) = tokio::join!(a.latest(), b.latest());
    let (ra, rb) = (ra.unwrap(), rb.unwrap());
    let mut all = [ra.clone(), rb.clone()].concat();
    all.sort();
    assert_eq!(all, [M1, M2, M3], "{dialect}: {ra:?} {rb:?}");
    assert!(ra.is_empty() || rb.is_empty(), "{dialect}: {ra:?} {rb:?}");
    assert_eq!(count_rows(&db).await, 3, "{dialect}");
    assert_eq!(m.rollback_all().await.unwrap(), [M3, M2, M1], "{dialect}");

    drop_all(&db).await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn migrator_on_every_dialect() {
    for dialect in dialects() {
        run(dialect).await;
    }
}

#[test]
fn migrations_dir_must_exist_for_discovery() {
    let db = connection("sqlite3", "unused.sqlite3");
    let m = Migrator::new(&db, PathBuf::from("/definitely/not/here")).unwrap();
    assert!(matches!(
        m.discover(),
        Err(MigrateError::NoDirectory { .. })
    ));
}
