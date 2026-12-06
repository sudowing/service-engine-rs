//! TLS against the parity databases (`#[ignore]`d like the other live
//! tests). Each test asks the server whether its own session is encrypted.
//!
//! The parity Postgres has TLS off by default. Turn it on with Debian's
//! snakeoil certificate first:
//!
//! ```sh
//! container exec se-pg psql -U postgres -c "alter system set ssl_cert_file = '/etc/ssl/certs/ssl-cert-snakeoil.pem'" \
//!   -c "alter system set ssl_key_file = '/etc/ssl/private/ssl-cert-snakeoil.key'" \
//!   -c "alter system set ssl = on" -c "select pg_reload_conf()"
//! ```
//!
//! MySQL 8.4 and SQL Server 2022 have TLS on with self-signed certificates.
//! None of the three certificates chains to a public root, so verification
//! is off (`rejectUnauthorized: false` / `trustServerCertificate: true`);
//! verification itself is covered by `postgres::tls_tests`.

use service_engine_core::config::{Client, ConnectionConfig, DbConfig, SslConfig};
use service_engine_core::value::JsValue;

fn network(client: Client, port: u16, user: &str, password: &str, database: &str) -> DbConfig {
    DbConfig {
        client,
        connection: ConnectionConfig::Network {
            host: "localhost".into(),
            port,
            user: user.into(),
            password: password.into(),
            database: database.into(),
            ssl: Some(SslConfig::no_verify()),
        },
        migrations: None,
        pool_max: Some(1),
        use_null_as_default: false,
    }
}

async fn first_value(config: &DbConfig, sql: &str) -> JsValue {
    let connection = super::connect(config).await.expect("connects");
    let rows = connection.raw(sql).await.expect("query runs");
    connection.close().await;
    rows[0].values().next().cloned().expect("one column")
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "needs the parity Postgres with ssl = on"]
async fn postgres_session_is_encrypted() {
    let config = network(Client::Pg, 15432, "postgres", "sepass", "se_parity");
    let ssl = first_value(
        &config,
        "select ssl from pg_stat_ssl where pid = pg_backend_pid()",
    )
    .await;
    assert_eq!(ssl, JsValue::Bool(true));
}

#[cfg(feature = "mysql")]
#[tokio::test]
#[ignore = "needs the parity MySQL"]
async fn mysql_session_is_encrypted() {
    let config = network(Client::Mysql2, 13306, "parity", "sepass", "se_parity");
    let cipher = first_value(&config, "select variable_value from performance_schema.session_status where variable_name = 'Ssl_cipher'").await;
    assert!(
        matches!(&cipher, JsValue::String(c) if !c.is_empty()),
        "{cipher:?}"
    );
}

#[cfg(feature = "mysql")]
#[tokio::test]
#[ignore = "needs the parity MySQL"]
async fn mysql_without_ssl_is_not_encrypted() {
    let mut config = network(Client::Mysql2, 13306, "parity", "sepass", "se_parity");
    if let ConnectionConfig::Network { ssl, .. } = &mut config.connection {
        *ssl = None;
    }
    let cipher = first_value(&config, "select variable_value from performance_schema.session_status where variable_name = 'Ssl_cipher'").await;
    assert_eq!(cipher, JsValue::String(String::new()));
}

#[cfg(feature = "mssql")]
#[tokio::test]
#[ignore = "needs the parity SQL Server"]
async fn mssql_session_is_encrypted() {
    let config = DbConfig {
        client: Client::Mssql,
        connection: ConnectionConfig::Mssql {
            server: "localhost".into(),
            port: 11433,
            user: "sa".into(),
            password: "Se_Pass_2026!".into(),
            database: "se_parity".into(),
            encrypt: true,
            trust_server_certificate: true,
        },
        migrations: None,
        pool_max: Some(1),
        use_null_as_default: false,
    };
    let encrypted = first_value(
        &config,
        "select encrypt_option from sys.dm_exec_connections where session_id = @@SPID",
    )
    .await;
    assert_eq!(encrypted, JsValue::String("TRUE".into()));
}
