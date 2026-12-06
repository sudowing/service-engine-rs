//! Migration helpers used by `service-engine-docker` (P-005, P-006):
//! `genNextMigrationName` and `modularMigration` with its helpers
//! (`src/utils.ts:1242-1326`).

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use service_engine_core::constants::{DEFAULT_MIGRATION_SCRIPT_NAME, REGEX_NON_DIGIT};
use service_engine_core::naming::snake_case;
use service_engine_core::value::date_to_iso_string;

/// `genNextMigrationName({ date, id, args })`:
/// `${YYYYMMDDHHMMSS}_${id}_${snakeCase(args.join("-") || "migration_by_sql_dir")}`.
/// The timestamp is the first 14 digits of `date.toISOString()`.
pub fn gen_next_migration_name(date: DateTime<Utc>, id: &str, args: &[String]) -> String {
    let iso = date_to_iso_string(date.timestamp_millis() as f64).unwrap_or_default();
    let digits = REGEX_NON_DIGIT.replace_all(&iso, "");
    let timestamp: String = digits.chars().take(14).collect();
    let name = if args.is_empty() {
        snake_case(DEFAULT_MIGRATION_SCRIPT_NAME)
    } else {
        snake_case(&args.join("-"))
    };
    [timestamp.as_str(), id, name.as_str()].join("_")
}

/// `surveyDirectory(dir)`: every file below `dir`, recursively, in
/// directory-listing order (libuv's `scandir` sorts names bytewise).
pub fn survey_directory(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut names: Vec<_> = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<_>>()?;
    names.sort();
    let mut files = Vec::new();
    for name in names {
        let path = dir.join(name);
        if path.is_dir() {
            files.extend(survey_directory(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

/// JS default sort order (UTF-16 code units).
fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// The sorted SQL files of one modular migration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModularMigration {
    /// files under `up` directories, sorted
    pub up: Vec<PathBuf>,
    /// files under `down` directories, sorted
    pub down: Vec<PathBuf>,
}

/// `reducerSqlContent`: a path with an `up` directory (either separator,
/// O30) goes to `up`, everything else to `down`.
pub fn reducer_sql_content(mut accum: ModularMigration, path: PathBuf) -> ModularMigration {
    let text = path.to_string_lossy();
    let is_up = ["/up/", "/up\\", "\\up/", "\\up\\"]
        .iter()
        .any(|needle| text.contains(needle));
    if is_up {
        accum.up.push(path);
    } else {
        accum.down.push(path);
    }
    accum
}

/// `gatherModularSQLContentByID(dir, id)`: the files under
/// `<dir>/sql/<id>`, split and each list sorted.
pub fn gather_modular_sql_content_by_id(dir: &Path, id: &str) -> io::Result<ModularMigration> {
    let root = PathBuf::from(format!("{}/sql/{id}", dir.to_string_lossy()));
    let mut source = survey_directory(&root)?
        .into_iter()
        .fold(ModularMigration::default(), reducer_sql_content);
    let sort = |v: &mut Vec<PathBuf>| {
        v.sort_by(|a, b| utf16_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    };
    sort(&mut source.up);
    sort(&mut source.down);
    Ok(source)
}

/// `processModularSQL(files)(knex)`: the SQL to run, one `knex.schema.raw`
/// per file in order (none: the migration is a no-op).
pub fn process_modular_sql(files: &[PathBuf]) -> io::Result<Vec<String>> {
    files.iter().map(std::fs::read_to_string).collect()
}

impl ModularMigration {
    /// `modularMigration(...).up(knex)`: run every `up` file, in order, on
    /// the database (`knex.schema.raw(file)` per file).
    pub async fn run_up(&self, db: &crate::DbConfig) -> Result<(), crate::IgniteError> {
        run_files(db, &self.up).await
    }

    /// `modularMigration(...).down(knex)`: run every `down` file, in order.
    pub async fn run_down(&self, db: &crate::DbConfig) -> Result<(), crate::IgniteError> {
        run_files(db, &self.down).await
    }
}

/// The statements knex sends to open and close a migration's transaction
/// (`None` for Oracle, where knex drives the transaction through the
/// driver's autocommit flag and DDL commits implicitly anyway).
fn transaction_statements(client: crate::Client) -> Option<[&'static str; 3]> {
    use crate::Client;
    match client {
        Client::Oracledb => None,
        Client::Mssql => Some([
            "BEGIN TRANSACTION",
            "COMMIT TRANSACTION",
            "ROLLBACK TRANSACTION",
        ]),
        _ => Some(["BEGIN", "COMMIT", "ROLLBACK"]),
    }
}

/// Run the files in order the way the knex migrator runs a migration: in
/// one transaction (on one connection), rolled back when a file fails.
async fn run_files(db: &crate::DbConfig, files: &[PathBuf]) -> Result<(), crate::IgniteError> {
    if files.is_empty() {
        return Ok(());
    }
    let sql = process_modular_sql(files).map_err(|e| crate::IgniteError::Config(e.to_string()))?;
    let mut single = db.clone();
    single.pool_max = Some(1);
    let connection = service_engine_dialects::connect(&single)
        .await
        .map_err(|e| crate::IgniteError::Database(e.message))?;
    let transaction = transaction_statements(db.client);
    let mut result = match transaction {
        Some([begin, _, _]) => connection
            .raw(begin)
            .await
            .map(|_| ())
            .map_err(|e| crate::IgniteError::Database(e.message)),
        None => Ok(()),
    };
    if result.is_ok() {
        for text in sql {
            if let Err(e) = connection.raw(&text).await {
                result = Err(crate::IgniteError::Database(e.message));
                break;
            }
        }
        if let Some([_, commit, rollback]) = transaction {
            let end = if result.is_ok() { commit } else { rollback };
            let ended = connection.raw(end).await;
            if result.is_ok()
                && let Err(e) = ended
            {
                result = Err(crate::IgniteError::Database(e.message));
            }
        }
    }
    connection.close().await;
    result
}

/// `modularMigration(dirname, filename)`: the migration id is the second
/// `_`-separated part of `filename` after removing the first occurrence of
/// `dirname`.
pub fn modular_migration(dirname: &Path, filename: &str) -> io::Result<ModularMigration> {
    let dir = dirname.to_string_lossy();
    let relative = filename.replacen(dir.as_ref(), "", 1);
    // `[dirname, "sql", undefined].join("/")`: no id surveys `sql/` itself
    let id = relative.split('_').nth(1).unwrap_or("");
    gather_modular_sql_content_by_id(dirname, id)
}

#[cfg(test)]
mod tests;
