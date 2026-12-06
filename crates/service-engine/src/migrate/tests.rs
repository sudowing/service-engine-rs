//! The migrator against SQLite (the live dialects are in
//! `tests/migrate_spec.rs`).

use std::path::{Path, PathBuf};

use super::*;
use crate::{ConnectionConfig, MigrationsConfig};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "se-migrate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        TempDir(dir)
    }

    fn migrations(&self) -> PathBuf {
        self.0.join("migrations")
    }

    fn db(&self) -> DbConfig {
        DbConfig {
            client: Client::Sqlite3,
            connection: ConnectionConfig::Sqlite {
                filename: self.0.join("db.sqlite3").to_string_lossy().into_owned(),
            },
            migrations: None,
            pool_max: None,
            use_null_as_default: true,
        }
    }

    /// fails at once on a held lock (the default waits a minute)
    fn migrator(&self) -> Migrator {
        Migrator::new(&self.db(), self.migrations())
            .unwrap()
            .with_lock_timeout(Some(Duration::ZERO))
    }

    async fn hold_lock(&self, by: &str) {
        let conn = service_engine_dialects::connect(&self.db()).await.unwrap();
        conn.raw(&format!(
            "update migrations_lock set is_locked = 1, locked_by = '{by}', \
             locked_at = '2026-12-05 10:00:00'"
        ))
        .await
        .unwrap();
        conn.close().await;
    }

    /// write `<migrations>/<name>/<direction>/<file>`
    fn write(&self, name: &str, direction: &str, file: &str, sql: &str) {
        let path = self.migrations().join(name).join(direction).join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, sql).unwrap();
    }

    /// a migration creating table `t` (and dropping it on the way down)
    fn table_migration(&self, name: &str, t: &str) {
        self.write(
            name,
            "up",
            "001_create.sql",
            &format!("create table {t} (a int)"),
        );
        self.write(name, "down", "001_drop.sql", &format!("drop table {t}"));
    }

    async fn tables(&self) -> Vec<String> {
        let conn = service_engine_dialects::connect(&self.db()).await.unwrap();
        let rows = conn
            .raw("select name from sqlite_master where type = 'table' order by name")
            .await
            .unwrap();
        conn.close().await;
        rows.iter()
            .map(|r| match &r["name"] {
                JsValue::String(s) => s.clone(),
                other => panic!("{other:?}"),
            })
            .collect()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const M1: &str = "20260101000000_0001_users";
const M2: &str = "20260102000000_0002_orders";
const M3: &str = "20260103000000_0003_items";

#[test]
fn names_and_tables_are_validated() {
    assert!(is_migration_name(M1));
    assert!(is_migration_name("20260101000000_x-y.z"));
    assert!(!is_migration_name("template"));
    assert!(!is_migration_name("20260101000000_"));
    assert!(!is_migration_name("2026010100000_0001_short"));
    assert!(!is_migration_name("20260101000000_0001_it's"));
    assert!(!is_migration_name("20260101000000_0001_café"));

    assert!(valid_table("se_migrations"));
    assert!(valid_table("_m2"));
    for bad in [
        "",
        "Migrations",
        "2m",
        "a-b",
        "a b",
        "a;drop",
        &"a".repeat(59),
    ] {
        assert!(!valid_table(bad), "{bad:?}");
    }
    let dir = TempDir::new();
    assert!(matches!(
        Migrator::new(&dir.db(), dir.migrations())
            .unwrap()
            .with_table("Bad"),
        Err(MigrateError::Config(_))
    ));
    // the table comes from DbConfig.migrations.table_name
    let mut db = dir.db();
    db.migrations = Some(MigrationsConfig {
        table_name: Some("my_migrations".into()),
    });
    assert_eq!(Migrator::new(&db, "m").unwrap().table(), "my_migrations");
    assert_eq!(dir.migrator().table(), DEFAULT_TABLE);
}

#[test]
fn discovers_migration_directories_and_sql_files_only() {
    let dir = TempDir::new();
    dir.write(M2, "up", "010_b.sql", "select 2");
    dir.write(M2, "up", "002_a.sql", "select 1");
    dir.write(M2, "up", "README.md", "not sql");
    dir.write(M2, "up", "nested/001_c.SQL", "select 3");
    dir.write(M2, "down", ".gitkeep", "");
    dir.write(M1, "up", "001.sql", "select 1");
    dir.write("template", "up", "001.sql", "select 1");
    std::fs::write(dir.migrations().join("20260109000000_file.sql"), "").unwrap();

    let found = dir.migrator().discover().unwrap();
    let names: Vec<_> = found.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, [M1, M2]);
    let up: Vec<_> = found[1]
        .up_files()
        .unwrap()
        .iter()
        .map(|p| p.strip_prefix(&found[1].path).unwrap().to_owned())
        .collect();
    assert_eq!(
        up,
        [
            Path::new("up/002_a.sql"),
            Path::new("up/010_b.sql"),
            Path::new("up/nested/001_c.SQL")
        ]
    );
    assert!(found[1].down_files().unwrap().is_empty());
}

#[test]
fn create_numbers_migrations_and_copies_the_template() {
    let dir = TempDir::new();
    let first = dir
        .migrator()
        .create(&["Add".into(), "Users".into()])
        .unwrap();
    let name = first.file_name().unwrap().to_string_lossy().into_owned();
    assert!(is_migration_name(&name), "{name}");
    assert!(name.ends_with("_0001_add_users"), "{name}");
    assert!(first.join("up").is_dir() && first.join("down").is_dir());

    dir.write("template", "up", "001_change_me.sql", "-- up");
    dir.write("template", "down", "001_change_me.sql", "-- down");
    let second = dir.migrator().create(&[]).unwrap();
    let name = second.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.ends_with("_0002_migration_by_sql_dir"), "{name}");
    assert_eq!(
        std::fs::read_to_string(second.join("up/001_change_me.sql")).unwrap(),
        "-- up"
    );
    assert!(matches!(
        dir.migrator().create(&["café".into()]),
        Err(MigrateError::Config(_))
    ));
}

#[tokio::test]
async fn latest_rollback_and_list() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    dir.table_migration(M2, "t2");
    let m = dir.migrator();

    let list = m.list().await.unwrap();
    assert!(list.completed.is_empty());
    assert_eq!(list.pending, [M1, M2]);
    assert_eq!(m.status().await.unwrap(), 2);

    assert_eq!(m.latest().await.unwrap(), [M1, M2]);
    assert_eq!(m.latest().await.unwrap(), Vec::<String>::new());
    assert_eq!(m.status().await.unwrap(), 0);
    assert_eq!(
        dir.tables().await,
        ["migrations", "migrations_lock", "t1", "t2"]
    );

    // a second batch
    dir.table_migration(M3, "t3");
    assert_eq!(m.latest().await.unwrap(), [M3]);
    let list = m.list().await.unwrap();
    let batches: Vec<_> = list
        .completed
        .iter()
        .map(|a| (a.name.as_str(), a.batch))
        .collect();
    assert_eq!(batches, [(M1, 1), (M2, 1), (M3, 2)]);

    // rollback undoes the last batch only
    assert_eq!(m.rollback().await.unwrap(), [M3]);
    assert_eq!(m.list().await.unwrap().pending, [M3]);
    // then the batch before it, newest first
    assert_eq!(m.rollback().await.unwrap(), [M2, M1]);
    assert_eq!(m.rollback().await.unwrap(), Vec::<String>::new());
    assert_eq!(dir.tables().await, ["migrations", "migrations_lock"]);

    // rollback-all crosses batches
    m.latest().await.unwrap();
    m.up(None).await.unwrap(); // nothing pending
    assert_eq!(m.rollback_all().await.unwrap(), [M3, M2, M1]);
    assert_eq!(m.status().await.unwrap(), 3);
}

#[tokio::test]
async fn up_and_down_one_at_a_time() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    dir.table_migration(M2, "t2");
    dir.table_migration(M3, "t3");
    let m = dir.migrator();

    assert_eq!(m.up(None).await.unwrap().as_deref(), Some(M1));
    assert_eq!(m.up(Some(M3)).await.unwrap().as_deref(), Some(M3));
    assert!(matches!(m.up(Some(M1)).await, Err(MigrateError::Config(_))));
    let list = m.list().await.unwrap();
    assert_eq!(list.pending, [M2]);
    // each `up` is its own batch
    assert_eq!(
        list.completed.iter().map(|a| a.batch).collect::<Vec<_>>(),
        [1, 2]
    );

    // down: the last applied (highest batch), or a named one
    assert_eq!(m.down(None).await.unwrap().as_deref(), Some(M3));
    assert!(matches!(
        m.down(Some(M2)).await,
        Err(MigrateError::Config(_))
    ));
    assert_eq!(m.down(Some(M1)).await.unwrap().as_deref(), Some(M1));
    assert_eq!(m.down(None).await.unwrap(), None);
    assert_eq!(dir.tables().await, ["migrations", "migrations_lock"]);
}

#[tokio::test]
async fn a_failing_migration_rolls_back_and_stays_pending() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    dir.write(M2, "up", "001_ok.sql", "create table t2 (a int)");
    dir.write(M2, "up", "002_bad.sql", "create tabel oops");
    dir.table_migration(M3, "t3");
    let m = dir.migrator();

    let err = m.latest().await.unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains(M2) && message.contains("002_bad.sql"),
        "{message}"
    );
    // M1 stays applied; M2's first file is rolled back; M3 never ran
    assert_eq!(dir.tables().await, ["migrations", "migrations_lock", "t1"]);
    let list = m.list().await.unwrap();
    assert_eq!(list.completed.len(), 1);
    assert_eq!(list.pending, [M2, M3]);

    // the lock was released: fix the file and carry on
    dir.write(M2, "up", "002_bad.sql", "create index i2 on t2 (a)");
    assert_eq!(m.latest().await.unwrap(), [M2, M3]);
    // M1 was batch 1; the retry is batch 2
    let list = m.list().await.unwrap();
    assert_eq!(
        list.completed.iter().map(|a| a.batch).collect::<Vec<_>>(),
        [1, 2, 2]
    );
}

#[tokio::test]
async fn the_lock_blocks_until_unlocked() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    let m = dir.migrator();
    m.list().await.unwrap(); // creates the tables
    dir.hold_lock("host-a (pid 1)").await;

    assert!(matches!(m.latest().await, Err(MigrateError::Locked { .. })));
    let lock = m.list().await.unwrap().lock.unwrap();
    assert_eq!(lock.locked_by, "host-a (pid 1)");
    assert!(matches!(
        m.rollback().await,
        Err(MigrateError::Locked { .. })
    ));
    // list and status do not need the lock
    assert_eq!(m.status().await.unwrap(), 1);
    m.unlock().await.unwrap();
    assert_eq!(m.latest().await.unwrap(), [M1]);
}

#[tokio::test]
async fn applied_migrations_missing_from_the_directory_stop_changes() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    dir.table_migration(M2, "t2");
    let m = dir.migrator();
    m.latest().await.unwrap();
    std::fs::remove_dir_all(dir.migrations().join(M1)).unwrap();

    let list = m.list().await.unwrap();
    assert_eq!(list.missing, [M1]);
    match m.rollback().await {
        Err(e @ MigrateError::Missing { .. }) => {
            let message = e.to_string();
            assert!(message.contains(M1), "{message}");
            assert!(message.contains("renamed or deleted"), "{message}");
            assert!(!message.contains("knex"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        m.latest().await,
        Err(MigrateError::Missing { .. })
    ));
    // and the lock is still free
    dir.table_migration(M1, "t1");
    assert_eq!(m.rollback().await.unwrap(), [M2, M1]);
}

#[tokio::test]
async fn an_empty_migration_is_recorded() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.migrations().join(M1).join("up")).unwrap();
    let m = dir.migrator();
    assert_eq!(m.latest().await.unwrap(), [M1]);
    assert_eq!(m.rollback().await.unwrap(), [M1]);
}

#[tokio::test]
async fn a_knex_table_of_the_same_name_is_explained() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    // what knex (e.g. the Node service-engine-docker image) leaves behind
    let conn = service_engine_dialects::connect(&dir.db()).await.unwrap();
    for sql in [
        "create table migrations (id integer primary key autoincrement, name varchar(255), \
         batch integer, migration_time datetime)",
        "create table migrations_lock (`index` integer primary key autoincrement, is_locked integer)",
        "insert into migrations_lock (is_locked) values (0)",
        "insert into migrations (name, batch, migration_time) \
         values ('20211114000000_0001_init.js', 1, current_timestamp)",
    ] {
        conn.raw(sql).await.unwrap();
    }
    conn.close().await;

    let err = dir.migrator().latest().await.unwrap_err();
    let message = err.to_string();
    assert!(matches!(err, MigrateError::Missing { .. }), "{err:?}");
    assert!(message.contains("20211114000000_0001_init.js"), "{message}");
    assert!(message.contains("written by knex"), "{message}");
    assert!(message.contains("DB_MIGRATIONS_TABLE"), "{message}");
    // its own table works
    let own = dir.migrator().with_table("rs_migrations").unwrap();
    assert_eq!(own.latest().await.unwrap(), [M1]);
}

#[tokio::test]
async fn another_tools_table_of_the_same_name_is_explained() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    // Laravel's `migrations` table: no `name` column
    let conn = service_engine_dialects::connect(&dir.db()).await.unwrap();
    conn.raw(
        "create table migrations (id integer primary key, migration varchar(255), batch integer)",
    )
    .await
    .unwrap();
    conn.close().await;

    let err = dir.migrator().latest().await.unwrap_err();
    let message = err.to_string();
    assert!(matches!(err, MigrateError::ForeignTable { .. }), "{err:?}");
    assert!(
        message.contains("does not have this migrator's columns"),
        "{message}"
    );
    assert!(message.contains("DB_MIGRATIONS_TABLE"), "{message}");
    assert_eq!(
        dir.migrator().list().await.unwrap_err().to_string(),
        message
    );
}

#[tokio::test]
async fn errors_explain_the_lock_and_a_missing_directory() {
    let dir = TempDir::new();
    let missing = Migrator::new(&dir.db(), dir.0.join("nope")).unwrap();
    let message = missing.discover().unwrap_err().to_string();
    assert!(message.contains("MIGRATIONS_DIR"), "{message}");
    assert!(message.contains("container"), "{message}");

    let m = dir.migrator();
    m.list().await.unwrap();
    dir.hold_lock("host-a (pid 1)").await;
    let message = m.latest().await.unwrap_err().to_string();
    assert!(message.contains("`migrations_lock`"), "{message}");
    assert!(
        message.contains("by `host-a (pid 1)` since 2026-12-05 10:00:00"),
        "{message}"
    );
    assert!(message.contains("migrate unlock"), "{message}");
    assert!(message.contains("MIGRATIONS_LOCK_TIMEOUT"), "{message}");

    let waited = m
        .with_lock_timeout(Some(Duration::from_millis(150)))
        .with_lock_poll(Duration::from_millis(20));
    let message = waited.latest().await.unwrap_err().to_string();
    assert!(
        message.contains("was still held after waiting"),
        "{message}"
    );
}

#[tokio::test]
async fn a_waiting_migrator_proceeds_once_the_lock_is_released() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    let m = dir
        .migrator()
        .with_lock_timeout(Some(Duration::from_secs(30)))
        .with_lock_poll(Duration::from_millis(20));
    m.list().await.unwrap();
    dir.hold_lock("host-a (pid 1)").await;

    let release = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        dir.migrator().unlock().await.unwrap();
    };
    let started = Instant::now();
    let (applied, ()) = tokio::join!(m.latest(), release);
    assert_eq!(applied.unwrap(), [M1]);
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(m.list().await.unwrap().lock.is_none());
}

#[tokio::test]
async fn racing_migrators_apply_each_migration_once() {
    let dir = TempDir::new();
    dir.table_migration(M1, "t1");
    dir.table_migration(M2, "t2");
    let a = dir
        .migrator()
        .with_lock_timeout(None)
        .with_lock_poll(Duration::from_millis(10));
    let b = a.clone();
    let (ra, rb) = tokio::join!(a.latest(), b.latest());
    let (ra, rb) = (ra.unwrap(), rb.unwrap());
    let mut all = [ra.clone(), rb.clone()].concat();
    all.sort();
    assert_eq!(all, [M1, M2], "{ra:?} {rb:?}");
    assert!(ra.is_empty() || rb.is_empty(), "{ra:?} {rb:?}");
    assert_eq!(a.status().await.unwrap(), 0);
}

/// The order `modularMigration` (service-engine 2.0.0, Node 26) gave the same
/// files: JavaScript's default sort of the paths, by UTF-16 code unit.
#[test]
fn sql_files_run_in_knex_plain_text_order() {
    let dir = TempDir::new();
    let knex_order = [
        "001_create.sql",
        "10_x.sql",
        "2_x.sql",
        "B.sql",
        "_under.sql",
        "a-b.sql",
        "a.sql",
        "a/x.sql",
        "z.sql",
        "\u{e9}.sql",
        "\u{1f600}.sql",
        "\u{ff71}.sql",
    ];
    // written in another order, so the result is the sort and not the listing
    for file in knex_order.iter().rev() {
        dir.write(M1, "up", file, "select 1");
    }
    let migration = &dir.migrator().discover().unwrap()[0];
    let up: Vec<String> = migration
        .up_files()
        .unwrap()
        .iter()
        .map(|p| relative_text(&migration.path.join("up"), p))
        .collect();
    assert_eq!(up, knex_order);
    // a UTF-8 byte sort would put U+FF71 before U+1F600; UTF-16 does not
    assert_eq!(
        plain_text_cmp("\u{ff71}", "\u{1f600}"),
        std::cmp::Ordering::Greater
    );
}
