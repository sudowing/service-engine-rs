//! The parity harness target: boots the Rust implementation against a
//! parity database with the reference configuration
//! (`parity/lib/app-config.mjs`, `parity/README.md` "The target app").
//!
//! ```sh
//! APP_VERSION=0.0.0-parity TZ=UTC \
//!   cargo run --example parity_target -- <dialect> [rest-port] [grpc-port]
//! node parity/bin/parity.mjs compare --dialect <dialect> \
//!   --target http://127.0.0.1:18081 --grpc 127.0.0.1:15052
//! ```
//!
//! Prints `PARITY_READY rest=<port>` on stderr once listening; bunyan logs
//! go to stdout.

use std::path::PathBuf;

use indexmap::IndexMap;
use service_engine::setup::{build_http_app, prepare_service, start_grpc};
use service_engine::{
    Client, ComplexResourceConfig, ConnectionConfig, DbConfig, IgniteOptions, JsValue, LogFormat,
    Metadata, MigrationsConfig, NumberLike, permit, search_middleware,
};

fn prefix(dialect: &str) -> &'static str {
    match dialect {
        "sqlite3" => "_",
        "pg" | "redshift" => "public_",
        "mysql2" => "se_parity_",
        "mssql" => "dbo_",
        "oracledb" => "PARITY_",
        other => panic!("unknown dialect {other}"),
    }
}

fn db_config(dialect: &str) -> DbConfig {
    let host = "127.0.0.1".to_owned();
    let network = |port, user: &str, password: &str, database: &str| ConnectionConfig::Network {
        host: host.clone(),
        port,
        user: user.into(),
        password: password.into(),
        database: database.into(),
        ssl: None,
    };
    let (client, connection) = match dialect {
        "sqlite3" => {
            let file =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../parity/.work/parity.sqlite3");
            (
                Client::Sqlite3,
                ConnectionConfig::Sqlite {
                    filename: file.to_string_lossy().into_owned(),
                },
            )
        }
        "pg" => (
            Client::Pg,
            network(15432, "postgres", "sepass", "se_parity"),
        ),
        "redshift" => (
            Client::Redshift,
            network(15432, "postgres", "sepass", "se_parity_redshift"),
        ),
        "mysql2" => (
            Client::Mysql2,
            network(13306, "parity", "sepass", "se_parity"),
        ),
        "mssql" => (
            Client::Mssql,
            ConnectionConfig::Mssql {
                server: host.clone(),
                port: 11433,
                user: "sa".into(),
                password: "Se_Pass_2026!".into(),
                database: "se_parity".into(),
                encrypt: false,
                trust_server_certificate: true,
            },
        ),
        "oracledb" => (
            Client::Oracledb,
            ConnectionConfig::Oracle {
                connect_string: format!("{host}:11521/FREEPDB1"),
                user: "parity".into(),
                password: "sepass".into(),
            },
        ),
        other => panic!("unknown dialect {other}"),
    };
    DbConfig {
        client,
        connection,
        migrations: Some(MigrationsConfig {
            table_name: Some("knex_migrations".into()),
        }),
        pool_max: None,
        use_null_as_default: dialect == "sqlite3",
    }
}

fn options(dialect: &str) -> IgniteOptions {
    let p = prefix(dialect);
    let rn = |name: &str| format!("{p}{name}");
    let col = |name: &str| {
        if dialect == "oracledb" {
            format!("\"{name}\"")
        } else {
            name.to_owned()
        }
    };
    let metadata = Metadata::new()
        .with("appShortName", "parity-app")
        .with("title", "Parity App")
        .with("description", "service-engine parity reference app")
        .with("termsOfService", "http://example.com/terms")
        .with("name", "Parity")
        .with("email", "parity@example.com")
        .with("url", "http://example.com")
        .with("servers", serde_json::json!(["http://localhost:18080"]));
    let mut options = IgniteOptions::new(db_config(dialect), metadata);
    // the Node reference app logs bunyan lines
    options.log_format = LogFormat::Bunyan;
    options.pagination_limit = Some(NumberLike::Number(100.0));
    options
        .resource_permissions
        .insert(rn("ro_items"), permit().read());
    options
        .resource_permissions
        .insert(rn("hidden_items"), permit().none());
    options
        .redacted_fields
        .insert(rn("users"), vec!["secret".into()]);
    options.resource_search_middleware.insert(
        rn("posts"),
        search_middleware(|mut payload| {
            if payload.get("title") == Some(&JsValue::from("magic")) {
                payload.insert("title".into(), JsValue::from("p1"));
            }
            payload
        }),
    );
    options.complex_resources = vec![
        ComplexResourceConfig {
            top_resource_name: rn("i001_post_counts"),
            sub_resource_name: rn("posts"),
            calculated_fields: IndexMap::from([("n".to_owned(), format!("count({})", col("id")))]),
            group_by: Some(vec!["user_id".into()]),
        },
        ComplexResourceConfig {
            top_resource_name: rn("posts"),
            sub_resource_name: rn("posts"),
            calculated_fields: IndexMap::from([(
                "title".to_owned(),
                format!("LOWER({})", col("title")),
            )]),
            group_by: None,
        },
        ComplexResourceConfig {
            top_resource_name: rn("ro_items"),
            sub_resource_name: rn("hidden_items"),
            calculated_fields: IndexMap::new(),
            group_by: None,
        },
    ];
    options
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dialect = args
        .next()
        .ok_or("usage: parity_target <dialect> [rest-port]")?;
    let port: u16 = args.next().map_or(Ok(18081), |p| p.parse())?;
    let grpc_port: u16 = args.next().map_or(Ok(15052), |p| p.parse())?;
    let mut options = options(&dialect);
    options.grpc_port = Some(NumberLike::Number(f64::from(grpc_port)));
    let prepared = prepare_service(options).await?;
    let app = build_http_app(&prepared)?;
    let _grpc = start_grpc(&prepared).await?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("PARITY_READY rest={port} grpc={grpc_port}");
    axum::serve(listener, app).await?;
    Ok(())
}
