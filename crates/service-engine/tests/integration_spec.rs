//! `src/tests/integration.spec.ts`: `ignite()` against a seeded database,
//! exercising REST, GraphQL and gRPC end to end, in the spec's order (the
//! cases share state).
//!
//! sqlite3 always runs. Other dialects run when listed in
//! `SE_TEST_DIALECTS` (comma separated, or `all`), against the containers
//! of service-engine's `scripts/test-databases.mjs`; each connection can be
//! overridden with `SE_TEST_<DIALECT>_{HOST,PORT,USER,PASSWORD,DATABASE}`.
//! Oracle needs Instant Client (`DYLD_LIBRARY_PATH`).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use bytes::Bytes;
use http::Request;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{Value, json};
use service_engine::{
    Client, ComplexResourceConfig, ConnectionConfig, DbConfig, HOSTNAME, IgniteOptions, Ignited,
    JsValue, Metadata, MigrationsConfig, NumberLike, ignite, init_post_processing, permit,
    search_middleware,
};
use service_engine_grpc::RawCodec;
use service_engine_grpc::structs::{encode_object, to_object};
use tower::ServiceExt as _;

const ALL: [&str; 6] = ["sqlite3", "pg", "redshift", "mysql2", "mssql", "oracledb"];

fn env(dialect: &str, key: &str, fallback: &str) -> String {
    std::env::var(format!("SE_TEST_{}_{key}", dialect.to_uppercase()))
        .unwrap_or_else(|_| fallback.to_owned())
}

fn connection(dialect: &str, sqlite_file: &str) -> DbConfig {
    let net = |port: &str, user: &str, password: &str, database: &str| {
        (
            env(dialect, "HOST", "127.0.0.1"),
            env(dialect, "PORT", port).parse::<u16>().unwrap(),
            env(dialect, "USER", user),
            env(dialect, "PASSWORD", password),
            env(dialect, "DATABASE", database),
        )
    };
    let network =
        |(host, port, user, password, database): (String, u16, String, String, String)| {
            ConnectionConfig::Network {
                host,
                port,
                user,
                password,
                database,
                ssl: None,
            }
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
            network(net("15432", "postgres", "sepass", "se_test")),
        ),
        "redshift" => (
            Client::Redshift,
            network(net("15432", "postgres", "sepass", "se_redshift")),
        ),
        "mysql2" => (
            Client::Mysql2,
            network(net("13306", "root", "sepass", "se")),
        ),
        "mssql" => {
            let (server, port, user, password, database) =
                net("11433", "sa", "Se_Pass_2026!", "se");
            (
                Client::Mssql,
                ConnectionConfig::Mssql {
                    server,
                    port,
                    user,
                    password,
                    database,
                    encrypt: false,
                    trust_server_certificate: true,
                },
            )
        }
        _ => {
            let (host, port, user, password, database) = net("11521", "se", "sepass", "FREEPDB1");
            (
                Client::Oracledb,
                ConnectionConfig::Oracle {
                    connect_string: format!("{host}:{port}/{database}"),
                    user,
                    password,
                },
            )
        }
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

fn resource_prefix(dialect: &str) -> &'static str {
    match dialect {
        "sqlite3" => "_",
        "pg" | "redshift" => "public_",
        "mysql2" => "se_",
        "mssql" => "dbo_",
        _ => "SE_",
    }
}

fn operation_prefix(dialect: &str) -> &'static str {
    match dialect {
        "sqlite3" => "",
        "pg" | "redshift" => "Public",
        "mysql2" | "oracledb" => "Se",
        _ => "Dbo",
    }
}

/// `fixtures/seed.ts`: the same schema & data, as the DDL knex 3 generates.
async fn seed(db: &DbConfig, dialect: &str) {
    let conn = service_engine_dialects::connect(db).await.unwrap();
    let q = |name: &str| match dialect {
        "sqlite3" | "mysql2" => format!("`{name}`"),
        "mssql" => format!("[{name}]"),
        _ => format!("\"{name}\""),
    };
    if dialect == "oracledb" {
        conn.raw("BEGIN EXECUTE IMMEDIATE 'DROP VIEW \"i001_post_counts\"'; EXCEPTION WHEN OTHERS THEN NULL; END;").await.unwrap();
        for t in ["docs", "places", "ro_items", "logs", "posts", "users"] {
            conn.raw(&format!("BEGIN EXECUTE IMMEDIATE 'DROP TABLE \"{t}\"'; EXCEPTION WHEN OTHERS THEN NULL; END;")).await.unwrap();
        }
    } else {
        conn.raw(&format!("drop view if exists {}", q("i001_post_counts")))
            .await
            .unwrap();
        for t in ["docs", "places", "ro_items", "logs", "posts", "users"] {
            conn.raw(&format!("drop table if exists {}", q(t)))
                .await
                .unwrap();
        }
    }
    let ddl: Vec<&str> = match dialect {
        "sqlite3" => vec![
            "create table `users` (`id` integer, `handle` varchar(50) not null, `email` varchar(100), `score` float, `active` boolean, `secret` varchar(20), primary key (`id`))",
            "create table `posts` (`id` integer, `user_id` integer, `title` varchar(100), `views` integer, primary key (`id`))",
            "create table `logs` (`msg` varchar(20), `level` integer)",
            "create table `ro_items` (`id` integer, `name` varchar(50), primary key (`id`))",
            "create view `i001_post_counts` as select `user_id`, count(`id`) as `n` from `posts` group by `user_id`",
        ],
        "pg" | "redshift" => vec![
            "create table \"users\" (\"id\" integer, \"handle\" varchar(50) not null, \"email\" varchar(100), \"score\" real, \"active\" boolean, \"secret\" varchar(20), constraint \"users_pkey\" primary key (\"id\"))",
            "create table \"posts\" (\"id\" integer, \"user_id\" integer, \"title\" varchar(100), \"views\" integer, constraint \"posts_pkey\" primary key (\"id\"))",
            "create table \"logs\" (\"msg\" varchar(20), \"level\" integer)",
            "create table \"ro_items\" (\"id\" integer, \"name\" varchar(50), constraint \"ro_items_pkey\" primary key (\"id\"))",
            "create view \"i001_post_counts\" as select \"user_id\", count(\"id\") as \"n\" from \"posts\" group by \"user_id\"",
        ],
        "mysql2" => vec![
            "create table `users` (`id` int, `handle` varchar(50) not null, `email` varchar(100), `score` float(8, 2), `active` boolean, `secret` varchar(20), primary key (`id`))",
            "create table `posts` (`id` int, `user_id` int, `title` varchar(100), `views` int, primary key (`id`))",
            "create table `logs` (`msg` varchar(20), `level` int)",
            "create table `ro_items` (`id` int, `name` varchar(50), primary key (`id`))",
            "create view `i001_post_counts` as select `user_id`, count(`id`) as `n` from `posts` group by `user_id`",
        ],
        "mssql" => vec![
            "CREATE TABLE [users] ([id] int, [handle] nvarchar(50) not null, [email] nvarchar(100), [score] float, [active] bit, [secret] nvarchar(20), CONSTRAINT [users_pkey] PRIMARY KEY ([id]))",
            "CREATE TABLE [posts] ([id] int, [user_id] int, [title] nvarchar(100), [views] int, CONSTRAINT [posts_pkey] PRIMARY KEY ([id]))",
            "CREATE TABLE [logs] ([msg] nvarchar(20), [level] int)",
            "CREATE TABLE [ro_items] ([id] int, [name] nvarchar(50), CONSTRAINT [ro_items_pkey] PRIMARY KEY ([id]))",
            "create view [i001_post_counts] as select [user_id], count([id]) as [n] from [posts] group by [user_id]",
        ],
        _ => vec![
            "create table \"users\" (\"id\" integer, \"handle\" varchar2(50) not null, \"email\" varchar2(100), \"score\" float, \"active\" number(1, 0) check (\"active\" in ('0', '1')), \"secret\" varchar2(20))",
            "alter table \"users\" add constraint \"users_pkey\" primary key (\"id\")",
            "create table \"posts\" (\"id\" integer, \"user_id\" integer, \"title\" varchar2(100), \"views\" integer)",
            "alter table \"posts\" add constraint \"posts_pkey\" primary key (\"id\")",
            "create table \"logs\" (\"msg\" varchar2(20), \"level\" integer)",
            "create table \"ro_items\" (\"id\" integer, \"name\" varchar2(50))",
            "alter table \"ro_items\" add constraint \"ro_items_pkey\" primary key (\"id\")",
            "create view \"i001_post_counts\" as select \"user_id\", count(\"id\") as \"n\" from \"posts\" group by \"user_id\"",
        ],
    };
    for sql in ddl {
        conn.raw(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
    let (t, f) = if matches!(dialect, "mssql" | "oracledb") {
        ("1", "0")
    } else {
        ("true", "false")
    };
    let rows = [
        format!("{}, 'alpha', 'a@x.io', 1.5, {t}, 's1'", 1),
        format!("{}, 'bravo', 'b@x.io', 2.5, {f}, 's2'", 2),
        format!("{}, 'charlie', NULL, 3.5, {t}, 's3'", 3),
    ];
    let cols = ["id", "handle", "email", "score", "active", "secret"]
        .map(&q)
        .join(", ");
    for row in rows {
        conn.raw(&format!(
            "insert into {} ({cols}) values ({row})",
            q("users")
        ))
        .await
        .unwrap();
    }
    for row in ["1, 1, 'p1', 10", "2, 1, 'p2', 0", "3, 2, 'p3', 5"] {
        let cols = ["id", "user_id", "title", "views"].map(&q).join(", ");
        conn.raw(&format!(
            "insert into {} ({cols}) values ({row})",
            q("posts")
        ))
        .await
        .unwrap();
    }
    for row in ["'m1', 1", "'m2', 2", "'m0', 0"] {
        conn.raw(&format!(
            "insert into {} ({}, {}) values ({row})",
            q("logs"),
            q("msg"),
            q("level")
        ))
        .await
        .unwrap();
    }
    conn.raw(&format!(
        "insert into {} ({}, {}) values (1, 'thing')",
        q("ro_items"),
        q("id"),
        q("name")
    ))
    .await
    .unwrap();
    // P11: a JSON column holding every kind of JSON value (and SQL NULL), on
    // the dialects with a native JSON type
    if dialect == "pg" || dialect == "mysql2" {
        let ddl = if dialect == "pg" {
            "create table \"docs\" (\"id\" integer primary key, \"doc\" jsonb)"
        } else {
            "create table `docs` (`id` int primary key, `doc` json)"
        };
        conn.raw(ddl).await.unwrap();
        let docs = [
            r#"{"a":1,"b":[true,null,"x"]}"#,
            "[1,2]",
            r#""abc""#,
            "5",
            "true",
        ];
        for (i, doc) in docs.iter().enumerate() {
            conn.raw(&format!(
                "insert into {} ({}, {}) values ({}, '{doc}')",
                q("docs"),
                q("id"),
                q("doc"),
                i + 1
            ))
            .await
            .unwrap();
        }
        conn.raw(&format!(
            "insert into {} ({}, {}) values (6, NULL)",
            q("docs"),
            q("id"),
            q("doc")
        ))
        .await
        .unwrap();
    }
    if dialect == "pg" {
        // P17: bigint keys past 2^53 (and range types) on every interface
        conn.raw("drop table if exists big_ids").await.unwrap();
        conn.raw("create table big_ids (id bigint primary key, span int8range, label text)")
            .await
            .unwrap();
        conn.raw("insert into big_ids values (42, '[1,10)', 'small'), (9007199254740993, '[5,6)', 'past 2^53')")
            .await
            .unwrap();
        conn.raw("create table places (id integer primary key, name varchar(50), pt geometry(Point, 4326), area geometry(Polygon, 4326), home_pt geometry(Point, 4326))").await.unwrap();
        conn.raw("insert into places values
      (1, 'white house', ST_SetSRID(ST_MakePoint(-77.0365, 38.8977), 4326), ST_GeomFromText('POLYGON((-77.04 38.89, -77.03 38.89, -77.03 38.90, -77.04 38.90, -77.04 38.89))', 4326), ST_SetSRID(ST_MakePoint(-77.0365, 38.8977), 4326)),
      (2, 'capitol', ST_SetSRID(ST_MakePoint(-77.0091, 38.8899), 4326), ST_GeomFromText('POLYGON((-77.02 38.88, -77.00 38.88, -77.00 38.90, -77.02 38.90, -77.02 38.88))', 4326), ST_SetSRID(ST_MakePoint(-77.0091, 38.8899), 4326)),
      (3, 'times square', ST_SetSRID(ST_MakePoint(-73.9855, 40.7580), 4326), ST_GeomFromText('POLYGON((-73.99 40.75, -73.98 40.75, -73.98 40.76, -73.99 40.76, -73.99 40.75))', 4326), ST_SetSRID(ST_MakePoint(-73.9855, 40.7580), 4326))").await.unwrap();
    }
    conn.close().await;
}

struct Reply {
    status: u16,
    headers: http::HeaderMap,
    text: String,
    json: Value,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// A gRPC client built from the published proto (proto-loader with
/// `keepCase`, longs as strings).
struct Rpc {
    pool: DescriptorPool,
    channel: tonic::transport::Channel,
}

impl Rpc {
    async fn call(&self, method: &str, args: Value) -> Result<Value, tonic::Status> {
        let service = self.pool.get_service_by_name("service.TestApp").unwrap();
        let m = service
            .methods()
            .find(|m| m.name() == method)
            .expect("method in proto");
        let bytes = encode_object(&m.input(), &JsValue::from(args)).unwrap();
        let mut grpc = tonic::client::Grpc::new(self.channel.clone());
        grpc.ready().await.unwrap();
        let path = http::uri::PathAndQuery::try_from(format!("/service.TestApp/{method}")).unwrap();
        let response = grpc
            .unary(tonic::Request::new(Bytes::from(bytes)), path, RawCodec)
            .await?;
        let message = DynamicMessage::decode(m.output(), response.into_inner()).unwrap();
        Ok(to_object(&message).to_json_value())
    }

    /// One unary call by path, with the response (metadata included).
    async fn unary(
        &self,
        path: &str,
        request: Vec<u8>,
    ) -> Result<tonic::Response<Bytes>, tonic::Status> {
        let mut grpc = tonic::client::Grpc::new(self.channel.clone());
        grpc.ready().await.unwrap();
        let path = http::uri::PathAndQuery::try_from(path.to_owned()).unwrap();
        grpc.unary(tonic::Request::new(Bytes::from(request)), path, RawCodec)
            .await
    }

    /// `grpc.health.v1.Health/Check`
    async fn health_check(&self, service: &str) -> Result<tonic::Response<Bytes>, tonic::Status> {
        use prost::Message as _;
        let request = service_engine_grpc::health::HealthCheckRequest {
            service: service.to_owned(),
        };
        self.unary("/grpc.health.v1.Health/Check", request.encode_to_vec())
            .await
    }
}

/// A health response's status.
fn serving_status(bytes: Bytes) -> service_engine_grpc::health::ServingStatus {
    use prost::Message as _;
    let status = service_engine_grpc::health::HealthCheckResponse::decode(bytes)
        .unwrap()
        .status;
    service_engine_grpc::health::ServingStatus::try_from(status).unwrap()
}

struct Suite {
    dialect: &'static str,
    p: &'static str,
    n: &'static str,
    returning: bool,
    app: axum::Router,
    rpc: Option<Rpc>,
    grpc_port: u16,
    /// how often the `logs` search middleware ran
    middleware_calls: Arc<AtomicUsize>,
    _dir: TempDir,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ids(rows: &Value) -> Vec<i64> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| number(&r["id"]))
        .collect()
}

/// JS `Number(x)` for ids and counts (strings on some dialects).
fn number(v: &Value) -> i64 {
    match v {
        Value::String(s) => s.parse::<f64>().unwrap() as i64,
        other => other.as_f64().unwrap() as i64,
    }
}

impl Suite {
    async fn http(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Reply {
        // what `fetch` sends raw (and hyper accepts) but `http::Uri` rejects;
        // Koa decodes both forms alike
        let uri: String = uri
            .chars()
            .map(|c| match c {
                '|' => "%7C".to_owned(),
                '>' => "%3E".to_owned(),
                '[' => "%5B".to_owned(),
                ']' => "%5D".to_owned(),
                c => c.to_string(),
            })
            .collect();
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some(Value::String(raw)) => {
                req = req
                    .header("content-type", "application/json")
                    .header("content-length", raw.len().to_string());
                Body::from(raw)
            }
            Some(b) => {
                let text = b.to_string();
                req = req
                    .header("content-type", "application/json")
                    .header("content-length", text.len().to_string());
                Body::from(text)
            }
            None => Body::empty(),
        };
        let response = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let json = serde_json::from_str(&text).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            text,
            json,
        }
    }

    async fn rest(&self, method: &str, path: &str, body: Option<Value>) -> Reply {
        self.http(method, &format!("/test-app{path}"), body, &[])
            .await
    }

    async fn gql(&self, query: &str, variables: Value) -> Reply {
        self.rest(
            "POST",
            "/graphql/",
            Some(json!({ "query": query, "variables": variables })),
        )
        .await
    }

    async fn rpc(&self, method: &str, args: Value) -> Result<Value, tonic::Status> {
        self.rpc
            .as_ref()
            .expect("gRPC client")
            .call(method, args)
            .await
    }

    async fn connect_grpc(&mut self, proto: &str) {
        let pool = service_engine_grpc::service::compile(proto).unwrap();
        let channel =
            tonic::transport::Channel::from_shared(format!("http://127.0.0.1:{}", self.grpc_port))
                .unwrap()
                .connect()
                .await
                .unwrap();
        self.rpc = Some(Rpc { pool, channel });
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn suite(dialect: &'static str) {
    let dir = std::env::temp_dir().join(format!("service-engine-{dialect}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = init_post_processing(connection(
        dialect,
        &dir.join("db.sqlite").to_string_lossy(),
    ));
    seed(&db, dialect).await;
    let p = resource_prefix(dialect);
    let grpc_port = free_port();
    let metadata = Metadata::new()
        .with("appShortName", "test-app")
        .with("title", "Test")
        .with("description", "integration test")
        .with("servers", json!(["http://localhost:8080"]));
    let mut options = IgniteOptions::new(db.clone(), metadata);
    options.pagination_limit = Some(NumberLike::Number(50.0));
    options.grpc_port = Some(NumberLike::Number(f64::from(grpc_port)));
    options
        .resource_permissions
        .insert(format!("{p}ro_items"), permit().read());
    options
        .redacted_fields
        .insert(format!("{p}users"), vec!["secret".into()]);
    let middleware_calls = Arc::new(AtomicUsize::new(0));
    let calls = middleware_calls.clone();
    options.resource_search_middleware.insert(
        format!("{p}logs"),
        search_middleware(move |mut query| {
            calls.fetch_add(1, Ordering::SeqCst);
            // P3: a middleware that fails must not take the process down
            // (Node: throws; Rust: panics)
            assert!(
                !query.values().any(|v| *v == JsValue::from("boom")),
                "middleware bug"
            );
            query.insert("level.gte".into(), JsValue::from("1"));
            query
        }),
    );
    options.complex_resources.push(ComplexResourceConfig {
        top_resource_name: format!("{p}i001_post_counts"),
        sub_resource_name: format!("{p}posts"),
        group_by: Some(vec!["user_id".into()]),
        calculated_fields: [(
            "n".to_owned(),
            if dialect == "oracledb" {
                "count(\"id\")".to_owned()
            } else {
                "count(id)".to_owned()
            },
        )]
        .into_iter()
        .collect(),
    });
    let Ignited {
        app,
        logger,
        apollo_server,
        app_short_name,
        grpc_service,
        metadata,
    } = ignite(options).await.unwrap();
    logger.set_level(service_engine::Level::Fatal as i64);
    assert_eq!(app_short_name, "TestApp");
    // Node mutates the caller's metadata
    assert_eq!(metadata.get_str("appName"), Some("test-app"));
    assert_eq!(metadata.get_str("routerPrefix"), Some("/test-app"));
    assert_eq!(apollo_server.graphql_path, "/test-app/graphql/");

    let mut s = Suite {
        dialect,
        p,
        n: operation_prefix(dialect),
        returning: db.client.supports_return(),
        app,
        rpc: None,
        grpc_port,
        middleware_calls,
        _dir: TempDir(dir),
    };
    service_routes(&s).await;
    rest(&s).await;
    counts_and_paging(&s).await;
    graphql(&s).await;
    updates(&s).await;
    let proto = s.http("GET", "/proto", None, &[]).await.text;
    s.connect_grpc(&proto).await;
    sql_rendering(&s).await;
    grpc(&s).await;
    if dialect == "sqlite3" {
        sqlite_booleans(&s).await;
    }
    if dialect == "pg" {
        postgis(&s).await;
        big_ids(&s).await;
    }
    grpc_service.shutdown();

    // readiness reports gRPC down once the server shut down (after the
    // 1 s cache)
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let r = s.http("GET", "/readyz", None, &[]).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.json["status"], "not_ready");
    assert_eq!(
        r.json["checks"]["grpc"],
        json!({ "status": "down", "port": s.grpc_port })
    );
    assert_eq!(r.json["checks"]["database"]["status"], "up");
}

async fn service_routes(s: &Suite) {
    let (p, n) = (s.p, s.n);
    // healthz reports app metadata and db info
    let r = s.http("GET", "/healthz", None, &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("x-request-id").unwrap().len(), 36);
    assert_eq!(r.json["metadata"]["appName"], "test-app");
    assert_eq!(r.json["metadata"]["routerPrefix"], "/test-app");
    assert_eq!(r.json["db_info"]["dialect"], s.dialect);
    assert_eq!(r.json["db_info"]["pageLimit"], 50);
    assert!(!r.json["db_info"]["version"].as_str().unwrap().is_empty());

    // healthz is liveness only and names the host
    assert_eq!(r.json["hostname"], HOSTNAME.as_str());
    let keys: Vec<&String> = r.json.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "serviceVersion",
            "hostname",
            "timestamp",
            "metadata",
            "db_info"
        ]
    );

    // readyz reports ready with database, pool and gRPC checks
    let r = s.http("GET", "/readyz", None, &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(r.json["status"], "ready");
    assert_eq!(r.json["hostname"], HOSTNAME.as_str());
    assert!(r.json["serviceVersion"].is_string());
    assert!(r.json["timestamp"].is_u64() && r.json["uptimeMs"].is_u64());
    let keys: Vec<&String> = r.json.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "status",
            "hostname",
            "serviceVersion",
            "timestamp",
            "uptimeMs",
            "checks"
        ]
    );
    assert_eq!(r.json["checks"]["database"]["status"], "up");
    assert_eq!(r.json["checks"]["database"]["dialect"], s.dialect);
    assert_eq!(r.json["checks"]["pool"]["status"], "up");
    assert!(r.json["checks"]["pool"]["max"].is_u64());
    assert_eq!(
        r.json["checks"]["grpc"],
        json!({ "status": "up", "port": s.grpc_port })
    );

    // sends x-served-by on every response, errors included
    let responses = [
        s.http("GET", "/healthz", None, &[]).await,
        s.rest("GET", &format!("/service/{p}users?|limit=1"), None)
            .await, // 200
        s.rest("GET", "/service/nope", None).await, // 404 from the view
        s.http("GET", "/no/such/route", None, &[]).await, // 404 from koa
        s.rest("GET", &format!("/service/{p}users?nope=1"), None)
            .await, // 400
        s.rest(
            "POST",
            &format!("/service/{p}users"),
            Some(Value::String("{not json".into())),
        )
        .await, // 422 thrown by the body parser
        s.gql("{ __typename }", Value::Null).await,
        s.http(
            "OPTIONS",
            "/healthz",
            None,
            &[("access-control-request-method", "GET")],
        )
        .await, // the CORS preflight
    ];
    assert_eq!(
        responses.iter().map(|r| r.status).collect::<Vec<_>>(),
        [200, 200, 404, 404, 400, 422, 200, 204]
    );
    for r in &responses {
        assert_eq!(r.header("x-served-by"), Some(HOSTNAME.as_str()));
    }
    // set first by the outermost middleware; after the CORS headers Koa
    // re-applies from `err.headers` on an error
    let names =
        |r: &Reply| -> Vec<String> { r.headers.keys().map(|k| k.as_str().to_owned()).collect() };
    assert_eq!(names(&responses[0])[0], "x-served-by");
    assert_eq!(
        names(&responses[5]),
        [
            "access-control-allow-origin",
            "vary",
            "x-served-by",
            "content-type",
            "content-length"
        ]
    );

    // documents only the correct `separator` spelling
    let openapi = s.http("GET", "/openapi", None, &[]).await.text;
    assert!(
        openapi.contains("\"|separator\"")
            && openapi.contains("\"]separator\"")
            && !openapi.contains("seperator")
    );
    let proto = s.http("GET", "/proto", None, &[]).await.text;
    assert!(proto.contains("optional string separator = 1;") && !proto.contains("seperator"));
    let intro = s
        .gql(
            "{ __type(name: \"inputContext\") { inputFields { name } } }",
            Value::Null,
        )
        .await;
    let names: Vec<&str> = intro.json["data"]["__type"]["inputFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"separator") && !names.contains(&"seperator"));

    // publishes the GraphQL schema, proto, openapi & resource reports
    let sdl = s.http("GET", "/schema", None, &[]).await.text;
    assert!(
        sdl.contains(&format!("Search{n}Users("))
            && sdl.contains("type Mutation {")
            && sdl.contains(&format!("Create{n}Users("))
    );
    assert!(proto.contains("service TestApp {"));
    let openapi = s.http("GET", "/openapi", None, &[]).await.json;
    assert!(
        openapi["paths"]
            .get(format!("/test-app/service/{p}users"))
            .is_some()
    );
    let debug = s.http("GET", "/openapi?debug=true", None, &[]).await.json;
    assert!(
        debug["paths"]
            .get(format!("/test-app/debug/{p}users"))
            .is_some()
    );
    assert!(
        s.http("GET", "/resources", None, &[])
            .await
            .json
            .get(format!("{p}users"))
            .is_some()
    );
    let one = s
        .http(
            "GET",
            &format!("/db_resources?resource={p}posts"),
            None,
            &[],
        )
        .await
        .json;
    assert_eq!(
        one.as_object().unwrap().keys().collect::<Vec<_>>(),
        [&format!("{p}posts")]
    );
    assert!(
        s.http("GET", "/db_resources/raw", None, &[])
            .await
            .json
            .is_array()
    );
}

async fn rest(s: &Suite) {
    let (p, returning) = (s.p, s.returning);
    // searches with operators, context and count/sql headers
    let r = s
        .http(
            "GET",
            &format!("/test-app/service/{p}users?handle.like=%25a%25&id.in=1,2,3&|orderBy=id:desc&|fields=id,handle"),
            None,
            &[("x-get-count", "1"), ("x-get-sql", "1")],
        )
        .await;
    assert_eq!(r.status, 200);
    let rows: Vec<(i64, String)> = r
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (number(&x["id"]), x["handle"].as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(
        rows,
        [
            (3, "charlie".to_owned()),
            (2, "bravo".to_owned()),
            (1, "alpha".to_owned())
        ]
    );
    assert_eq!(r.header("x-count").unwrap().parse::<f64>().unwrap(), 3.0);
    assert!(
        r.header("x-sql")
            .unwrap()
            .to_lowercase()
            .starts_with("select ")
    );

    // pages, applies range/null operators and distinct
    assert_eq!(
        ids(&s
            .rest(
                "GET",
                &format!("/service/{p}users?|orderBy=id&|limit=1&|page=2&|fields=id"),
                None
            )
            .await
            .json),
        [2]
    );
    assert_eq!(
        ids(&s
            .rest(
                "GET",
                &format!("/service/{p}posts?views.range=1,10&|orderBy=id&|fields=id"),
                None
            )
            .await
            .json),
        [1, 3]
    );
    assert_eq!(
        ids(&s
            .rest(
                "GET",
                &format!("/service/{p}users?email.null=&|fields=id"),
                None
            )
            .await
            .json),
        [3]
    );
    let distinct = s
        .rest(
            "GET",
            &format!("/service/{p}posts?|distinct=true&|fields=user_id&|orderBy=user_id"),
            None,
        )
        .await
        .json;
    assert_eq!(
        distinct
            .as_array()
            .unwrap()
            .iter()
            .map(|r| number(&r["user_id"]))
            .collect::<Vec<_>>(),
        [1, 2]
    );

    // accepts |separator and the legacy |seperator spelling
    for key in ["separator", "seperator"] {
        let r = s
            .rest(
                "GET",
                &format!("/service/{p}users?id.in=1;3&|{key}=;&|orderBy=id&|fields=id"),
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{key}");
        assert_eq!(ids(&r.json), [1, 3], "{key}");
    }

    // never returns redacted fields and applies middleware
    let users = s
        .rest("GET", &format!("/service/{p}users"), None)
        .await
        .json;
    assert!(users[0].get("secret").is_none());
    let mut msgs: Vec<String> = s
        .rest("GET", &format!("/service/{p}logs"), None)
        .await
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["msg"].as_str().unwrap().to_owned())
        .collect();
    msgs.sort();
    assert_eq!(msgs, ["m1", "m2"]);

    // P4: a redacted column is never rendered. 1.x returned it to
    // `|fields=id,secret`; it now fails like an unknown column. It stays
    // queryable: filters, read conditions and orderBy (partition-key use).
    let users = format!("/service/{p}users");
    for (redacted, unknown) in [
        (
            format!("{users}?|fields=id,secret"),
            format!("{users}?|fields=id,nope"),
        ),
        (
            format!("{users}/record?id=1&|fields=id,secret"),
            format!("{users}/record?id=1&|fields=id,nope"),
        ),
    ] {
        let (a, b) = (
            s.rest("GET", &redacted, None).await,
            s.rest("GET", &unknown, None).await,
        );
        assert_eq!((a.status, b.status), (400, 400), "{redacted}");
        assert_eq!(
            a.text.replace("secret", "X"),
            b.text.replace("nope", "X"),
            "{redacted}"
        );
    }
    let filtered = s
        .rest("GET", &format!("{users}?secret=s2&|fields=id"), None)
        .await;
    assert_eq!(ids(&filtered.json), [2]);
    let ordered = s
        .rest(
            "GET",
            &format!("{users}?|orderBy=secret:desc&|fields=id"),
            None,
        )
        .await;
    assert_eq!(ids(&ordered.json), [3, 2, 1]);
    let read = s
        .rest("GET", &format!("{users}/record?id=1&secret=s1"), None)
        .await;
    assert_eq!(read.status, 200);
    assert_eq!(read.json["handle"], "alpha");
    assert!(read.json.get("secret").is_none());
    let miss = s
        .rest("GET", &format!("{users}/record?id=1&secret=nope"), None)
        .await;
    assert_eq!(miss.status, 404);

    pagination_and_query_string_edge_cases(s).await;

    // rejects bad searches with 400
    let r = s
        .rest("GET", &format!("/service/{p}users?nope=1"), None)
        .await;
    assert_eq!(
        (r.status, r.json["errorType"].as_str()),
        (400, Some("context_errors"))
    );

    // supports read / create / update / delete on keyed records
    assert_eq!(
        s.rest(
            "GET",
            &format!("/service/{p}users/record?id=1&|fields=handle"),
            None
        )
        .await
        .json,
        json!({ "handle": "alpha" })
    );
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users/record?id=99"), None)
            .await
            .status,
        404
    );
    let single = s
        .rest(
            "POST",
            &format!("/service/{p}users"),
            Some(json!({ "id": 11, "handle": "single" })),
        )
        .await;
    assert_eq!(single.status, if returning { 200 } else { 204 });
    if returning {
        assert_eq!(single.json["handle"], "single");
    }
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users/record?id=11"), None)
            .await
            .json["handle"],
        "single"
    );
    s.rest("DELETE", &format!("/service/{p}users/record?id=11"), None)
        .await;
    let create = s
        .rest(
            "POST",
            &format!("/service/{p}users"),
            Some(json!([{ "id": 10, "handle": "x" }])),
        )
        .await;
    assert_eq!(create.status, if returning { 200 } else { 204 });
    if returning {
        assert_eq!(create.json[0]["handle"], "x");
    }
    let update = s
        .rest(
            "PUT",
            &format!("/service/{p}users/record?id=10"),
            Some(json!({ "handle": "y" })),
        )
        .await;
    assert_eq!(update.status, if returning { 200 } else { 204 });
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users/record?id=10"), None)
            .await
            .json["handle"],
        "y"
    );
    let remove = s
        .rest("DELETE", &format!("/service/{p}users/record?id=10"), None)
        .await;
    assert_eq!(number(&remove.json["count"]), 1);
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users/record?id=10"), None)
            .await
            .status,
        404
    );

    // reports database failures on create as 500, never as success
    let duplicate = s
        .rest(
            "POST",
            &format!("/service/{p}users"),
            Some(json!({ "id": 1, "handle": "duplicate" })),
        )
        .await;
    assert_eq!(duplicate.status, 500);
    assert_eq!(duplicate.header("x-served-by"), Some(HOSTNAME.as_str()));
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users/record?id=1"), None)
            .await
            .json["handle"],
        "alpha"
    );

    // offers no /record operations on tables without a primary key
    for (method, body) in [
        ("PUT", Some(json!({ "level": 99 }))),
        ("DELETE", None),
        ("GET", None),
    ] {
        let r = s
            .rest(method, &format!("/service/{p}logs/record?msg=m1"), body)
            .await;
        assert_eq!(r.status, 404, "{method}");
        assert!(r.json["checklist"].is_array(), "{method}");
    }
    let mut rows: Vec<(String, i64)> = s
        .rest("GET", &format!("/service/{p}logs?|fields=msg,level"), None)
        .await
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["msg"].as_str().unwrap().to_owned(), number(&r["level"])))
        .collect();
    rows.sort();
    assert_eq!(rows, [("m1".to_owned(), 1), ("m2".to_owned(), 2)]);

    // validates create payloads and request bodies
    let invalid = s
        .rest(
            "POST",
            &format!("/service/{p}users"),
            Some(json!({ "id": "x" })),
        )
        .await;
    assert_eq!(
        (invalid.status, invalid.json["errorType"].as_str()),
        (400, Some("validation_error"))
    );
    let bad = s
        .rest(
            "POST",
            &format!("/service/{p}users"),
            Some(Value::String("{nope".into())),
        )
        .await;
    assert_eq!((bad.status, bad.text.as_str()), (422, "body parse error"));

    // 404s with the checklist for unknown, unpermitted or malformed routes
    for (method, path) in [
        ("GET", format!("/nope/{p}users")),
        ("GET", format!("/service/{p}nope")),
        ("GET", format!("/service/{p}users/record/?id=1")),
        ("POST", format!("/service/{p}ro_items")),
    ] {
        let r = s
            .rest(method, &path, (method == "POST").then(|| json!({})))
            .await;
        assert_eq!(r.status, 404, "{path}");
        assert!(r.json["checklist"].is_array(), "{path}");
    }
    assert_eq!(
        s.rest("GET", &format!("/service/{p}ro_items"), None)
            .await
            .status,
        200
    );

    // queries complex resources over their subresource
    let r = s
        .rest(
            "GET",
            &format!("/service/{p}i001_post_counts:{p}posts?>views.gte=1&|orderBy=user_id"),
            None,
        )
        .await;
    let pairs: Vec<(i64, i64)> = r
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (number(&x["n"]), number(&x["user_id"])))
        .collect();
    assert_eq!(pairs, [(1, 1), (1, 2)]);
    for key in ["separator", "seperator"] {
        let sub = s
            .rest(
                "GET",
                &format!(
                    "/service/{p}i001_post_counts:{p}posts?>views.in=10;5&]{key}=;&|orderBy=user_id"
                ),
                None,
            )
            .await;
        assert_eq!(sub.status, 200, "{key}");
        assert_eq!(
            sub.json
                .as_array()
                .unwrap()
                .iter()
                .map(|x| number(&x["user_id"]))
                .collect::<Vec<_>>(),
            [1, 2],
            "{key}"
        );
    }

    // P10: a complex resource filtered or ordered by a calculated field it
    // didn't select ran SQL against a column that was never computed (500)
    let complex = format!("/service/{p}i001_post_counts:{p}posts?|fields=user_id");
    let ordered = s
        .rest("GET", &format!("{complex}&|orderBy=n:desc"), None)
        .await;
    assert_eq!(ordered.status, 200);
    let user_ids = |rows: &Value| -> Vec<i64> {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|x| number(&x["user_id"]))
            .collect()
    };
    assert_eq!(user_ids(&ordered.json), [1, 2]);
    assert!(ordered.json[0].get("n").is_none());
    // P29: on SQLite the view's aggregate column has no declared type and
    // compared as text (`n >= '2'`: never true); it now compares as a number
    let filtered = s.rest("GET", &format!("{complex}&n.gte=2"), None).await;
    assert_eq!(filtered.status, 200);
    assert_eq!(user_ids(&filtered.json), [1]);
    let view = s
        .rest(
            "GET",
            &format!("/service/{p}i001_post_counts?n.gte=2&|fields=user_id"),
            None,
        )
        .await;
    assert_eq!(user_ids(&view.json), [1]);

    // debug category returns the generated query without executing it
    let r = s
        .rest(
            "GET",
            &format!("/debug/{p}users?handle=alpha&|fields=id"),
            None,
        )
        .await;
    assert_eq!(
        (r.json["category"].as_str(), r.json["operation"].as_str()),
        (Some("debug"), Some("search"))
    );
    assert_eq!(r.json["resource"], format!("{p}users"));
    assert!(
        r.json["serviceResponse"]["result"]["sqlString"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .starts_with("select ")
    );
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users?handle=alpha"), None)
            .await
            .json
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let create = s
        .rest(
            "POST",
            &format!("/debug/{p}users"),
            Some(json!({ "id": 50, "handle": "dbg" })),
        )
        .await;
    assert_eq!(create.status, 200);
    assert_eq!(
        (
            create.json["category"].as_str(),
            create.json["operation"].as_str()
        ),
        (Some("debug"), Some("create"))
    );
    assert!(
        create.json["serviceResponse"]["result"]["sqlString"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .starts_with("insert ")
    );
    let update = s
        .rest(
            "PUT",
            &format!("/debug/{p}users/record?id=1"),
            Some(json!({ "handle": "dbg" })),
        )
        .await;
    assert_eq!(
        (update.status, update.json["operation"].as_str()),
        (200, Some("update"))
    );
    let handles: Vec<String> = s
        .rest(
            "GET",
            &format!("/service/{p}users?id.in=1,50&|fields=id,handle"),
            None,
        )
        .await
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["handle"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(handles, ["alpha"]);
}

/// P19, P1, P27: counts derived from the validated search, and paging
/// without an `orderBy`.
/// P8 (strict `page` / `limit`) and P12 (query-string edge cases).
async fn pagination_and_query_string_edge_cases(s: &Suite) {
    let (p, n) = (s.p, s.n);
    // P8: |limit=-1 bypassed paginationLimit (or failed with a 500 per
    // dialect) and |page=-1 threw while building the SQL
    let users = format!("/service/{p}users?|fields=id");
    for (query, field, received) in [
        ("|limit=-1", "limit", "\"-1\""),
        ("|limit=0", "limit", "\"0\""),
        ("|limit=abc", "limit", "\"abc\""),
        ("|limit=", "limit", "\"\""),
        ("|page=0", "page", "\"0\""),
        ("|page=-1", "page", "\"-1\""),
        ("|page=1.5", "page", "\"1.5\""),
    ] {
        let r = s.rest("GET", &format!("{users}&{query}"), None).await;
        assert_eq!(r.status, 400, "{query}");
        assert_eq!(r.json["errorType"], "context_errors", "{query}");
        let rule = if field == "limit" {
            "Values above 50 are capped at 50."
        } else {
            "Pages start at 1."
        };
        assert_eq!(
            r.json["error"],
            json!([{
                "field": field,
                "error": format!(
                    "'{field}' must be a whole number of 1 or more (received {received}). {rule}"
                ),
            }]),
            "{query}"
        );
    }
    let capped = s
        .http(
            "GET",
            &format!("/test-app{users}&|limit=999"),
            None,
            &[("x-get-sql", "1")],
        )
        .await;
    assert_eq!(capped.status, 200);
    assert!(
        capped.headers["x-sql"].to_str().unwrap().contains("50"),
        "{:?}",
        capped.headers["x-sql"]
    );
    // ]page / ]limit of a complex resource's subquery are validated too
    let sub = s
        .rest(
            "GET",
            &format!("/service/{p}i001_post_counts:{p}posts?]limit=-1"),
            None,
        )
        .await;
    assert_eq!(sub.status, 400);
    assert_eq!(sub.json["error"][0]["field"], "limit");
    let graphql = s
        .gql(
            &format!("{{ Search{n}Users(context: {{ limit: -1 }}) {{ data {{ id }} }} }}"),
            json!({}),
        )
        .await;
    let error = &graphql.json["errors"][0];
    assert_eq!(error["extensions"]["code"], "BAD_USER_INPUT");
    assert!(
        error["extensions"]["detail"]["error"][0]["error"]
            .as_str()
            .unwrap()
            .contains("'limit' must be a whole number of 1 or more (received -1)"),
        "{error}"
    );
    let whole_float = s
        .gql(
            &format!(
                "{{ Search{n}Users(context: {{ limit: 2.0, page: 1, orderBy: \"id\" }}) {{ data {{ id }} }} }}"
            ),
            json!({}),
        )
        .await;
    assert_eq!(
        ids(&whole_float.json["data"][format!("Search{n}Users")]["data"]),
        [1, 2]
    );

    // P12: query-string edge cases answered 500 or silently wrong results
    let error_of = |path: String| async move {
        let r = s.rest("GET", &path, None).await;
        assert_eq!(r.status, 400, "{path}: {}", r.text);
        r.json["error"][0]["error"].as_str().unwrap().to_owned()
    };
    // repeated list context keys combine (were 500)
    let fields = s
        .rest(
            "GET",
            &format!("/service/{p}users?|fields=id&|fields=handle&|orderBy=id"),
            None,
        )
        .await;
    assert_eq!(fields.status, 200);
    let keys: Vec<&String> = fields.json[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["id", "handle"]);
    let orders = s
        .rest("GET", &format!("{users}&|orderBy=handle&|orderBy=id"), None)
        .await;
    assert_eq!(ids(&orders.json), [1, 2, 3]);
    // repeated single values are rejected
    assert_eq!(
        error_of(format!("{users}&|page=1&|page=2")).await,
        "'page' was sent more than once; it takes a single value"
    );
    assert_eq!(
        error_of(format!("{users}&handle=alpha&handle=bravo")).await,
        "'handle' was sent more than once; the 'equal' operation takes a single value"
    );
    // ...but multi-value operations still combine them
    let combined = s
        .rest("GET", &format!("{users}&id.in=1&id.in=3&|orderBy=id"), None)
        .await;
    assert_eq!(ids(&combined.json), [1, 3]);
    // sort direction: any case; anything else is rejected (was ignored)
    let desc = s
        .rest("GET", &format!("{users}&|orderBy=id:DESC"), None)
        .await;
    assert_eq!(ids(&desc.json), [3, 2, 1]);
    assert_eq!(
        error_of(format!("{users}&|orderBy=id:up")).await,
        "'orderBy' direction must be 'asc' or 'desc' (received 'id:up')"
    );
    // geo operators need a geometry column (was 500)
    assert_eq!(
        error_of(format!("{users}&handle.geo_bbox=1,2,3,4")).await,
        "'geo_bbox' operation not supported on 'handle' (not a geometry column)"
    );
    // empty values are not 0 (silently searched id 0)
    assert!(
        error_of(format!("{users}&id="))
            .await
            .starts_with("'id': number conversion failed")
    );
    assert_eq!(
        error_of(format!("{users}&id.in=1,,2")).await,
        "'id': 'in' values can't be empty"
    );
    let nulls = s.rest("GET", &format!("{users}&score.null="), None).await;
    assert_eq!(nulls.status, 200);
    let range = s
        .gql(
            &format!(
                "{{ Search{n}Users(payload: {{ range: {{ id: {{ min: 1 }} }} }}) {{ data {{ id }} }} }}"
            ),
            json!({}),
        )
        .await;
    assert_eq!(
        range.json["errors"][0]["extensions"]["detail"]["error"],
        json!([{ "field": "id", "error": "'id': 'range' values can't be empty" }])
    );

    // P12: SQL with non-ASCII characters can't be a raw header value (500)
    let plain = s
        .http(
            "GET",
            &format!("/test-app/service/{p}users?|fields=id&handle=alpha"),
            None,
            &[("x-get-sql", "1")],
        )
        .await;
    assert!(plain.headers["x-sql"].to_str().unwrap().contains("'alpha'"));
    assert!(plain.headers.get("x-sql-encoding").is_none());
    let unicode = s
        .http(
            "GET",
            &format!("/test-app/service/{p}users?|fields=id&handle=%E6%97%A5"),
            None,
            &[("x-get-sql", "1")],
        )
        .await;
    assert_eq!(unicode.status, 200);
    assert_eq!(unicode.headers["x-sql-encoding"], "uri-component");
    let encoded = unicode.headers["x-sql"].to_str().unwrap();
    assert!(encoded.contains("%E6%97%A5"), "{encoded}");
    assert!(encoded.is_ascii());
}

async fn counts_and_paging(s: &Suite) {
    let (p, n) = (s.p, s.n);
    let count = |r: &Reply| r.header("x-count").map(|c| c.parse::<f64>().unwrap());

    // P19: the count is derived from the validated search instead of
    // re-running the pipeline (middleware ran twice per counted request)
    let logs = format!("/test-app/service/{p}logs?|fields=msg&|orderBy=msg");
    let calls = s.middleware_calls.load(Ordering::SeqCst);
    let page2 = s
        .http(
            "GET",
            &format!("{logs}&|limit=1&|page=2"),
            None,
            &[("x-get-count", "1")],
        )
        .await;
    assert_eq!(page2.json, json!([{ "msg": "m2" }]));
    assert_eq!(count(&page2), Some(2.0));
    assert_eq!(s.middleware_calls.load(Ordering::SeqCst) - calls, 1);

    let gql_count = s
        .gql(
            &format!("{{ Search{n}Logs(context: {{ limit: 1, page: 2, orderBy: \"msg\" }}, options: {{ count: true }}) {{ count data {{ msg }} }} }}"),
            json!({}),
        )
        .await;
    let found = &gql_count.json["data"][format!("Search{n}Logs")];
    assert_eq!(
        found["data"],
        json!([{ "msg": "m2" }]),
        "{}",
        gql_count.text
    );
    assert_eq!(number(&found["count"]), 2);
    assert_eq!(s.middleware_calls.load(Ordering::SeqCst) - calls, 2);

    // P1: the count of a complex resource ignored its `>` subresource filters
    let complex = s
        .http(
            "GET",
            &format!("/test-app/service/{p}i001_post_counts:{p}posts?%3Euser_id=2"),
            None,
            &[("x-get-count", "1")],
        )
        .await;
    assert_eq!(complex.json.as_array().unwrap().len(), 1);
    assert_eq!(count(&complex), Some(1.0));

    // P27: SQL Server rejected pages past the first without an orderBy
    for path in [
        format!("/service/{p}users?|fields=id&|limit=1&|page=2"), // primary key
        format!("/service/{p}logs?|fields=msg&|limit=1&|page=2"), // no key
        format!("/service/{p}posts?|fields=user_id&|distinct=true&|limit=1&|page=2"),
        format!("/service/{p}i001_post_counts:{p}posts?|limit=1&|page=2"), // complex
    ] {
        let r = s.rest("GET", &path, None).await;
        assert_eq!(r.status, 200, "{path}: {}", r.text);
        assert_eq!(r.json.as_array().unwrap().len(), 1, "{path}");
    }
    let paged = s
        .gql(
            &format!("{{ Search{n}Logs(context: {{ limit: 1, page: 2 }}) {{ data {{ msg }} }} }}"),
            json!({}),
        )
        .await;
    assert_eq!(
        paged.json["data"][format!("Search{n}Logs")]["data"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{}",
        paged.text
    );
}

/// P18, P20: SQL is rendered to text only when the caller asks for it (REST
/// `x-get-sql` or `/debug/`, GraphQL `sql`), and then once; counts and
/// complex-resource subqueries nest without rendering. Counts renders of
/// `knex::to_string` on this thread (the spec's spy on `Builder#toString`).
async fn sql_rendering(s: &Suite) {
    let (p, n) = (s.p, s.n);
    let renders = service_engine_dialects::knex::render_count;
    let search = format!("/test-app/service/{p}users?id.in=1,2&|fields=id");

    // REST renders only for x-get-sql or /debug/
    let before = renders();
    let plain = s.http("GET", &search, None, &[]).await;
    assert_eq!(renders() - before, 0);
    assert_eq!(plain.header("x-sql"), None);

    let before = renders();
    let asked = s.http("GET", &search, None, &[("x-get-sql", "1")]).await;
    assert_eq!(renders() - before, 1);
    assert!(
        asked
            .header("x-sql")
            .unwrap()
            .to_lowercase()
            .starts_with("select ")
    );

    let before = renders();
    let debug = s
        .rest(
            "GET",
            &format!("/debug/{p}users?id.in=1,2&|fields=id"),
            None,
        )
        .await;
    assert_eq!(renders() - before, 1);
    assert!(
        debug.json["serviceResponse"]["result"]["sqlString"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .starts_with("select ")
    );

    // GraphQL renders only when `sql` is selected
    let query = |selection: &str| {
        format!("{{ Search{n}Users(payload: {{ in: {{ id: [1, 2] }} }}) {{ {selection} }} }}")
    };
    let before = renders();
    s.gql(&query("data { id }"), json!({})).await;
    assert_eq!(renders() - before, 0);
    let before = renders();
    let asked = s.gql(&query("sql data { id }"), json!({})).await;
    assert_eq!(renders() - before, 1);
    assert!(
        asked.json["data"][format!("Search{n}Users")]["sql"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .starts_with("select ")
    );

    // gRPC never renders
    let before = renders();
    s.rpc(
        &format!("Search{n}Users"),
        json!({ "payload": { "in": { "id": [1, 2] } }, "context": { "fields": "id" } }),
    )
    .await
    .unwrap();
    assert_eq!(renders() - before, 0);

    // P20: counts and complex resources nest queries without rendering
    let before = renders();
    let counted = s.http("GET", &search, None, &[("x-get-count", "1")]).await;
    assert_eq!(renders() - before, 0);
    assert_eq!(
        counted.header("x-count").unwrap().parse::<f64>().unwrap(),
        2.0
    );

    let before = renders();
    let complex = s
        .http(
            "GET",
            &format!("/test-app/service/{p}i001_post_counts:{p}posts?%3Euser_id=1"),
            None,
            &[("x-get-count", "1")],
        )
        .await;
    assert_eq!(renders() - before, 0);
    assert_eq!(complex.json.as_array().unwrap().len(), 1);
    assert_eq!(
        complex.header("x-count").unwrap().parse::<f64>().unwrap(),
        1.0
    );
}

async fn graphql(s: &Suite) {
    let (n, returning) = (s.n, s.returning);
    let field = if returning { "handle" } else { "success" };
    // declares each service type once and exposes the page limit
    let sdl = s.http("GET", "/schema", None, &[]).await.text;
    assert_eq!(sdl.matches("type serviceAppDataBaseInfo {").count(), 1);
    let r = s
        .gql(
            "{ service_healthz { db_info { dialect pageLimit } } }",
            Value::Null,
        )
        .await;
    assert_eq!(
        r.json["data"]["service_healthz"]["db_info"],
        json!({ "dialect": s.dialect, "pageLimit": 50 })
    );

    // serves service_healthz and searches with count
    let r = s
        .gql(
            &format!("{{ service_healthz {{ metadata {{ appName }} }} Search{n}Users(payload: {{ in: {{ id: [1, 2] }} }}, context: {{ orderBy: \"id:desc\" }}, options: {{ count: true }}) {{ data {{ id handle }} count sql }} }}"),
            Value::Null,
        )
        .await;
    assert!(r.json.get("errors").is_none(), "{}", r.text);
    assert_eq!(
        r.json["data"]["service_healthz"]["metadata"]["appName"],
        "test-app"
    );
    let search = &r.json["data"][format!("Search{n}Users")];
    assert_eq!(
        search["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["handle"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["bravo", "alpha"]
    );
    assert_eq!(number(&search["count"]), 2);

    // P9: an array element containing the separator was split into two
    // values (`["alpha,bravo"]` matched alpha and bravo)
    let one = s
        .gql(
            &format!("{{ Search{n}Users(payload: {{ in: {{ handle: [\"alpha,bravo\"] }} }}) {{ data {{ id }} }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(
        one.json["data"][format!("Search{n}Users")]["data"],
        json!([])
    );
    let two = s
        .gql(
            &format!("{{ Search{n}Users(payload: {{ in: {{ handle: [\"alpha\", \"bravo\"] }} }}, context: {{ orderBy: \"id\" }}) {{ data {{ id }} }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(
        ids(&two.json["data"][format!("Search{n}Users")]["data"]),
        [1, 2]
    );

    // reads with variables and mutates
    let read = s.gql(&format!("query ($id: Float!) {{ Read{n}Users(payload: {{ id: $id }}) {{ data {{ handle }} }} }}"), json!({ "id": 1 })).await;
    assert_eq!(
        read.json["data"][format!("Read{n}Users")]["data"],
        json!({ "handle": "alpha" })
    );
    let create = s.gql(&format!("mutation {{ Create{n}Users(payload: [{{ id: 20, handle: \"g\" }}]) {{ data {{ {field} }} }} }}"), Value::Null).await;
    assert!(create.json.get("errors").is_none(), "{}", create.text);
    let expected = if returning {
        json!([{ "handle": "g" }])
    } else {
        json!({ "success": true })
    };
    assert_eq!(
        create.json["data"][format!("Create{n}Users")]["data"],
        expected
    );
    let remove = s
        .gql(
            &format!("mutation {{ Delete{n}Users(payload: {{ id: 20 }}) {{ data }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(remove.json["data"][format!("Delete{n}Users")]["data"], 1);

    // accepts context.separator and the deprecated context.seperator
    for key in ["separator", "seperator"] {
        let list = s.gql(&format!("{{ Search{n}Users(payload: {{ in: {{ id: [1, 3] }} }}, context: {{ {key}: \";\", orderBy: \"id\" }}) {{ data {{ id }} }} }}"), Value::Null).await;
        assert!(list.json.get("errors").is_none(), "{key}");
        assert_eq!(
            ids(&list.json["data"][format!("Search{n}Users")]["data"]),
            [1, 3],
            "{key}"
        );
    }
    for key in ["separator", "seperator"] {
        let r = s
            .gql(
                &format!("{{ Search{n}Users(payload: {{ range: {{ id: {{ min: 1, max: 2 }} }} }}, context: {{ {key}: \";\", orderBy: \"id\" }}, options: {{ count: true }}) {{ data {{ id }} count }} }}"),
                Value::Null,
            )
            .await;
        assert!(r.json.get("errors").is_none(), "{key}");
        assert_eq!(
            ids(&r.json["data"][format!("Search{n}Users")]["data"]),
            [1, 2],
            "{key}"
        );
        assert_eq!(
            number(&r.json["data"][format!("Search{n}Users")]["count"]),
            2,
            "{key}"
        );
    }

    // returns database failures as GraphQL errors
    let r = s.gql(&format!("mutation {{ Create{n}Users(payload: [{{ id: 1, handle: \"duplicate\" }}]) {{ data {{ {field} }} }} }}"), Value::Null).await;
    assert_eq!(r.status, 200);
    let errors = r.json["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["path"], json!([format!("Create{n}Users")]));
    assert_eq!(errors[0]["message"], "Internal server error");
    assert_eq!(errors[0]["extensions"]["code"], "INTERNAL_SERVER_ERROR");
    assert!(errors[0]["extensions"]["reqId"].is_string());
    assert!(
        errors[0]["extensions"]["detail"]["result"]
            .get("sql")
            .is_none()
    );

    // only the sqlite3 & postgres type maps turn varchar(n) into a Joi max
    if matches!(s.dialect, "sqlite3" | "pg") {
        let long = "x".repeat(60);
        let r = s.gql(&format!("mutation {{ Create{n}Users(payload: [{{ id: 60, handle: \"{long}\" }}]) {{ data {{ {field} }} }} }}"), Value::Null).await;
        let error = &r.json["errors"][0];
        assert_eq!(error["message"], "Bad request: validation_error");
        assert_eq!(error["extensions"]["code"], "BAD_USER_INPUT");
        assert_eq!(
            error["extensions"]["detail"]["errorType"],
            "validation_error"
        );
    }

    // keeps the apollo-server@2 error shape
    let r = s
        .gql(
            &format!("{{ Search{n}Users(context: {{ orderBy: \"nope\" }}) {{ data {{ id }} }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(r.status, 200);
    let error = &r.json["errors"][0];
    assert_eq!(error["message"], "Bad request: context_errors");
    assert_eq!(error["extensions"]["code"], "BAD_USER_INPUT");
    assert_eq!(error["extensions"]["detail"]["errorType"], "context_errors");
    assert_eq!(
        error["extensions"]["exception"]["detail"],
        error["extensions"]["detail"]
    );

    // omits operations the permissions do not allow
    let r = s
        .gql(
            &format!("mutation {{ Create{n}RoItems(payload: [{{ id: 2 }}]) {{ sql }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(r.status, 400);
    assert_eq!(
        r.json["errors"][0]["extensions"]["code"],
        "GRAPHQL_VALIDATION_FAILED"
    );

    // P5: Apollo Client adds `__typename` to every selection and many
    // clients use fragments; each was rejected as an unknown column or crashed
    let search = format!(
        "Search{n}Users(payload: {{ in: {{ id: [1, 2] }} }}, context: {{ orderBy: \"id\" }})"
    );
    let key = format!("Search{n}Users");
    let typed = s
        .gql(
            &format!("{{ {search} {{ __typename data {{ __typename id }} }} }}"),
            Value::Null,
        )
        .await;
    assert!(typed.json.get("errors").is_none(), "{}", typed.text);
    assert_eq!(ids(&typed.json["data"][&key]["data"]), [1, 2]);
    assert_eq!(
        typed.json["data"][&key]["__typename"],
        format!("resSearch{n}Users")
    );
    assert_eq!(
        typed.json["data"][&key]["data"][0]["__typename"],
        format!("{n}Users")
    );

    // a named fragment on the response type and one inside `data`
    let named = s
        .gql(
            &format!(
                "fragment Cols on {n}Users {{ id handle }}
                 fragment Response on resSearch{n}Users {{ data {{ ...Cols }} }}
                 {{ {search} {{ ...Response }} }}"
            ),
            Value::Null,
        )
        .await;
    assert!(named.json.get("errors").is_none(), "{}", named.text);
    assert_eq!(named.json["data"][&key]["data"][0]["handle"], "alpha");

    // inline fragments at both levels (the inner one crashed the resolver)
    let inline = s
        .gql(
            &format!("{{ {search} {{ ... on resSearch{n}Users {{ data {{ ... on {n}Users {{ id }} }} }} }} }}"),
            Value::Null,
        )
        .await;
    assert!(inline.json.get("errors").is_none(), "{}", inline.text);
    assert_eq!(ids(&inline.json["data"][&key]["data"]), [1, 2]);

    // aliases select the field name, not the alias
    let aliased = s
        .gql(
            &format!("{{ {search} {{ rows: data {{ key: id name: handle }} }} }}"),
            Value::Null,
        )
        .await;
    assert!(aliased.json.get("errors").is_none(), "{}", aliased.text);
    assert_eq!(aliased.json["data"][&key]["rows"][1]["name"], "bravo");

    // @skip / @include, with variables; duplicates are dropped
    let directives = s
        .gql(
            &format!("query ($skip: Boolean!) {{ {search} {{ data {{ id id handle @skip(if: $skip) email @include(if: false) }} sql }} }}"),
            json!({ "skip": true }),
        )
        .await;
    assert!(
        directives.json.get("errors").is_none(),
        "{}",
        directives.text
    );
    let row = directives.json["data"][&key]["data"][0]
        .as_object()
        .unwrap();
    assert_eq!(row.keys().collect::<Vec<_>>(), ["id"]);
    let sql = directives.json["data"][&key]["sql"].as_str().unwrap();
    assert!(!sql.contains("handle") && !sql.contains("email"), "{sql}");

    // `data` selecting no columns uses the default columns (never an empty
    // select list); the redacted column stays out
    let defaults = s
        .gql(
            &format!("{{ {search} {{ data {{ __typename }} sql }} }}"),
            Value::Null,
        )
        .await;
    assert!(defaults.json.get("errors").is_none(), "{}", defaults.text);
    assert_eq!(
        defaults.json["data"][&key]["data"],
        json!([{ "__typename": format!("{n}Users") }, { "__typename": format!("{n}Users") }])
    );
    let sql = defaults.json["data"][&key]["sql"].as_str().unwrap();
    assert!(sql.contains("handle") && !sql.contains("secret"), "{sql}");
    let read = s
        .gql(
            &format!("{{ Read{n}Users(payload: {{ id: 1 }}) {{ data {{ __typename }} }} }}"),
            Value::Null,
        )
        .await;
    assert!(read.json.get("errors").is_none(), "{}", read.text);
    assert_eq!(
        read.json["data"][format!("Read{n}Users")]["data"],
        json!({ "__typename": format!("{n}Users") })
    );

    // a context key sent as null is absent
    let nulls = s
        .gql(
            &format!("{{ Search{n}Users(payload: {{ in: {{ id: [1, 2] }} }}, context: {{ orderBy: \"id\", page: null, limit: null, distinct: null }}) {{ data {{ id }} }} }}"),
            Value::Null,
        )
        .await;
    assert!(nulls.json.get("errors").is_none(), "{}", nulls.text);
    assert_eq!(ids(&nulls.json["data"][&key]["data"]), [1, 2]);

    // P6: a mutation selecting only `sql` returned the SQL and reported
    // success without writing; options.count was ignored without `data`
    let create = s
        .gql(
            &format!("mutation {{ Create{n}Users(payload: [{{ id: 41, handle: \"nodata\" }}]) {{ sql }} }}"),
            Value::Null,
        )
        .await;
    assert!(create.json.get("errors").is_none(), "{}", create.text);
    assert!(
        create.json["data"][format!("Create{n}Users")]["sql"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("insert")
    );
    let record = |id: i64| {
        let path = format!("/service/{}users/record?id={id}", s.p);
        async move { s.rest("GET", &path, None).await }
    };
    assert_eq!(record(41).await.json["handle"], "nodata");
    let update = s
        .gql(
            &format!("mutation {{ Update{n}Users(keys: {{ id: 41 }}, payload: {{ handle: \"renamed\" }}) {{ sql }} }}"),
            Value::Null,
        )
        .await;
    assert!(update.json.get("errors").is_none(), "{}", update.text);
    assert_eq!(record(41).await.json["handle"], "renamed");
    let remove = s
        .gql(
            &format!("mutation {{ Delete{n}Users(payload: {{ id: 41 }}) {{ sql }} }}"),
            Value::Null,
        )
        .await;
    assert!(remove.json.get("errors").is_none(), "{}", remove.text);
    assert_eq!(record(41).await.status, 404);

    let counted = s
        .gql(
            &format!("{{ Search{n}Users(payload: {{ in: {{ id: [1, 2] }} }}, options: {{ count: true }}) {{ count }} }}"),
            Value::Null,
        )
        .await;
    assert!(counted.json.get("errors").is_none(), "{}", counted.text);
    assert_eq!(number(&counted.json["data"][&key]["count"]), 2);

    // accepts GET queries, OPTIONS and the apollo health check
    let get = s
        .http(
            "GET",
            "/test-app/graphql/?query=%7B%20service_healthz%20%7B%20serviceVersion%20%7D%20%7D",
            None,
            &[("accept", "application/json")],
        )
        .await;
    assert_eq!(get.status, 200);
    assert!(
        get.json["data"]["service_healthz"]
            .get("serviceVersion")
            .is_some()
    );
    assert_eq!(s.rest("OPTIONS", "/graphql/", None).await.status, 204);
    assert_eq!(
        s.rest("POST", "/graphql", Some(json!({}))).await.status,
        404
    );
    assert_eq!(
        s.http("GET", "/.well-known/apollo/server-health", None, &[])
            .await
            .json,
        json!({ "status": "pass" })
    );
}

async fn grpc(s: &Suite) {
    let (n, returning) = (s.n, s.returning);
    let details = |e: &tonic::Status| -> Value { serde_json::from_str(e.message()).unwrap() };
    // serves healthz and searches
    assert_eq!(
        s.rpc("service_healthz", json!({})).await.unwrap()["metadata"]["appName"],
        "test-app"
    );
    let search = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "payload": { "in": { "id": [1, 2] } }, "context": { "orderBy": "id:desc", "fields": "id,handle" }, "options": { "count": true } }),
        )
        .await
        .unwrap();
    assert_eq!(
        search["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["handle"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["bravo", "alpha"]
    );
    assert_eq!(number(&search["count"]), 2);

    // P4: never renders a redacted field, but orders by it
    let err = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "context": { "fields": "id,secret" } }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    let ordered = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "context": { "orderBy": "secret:desc", "fields": "id" } }),
        )
        .await
        .unwrap();
    assert_eq!(ids(&ordered["data"]), [3, 2, 1]);

    // accepts context.separator
    let search = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "payload": { "in": { "id": [1, 3] } }, "context": { "separator": ";", "orderBy": "id", "fields": "id" }, "options": { "count": true } }),
        )
        .await
        .unwrap();
    assert_eq!(ids(&search["data"]), [1, 3]);
    assert_eq!(number(&search["count"]), 2);

    // searches by range and not_range
    let range = s.rpc(&format!("Search{n}Users"), json!({ "payload": { "range": { "id": [1, 2] } }, "context": { "orderBy": "id", "fields": "id" } })).await.unwrap();
    assert_eq!(ids(&range["data"]), [1, 2]);
    let not_range = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "payload": { "not_range": { "id": [1, 2] } }, "context": { "fields": "id" } }),
        )
        .await
        .unwrap();
    assert_eq!(ids(&not_range["data"]), [3]);

    // supports read / create / update / delete
    assert_eq!(
        s.rpc(&format!("Read{n}Users"), json!({ "id": 1 }))
            .await
            .unwrap()["handle"],
        "alpha"
    );
    let create = s
        .rpc(
            &format!("Create{n}Users"),
            json!({ "payload": [{ "id": 30, "handle": "i" }] }),
        )
        .await
        .unwrap();
    if returning {
        assert_eq!(create["data"][0]["handle"], "i");
    } else {
        assert_eq!(create, json!({ "success": true }));
    }
    let update = s
        .rpc(
            &format!("Update{n}Users"),
            json!({ "keys": { "id": 30 }, "payload": { "handle": "j" } }),
        )
        .await
        .unwrap();
    if returning {
        assert_eq!(update["handle"], "j");
    } else {
        assert_eq!(update, json!({ "success": true }));
    }
    assert_eq!(
        s.rpc(&format!("Read{n}Users"), json!({ "id": 30 }))
            .await
            .unwrap()["handle"],
        "j"
    );
    assert_eq!(
        s.rpc(&format!("Delete{n}Users"), json!({ "id": 30 }))
            .await
            .unwrap(),
        json!({ "number": 1 })
    );

    // returns NOT_FOUND for a missing record
    let e = s
        .rpc(&format!("Read{n}Users"), json!({ "id": 999 }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::NotFound);
    assert_eq!(details(&e)["message"], "BAD_REQUEST");
    assert_eq!(
        details(&e)["detail"],
        "Unique Record Not Found with those keys"
    );

    // returns INVALID_ARGUMENT for invalid requests
    let e = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "context": { "orderBy": "nope" } }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    assert_eq!(details(&e)["message"], "BAD_REQUEST");
    assert_eq!(details(&e)["detail"]["errorType"], "context_errors");

    // P8: a negative page threw while building the SQL, outside the
    // handler's try block, and the unhandled rejection ended the process
    let e = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "context": { "page": -1, "fields": "id" } }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    assert_eq!(
        details(&e)["detail"]["error"][0],
        json!({
            "field": "page",
            "error": "'page' must be a whole number of 1 or more (received -1). Pages start at 1."
        })
    );
    assert_eq!(
        s.rpc(&format!("Read{n}Users"), json!({ "id": 1 }))
            .await
            .unwrap()["handle"],
        "alpha"
    );

    // P9: each array element is one value (`["alpha,bravo"]` matched alpha
    // and bravo)
    let one = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "payload": { "in": { "handle": ["alpha,bravo"] } }, "context": { "fields": "id" } }),
        )
        .await
        .unwrap();
    // an empty repeated field is omitted on the wire
    assert_eq!(one.get("data").cloned().unwrap_or(json!([])), json!([]));
    let two = s
        .rpc(
            &format!("Search{n}Users"),
            json!({ "payload": { "in": { "handle": ["alpha", "bravo"] } }, "context": { "fields": "id", "orderBy": "id" } }),
        )
        .await
        .unwrap();
    assert_eq!(ids(&two["data"]), [1, 2]);

    // returns INTERNAL for database failures
    let e = s
        .rpc(
            &format!("Create{n}Users"),
            json!({ "payload": [{ "id": 1, "handle": "duplicate" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::Internal);
    assert_eq!(details(&e)["message"], "INTERNAL_SERVER_ERROR");

    // P3: a failure before the database call (here: middleware) was an
    // unhandled rejection that ended the process
    let boom = s
        .rpc(
            &format!("Search{n}Logs"),
            json!({ "payload": { "equal": { "msg": "boom" } } }),
        )
        .await
        .unwrap_err();
    assert_eq!(boom.code(), tonic::Code::Internal);
    let body = details(&boom);
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["message", "reqId", "detail"]);
    assert_eq!(body["message"], "INTERNAL_SERVER_ERROR");
    assert_eq!(body["detail"], "middleware bug");
    assert_eq!(body["reqId"].as_str().unwrap().len(), 36);
    assert_eq!(
        s.rpc(&format!("Read{n}Users"), json!({ "id": 1 }))
            .await
            .unwrap()["handle"],
        "alpha"
    );

    // P3: an update without changes is INVALID_ARGUMENT
    let empty = s
        .rpc(&format!("Update{n}Users"), json!({ "keys": { "id": 2 } }))
        .await
        .unwrap_err();
    assert_eq!(empty.code(), tonic::Code::InvalidArgument);
    assert_eq!(details(&empty)["detail"]["errorType"], "validation_error");

    // P7 / P13: an update of a missing row: NOT_FOUND with RETURNING (the
    // null record crashed the JSON transform: INTERNAL), else
    // `{ success: false }`
    let missing = s
        .rpc(
            &format!("Update{n}Users"),
            json!({ "keys": { "id": 999 }, "payload": { "handle": "nobody" } }),
        )
        .await;
    if returning {
        let e = missing.unwrap_err();
        assert_eq!(e.code(), tonic::Code::NotFound);
        assert_eq!(details(&e)["message"], "BAD_REQUEST");
        assert_eq!(
            details(&e)["detail"],
            "Unique Record Not Found with those keys"
        );
    } else {
        assert_eq!(missing.unwrap(), json!({ "success": false }));
    }

    // P11: JSON columns were declared google.protobuf.Struct (an object), so
    // arrays and scalars were mangled ({"0":1,"1":2}) or lost ({})
    if s.dialect == "pg" || s.dialect == "mysql2" {
        let proto = s.http("GET", "/proto", None, &[]).await.text;
        assert!(proto.contains("optional google.protobuf.Value doc = "));
        assert!(proto.contains("optional string doc = ")); // input messages
        let docs = s
            .rpc(
                &format!("Search{n}Docs"),
                json!({ "context": { "orderBy": "id" } }),
            )
            .await
            .unwrap();
        let docs: Vec<Value> = docs["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d.get("doc").cloned().unwrap_or(Value::Null))
            .collect();
        assert_eq!(
            docs,
            [
                json!({ "structValue": { "fields": {
                    "a": { "numberValue": 1 },
                    "b": { "listValue": { "values": [
                        { "boolValue": true },
                        { "nullValue": "NULL_VALUE" },
                        { "stringValue": "x" }
                    ] } }
                } } }),
                json!({ "listValue": { "values": [{ "numberValue": 1 }, { "numberValue": 2 }] } }),
                json!({ "stringValue": "abc" }),
                json!({ "numberValue": 5 }),
                json!({ "boolValue": true }),
                Value::Null, // SQL NULL: the optional field is unset
            ]
        );
    }

    // sends x-served-by as gRPC initial metadata
    let rpc = s.rpc.as_ref().unwrap();
    let served = |metadata: &tonic::metadata::MetadataMap| {
        metadata
            .get("x-served-by")
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let read = rpc
        .pool
        .get_service_by_name("service.TestApp")
        .unwrap()
        .methods()
        .find(|m| m.name() == format!("Read{n}Users"))
        .unwrap();
    let request = encode_object(&read.input(), &JsValue::from(json!({ "id": 1 }))).unwrap();
    let response = rpc
        .unary(&format!("/service.TestApp/Read{n}Users"), request)
        .await
        .unwrap();
    assert_eq!(
        served(response.metadata()).as_deref(),
        Some(HOSTNAME.as_str())
    );
    let response = rpc
        .unary("/service.TestApp/service_healthz", Vec::new())
        .await
        .unwrap();
    assert_eq!(
        served(response.metadata()).as_deref(),
        Some(HOSTNAME.as_str())
    );
    // an error answer too (grpc-js sent the metadata before the handler ran)
    assert_eq!(served(e.metadata()).as_deref(), Some(HOSTNAME.as_str()));

    // serves grpc.health.v1 from the readiness check
    use service_engine_grpc::health::ServingStatus;
    for name in ["", "service.TestApp"] {
        let response = rpc.health_check(name).await.unwrap();
        assert_eq!(
            served(response.metadata()).as_deref(),
            Some(HOSTNAME.as_str())
        );
        assert_eq!(
            serving_status(response.into_inner()),
            ServingStatus::Serving
        );
    }
    let unknown = rpc.health_check("nope").await.unwrap_err();
    assert_eq!(unknown.code(), tonic::Code::NotFound);
    assert_eq!(unknown.message(), "unknown service: nope");

    // Watch streams the current status (SERVICE_UNKNOWN for an unknown name)
    for (name, expected) in [
        ("", ServingStatus::Serving),
        ("nope", ServingStatus::ServiceUnknown),
    ] {
        use prost::Message as _;
        let mut grpc = tonic::client::Grpc::new(rpc.channel.clone());
        grpc.ready().await.unwrap();
        let request = service_engine_grpc::health::HealthCheckRequest {
            service: name.to_owned(),
        };
        let response = grpc
            .server_streaming(
                tonic::Request::new(Bytes::from(request.encode_to_vec())),
                http::uri::PathAndQuery::from_static("/grpc.health.v1.Health/Watch"),
                RawCodec,
            )
            .await
            .unwrap();
        assert_eq!(
            served(response.metadata()).as_deref(),
            Some(HOSTNAME.as_str())
        );
        let mut stream = response.into_inner();
        let first = stream.message().await.unwrap().unwrap();
        assert_eq!(serving_status(first), expected);
    }

    // unknown methods answer UNIMPLEMENTED, without the metadata (no handler ran)
    let missing = rpc
        .unary("/service.TestApp/Nope", Vec::new())
        .await
        .unwrap_err();
    assert_eq!(missing.code(), tonic::Code::Unimplemented);
    assert_eq!(served(missing.metadata()), None);
}

/// P3 / P7 on REST and GraphQL: an update that changes nothing is a
/// validation error; an update's outcome comes from the affected rows.
async fn updates(s: &Suite) {
    let (p, n, returning) = (s.p, s.n, s.returning);

    // P3: an update that changes nothing (keys only) reached knex, which
    // threw "Empty .update() call detected!" (500 / INTERNAL)
    let message = "\"value\" must include at least one field to update besides the key (id)";
    let rest_update = s
        .rest(
            "PUT",
            &format!("/service/{p}users/record?id=1"),
            Some(json!({})),
        )
        .await;
    assert_eq!(rest_update.status, 400);
    assert_eq!(rest_update.json["errorType"], "validation_error");
    assert_eq!(rest_update.json["error"]["details"][0]["message"], message);
    assert_eq!(
        rest_update.json["error"]["details"][0]["type"],
        "object.min"
    );
    let selection = if returning {
        "data { id }"
    } else {
        "data { success }"
    };
    let graphql = s
        .gql(
            &format!(
                "mutation {{ Update{n}Users(keys: {{ id: 1 }}, payload: {{}}) {{ {selection} }} }}"
            ),
            json!({}),
        )
        .await;
    let error = &graphql.json["errors"][0];
    assert_eq!(error["extensions"]["code"], "BAD_USER_INPUT");
    assert_eq!(error["message"], "Bad request: validation_error");
    assert_eq!(
        error["extensions"]["detail"]["error"]["details"][0]["message"],
        message
    );

    // P7: an update's outcome comes from the affected rows on every
    // interface (non-returning dialects answered 204 / success: true for a
    // row that doesn't exist)
    let missing = s
        .rest(
            "PUT",
            &format!("/service/{p}users/record?id=999"),
            Some(json!({ "handle": "nobody" })),
        )
        .await;
    assert_eq!(missing.status, 404);
    let existing = s
        .rest(
            "PUT",
            &format!("/service/{p}users/record?id=3"),
            // same value: still a match
            Some(json!({ "handle": "charlie" })),
        )
        .await;
    assert_eq!(existing.status, if returning { 200 } else { 204 });
    let update = |id: i64| {
        format!(
            "mutation {{ Update{n}Users(keys: {{ id: {id} }}, payload: {{ handle: \"charlie\" }}) {{ {selection} }} }}"
        )
    };
    let gql_missing = s.gql(&update(999), json!({})).await.json["data"][format!("Update{n}Users")]
        ["data"]
        .clone();
    let gql_existing =
        s.gql(&update(3), json!({})).await.json["data"][format!("Update{n}Users")]["data"].clone();
    if returning {
        assert_eq!(gql_missing, Value::Null);
        assert_eq!(number(&gql_existing["id"]), 3);
    } else {
        assert_eq!(gql_missing, json!({ "success": false }));
        assert_eq!(gql_existing, json!({ "success": true }));
    }
}

async fn sqlite_booleans(s: &Suite) {
    let (p, n) = (s.p, s.n);
    let active_of = |id: i64| async move {
        s.rest(
            "GET",
            &format!("/service/{p}users/record?id={id}&|fields=active"),
            None,
        )
        .await
        .json["active"]
            .clone()
    };

    // publishes boolean in OpenAPI, GraphQL and the proto
    let openapi = s.http("GET", "/openapi", None, &[]).await.json;
    assert_eq!(
        openapi["components"]["schemas"]["Users"]["properties"]["active"]["type"],
        "boolean"
    );
    let intro = s
        .gql(
            "{ __type(name: \"Users\") { fields { name type { name } } } }",
            Value::Null,
        )
        .await;
    let active = intro.json["data"]["__type"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "active")
        .unwrap()
        .clone();
    assert_eq!(active["type"]["name"], "Boolean");
    let proto = s.http("GET", "/proto", None, &[]).await.text;
    assert!(proto.contains("optional bool active"));

    // returns true/false, not 1/0
    let rows = s
        .rest(
            "GET",
            &format!("/service/{p}users?|fields=id,active&|orderBy=id"),
            None,
        )
        .await
        .json;
    assert_eq!(
        rows,
        json!([{ "id": 1, "active": true }, { "id": 2, "active": false }, { "id": 3, "active": true }])
    );

    // REST accepts true/false, and 1/0/"1"/"0" as alternatives
    let cases = [
        (json!(true), true),
        (json!(false), false),
        (json!(1), true),
        (json!(0), false),
        (json!("1"), true),
        (json!("0"), false),
    ];
    for (i, (value, stored)) in cases.into_iter().enumerate() {
        let id = 70 + i as i64;
        let r = s
            .rest(
                "POST",
                &format!("/service/{p}users"),
                Some(json!({ "id": id, "handle": "b", "active": value })),
            )
            .await;
        assert_eq!(r.status, 204, "{value}");
        assert_eq!(active_of(id).await, json!(stored), "{value}");
    }

    // REST rejects values that are not booleans
    for value in [json!(2), json!(-3.5), json!("yes"), json!("t")] {
        let r = s
            .rest(
                "POST",
                &format!("/service/{p}users"),
                Some(json!({ "id": 80, "handle": "b", "active": value })),
            )
            .await;
        assert_eq!(r.status, 400, "{value}");
        assert_eq!(r.json["errorType"], "validation_error");
    }
    assert_eq!(
        s.rest("GET", &format!("/service/{p}users/record?id=80"), None)
            .await
            .status,
        404
    );

    // REST search filters with true/false or 1/0
    for value in ["true", "1"] {
        assert_eq!(
            ids(&s
                .rest(
                    "GET",
                    &format!("/service/{p}users?active={value}&id.lte=3&|fields=id&|orderBy=id"),
                    None
                )
                .await
                .json),
            [1, 3],
            "{value}"
        );
    }
    for value in ["false", "0"] {
        assert_eq!(
            ids(&s
                .rest(
                    "GET",
                    &format!("/service/{p}users?active={value}&id.lte=3&|fields=id"),
                    None
                )
                .await
                .json),
            [2],
            "{value}"
        );
    }

    // GraphQL takes and returns Boolean
    let create = s.gql(&format!("mutation {{ Create{n}Users(payload: [{{ id: 90, handle: \"g\", active: false }}]) {{ data {{ success }} }} }}"), Value::Null).await;
    assert!(create.json.get("errors").is_none());
    let read = s
        .gql(
            &format!("{{ Read{n}Users(payload: {{ id: 90 }}) {{ data {{ active }} }} Search{n}Users(payload: {{ equal: {{ active: true }} }}, context: {{ orderBy: \"id\" }}) {{ data {{ id }} }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(
        read.json["data"][format!("Read{n}Users")]["data"]["active"],
        false
    );
    let found: Vec<i64> = ids(&read.json["data"][format!("Search{n}Users")]["data"])
        .into_iter()
        .filter(|id| *id <= 3)
        .collect();
    assert_eq!(found, [1, 3]);
    let numeric = s.gql(&format!("mutation {{ Create{n}Users(payload: [{{ id: 91, handle: \"g\", active: 1 }}]) {{ data {{ success }} }} }}"), Value::Null).await;
    assert_eq!(
        numeric.json["errors"][0]["extensions"]["code"],
        "GRAPHQL_VALIDATION_FAILED"
    );

    // gRPC takes and returns bool; clients on the old uint32 proto keep working
    let current = Rpc {
        pool: service_engine_grpc::service::compile(&proto).unwrap(),
        channel: s.rpc.as_ref().unwrap().channel.clone(),
    };
    current
        .call(
            &format!("Create{n}Users"),
            json!({ "payload": [{ "id": 95, "handle": "r", "active": true }] }),
        )
        .await
        .unwrap();
    assert_eq!(
        current
            .call(&format!("Read{n}Users"), json!({ "id": 95 }))
            .await
            .unwrap()["active"],
        true
    );
    let legacy = Rpc {
        pool: service_engine_grpc::service::compile(
            &proto.replace("optional bool active", "optional uint32 active"),
        )
        .unwrap(),
        channel: s.rpc.as_ref().unwrap().channel.clone(),
    };
    legacy
        .call(
            &format!("Create{n}Users"),
            json!({ "payload": [{ "id": 96, "handle": "r", "active": 0 }] }),
        )
        .await
        .unwrap();
    assert_eq!(
        legacy
            .call(&format!("Read{n}Users"), json!({ "id": 95 }))
            .await
            .unwrap()["active"],
        1
    );
    assert_eq!(active_of(96).await, json!(false));
}

async fn postgis(s: &Suite) {
    let (p, n) = (s.p, s.n);
    // searches by bounding box and returns GeoJSON
    let r = s
        .rest(
            "GET",
            &format!("/service/{p}places?area.geo_bbox=-78,38,-76,40&|orderBy=id&|fields=id,area"),
            None,
        )
        .await
        .json;
    assert_eq!(ids(&r), [1, 2]);
    assert_eq!(r[0]["area"]["type"], "Polygon");

    // searches by polygon and radius
    let polygon =
        "POLYGON((-74%2040.7%2C%20-73.9%2040.7%2C%20-73.9%2040.8%2C%20-74%2040.8%2C%20-74%2040.7))";
    assert_eq!(
        ids(&s
            .rest(
                "GET",
                &format!("/service/{p}places?pt.geo_polygon={polygon}&|fields=id"),
                None
            )
            .await
            .json),
        [3]
    );
    assert_eq!(
        ids(&s
            .rest(
                "GET",
                &format!(
                    "/service/{p}places?pt.geo_radius=-77.03,38.89,1500&|orderBy=id&|fields=id"
                ),
                None
            )
            .await
            .json),
        [1]
    );
    let near = s
        .rest(
            "GET",
            &format!(
                "/service/{p}places?pt.geo_radius=-77.03,38.89,5000&|orderBy=id&|fields=id,pt"
            ),
            None,
        )
        .await
        .json;
    assert_eq!(ids(&near), [1, 2]);
    assert_eq!(
        near[0]["pt"],
        json!({ "type": "Point", "coordinates": [-77.0365, 38.8977] })
    );

    // measures GraphQL & gRPC radius searches in meters
    let r = s.gql(&format!("{{ Search{n}Places(payload: {{ geo: {{ radius_pt: {{ long: -77.03, lat: 38.89, meters: 1500 }} }} }}) {{ data {{ id }} }} }}"), Value::Null).await;
    assert_eq!(
        ids(&r.json["data"][format!("Search{n}Places")]["data"]),
        [1]
    );
    let via = s
        .rpc(&format!("Search{n}Places"), json!({ "payload": { "geo": { "radius_pt": { "long": -77.03, "lat": 38.89, "meters": 5000 } } }, "context": { "fields": "id", "orderBy": "id" } }))
        .await
        .unwrap();
    assert_eq!(ids(&via["data"]), [1, 2]);

    // searches geo columns whose names contain underscores
    let r = s.gql(&format!("{{ Search{n}Places(payload: {{ geo: {{ bbox_home_pt: {{ xMin: -74, yMin: 40, xMax: -73, yMax: 41 }} }} }}) {{ data {{ id }} }} }}"), Value::Null).await;
    assert!(r.json.get("errors").is_none());
    assert_eq!(
        ids(&r.json["data"][format!("Search{n}Places")]["data"]),
        [3]
    );
    let via = s
        .rpc(&format!("Search{n}Places"), json!({ "payload": { "geo": { "bbox_home_pt": { "xMin": -74, "yMin": 40, "xMax": -73, "yMax": 41 } } }, "context": { "fields": "id" } }))
        .await
        .unwrap();
    assert_eq!(ids(&via["data"]), [3]);

    // exposes geo search through GraphQL & gRPC
    let r = s.gql(&format!("{{ Search{n}Places(payload: {{ geo: {{ bbox_area: {{ xMin: -74, yMin: 40, xMax: -73, yMax: 41 }} }} }}) {{ data {{ id name pt }} }} }}"), Value::Null).await;
    assert_eq!(
        r.json["data"][format!("Search{n}Places")]["data"],
        json!([{ "id": 3, "name": "times square", "pt": { "type": "Point", "coordinates": [-73.9855, 40.758] } }])
    );
    let via = s
        .rpc(&format!("Search{n}Places"), json!({ "payload": { "geo": { "bbox_area": { "xMin": -74, "yMin": 40, "xMax": -73, "yMax": 41 } } }, "context": { "fields": "id,name" } }))
        .await
        .unwrap();
    assert_eq!(via["data"], json!([{ "id": 3, "name": "times square" }]));
}

/// P17: bigint was GraphQL Float: values past 2^53 came back wrong
/// (...993 as ...992), and keys sent as numbers failed the string
/// validator, so read / update / delete by a bigint key always failed.
async fn big_ids(s: &Suite) {
    let (p, n) = (s.p, s.n);
    let intro = s
        .gql(
            &format!("{{ __type(name: \"{n}BigIds\") {{ fields {{ name type {{ name ofType {{ name }} }} }} }} }}"),
            Value::Null,
        )
        .await;
    let types: serde_json::Map<String, Value> = intro.json["data"]["__type"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            // keys are non-null wrapped
            let t = &f["type"];
            let name = if t["name"].is_null() {
                &t["ofType"]["name"]
            } else {
                &t["name"]
            };
            (f["name"].as_str().unwrap().to_owned(), name.clone())
        })
        .collect();
    assert_eq!(types["id"], "String");
    assert_eq!(types["span"], "String");

    let search = s
        .gql(
            &format!(
                "{{ Search{n}BigIds(context: {{ orderBy: \"id\" }}) {{ data {{ id span }} }} }}"
            ),
            Value::Null,
        )
        .await;
    assert_eq!(
        search.json["data"][format!("Search{n}BigIds")]["data"],
        json!([
            { "id": "42", "span": "[1,10)" },
            { "id": "9007199254740993", "span": "[5,6)" },
        ])
    );
    for id in ["42", "9007199254740993"] {
        let read = s
            .gql(
                &format!(
                    "{{ Read{n}BigIds(payload: {{ id: \"{id}\" }}) {{ data {{ id label }} }} }}"
                ),
                Value::Null,
            )
            .await;
        assert!(read.json.get("errors").is_none(), "{id}: {}", read.text);
        assert_eq!(
            read.json["data"][format!("Read{n}BigIds")]["data"]["id"],
            id
        );
    }
    let update = s
        .gql(
            &format!("mutation {{ Update{n}BigIds(keys: {{ id: \"9007199254740993\" }}, payload: {{ label: \"renamed\" }}) {{ data {{ id label }} }} }}"),
            Value::Null,
        )
        .await;
    assert_eq!(
        update.json["data"][format!("Update{n}BigIds")]["data"],
        json!({ "id": "9007199254740993", "label": "renamed" })
    );
    // REST and gRPC were already exact; they stay so
    let rest = s
        .rest(
            "GET",
            &format!("/service/{p}big_ids/record?id=9007199254740993"),
            None,
        )
        .await;
    assert_eq!(rest.json["id"], "9007199254740993");
}

#[tokio::test]
async fn integration_sqlite3() {
    suite("sqlite3").await;
}

/// The other dialects, as `SE_TEST_DIALECTS` asks.
#[tokio::test]
async fn integration_other_dialects() {
    let requested = std::env::var("SE_TEST_DIALECTS").unwrap_or_default();
    let requested: Vec<&str> = requested
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for dialect in ALL.iter().skip(1) {
        if requested.contains(&"all") || requested.contains(dialect) {
            suite(dialect).await;
        }
    }
}
