//! `service-engine migrate <command>`: the migrator of
//! [`service_engine::migrate`] on the command line.
//!
//! The database comes from the same environment variables as the
//! `service-engine-docker` image (`DB_CLIENT`, `DB_HOST`, ...); run
//! `service-engine --help` for the list.

use std::process::ExitCode;
use std::time::Duration;

use service_engine::migrate::{DEFAULT_LOCK_TIMEOUT, DEFAULT_TABLE, MigrateError, Migrator};
use service_engine::{Client, ConnectionConfig, DbConfig, MigrationsConfig, SslConfig};

const USAGE: &str = "\
service-engine: database migrations kept as .sql files

USAGE:
    service-engine migrate <COMMAND> [ARGS] [--dir DIR] [--table NAME] [--lock-timeout SECS]

COMMANDS:
    create <words...>   new migration directory <timestamp>_<id>_<words> with up/ and down/
                        (copies <dir>/template/ if it exists; needs no database)
    latest              apply every pending migration, as one batch
    up [NAME]           apply the next pending migration (or NAME)
    down [NAME]         undo the last applied migration (or NAME)
    rollback            undo the last batch
    rollback-all        undo every applied migration
    list                show applied, pending and missing migrations, and who holds the lock
    status              exit 0 when up to date, 1 when migrations are pending
    unlock              clear a lock left by a killed process

OPTIONS:
    --dir DIR           migrations directory (default: $MIGRATIONS_DIR, else ./migrations)
    --table NAME        tracking table (default: $DB_MIGRATIONS_TABLE, else migrations)
    --lock-timeout SECS how long to wait while another process holds the migration lock
                        (default: $MIGRATIONS_LOCK_TIMEOUT, else 60; 0 waits indefinitely)
    -h, --help          show this help

ENVIRONMENT (the same names as the service-engine-docker image):
    DB_CLIENT           pg | redshift | mysql2 | mysql | mssql | sqlite3 | oracledb
                        (also: postgres, postgresql, tedious, sqlite, oracle)
    DB_HOST             default 127.0.0.1
    DB_PORT             default: the client's standard port
    DB_USER, DB_PASSWORD, DB_DATABASE
    DB_FILENAME         sqlite3: the database file
    DB_SSL              pg / redshift / mysql: true to use TLS, verifying the server
                        certificate (DB_SSL_REJECT_UNAUTHORIZED=false: encrypt only)
    DB_ENCRYPT          mssql: default true
    DB_TRUST_SERVER_CERTIFICATE
                        mssql: default false
    DB_CONNECT_STRING   oracledb: default <host>:<port>/<database>
";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn env_flag(name: &str, default: bool) -> bool {
    match env(name).as_deref() {
        Some("true" | "1" | "yes") => true,
        Some("false" | "0" | "no") => false,
        _ => default,
    }
}

fn client() -> Result<Client, String> {
    let name = env("DB_CLIENT").ok_or("DB_CLIENT is not set (see --help)")?;
    let name = match name.as_str() {
        "postgres" | "postgresql" => "pg",
        "tedious" => "mssql",
        "sqlite" => "sqlite3",
        "oracle" => "oracledb",
        other => other,
    };
    Client::from_knex_name(name)
}

/// The database configuration from the environment.
fn db_config(table: &str) -> Result<DbConfig, String> {
    let client = client()?;
    let default_port = match client {
        Client::Pg => 5432,
        Client::Redshift => 5439,
        Client::Mysql | Client::Mysql2 => 3306,
        Client::Mssql => 1433,
        Client::Oracledb => 1521,
        Client::Sqlite3 => 0,
    };
    let host = env("DB_HOST").unwrap_or_else(|| "127.0.0.1".into());
    let port = match env("DB_PORT") {
        Some(p) => p
            .parse::<u16>()
            .map_err(|_| format!("DB_PORT {p:?} is not a port"))?,
        None => default_port,
    };
    let user = env("DB_USER").unwrap_or_default();
    let password = env("DB_PASSWORD").unwrap_or_default();
    let database = env("DB_DATABASE").unwrap_or_default();
    let connection = match client {
        Client::Sqlite3 => ConnectionConfig::Sqlite {
            filename: env("DB_FILENAME").ok_or("DB_FILENAME is not set (sqlite3)")?,
        },
        Client::Mssql => ConnectionConfig::Mssql {
            server: host,
            port,
            user,
            password,
            database,
            encrypt: env_flag("DB_ENCRYPT", true),
            trust_server_certificate: env_flag("DB_TRUST_SERVER_CERTIFICATE", false),
        },
        Client::Oracledb => ConnectionConfig::Oracle {
            connect_string: env("DB_CONNECT_STRING")
                .unwrap_or_else(|| format!("{host}:{port}/{database}")),
            user,
            password,
        },
        _ => ConnectionConfig::Network {
            host,
            port,
            user,
            password,
            database,
            ssl: env_flag("DB_SSL", false).then(|| SslConfig {
                reject_unauthorized: env_flag("DB_SSL_REJECT_UNAUTHORIZED", true),
                ..SslConfig::default()
            }),
        },
    };
    Ok(DbConfig {
        client,
        connection,
        migrations: Some(MigrationsConfig {
            table_name: Some(table.to_owned()),
        }),
        pool_max: Some(1),
        use_null_as_default: client == Client::Sqlite3,
    })
}

struct Args {
    command: String,
    rest: Vec<String>,
    dir: String,
    table: String,
    lock_timeout: Option<Duration>,
}

/// Seconds; `0` waits indefinitely.
fn lock_timeout(value: &str) -> Result<Option<Duration>, String> {
    match value.trim().parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(secs) => Ok(Some(Duration::from_secs(secs))),
        Err(_) => Err(format!(
            "lock timeout {value:?} is not a number of seconds (0 waits indefinitely)"
        )),
    }
}

fn parse(args: Vec<String>) -> Result<Option<Args>, String> {
    let mut dir = env("MIGRATIONS_DIR").unwrap_or_else(|| "migrations".into());
    let mut table = env("DB_MIGRATIONS_TABLE").unwrap_or_else(|| DEFAULT_TABLE.into());
    let mut timeout = match env("MIGRATIONS_LOCK_TIMEOUT") {
        Some(v) => lock_timeout(&v).map_err(|e| format!("MIGRATIONS_LOCK_TIMEOUT: {e}"))?,
        None => Some(DEFAULT_LOCK_TIMEOUT),
    };
    let mut positional = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--dir" => dir = iter.next().ok_or("--dir needs a value")?,
            "--table" => table = iter.next().ok_or("--table needs a value")?,
            "--lock-timeout" => {
                timeout = lock_timeout(&iter.next().ok_or("--lock-timeout needs a value")?)?
            }
            _ if arg.starts_with("--lock-timeout=") => {
                timeout = lock_timeout(&arg["--lock-timeout=".len()..])?
            }
            _ if arg.starts_with("--dir=") => dir = arg["--dir=".len()..].to_owned(),
            _ if arg.starts_with("--table=") => table = arg["--table=".len()..].to_owned(),
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}")),
            _ => positional.push(arg),
        }
    }
    let mut positional = positional.into_iter();
    match positional.next().as_deref() {
        Some("migrate") => {}
        None => return Ok(None),
        Some(other) => return Err(format!("unknown command {other:?} (expected `migrate`)")),
    }
    let command = positional.next().ok_or("missing migrate command")?;
    Ok(Some(Args {
        command,
        rest: positional.collect(),
        dir,
        table,
        lock_timeout: timeout,
    }))
}

fn one_name(rest: &[String]) -> Result<Option<&str>, String> {
    match rest {
        [] => Ok(None),
        [name] => Ok(Some(name.as_str())),
        _ => Err("expected at most one migration name".into()),
    }
}

fn print_names(done: &str, nothing: &str, names: &[String]) {
    if names.is_empty() {
        println!("{nothing}");
    }
    for name in names {
        println!("{done}: {name}");
    }
}

async fn run(args: Args) -> Result<ExitCode, String> {
    let err = |e: MigrateError| e.to_string();
    if args.command == "create" {
        // needs no database: any client will do for the configuration
        let db = DbConfig {
            client: Client::Sqlite3,
            connection: ConnectionConfig::Sqlite {
                filename: String::new(),
            },
            migrations: None,
            pool_max: None,
            use_null_as_default: true,
        };
        let migrator = Migrator::new(&db, &args.dir)
            .and_then(|m| m.with_table(&args.table))
            .map_err(err)?;
        let path = migrator.create(&args.rest).map_err(err)?;
        println!("created {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    let db = db_config(&args.table)?;
    let migrator = Migrator::new(&db, &args.dir)
        .map_err(err)?
        .with_lock_timeout(args.lock_timeout);
    if matches!(
        args.command.as_str(),
        "latest" | "up" | "down" | "rollback" | "rollback-all"
    ) && let Ok(list) = migrator.list().await
        && let Some(lock) = list.lock
    {
        let limit = match args.lock_timeout {
            Some(t) => format!("up to {}s", t.as_secs()),
            None => "indefinitely".into(),
        };
        eprintln!(
            "waiting {limit} for the migration lock, held by {} since {}",
            lock.locked_by, lock.locked_at
        );
    }
    match args.command.as_str() {
        "latest" => print_names(
            "applied",
            "nothing to apply",
            &migrator.latest().await.map_err(err)?,
        ),
        "up" => match migrator.up(one_name(&args.rest)?).await.map_err(err)? {
            Some(name) => println!("applied: {name}"),
            None => println!("nothing to apply"),
        },
        "down" => match migrator.down(one_name(&args.rest)?).await.map_err(err)? {
            Some(name) => println!("reverted: {name}"),
            None => println!("nothing to revert"),
        },
        "rollback" => print_names(
            "reverted",
            "nothing to revert",
            &migrator.rollback().await.map_err(err)?,
        ),
        "rollback-all" => print_names(
            "reverted",
            "nothing to revert",
            &migrator.rollback_all().await.map_err(err)?,
        ),
        "list" => {
            let list = migrator.list().await.map_err(err)?;
            println!("completed ({}):", list.completed.len());
            for m in &list.completed {
                println!("  [batch {}] {}", m.batch, m.name);
            }
            println!("pending ({}):", list.pending.len());
            for name in &list.pending {
                println!("  {name}");
            }
            if let Some(lock) = &list.lock {
                println!(
                    "locked by {} since {} (a migration is running, or that process died: \
                     see `migrate unlock`)",
                    lock.locked_by, lock.locked_at
                );
            }
            if !list.missing.is_empty() {
                println!("missing from {} ({}):", args.dir, list.missing.len());
                for name in &list.missing {
                    println!("  {name}");
                }
            }
        }
        "status" => {
            let pending = migrator.status().await.map_err(err)?;
            if pending == 0 {
                println!("up to date");
            } else {
                println!("{pending} pending migration(s)");
                return Ok(ExitCode::FAILURE);
            }
        }
        "unlock" => {
            migrator.unlock().await.map_err(err)?;
            println!("unlocked");
        }
        other => return Err(format!("unknown migrate command {other:?} (see --help)")),
    }
    Ok(ExitCode::SUCCESS)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1).collect()) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match run(args).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
