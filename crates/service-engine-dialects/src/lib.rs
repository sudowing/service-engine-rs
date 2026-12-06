//! Dialects (`src/dialects/*.ts`) and drivers (knex + JS drivers).
//!
//! - one module per dialect: survey/version SQL verbatim (P-220..P-224) and
//!   the Joi/GraphQL/proto type maps (P-225)
//! - [`knex`] — a knex-compatible SQL compiler. Parity requires the exact SQL
//!   text knex produces (`x-sql`, debug output, logs), which a generic query
//!   builder cannot give us on all six dialects
//! - [`drivers`] — sqlx (pg, redshift, mysql, sqlite), tiberius (mssql),
//!   oracle (oracledb); each maps rows to `JsValue` the way the JS driver does
//!   (P-154)

use std::sync::Arc;

use service_engine_core::config::{Client, DbConfig};
use service_engine_core::dialect::{Connection, Dialect, DriverError};

pub mod drivers;
pub mod knex;
pub mod mssql;
pub mod mysql;
pub mod oracle;
pub mod postgres;
pub mod redshift;
pub mod sqlite;

#[cfg(test)]
mod test_support;

/// `getDatabaseResources`: the dialect for a knex client name (P-018).
pub fn dialect_for(client: Client, options: knex::KnexOptions) -> Arc<dyn Dialect> {
    match client {
        Client::Pg => Arc::new(postgres::PostgresDialect { options }),
        Client::Redshift => Arc::new(redshift::RedshiftDialect { options }),
        Client::Sqlite3 => Arc::new(sqlite::SqliteDialect { options }),
        Client::Mysql | Client::Mysql2 => Arc::new(mysql::MysqlDialect { client, options }),
        Client::Mssql => Arc::new(mssql::MssqlDialect { options }),
        Client::Oracledb => Arc::new(oracle::OracleDialect { options }),
    }
}

/// The dialect for a database config.
pub fn dialect_for_config(config: &DbConfig) -> Arc<dyn Dialect> {
    dialect_for(
        config.client,
        knex::KnexOptions {
            use_null_as_default: config.use_null_as_default,
        },
    )
}

/// Open a connection pool for a config (knex(config)).
pub async fn connect(config: &DbConfig) -> Result<Arc<dyn Connection>, DriverError> {
    drivers::connect(config).await
}
