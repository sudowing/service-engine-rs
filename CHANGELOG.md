# Changelog

## Unreleased

## 2.0.1 (2026-12-06)

Updated path for promo art so it shows on crates.io.

## 2.0.0 (2026-12-05)

First release on crates.io. It serves the same REST, OpenAPI, GraphQL and gRPC interfaces as the npm package `service-engine@2.0.0`, so clients written against either work with both. A recorded corpus of that package's responses is replayed against this release on every dialect:
sqlite3 358/369, pg 402/402, redshift 368/368, mysql2 368/369, mssql 368/368, oracledb 370/370.

Both remaining differences are environmental: the SQLite version (`db_info.version` is the linked library's, 3.54.1 here and 3.44.2 in node-sqlite3 5.1.7) and how many idle connections the MySQL pool happens to hold (`/readyz` `checks.pool.free`).

### Added
- `ignite()`: REST (with OpenAPI 3), GraphQL and gRPC services with validated CRUD over the
  tables, views and materialized views of PostgreSQL (+ PostGIS), MySQL, SQLite, SQL Server,
  Redshift and Oracle (opt-in feature `oracle`). Permissions, search middleware, complex
  resources and redacted fields are configured through `IgniteOptions`.
- A schema migrator for plain `.sql` files (`service_engine::migrate::Migrator`) and a
  `service-engine` command-line tool: `migrate create | latest | up | down | rollback |
  rollback-all | list | status | unlock`. Applied migrations are tracked in `migrations` (the
  service-engine-docker image's default; or `DbConfig.migrations.table_name`) with a lock table,
  one transaction per migration. A process that finds the lock held waits for it (up to
  `MIGRATIONS_LOCK_TIMEOUT`, default 60 s; `Migrator::with_lock_timeout`), so replicas that
  start together migrate once; the lock records its holder and time. Failures explain the likely
  cause and the fix, including a knex or other tool's table of the same name. This format is
  the crate's own; knex-layout helpers (`modular_migration`, `gen_next_migration_name`) are
  included too. See README "Schema Migrations".
- `GET /readyz` readiness check: `select 1` with a timeout, plus pool and gRPC state; 200
  `ready` / `degraded` or 503 `not_ready`, cached for 1 s. Configure with
  `IgniteOptions.readiness: ReadinessOptions { timeout_ms, warn_after_ms, cache_ms }`.
  `/healthz` is the liveness check.
- The standard gRPC health service `grpc.health.v1.Health` (`Check`, `Watch`), backed by the
  same check.
- `hostname` in the `/healthz` and `/readyz` bodies, and `x-served-by: <hostname>` on every HTTP
  response (errors included) and as gRPC initial metadata. Disable with
  `IgniteOptions.served_by_header = false`.
- Logging through `tracing`, or the npm package's bunyan JSON lines with
  `IgniteOptions.log_format = LogFormat::Bunyan`.
- TLS for Postgres, Redshift and MySQL (`SslConfig`, rustls with Mozilla's roots) and SQL
  Server (`encrypt`, `trust_server_certificate`).
- Request bodies with `Content-Encoding: gzip`, `deflate` or `br` are decoded.
- Startup warns when two database resources publish the same name.
- Helpers: `cast_boolean`, `extract_permissions`, `Client::supports_return`,
  `init_post_processing`.

### Behaviour worth knowing
- A panic while handling a request (usually in a search middleware) is answered with REST 500,
  GraphQL `INTERNAL_SERVER_ERROR` or gRPC `INTERNAL`; the server keeps serving.
- An update with only key fields answers a validation error on every interface; updating a
  missing row answers REST 404, GraphQL `{ success: false }` and gRPC `NOT_FOUND`.
- A redacted field can't be selected: `|fields=id,secret` answers 400 / `BAD_USER_INPUT` /
  `INVALID_ARGUMENT` like an unknown column. Complex resources inherit their top resource's
  redactions.
- `page` and `limit` must be whole numbers of 1 or more on every interface; a `limit` above
  `pagination_limit` is capped.
- Ambiguous REST query strings answer 400 with an explanation: a single-value filter sent twice,
  repeated `|page` / `|limit` / `|separator` / `|distinct`, an `orderBy` direction other than
  `asc` / `desc`, empty numbers and list items. A repeated `|fields` / `|orderBy` combines;
  non-ASCII `x-sql` is percent-encoded with `x-sql-encoding: uri-component`.
- GraphQL / gRPC list values reach search middleware as arrays.
- gRPC JSON columns are `google.protobuf.Value`; Postgres `bigint` (and `int4range` /
  `int8range`) is GraphQL `String`.
- SQL Server pages past the first without `orderBy` order by the key; SQLite numeric filters
  on a view's expression columns compare as numbers; on Oracle, paged searches don't return
  knex's `ROWNUM_` paging column.
- SQL is rendered to text only when requested (`x-get-sql`, `/debug/`, GraphQL `sql`); counts
  run alongside the search with bound parameters; the GraphQL schema and the `.proto` are built
  once at startup.

### Known gaps
- `/readyz`: `uptimeMs` counts from `ignite()`; network errors carry no `driverCode`. On SQLite
  and MySQL (sqlx pools) the number of open connections can differ from knex's: sqlx pings a
  released connection before it is idle again, and a request arriving meanwhile opens another
  one, so `free` may be higher than the npm package reports.
- `db_info.version` on SQLite reports the SQLite library the crate links (bundled by
  `libsqlite3-sys`).
- An unsupported proto import reports protox's "file not found" (the generated proto never has
  one).
- Oracle needs Oracle Instant Client at runtime.
