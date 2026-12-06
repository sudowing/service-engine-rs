//! Schema migrations kept as plain `.sql` files, with the applied ones
//! recorded in the database: `create`, `latest`, `up`, `down`, `rollback`,
//! `rollback_all`, `list`, `status` and `unlock`.
//!
//! This is the Rust crate's own migrator (the Node package leaves this to
//! knex). Its format is its own: it does not read or write knex's
//! `knex_migrations` table. The knex-compatible helpers are in
//! [`crate::migrations`].
//!
//! # Layout
//!
//! ```text
//! migrations/
//!   template/                                  optional: copied by `create`
//!   20261205120000_0001_create_users/
//!     up/    001_create_users.sql  002_index.sql
//!     down/  001_drop_users.sql
//!   20261206093000_0002_add_orders/
//!     up/    ...
//!     down/  ...
//! ```
//!
//! - A migration is a directory whose name starts with a 14-digit UTC
//!   timestamp and `_`. Migrations run in name order, so the timestamp sets
//!   the order. Other directories (such as `template/`) are ignored.
//! - Names may only use ASCII letters, digits, `_`, `-` and `.`.
//! - Only `.sql` files run, from `up/` or `down/` and their subdirectories,
//!   in plain-text order of their paths: the order knex uses (JavaScript's
//!   default sort, by UTF-16 code unit). `10_x.sql` runs before `2_x.sql` and
//!   `B.sql` before `a.sql`, so zero-pad numeric prefixes (`002_`, `010_`) and
//!   keep one letter case. File browsers and IDEs that sort "naturally" may
//!   list unpadded numbers differently; zero-padded names look the same
//!   everywhere.
//! - Each file is sent to the database as one query. One statement per file
//!   is portable; Oracle accepts only one, without a trailing `;` (PL/SQL
//!   blocks keep theirs).
//!
//! # Tracking
//!
//! Applied migrations are rows of a table (default
//! [`DEFAULT_TABLE`], `migrations`, as in the service-engine-docker image; or
//! `DbConfig.migrations.table_name`) with columns `name`, `batch` and
//! `migration_time`. A second table, `<table>_lock`,
//! holds the lock that keeps two processes from migrating at once. Both are
//! created on first use. `latest` applies every pending migration as one
//! batch; `rollback` undoes the last batch.
//!
//! Set `DbConfig.migrations.table_name` to the same name for `ignite()`, so
//! the survey keeps both tables out of the published API.
//!
//! The format is not knex's. If a table of the same name was created by
//! another tool (knex, which the Node service-engine-docker image also
//! points at `migrations`; Laravel; TypeORM; ...), every command stops with
//! an error that says so; give the migrator a table of its own.
//!
//! # Transactions
//!
//! Each migration runs in its own transaction together with its tracking
//! row, so a failing file rolls the whole migration back and leaves it
//! pending. Oracle and MySQL commit DDL immediately, so there a failed
//! migration can leave its earlier statements applied; on Oracle no
//! transaction is opened at all.
//!
//! # Running on startup
//!
//! ```no_run
//! # async fn run(db: service_engine::DbConfig) -> Result<(), Box<dyn std::error::Error>> {
//! use service_engine::migrate::Migrator;
//!
//! // on by default; MIGRATIONS=false skips it
//! if std::env::var("MIGRATIONS").as_deref() != Ok("false") {
//!     let applied = Migrator::new(&db, "migrations")?.latest().await?;
//!     println!("applied {} migration(s)", applied.len());
//! }
//! // then ignite(...)
//! # Ok(())
//! # }
//! ```

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use service_engine_core::dialect::{CompiledQuery, Connection, QueryMethod, QueryOutput};
use service_engine_core::value::{JsValue, Row};

use crate::migrations::gen_next_migration_name;
use crate::{Client, DbConfig};

/// The tracking table used when `DbConfig.migrations.table_name` is unset.
pub const DEFAULT_TABLE: &str = "migrations";

/// How long a command waits for another process's migration lock before
/// failing with [`MigrateError::Locked`] (see [`Migrator::with_lock_timeout`]).
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a waiting command retries the lock.
pub const DEFAULT_LOCK_POLL: Duration = Duration::from_secs(1);

/// The directory `create` copies into a new migration, if it exists.
pub const TEMPLATE_DIR: &str = "template";

/// What can go wrong while migrating. The messages explain the likely
/// causes and the fix, for a log or a terminal.
#[derive(Debug)]
pub enum MigrateError {
    /// invalid input: a table or migration name, an unknown migration, ...
    Config(String),
    /// creating a migration or reading its files failed
    Io(String),
    /// connecting, or a statement of the migrator's own, failed
    Database(String),
    /// the migrations directory does not exist or cannot be read
    NoDirectory {
        /// the directory
        dir: PathBuf,
        /// the operating system's error
        error: String,
    },
    /// a migration's SQL failed; it was rolled back where the database
    /// allows, and is still pending (up) or applied (down)
    Failed {
        /// the migration directory's name
        migration: String,
        /// the file that failed
        file: PathBuf,
        /// `true` while applying (`up/`), `false` while reverting (`down/`)
        up: bool,
        /// the database's error
        error: String,
        /// the dialect, for what a failed transaction leaves behind
        client: Client,
    },
    /// another process held the migration lock for longer than the lock
    /// timeout (see [`Migrator::with_lock_timeout`] and [`Migrator::unlock`])
    Locked {
        /// the tracking table (the lock is in `<table>_lock`)
        table: String,
        /// who holds it and since when, as recorded in the lock table
        holder: Option<LockHolder>,
        /// how long this command waited
        waited: Duration,
    },
    /// the tracking table records migrations that are not in the directory
    Missing {
        /// the tracking table
        table: String,
        /// the migrations directory
        dir: PathBuf,
        /// the recorded names with no directory
        names: Vec<String>,
    },
    /// the tracking table exists but cannot be read as this migrator's
    /// (another tool's table of the same name)
    ForeignTable {
        /// the tracking table
        table: String,
        /// the database's error
        error: String,
    },
}

const SET_TABLE: &str = "set DB_MIGRATIONS_TABLE (CLI: --table; library: \
                         DbConfig.migrations.table_name) to a name of its own, e.g. `rs_migrations`";

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrateError::Config(m) | MigrateError::Io(m) => f.write_str(m),
            MigrateError::Database(m) => write!(f, "database error: {m}"),
            MigrateError::NoDirectory { dir, error } => write!(
                f,
                "cannot read the migrations directory `{}`: {error}\n\
                 Possible causes:\n\
                 \x20 - the path is wrong: set MIGRATIONS_DIR (CLI: --dir; library: the path given \
                 to Migrator::new). Relative paths are resolved from the working directory, `{}`.\n\
                 \x20 - in a container, the migrations directory was not copied or mounted into the \
                 image.",
                dir.display(),
                std::env::current_dir()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|_| "?".into())
            ),
            MigrateError::Failed {
                migration,
                file,
                up,
                error,
                client,
            } => {
                let (doing, state, retry) = if *up {
                    ("applying", "still pending", "latest")
                } else {
                    ("reverting", "still applied", "rollback")
                };
                write!(
                    f,
                    "migration `{migration}` failed while {doing} `{}`:\n  {error}\n",
                    file.display()
                )?;
                match client {
                    Client::Oracledb => write!(
                        f,
                        "Oracle runs each statement in its own transaction, so the files of \
                         `{migration}` before this one were applied and are NOT undone. The \
                         migration is {state}: undo or adjust those changes by hand, fix the file, \
                         then run `{retry}` again."
                    ),
                    Client::Mysql | Client::Mysql2 => write!(
                        f,
                        "The migration was rolled back and is {state}. MySQL commits DDL \
                         (create, alter, drop, ...) immediately, so DDL in the files before this \
                         one may already be applied: check the schema, fix the file, then run \
                         `{retry}` again."
                    ),
                    _ => write!(
                        f,
                        "The migration was rolled back and is {state}; migrations completed \
                         before it in this run stay as they are. Fix the file, then run `{retry}` \
                         again."
                    ),
                }
            }
            MigrateError::Locked {
                table,
                holder,
                waited,
            } => {
                if waited.is_zero() {
                    write!(f, "the migration lock (`{table}_lock`) is held")?;
                } else {
                    write!(
                        f,
                        "the migration lock (`{table}_lock`) was still held after waiting {}s",
                        waited.as_secs()
                    )?;
                }
                match holder {
                    Some(h) => writeln!(
                        f,
                        ", by `{}` since {}. Nothing was changed.",
                        h.locked_by, h.locked_at
                    )?,
                    None => writeln!(f, ". Nothing was changed.")?,
                }
                write!(
                    f,
                    "Possible causes:\n\
                     \x20 - another process is running a long migration (e.g. another replica \
                     that started first): wait for it, or raise the timeout \
                     (MIGRATIONS_LOCK_TIMEOUT, in seconds; 0 waits indefinitely).\n\
                     \x20 - the process holding it was killed before it released the lock: if \
                     that process is gone and no migration is running, clear the lock with \
                     `service-engine migrate unlock` (library: Migrator::unlock), then retry."
                )
            }
            MigrateError::Missing { table, dir, names } => {
                writeln!(
                    f,
                    "the tracking table `{table}` lists {} applied migration(s) that are not in \
                     the migrations directory `{}`, so nothing was changed:",
                    names.len(),
                    dir.display()
                )?;
                for name in names.iter().take(10) {
                    writeln!(f, "  - {name}")?;
                }
                if names.len() > 10 {
                    writeln!(f, "  - ... and {} more", names.len() - 10)?;
                }
                if names
                    .iter()
                    .any(|n| n.ends_with(".js") || n.ends_with(".ts"))
                {
                    write!(
                        f,
                        "These names end in `.js`: the table was written by knex, for example by \
                         the Node service-engine-docker image, whose tracking table is also \
                         called `migrations` by default. The Rust migrator keeps its own format \
                         and cannot share a knex table. To fix: {SET_TABLE}. The migrations \
                         knex applied stay applied: put only migrations that knex has not already \
                         run in `{}`.",
                        dir.display()
                    )
                } else {
                    write!(
                        f,
                        "Possible causes:\n\
                         \x20 - the directory is wrong: check MIGRATIONS_DIR (CLI: --dir).\n\
                         \x20 - in a container, an older image or a different migrations \
                         directory is in use.\n\
                         \x20 - a migration directory was renamed or deleted after it was \
                         applied: restore it (its down/ files are needed to roll it back).\n\
                         \x20 - another app tracks its migrations in the same table: {SET_TABLE}."
                    )
                }
            }
            MigrateError::ForeignTable { table, error } => write!(
                f,
                "cannot read the tracking table `{table}`: {error}\n\
                 The table exists but does not have this migrator's columns (name, batch, \
                 migration_time). Most likely another tool created it: `migrations` is also the \
                 default for knex (as configured by service-engine-docker), Laravel, TypeORM and \
                 others. Nothing was changed. To fix: {SET_TABLE}."
            ),
        }
    }
}

impl std::error::Error for MigrateError {}

fn io_error(context: &str, path: &Path, e: std::io::Error) -> MigrateError {
    MigrateError::Io(format!("{context} {}: {e}", path.display()))
}

/// One migration directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// the directory name, which is also the name recorded when applied
    pub name: String,
    /// the directory
    pub path: PathBuf,
}

impl Migration {
    /// The `.sql` files under `up/`, in the order they run.
    pub fn up_files(&self) -> Result<Vec<PathBuf>, MigrateError> {
        sql_files(&self.path.join("up"))
    }

    /// The `.sql` files under `down/`, in the order they run.
    pub fn down_files(&self) -> Result<Vec<PathBuf>, MigrateError> {
        sql_files(&self.path.join("down"))
    }
}

/// An applied migration, as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    /// the migration directory's name
    pub name: String,
    /// the batch it was applied in (1 for the first `latest` / `up`)
    pub batch: i64,
}

/// Who holds the migration lock, as recorded when it was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolder {
    /// `<hostname> (pid <pid>)` of the process that took it
    pub locked_by: String,
    /// when it was taken, as the database reports `current_timestamp`
    pub locked_at: String,
}

/// What [`Migrator::list`] reports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationList {
    /// applied migrations, oldest first
    pub completed: Vec<AppliedMigration>,
    /// migrations in the directory that are not applied, in run order
    pub pending: Vec<String>,
    /// applied migrations that are no longer in the directory
    pub missing: Vec<String>,
    /// the lock's holder, if a migration is running (or a process died
    /// holding it)
    pub lock: Option<LockHolder>,
}

/// Runs the migrations of one directory against one database.
#[derive(Debug, Clone)]
pub struct Migrator {
    db: DbConfig,
    dir: PathBuf,
    table: String,
    lock_timeout: Option<Duration>,
    lock_poll: Duration,
}

/// A tracking-table name: lowercase ASCII, so it means the same table on
/// every dialect when left unquoted (Oracle folds it to uppercase).
fn valid_table(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z' | '_'))
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
        && name.len() <= 58
}

/// A migration directory name: a 14-digit timestamp, `_`, then ASCII
/// letters, digits, `_`, `-` or `.` (safe inside a SQL string literal).
fn is_migration_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 15
        && bytes.len() <= 255
        && bytes[..14].iter().all(u8::is_ascii_digit)
        && bytes[14] == b'_'
        && bytes[15..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// A file's path below its `up/` or `down/` directory, `/`-separated (as
/// knex sees it on Linux and macOS).
fn relative_text(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Plain-text order, exactly as knex / `modularMigration` sorts the files:
/// JavaScript's default sort, by UTF-16 code unit, over the whole path. So
/// `10_x.sql` comes before `2_x.sql`, `B.sql` before `a.sql`, and `a.sql`
/// before `a/x.sql`.
fn plain_text_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Every `.sql` file below `dir`, recursively, in plain-text order of
/// their paths ([`plain_text_cmp`]). A missing directory has none.
fn sql_files(dir: &Path) -> Result<Vec<PathBuf>, MigrateError> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), MigrateError> {
        let entries = std::fs::read_dir(dir).map_err(|e| io_error("cannot read", dir, e))?;
        for entry in entries {
            let path = entry.map_err(|e| io_error("cannot read", dir, e))?.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
            {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    if dir.is_dir() {
        walk(dir, &mut files)?;
    }
    let mut keyed: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|path| (relative_text(dir, &path), path))
        .collect();
    keyed.sort_by(|a, b| plain_text_cmp(&a.0, &b.0));
    Ok(keyed.into_iter().map(|(_, path)| path).collect())
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), MigrateError> {
    std::fs::create_dir_all(to).map_err(|e| io_error("cannot create", to, e))?;
    let entries = std::fs::read_dir(from).map_err(|e| io_error("cannot read", from, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_error("cannot read", from, e))?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .map_err(|e| io_error("cannot copy to", &target, e))?;
        }
    }
    Ok(())
}

/// The first value of a row as an integer (`count(*)`, `max(batch)`), or
/// `None` for SQL `NULL`. Drivers return these as numbers or strings.
fn int_value(value: Option<&JsValue>) -> Option<i64> {
    match value? {
        JsValue::Number(n) => Some(*n as i64),
        JsValue::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A row's value by column name, whatever case the driver reports it in
/// (Oracle reports unquoted names in uppercase).
fn column<'a>(row: &'a Row, name: &str) -> Option<&'a JsValue> {
    row.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// `<hostname> (pid <pid>)`, recorded with the lock, keeping only
/// characters that are safe in a SQL string literal.
fn lock_holder_name() -> String {
    let name = format!(
        "{} (pid {})",
        service_engine_core::health::HOSTNAME.as_str(),
        std::process::id()
    );
    name.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .filter(|c| !matches!(c, '\'' | '\\'))
        .take(255)
        .collect()
}

/// A lock-table value for a message: dates in UTC, text as stored.
fn display_value(value: Option<&JsValue>, unknown: &str) -> String {
    match value {
        Some(JsValue::String(s)) if !s.is_empty() => s.clone(),
        Some(JsValue::Date(ms)) => chrono::DateTime::from_timestamp_millis(*ms as i64)
            .map(|d| d.format("%Y-%m-%d %H:%M:%S UTC").to_string())
            .unwrap_or_else(|| unknown.into()),
        Some(JsValue::Number(n)) => n.to_string(),
        _ => unknown.into(),
    }
}

/// The SQL of each command, per dialect.
struct Sql {
    client: Client,
    table: String,
}

impl Sql {
    fn lock_table(&self) -> String {
        format!("{}_lock", self.table)
    }

    /// does `table` exist in the connection's current schema?
    fn exists(&self, table: &str) -> String {
        match self.client {
            Client::Pg | Client::Redshift => format!(
                "select 1 as found from information_schema.tables \
                 where table_schema = current_schema() and table_name = '{table}'"
            ),
            Client::Mysql | Client::Mysql2 => format!(
                "select 1 as found from information_schema.tables \
                 where table_schema = database() and table_name = '{table}'"
            ),
            Client::Mssql => format!(
                "select 1 as found from information_schema.tables \
                 where table_schema = schema_name() and table_name = '{table}'"
            ),
            Client::Sqlite3 => {
                format!(
                    "select 1 as found from sqlite_master where type = 'table' and name = '{table}'"
                )
            }
            Client::Oracledb => format!(
                "select 1 as found from user_tables where table_name = '{}'",
                table.to_uppercase()
            ),
        }
    }

    fn create_table(&self) -> String {
        let (text, int, time) = match self.client {
            Client::Pg | Client::Redshift => ("varchar(255)", "integer", "timestamp"),
            Client::Mysql | Client::Mysql2 => ("varchar(255)", "integer", "datetime"),
            Client::Mssql => ("varchar(255)", "integer", "datetime2"),
            Client::Sqlite3 => ("varchar(255)", "integer", "datetime"),
            Client::Oracledb => ("varchar2(255)", "number(10)", "timestamp"),
        };
        format!(
            "create table {} (name {text} not null primary key, batch {int} not null, \
             migration_time {time} not null)",
            self.table
        )
    }

    fn create_lock_table(&self) -> String {
        let (text, int, time) = match self.client {
            Client::Pg | Client::Redshift => ("varchar(255)", "integer", "timestamp"),
            Client::Mysql | Client::Mysql2 => ("varchar(255)", "integer", "datetime"),
            Client::Mssql => ("varchar(255)", "integer", "datetime2"),
            Client::Sqlite3 => ("varchar(255)", "integer", "datetime"),
            Client::Oracledb => ("varchar2(255)", "number(10)", "timestamp"),
        };
        format!(
            "create table {} (is_locked {int} not null, locked_by {text}, locked_at {time})",
            self.lock_table()
        )
    }

    fn begin(&self) -> Option<&'static str> {
        match self.client {
            Client::Oracledb => None,
            Client::Mssql => Some("begin transaction"),
            _ => Some("begin"),
        }
    }

    fn commit(&self) -> &'static str {
        match self.client {
            Client::Mssql => "commit transaction",
            _ => "commit",
        }
    }

    fn rollback(&self) -> &'static str {
        match self.client {
            Client::Mssql => "rollback transaction",
            _ => "rollback",
        }
    }
}

/// An open, single-connection session (so `begin` / `commit` apply to the
/// statements in between).
struct Session {
    conn: std::sync::Arc<dyn Connection>,
    sql: Sql,
}

impl Session {
    async fn raw(&self, sql: &str) -> Result<Vec<Row>, MigrateError> {
        self.conn
            .raw(sql)
            .await
            .map_err(|e| MigrateError::Database(e.message))
    }

    /// an update or delete, returning the affected row count
    async fn affected(&self, sql: &str) -> Result<u64, MigrateError> {
        // the mssql driver reads the count from a trailing `select
        // @@rowcount`, as knex compiles updates for it
        let sql = if self.sql.client == Client::Mssql {
            format!("{sql};select @@rowcount")
        } else {
            sql.to_owned()
        };
        let sql = sql.as_str();
        let query = CompiledQuery {
            sql: sql.to_owned(),
            native_sql: sql.to_owned(),
            bindings: Vec::new(),
            method: QueryMethod::Update,
        };
        match self.conn.execute(&query).await {
            Ok(QueryOutput::Count(n)) => Ok(n),
            Ok(_) => Ok(0),
            Err(e) => Err(MigrateError::Database(e.message)),
        }
    }

    async fn table_exists(&self, table: &str) -> Result<bool, MigrateError> {
        Ok(!self.raw(&self.sql.exists(table)).await?.is_empty())
    }

    /// Create `table` unless it exists. Another process may create it at
    /// the same moment: a failed create is fine if the table is there now.
    async fn ensure(&self, table: &str, create: &str) -> Result<(), MigrateError> {
        if self.table_exists(table).await? {
            return Ok(());
        }
        match self.raw(create).await {
            Ok(_) => Ok(()),
            Err(e) => {
                if self.table_exists(table).await? {
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Create the tracking and lock tables and the lock row, if missing.
    async fn ensure_tables(&self) -> Result<(), MigrateError> {
        self.ensure(&self.sql.table, &self.sql.create_table())
            .await?;
        let lock = self.sql.lock_table();
        self.ensure(&lock, &self.sql.create_lock_table()).await?;
        let rows = self
            .raw(&format!("select count(*) as n from {lock}"))
            .await?;
        let count = rows.first().and_then(|r| int_value(column(r, "n")));
        if count.unwrap_or(0) == 0 {
            self.raw(&format!("insert into {lock} (is_locked) values (0)"))
                .await?;
        }
        Ok(())
    }

    /// Try to take the lock: one atomic update, which only one process can
    /// win. `false` when another process holds it.
    async fn try_lock(&self) -> Result<bool, MigrateError> {
        let lock = self.sql.lock_table();
        let taken = match self
            .affected(&format!(
                "update {lock} set is_locked = 1, locked_by = '{}', \
                 locked_at = current_timestamp where is_locked = 0",
                lock_holder_name()
            ))
            .await
        {
            Ok(n) => n,
            // a lock table without the holder columns (e.g. knex's): lock it
            // all the same, so the checks that follow can explain the table
            Err(_) => {
                self.affected(&format!(
                    "update {lock} set is_locked = 1 where is_locked = 0"
                ))
                .await?
            }
        };
        Ok(taken > 0)
    }

    async fn unlock(&self) -> Result<(), MigrateError> {
        let lock = self.sql.lock_table();
        if self
            .affected(&format!(
                "update {lock} set is_locked = 0, locked_by = null, locked_at = null"
            ))
            .await
            .is_err()
        {
            self.affected(&format!("update {lock} set is_locked = 0"))
                .await?;
        }
        Ok(())
    }

    /// The lock's holder, if it is held (`None` too when the lock table
    /// cannot say, e.g. one without the holder columns).
    async fn holder(&self) -> Option<LockHolder> {
        let rows = self
            .raw(&format!(
                "select locked_by, locked_at from {} where is_locked = 1",
                self.sql.lock_table()
            ))
            .await
            .ok()?;
        rows.first().map(|row| LockHolder {
            locked_by: display_value(column(row, "locked_by"), "an unknown process"),
            locked_at: display_value(column(row, "locked_at"), "an unknown time"),
        })
    }

    async fn applied(&self) -> Result<Vec<AppliedMigration>, MigrateError> {
        let rows = self
            .raw(&format!(
                "select name, batch from {} order by batch, name",
                self.sql.table
            ))
            .await
            .map_err(|e| MigrateError::ForeignTable {
                table: self.sql.table.clone(),
                error: match e {
                    MigrateError::Database(m) => m,
                    other => other.to_string(),
                },
            })?;
        Ok(rows
            .iter()
            .filter_map(|row| {
                let name = match column(row, "name")? {
                    JsValue::String(s) => s.clone(),
                    _ => return None,
                };
                Some(AppliedMigration {
                    name,
                    batch: int_value(column(row, "batch")).unwrap_or(0),
                })
            })
            .collect())
    }

    /// Run `files` and then `record` in one transaction (none on Oracle),
    /// rolled back if any of them fails.
    async fn run(
        &self,
        migration: &str,
        up: bool,
        files: &[PathBuf],
        record: &str,
    ) -> Result<(), MigrateError> {
        let mut statements = Vec::with_capacity(files.len());
        for file in files {
            let text =
                std::fs::read_to_string(file).map_err(|e| io_error("cannot read", file, e))?;
            statements.push((file, text));
        }
        if let Some(begin) = self.sql.begin() {
            self.raw(begin).await?;
        }
        let mut result = Ok(());
        for (file, text) in &statements {
            if let Err(e) = self.raw(text).await {
                result = Err(MigrateError::Failed {
                    migration: migration.to_owned(),
                    file: (*file).clone(),
                    up,
                    error: match e {
                        MigrateError::Database(m) => m,
                        other => other.to_string(),
                    },
                    client: self.sql.client,
                });
                break;
            }
        }
        if result.is_ok() {
            result = self.raw(record).await.map(drop);
        }
        if self.sql.begin().is_some() {
            if result.is_ok() {
                result = self.raw(self.sql.commit()).await.map(drop);
            } else {
                // the error to report is the statement's, not the rollback's
                let _ = self.raw(self.sql.rollback()).await;
            }
        }
        result
    }
}

impl Migrator {
    /// A migrator for the migrations in `dir`, tracked in
    /// `db.migrations.table_name` (or [`DEFAULT_TABLE`]).
    pub fn new(db: &DbConfig, dir: impl Into<PathBuf>) -> Result<Self, MigrateError> {
        let table = db
            .migrations
            .as_ref()
            .and_then(|m| m.table_name.clone())
            .unwrap_or_else(|| DEFAULT_TABLE.to_owned());
        Migrator {
            db: db.clone(),
            dir: dir.into(),
            table: String::new(),
            lock_timeout: Some(DEFAULT_LOCK_TIMEOUT),
            lock_poll: DEFAULT_LOCK_POLL,
        }
        .with_table(table)
    }

    /// How long `latest`, `up`, `down`, `rollback` and `rollback_all` wait
    /// for another process's migration lock: `Some(duration)` (default
    /// [`DEFAULT_LOCK_TIMEOUT`]; `Some(Duration::ZERO)` fails at once) or
    /// `None` to wait indefinitely. A waiting command retries every
    /// [`DEFAULT_LOCK_POLL`]; when it gets the lock it re-reads what is
    /// applied, so replicas that start together migrate once and then all
    /// find nothing pending.
    pub fn with_lock_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// How often a waiting command retries the lock (default
    /// [`DEFAULT_LOCK_POLL`]).
    pub fn with_lock_poll(mut self, every: Duration) -> Self {
        self.lock_poll = every.max(Duration::from_millis(10));
        self
    }

    /// Track migrations in `table` instead (lowercase ASCII letters, digits
    /// and `_`, starting with a letter or `_`; at most 58 characters, so
    /// `<table>_lock` fits every dialect).
    pub fn with_table(mut self, table: impl Into<String>) -> Result<Self, MigrateError> {
        let table = table.into();
        if !valid_table(&table) {
            return Err(MigrateError::Config(format!(
                "invalid migrations table name {table:?}: use lowercase ASCII letters, digits \
                 and _ (at most 58 characters)"
            )));
        }
        self.table = table;
        Ok(self)
    }

    /// The migrations directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The tracking table (the lock table is `<table>_lock`).
    pub fn table(&self) -> &str {
        &self.table
    }

    /// The migrations in the directory, in run order.
    pub fn discover(&self) -> Result<Vec<Migration>, MigrateError> {
        let no_dir = |e: std::io::Error| MigrateError::NoDirectory {
            dir: self.dir.clone(),
            error: e.to_string(),
        };
        let entries = std::fs::read_dir(&self.dir).map_err(no_dir)?;
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.map_err(no_dir)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() && is_migration_name(&name) {
                found.push(Migration {
                    name,
                    path: entry.path(),
                });
            }
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(found)
    }

    /// Create a new migration directory, `<timestamp>_<id>_<name>`, with
    /// empty `up/` and `down/` (or a copy of `template/`, if it exists).
    /// `id` is the next number, zero-padded to 4 digits; the name is the
    /// words joined in snake case (`migration_by_sql_dir` if none). Needs no
    /// database. Returns the new directory.
    pub fn create(&self, words: &[String]) -> Result<PathBuf, MigrateError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| io_error("cannot create", &self.dir, e))?;
        let id = format!("{:04}", self.discover()?.len() + 1);
        let name = gen_next_migration_name(Utc::now(), &id, words);
        if !is_migration_name(&name) {
            return Err(MigrateError::Config(format!(
                "invalid migration name {name:?}: use ASCII letters, digits, _, - and ."
            )));
        }
        let path = self.dir.join(&name);
        if path.exists() {
            return Err(MigrateError::Config(format!(
                "{} already exists",
                path.display()
            )));
        }
        let template = self.dir.join(TEMPLATE_DIR);
        if template.is_dir() {
            copy_dir(&template, &path)?;
        }
        for direction in ["up", "down"] {
            let dir = path.join(direction);
            std::fs::create_dir_all(&dir).map_err(|e| io_error("cannot create", &dir, e))?;
        }
        Ok(path)
    }

    async fn session(&self) -> Result<Session, MigrateError> {
        let mut single = self.db.clone();
        single.pool_max = Some(1);
        let conn = service_engine_dialects::connect(&single)
            .await
            .map_err(|e| MigrateError::Database(e.message))?;
        let session = Session {
            conn,
            sql: Sql {
                client: self.db.client,
                table: self.table.clone(),
            },
        };
        if let Err(e) = session.ensure_tables().await {
            session.conn.close().await;
            return Err(e);
        }
        Ok(session)
    }

    /// Open a session, take the lock, run `work`, then release the lock
    /// and close the connection whatever happened.
    async fn locked<T>(
        &self,
        work: impl AsyncFnOnce(&Session) -> Result<T, MigrateError>,
    ) -> Result<T, MigrateError> {
        let session = self.session().await?;
        let result = match self.acquire(&session).await {
            Ok(()) => {
                let result = work(&session).await;
                let released = session.unlock().await;
                result.and_then(|value| released.map(|()| value))
            }
            Err(e) => Err(e),
        };
        session.conn.close().await;
        result
    }

    /// Take the lock, waiting up to the lock timeout for another process to
    /// release it.
    async fn acquire(&self, session: &Session) -> Result<(), MigrateError> {
        let started = Instant::now();
        let mut last_report: Option<Instant> = None;
        loop {
            if session.try_lock().await? {
                if last_report.is_some() {
                    tracing::info!(
                        waited_ms = started.elapsed().as_millis() as u64,
                        "migration lock acquired"
                    );
                }
                return Ok(());
            }
            let waited = started.elapsed();
            if self.lock_timeout.is_some_and(|limit| waited >= limit) {
                return Err(MigrateError::Locked {
                    table: self.table.clone(),
                    holder: session.holder().await,
                    waited,
                });
            }
            // say who we are waiting for, then every 10 seconds
            if last_report.is_none_or(|at| at.elapsed() >= Duration::from_secs(10)) {
                let holder = session.holder().await;
                tracing::info!(
                    table = %self.table,
                    locked_by = holder.as_ref().map(|h| h.locked_by.as_str()).unwrap_or("?"),
                    locked_at = holder.as_ref().map(|h| h.locked_at.as_str()).unwrap_or("?"),
                    waited_s = waited.as_secs(),
                    "waiting for the migration lock (another process is migrating)"
                );
                last_report = Some(Instant::now());
            }
            let pause = match self.lock_timeout {
                Some(limit) => self.lock_poll.min(limit.saturating_sub(waited)),
                None => self.lock_poll,
            };
            tokio::time::sleep(pause).await;
        }
    }

    fn list_from(&self, on_disk: &[Migration], completed: Vec<AppliedMigration>) -> MigrationList {
        let pending = on_disk
            .iter()
            .filter(|m| !completed.iter().any(|a| a.name == m.name))
            .map(|m| m.name.clone())
            .collect();
        let missing = completed
            .iter()
            .filter(|a| !on_disk.iter().any(|m| m.name == a.name))
            .map(|a| a.name.clone())
            .collect();
        MigrationList {
            completed,
            pending,
            missing,
            lock: None,
        }
    }

    /// Applied, pending and missing migrations.
    pub async fn list(&self) -> Result<MigrationList, MigrateError> {
        let on_disk = self.discover()?;
        let session = self.session().await?;
        let completed = session.applied().await;
        let lock = session.holder().await;
        session.conn.close().await;
        let mut list = self.list_from(&on_disk, completed?);
        list.lock = lock;
        Ok(list)
    }

    /// The number of pending migrations (0: up to date).
    pub async fn status(&self) -> Result<usize, MigrateError> {
        Ok(self.list().await?.pending.len())
    }

    /// The current state, refusing to go on if applied migrations are
    /// missing from the directory.
    async fn checked(
        &self,
        session: &Session,
    ) -> Result<(Vec<Migration>, MigrationList), MigrateError> {
        let on_disk = self.discover()?;
        let list = self.list_from(&on_disk, session.applied().await?);
        if !list.missing.is_empty() {
            return Err(MigrateError::Missing {
                table: self.table.clone(),
                dir: self.dir.clone(),
                names: list.missing,
            });
        }
        Ok((on_disk, list))
    }

    fn next_batch(list: &MigrationList) -> i64 {
        list.completed.iter().map(|m| m.batch).max().unwrap_or(0) + 1
    }

    async fn apply(
        &self,
        session: &Session,
        migration: &Migration,
        batch: i64,
    ) -> Result<(), MigrateError> {
        let record = format!(
            "insert into {} (name, batch, migration_time) values ('{}', {batch}, current_timestamp)",
            self.table, migration.name
        );
        session
            .run(&migration.name, true, &migration.up_files()?, &record)
            .await
    }

    async fn revert(&self, session: &Session, migration: &Migration) -> Result<(), MigrateError> {
        let record = format!(
            "delete from {} where name = '{}'",
            self.table, migration.name
        );
        session
            .run(&migration.name, false, &migration.down_files()?, &record)
            .await
    }

    /// Apply every pending migration, in order, as one new batch. Stops at
    /// the first failure (that migration is rolled back; the ones before it
    /// stay applied). Returns the names applied.
    pub async fn latest(&self) -> Result<Vec<String>, MigrateError> {
        self.locked(async |session: &Session| {
            let (on_disk, list) = self.checked(session).await?;
            let batch = Self::next_batch(&list);
            let mut applied = Vec::new();
            for migration in on_disk.iter().filter(|m| list.pending.contains(&m.name)) {
                self.apply(session, migration, batch).await?;
                applied.push(migration.name.clone());
            }
            Ok(applied)
        })
        .await
    }

    /// Apply one pending migration as a new batch: `name`, or the next one.
    /// Returns its name, or `None` when nothing is pending.
    pub async fn up(&self, name: Option<&str>) -> Result<Option<String>, MigrateError> {
        self.locked(async |session: &Session| {
            let (on_disk, list) = self.checked(session).await?;
            let target = match name {
                Some(name) if !list.pending.iter().any(|p| p == name) => {
                    return Err(MigrateError::Config(format!(
                        "{name} is not a pending migration"
                    )));
                }
                Some(name) => name.to_owned(),
                None => match list.pending.first() {
                    Some(first) => first.clone(),
                    None => return Ok(None),
                },
            };
            let migration = on_disk.iter().find(|m| m.name == target).expect("pending");
            self.apply(session, migration, Self::next_batch(&list))
                .await?;
            Ok(Some(target))
        })
        .await
    }

    /// Undo one applied migration: `name`, or the last one applied.
    /// Returns its name, or `None` when nothing is applied.
    pub async fn down(&self, name: Option<&str>) -> Result<Option<String>, MigrateError> {
        self.locked(async |session: &Session| {
            let (on_disk, list) = self.checked(session).await?;
            let target = match name {
                Some(name) if !list.completed.iter().any(|c| c.name == name) => {
                    return Err(MigrateError::Config(format!(
                        "{name} is not an applied migration"
                    )));
                }
                Some(name) => name.to_owned(),
                None => match list.completed.last() {
                    Some(last) => last.name.clone(),
                    None => return Ok(None),
                },
            };
            let migration = on_disk.iter().find(|m| m.name == target).expect("applied");
            self.revert(session, migration).await?;
            Ok(Some(target))
        })
        .await
    }

    /// Undo the last batch, newest migration first. Returns the names
    /// undone.
    pub async fn rollback(&self) -> Result<Vec<String>, MigrateError> {
        self.undo(false).await
    }

    /// Undo every applied migration, newest first. Returns the names undone.
    pub async fn rollback_all(&self) -> Result<Vec<String>, MigrateError> {
        self.undo(true).await
    }

    async fn undo(&self, all: bool) -> Result<Vec<String>, MigrateError> {
        self.locked(async |session: &Session| {
            let (on_disk, list) = self.checked(session).await?;
            let last = list.completed.iter().map(|m| m.batch).max();
            let mut undone = Vec::new();
            // completed is ordered by batch, then name: newest is last
            for applied in list
                .completed
                .iter()
                .rev()
                .filter(|m| all || Some(m.batch) == last)
            {
                let migration = on_disk
                    .iter()
                    .find(|m| m.name == applied.name)
                    .expect("checked");
                self.revert(session, migration).await?;
                undone.push(applied.name.clone());
            }
            Ok(undone)
        })
        .await
    }

    /// Clear the migration lock. Use only when no migration is running,
    /// e.g. after a process was killed mid-migration.
    pub async fn unlock(&self) -> Result<(), MigrateError> {
        let session = self.session().await?;
        let result = session.unlock().await;
        session.conn.close().await;
        result
    }
}

#[cfg(test)]
mod tests;
