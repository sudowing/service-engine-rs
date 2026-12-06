//! `utils.spec.ts` "modular migrations" plus the `genNextMigrationName`
//! goldens of `parity/fixtures/utils.json`.

use std::path::PathBuf;

use chrono::DateTime;

use super::*;

fn goldens() -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../parity/fixtures/utils.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn gen_next_migration_name_matches_node() {
    let g = goldens();
    for case in g["genNextMigrationName"].as_array().unwrap() {
        let date = DateTime::from_timestamp_millis(case["date"].as_i64().unwrap()).unwrap();
        let args: Vec<String> = serde_json::from_value(case["args"].clone()).unwrap();
        assert_eq!(
            gen_next_migration_name(date, case["id"].as_str().unwrap(), &args),
            case["result"].as_str().unwrap(),
            "{case}"
        );
    }
}

#[test]
fn spec_gen_next_migration_name_builds_timestamp_id_name() {
    let date = "2021-02-03T04:05:06.789Z".parse::<DateTime<Utc>>().unwrap();
    assert_eq!(
        gen_next_migration_name(date, "abc123", &["Add".into(), "Users".into()]),
        "20210203040506_abc123_add_users"
    );
    assert_eq!(
        gen_next_migration_name(date, "abc123", &[]),
        format!("20210203040506_abc123_{DEFAULT_MIGRATION_SCRIPT_NAME}")
    );
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "se-migrations-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (direction, file, sql) in [
            ("up", "002_second.sql", "create index i on t (a);"),
            ("up", "001_first.sql", "create table t (a int);"),
            ("down", "001_drop.sql", "drop table t;"),
        ] {
            let d = dir.join("sql").join("abc123").join(direction);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(file), sql).unwrap();
        }
        std::fs::create_dir_all(dir.join("sql").join("empty").join("up")).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn spec_modular_migration_runs_sorted_sql_files() {
    let tmp = TempDir::new();
    let filename = tmp.0.join("20210203040506_abc123_add_users.js");
    let migration = modular_migration(&tmp.0, &filename.to_string_lossy()).unwrap();
    assert_eq!(
        process_modular_sql(&migration.up).unwrap(),
        ["create table t (a int);", "create index i on t (a);"]
    );
    assert_eq!(
        process_modular_sql(&migration.down).unwrap(),
        ["drop table t;"]
    );
}

#[test]
fn spec_sorts_up_down_with_posix_and_windows_separators() {
    let sorted = [
        "/app/sql/abc/up/001.sql",
        "/app/sql/abc/down/001.sql",
        "C:\\app\\sql\\abc\\up\\002.sql",
        "C:\\app\\sql\\abc\\down\\002.sql",
    ]
    .into_iter()
    .map(PathBuf::from)
    .fold(ModularMigration::default(), reducer_sql_content);
    assert_eq!(
        sorted,
        ModularMigration {
            up: vec![
                "/app/sql/abc/up/001.sql".into(),
                "C:\\app\\sql\\abc\\up\\002.sql".into()
            ],
            down: vec![
                "/app/sql/abc/down/001.sql".into(),
                "C:\\app\\sql\\abc\\down\\002.sql".into()
            ],
        }
    );
}

#[test]
fn spec_migrations_without_sql_files_are_a_no_op() {
    let tmp = TempDir::new();
    let filename = tmp.0.join("1_empty_x.js");
    let migration = modular_migration(&tmp.0, &filename.to_string_lossy()).unwrap();
    assert!(process_modular_sql(&migration.up).unwrap().is_empty());
}

#[tokio::test]
async fn modular_migration_runs_up_and_down_on_the_database() {
    let tmp = TempDir::new();
    let filename = tmp.0.join("20210203040506_abc123_add_users.js");
    let migration = modular_migration(&tmp.0, &filename.to_string_lossy()).unwrap();
    let db = crate::DbConfig {
        client: crate::Client::Sqlite3,
        connection: crate::ConnectionConfig::Sqlite {
            filename: tmp.0.join("db.sqlite").to_string_lossy().into_owned(),
        },
        migrations: None,
        pool_max: None,
        use_null_as_default: true,
    };
    let count = || async {
        let conn = service_engine_dialects::connect(&db).await.unwrap();
        let rows = conn
            .raw("select name from sqlite_master where name in ('t', 'i')")
            .await
            .unwrap();
        conn.close().await;
        rows.len()
    };
    migration.run_up(&db).await.unwrap();
    assert_eq!(count().await, 2);
    migration.run_down(&db).await.unwrap();
    assert_eq!(count().await, 0);
    // a failing statement surfaces as a database error
    assert!(matches!(
        migration.run_down(&db).await,
        Err(crate::IgniteError::Database(_))
    ));

    // the knex migrator's transaction: a failing file rolls back the rest
    let broken = tmp.0.join("sql").join("broken").join("up");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("001_ok.sql"), "create table kept (a int);").unwrap();
    std::fs::write(broken.join("002_bad.sql"), "create tabel nope (a int);").unwrap();
    let migration =
        modular_migration(&tmp.0, &tmp.0.join("2021_broken_x.js").to_string_lossy()).unwrap();
    assert!(migration.run_up(&db).await.is_err());
    let conn = service_engine_dialects::connect(&db).await.unwrap();
    let rows = conn
        .raw("select name from sqlite_master where name = 'kept'")
        .await
        .unwrap();
    conn.close().await;
    assert!(rows.is_empty());
}

#[test]
fn a_filename_without_an_id_surveys_every_sql_directory() {
    let tmp = TempDir::new();
    let migration =
        modular_migration(&tmp.0, &tmp.0.join("nounderscore.js").to_string_lossy()).unwrap();
    assert_eq!(migration.up.len(), 2);
    assert_eq!(migration.down.len(), 1);
}
