//! The Node README's configuration examples in Rust: page limit, gRPC port,
//! permissions, middleware, complex resources and redacted fields on a
//! Postgres database. REST and GraphQL listen on :8080, gRPC on :50051.
//!
//! ```sh
//! DATABASE_HOST=localhost DATABASE_PASSWORD=secret cargo run -p example-basic
//! ```
//!
//! The resource names are the README's (`public_accounts`,
//! `cms_providers`, ...); point it at a database with those objects, or
//! change them to your own `<schema>_<name>` resources.

use indexmap::IndexMap;
use serde_json::json;
use service_engine::{
    Client, ComplexResourceConfig, ConnectionConfig, DbConfig, IgniteError, IgniteOptions, JsValue,
    Metadata, MigrationsConfig, SslConfig, ignite, init_post_processing, permit, search_middleware,
};

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| fallback.to_owned())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // service-engine logs through `tracing`: print its events. For the Node
    // package's bunyan JSON lines instead, set `options.log_format =
    // LogFormat::Bunyan`.
    tracing_subscriber::fmt().init();

    // the knex config (`initPostProcessing` matters for mysql in Node only)
    let db = init_post_processing(DbConfig {
        client: Client::Pg,
        connection: ConnectionConfig::Network {
            host: env("DATABASE_HOST", "localhost"),
            port: env("DATABASE_PORT", "5432").parse()?,
            user: env("DATABASE_USER", "postgres"),
            password: env("DATABASE_PASSWORD", "secret"),
            database: env("DATABASE_NAME", "postgres"),
            // DATABASE_SSL=1 → TLS with certificate verification
            ssl: (env("DATABASE_SSL", "") == "1").then(SslConfig::default),
        },
        migrations: Some(MigrationsConfig {
            table_name: Some("knex_migrations".into()),
        }),
        pool_max: None,
        use_null_as_default: false,
    });

    let metadata = Metadata::new()
        .with("appShortName", "sample-app-name")
        .with("title", "Sample App")
        .with("description", "Sample App built with service-engine")
        .with("termsOfService", "http://example.com/terms")
        .with("name", "Sample")
        .with("email", "sample@example.com")
        .with("url", "http://example.com")
        .with("servers", json!(["http://localhost:8080"]));

    let mut options = IgniteOptions::new(db, metadata);

    // README "Default & Max Page Limit" and "gRPC Service Port"
    options.pagination_limit = Some(250_i64.into());
    options.grpc_port = Some(50051_u16.into());

    // README "Permissions"
    options.system_permissions = Some(permit().none());
    options.resource_permissions = IndexMap::from([
        (
            "public_some_table".to_owned(),
            permit().create().read().update().delete(),
        ),
        ("some_schema_some_view_name".to_owned(), permit().read()),
        ("some_schema_some_mat_view".to_owned(), permit().read()),
    ]);

    // README "Middleware" and "Redacted Fields": derive partition keys
    options.resource_search_middleware = IndexMap::from([
        (
            "public_accounts".to_owned(),
            search_middleware(|mut query| {
                let key = match query.get("email") {
                    Some(JsValue::String(email)) if !email.is_empty() => {
                        JsValue::String(email.to_lowercase().chars().take(1).collect())
                    }
                    _ => JsValue::Null,
                };
                query.insert("partition_key".to_owned(), key);
                query
            }),
        ),
        (
            "public_people".to_owned(),
            search_middleware(|mut query| {
                let key = match query.get("last_name") {
                    Some(JsValue::String(name)) if !name.is_empty() => {
                        JsValue::String(name.to_lowercase().chars().take(3).collect())
                    }
                    _ => JsValue::Null,
                };
                query.insert("partition_key".to_owned(), key);
                query
            }),
        ),
    ]);
    options.redacted_fields = IndexMap::from([(
        "public_people".to_owned(),
        vec![
            "this".into(),
            "that".into(),
            "the_other".into(),
            "partition_key".into(),
        ],
    )]);

    // README "Complex Resources (subqueries)"
    options.complex_resources = vec![
        ComplexResourceConfig {
            top_resource_name: "cms_providers".into(),
            sub_resource_name: "cms_providers".into(),
            calculated_fields: IndexMap::from([(
                "address_city".to_owned(),
                "LOWER(address_city)".to_owned(),
            )]),
            group_by: None,
        },
        ComplexResourceConfig {
            top_resource_name: "public_i001_city_state_entity_provider_n".into(),
            sub_resource_name: "cms_providers".into(),
            calculated_fields: IndexMap::from([("n".to_owned(), "count(npi)".to_owned())]),
            group_by: Some(vec![
                "address_city".into(),
                "address_state".into(),
                "entity_type".into(),
                "provider_type".into(),
            ]),
        },
    ];

    // `const { App, logger, grpcService } = await ignite({ ... })`; startup
    // failures are a `StartupError` with a code and detail
    let ignited = match ignite(options).await {
        Ok(ignited) => ignited,
        Err(IgniteError::Startup(e)) => {
            eprintln!(
                "startup failed: {} ({}) {}",
                e.code.as_str(),
                e.message,
                e.detail
            );
            std::process::exit(1);
        }
        Err(e) => return Err(e.into()),
    };
    println!(
        "REST on :8080, GraphQL at {}, gRPC service {} on {}",
        ignited.apollo_server.graphql_path, ignited.app_short_name, ignited.grpc_service.local_addr
    );
    // `App.listen(8080)`
    ignited.listen(8080).await?;
    Ok(())
}
