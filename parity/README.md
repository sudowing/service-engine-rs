# parity — golden fixtures and compatibility tests for service-engine

The Node implementation (`service-engine`) is the spec ([../PARITY.md](../PARITY.md)).
This harness records what it actually does over the wire, on every dialect, and
replays the same requests against any other implementation to diff the results.

It talks to targets only over HTTP and gRPC, so the target can be written in any
language. The harness itself runs on Node (>= 24).

The reference is the **published** `service-engine` npm package, pinned in
`reference/package.json` together with the database drivers (pg, mysql2, tedious,
oracledb; sqlite3 comes with service-engine). The harness borrows its dependencies
(knex, drivers, grpc-js, graphql, change-case) from that install, so it has no
`package.json` dependencies of its own. Each fixture directory's `_index.json`
records the version it was recorded from.

```sh
npm ci --prefix parity/reference
```

npm 11.20+ blocks dependency install scripts unless they are approved;
`reference/package.json` approves sqlite3's (it fetches the native binding) under
`allowScripts`. To record from unreleased Node changes, set `SE_REPO` to a built
service-engine checkout with its `node_modules` installed. To move to a new release,
bump `service-engine` in `reference/package.json`, run `npm install --prefix
parity/reference`, and re-record.

## Quick start

```sh
node parity/bin/parity.mjs db up                 # containers (Apple container / Docker / Podman)
node parity/bin/parity.mjs db prepare --dialect all
node parity/bin/parity.mjs record --dialect all  # re-record from the Node app (fixtures are committed)

# compare another implementation (started with the reference config, below)
node parity/bin/parity.mjs compare --dialect pg \
  --target http://localhost:8080 --grpc localhost:50051
```

With Docker you can use `docker compose -f parity/docker-compose.yml up -d` instead of
`db up`. The ports and credentials are the same as service-engine's
`scripts/test-databases.mjs` (copied here as `tools/test-databases.mjs`). SQLite needs no container, and the Redshift dialect
runs on the Postgres container (there is no local Redshift).

## Commands

| command | what it does |
|---|---|
| `db up\|down\|status` | manage the database containers (`tools/test-databases.mjs`, a copy of service-engine's script) |
| `db prepare --dialect D\|all` | create the parity databases/users (idempotent) |
| `seed --dialect D [--schema]` | reset the data; `--schema` also drops and recreates the DDL |
| `serve-node --dialect D` | run the Node reference app in the foreground (REST :18080, gRPC :15051) |
| `record --dialect D\|all [--no-verify]` | seed, boot the Node app, run the corpus, write `fixtures/<dialect>/`, then reseed and replay to prove the fixtures are deterministic |
| `compare --dialect D --target URL --grpc HOST:PORT` | reseed the data, replay the corpus against the target, print diffs; exits 1 on any diff |
| `list --dialect D` | list the cases that apply to a dialect |
| `config` | print the reference app configuration |

`node parity/tools/gen-querystring-goldens.mjs` re-records `fixtures/querystring.json`: how Koa 3 parses query strings and how co-body's qs parses form bodies, for 1,286 inputs (the Rust `rest::querystring` tests read it).

Case fields beyond the basics (see `lib/corpus.mjs`): `rawBodyBase64` for binary request bodies, `recordHeaders` to record extra response headers, `grpcOptions` for grpc-js channel options (the case gets a client of its own), and a `{repeat:N:text}` template for large inputs.

`compare` options: `--only REGEX` (filter case ids), `--no-seed`, `--ignore-key-order`,
`--include-crashers`, `--max-diffs N`, `--verbose`, `--json FILE` (full report and responses).

## The Rust target

`crates/service-engine/examples/parity_target.rs` boots the Rust implementation with the
reference configuration:

```sh
APP_VERSION=0.0.0-parity TZ=UTC cargo run --features oracle --example parity_target -- pg 18081
node parity/bin/parity.mjs compare --dialect pg --target http://127.0.0.1:18081 --grpc 127.0.0.1:15052
```

It serves REST, OpenAPI, GraphQL and gRPC (`-- <dialect> [rest-port] [grpc-port]`). Oracle needs `DYLD_LIBRARY_PATH`
pointing at Instant Client. The harness connects to gRPC on the first gRPC case only, so an
HTTP-only target can be compared with `--only '^(?!grpc\.)'`.

## The target app

A target must be started against the **same database** with the **same
configuration** as the Node reference app (`lib/app-config.mjs`, `node parity/bin/parity.mjs config`):

- metadata `appShortName: "parity-app"` (URL prefix `/parity-app`), title, description,
  termsOfService, name, email, url, `servers: ["http://localhost:18080"]`
- environment `APP_VERSION=0.0.0-parity`, `TZ=UTC`
- knex `migrations.tableName = "knex_migrations"` (interpolated into the survey SQL; see PARITY P-251)
- `paginationLimit: 100`
- `resourcePermissions`: `<prefix>ro_items` read only; `<prefix>hidden_items` none
- `redactedFields`: `<prefix>users: ["secret"]`
- `resourceSearchMiddleware`: `<prefix>posts` rewrites `title == "magic"` to `title = "p1"`
- `complexResources`:
  `<prefix>i001_post_counts:<prefix>posts` (groupBy `user_id`, `n: count(id)`),
  `<prefix>posts:<prefix>posts` (`title: LOWER(title)`),
  `<prefix>ro_items:<prefix>hidden_items` (held back: hidden subresource)

Resource prefixes: sqlite3 `_`, pg/redshift `public_`, mysql2 `se_parity_`,
mssql `dbo_`, oracledb `PARITY_`. Connections are in `lib/env.mjs` (`connection()`).

## Fixture schema (`lib/seed.mjs`)

On every dialect:
- `users` (keyed, redacted `secret`), `posts` (keyed, middleware)
- `memberships` (composite key), `logs` (no key), `ro_items` (read-only), `hidden_items` (unpublished)
- views `i001_post_counts` (top resource of a complex resource) and `v_users`
- `typed_values`: one column per notable type for that dialect. Row 1 is populated, row 2 is all nulls.

On Postgres also: PostGIS `places` (Point/Polygon in SRID 4326, Point in 3857, SRID 0, MultiPoint, geography), `pg_geom_native` (point/line/lseg/box/path/polygon/circle), materialized view `mv_post_counts`. Oracle also gets `mv_post_counts`.

`seed --schema` recreates the DDL; `seed` only deletes and re-inserts rows, so a running target's startup survey stays valid between runs.

## Corpus (`corpus/*.json`)

416 cases (302 REST, 66 GraphQL, 48 gRPC). Files run in name order and cases run in
file order: CRUD cases mutate state, so the order is part of the contract.

| file | covers |
|---|---|
| `00-service` | `/healthz`, `/openapi` (+debug), `/proto`, `/schema`, `/resources`, `/db_resources` (+raw), CORS, compression, 404/405/OPTIONS, Apollo health, body-parser errors |
| `10-rest-search` | every operator, typecasting quirks, error texts and ordering, duplicate keys, redacted filters, every resource kind |
| `20-rest-context` | `fields`, `orderBy`, `limit`/`page` edge values, `distinct`, `separator` (and the legacy spelling), `x-get-count` / `x-get-sql` |
| `30-rest-routing` | the 404 checklist, permissions, views, unkeyed tables, complex resources |
| `40-rest-crud` | read/create/update/delete success and failure paths, composite keys, form bodies, every column type per dialect |
| `50-rest-complex` | subquery `>` / `]` parameters, calculated fields, counts (P-089), middleware |
| `60-rest-geo` | PostGIS bbox / radius (every SRID branch) / polygon, failure modes |
| `70-rest-debug` | the `debug` category |
| `80-graphql` | introspection, every search input, context, count, fragments, `__typename`, mutations, errors, GET/OPTIONS, geo |
| `90-grpc` | every generated method kind, status codes, Struct encoding, complex and geo search |
| `95-audit` | audit regressions: `x-sql` encodings, GraphQL null arguments, subquery edge cases |
| `97-pseries` | the Node P-series fixes: `x-served-by` (P23, also on errors), `/readyz` (P2), strict `page`/`limit` (P8), redacted field selection (P4), repeated keys and `orderBy` directions (P12), empty / missing-row updates (P3, P7), mutations selecting only `sql` (P6), top-level `__typename` / fragments (P21) |

Template syntax and case fields are documented in `lib/corpus.mjs`. The type maps
(DB type → Joi / GraphQL / proto) are pure functions with no wire surface. They
are copied verbatim from service-engine into `fixtures/type-maps.json` for the
Rust unit tests.

## Core goldens (`tools/gen-core-goldens.mjs`)

`node parity/tools/gen-core-goldens.mjs` writes two oracles for the Rust unit tests,
both generated by the Node implementation itself:
- `fixtures/constants.json`: every export of service-engine's `lib/const.js`
- `fixtures/js-json.json`: `JSON.stringify` of tricky JS values (number formatting,
  Dates, Buffers, `undefined`, key order, string escapes)

`node parity/tools/gen-utils-goldens.mjs` writes `fixtures/utils.json`: about 3,600 cases for the
`utils.ts` behavior, produced by the Node functions and libraries themselves (change-case,
`Number()`/`String()`, Joi scalar rules, `searchQueryParser`, `queryContextParser`,
`contextTransformer`, `gqlParsePayload`, `stringValues`, `encodeStruct`, wkx WKB → GeoJSON,
`extractSelectedFields`, `publicationPolicy`, migration names). Random cases use a seeded PRNG,
so the file is reproducible. It runs with `TZ=UTC`.

`node parity/tools/gen-validation-goldens.mjs` writes `fixtures/validation.json`. It holds the Joi
validator of every resource on every dialect (built by the dialect's Node `joiBase` from the
recorded raw survey) and 2,000 `validateOneOrMany` cases with Joi's exact error JSON.

## Normalization (`lib/normalize.mjs`)

Only truly volatile values are scrubbed: v4 UUIDs (request ids) become `<uuid>`,
numeric `now` / `timestamp` become `<ts>`, numeric `latencyMs` / `uptimeMs` (`/readyz`) become `<ms>`,
the host name (a `hostname` field, the `x-served-by` header when a case records it) becomes
`<hostname>`, and Apollo `stacktrace` becomes `<stack>`. Seed
data uses a non-v4 UUID so it is not masked. `NaN` / `±Infinity` are kept as
`<NaN>` / `<Infinity>`. The recorded headers are listed in `RECORDED_HEADERS`.
JSON key order is compared (use `--ignore-key-order` to relax it). Cases flagged
`unorderedRows` (no ORDER BY) compare row content without row order.

## Recording notes

- Fixtures were recorded for **all six dialects** (sqlite3, pg+PostGIS, redshift-on-postgres,
  mysql2, mssql, oracledb) at Node `1c0c73f`, and each run was verified deterministic by a second
  replay. **sqlite3 was re-recorded at Node `fd15605`** (the P-series fixes, plus the
  `97-pseries` cases); the other dialects still hold the `1c0c73f` recording and need a live
  re-record (they lack the `97-pseries` cases and predate the P-series behaviour changes).
- If a case crashes the Node process, the recorder detects it, marks the fixture `nodeCrashed`,
  restarts the app and continues; `compare` skips such cases unless `--include-crashers` is
  given. At `fd15605` no case crashes (`grpc.search-invalid-value`, PARITY P-252, now answers
  `INTERNAL`); the `1c0c73f` recordings of the other dialects still carry the old crash.
- Not covered by fixtures: bunyan log lines (stdout of the target; P-230) and the
  Apollo landing page (needs `Accept: text/html`, AMBIGUOUS P-181).
