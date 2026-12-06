# PARITY.md — behavior spec for the Rust port of `service-engine`

The Node package is the spec. Every item below is observable behavior that the Rust
port must reproduce **1-for-1**, including quirks and apparent bugs. Do not "fix"
anything here without recording the decision on the item.

- **Baseline:** `~/Documents/repos/service-engine`, branch `feature/ai-refactor`,
  commit `1c0c73f8ccbab0b5eac76c0a028f2257bc62ddbd` (package.json says `1.9.1`; the
  README/CHANGELOG describe this tree as the unreleased 2.0). **Updated baseline:** the
  Node P-series fixes (P1–P29) up to `fd15605` are ported; where they changed an item below,
  the item says so ("Superseded by" / "No longer a divergence").
- **Citations** are `src/<file>:<line>` relative to that repo.
- **IDs** (`P-xxx`) are stable so later phases can tick them off. Checkbox = covered
  by a passing Rust test or parity fixture.
- `AMBIGUOUS:` marks behavior where intent is unclear or the output depends on a
  third-party library (Joi, knex, Koa, Apollo, protobufjs, bunyan, driver). Those
  must be settled by **golden fixtures** (prompt 2), not by reasoning.
- "JS key order" means insertion order, **except** integer-like keys
  (`"0"`…`"4294967294"`), which JS objects enumerate first in ascending numeric
  order. Anywhere the Node code builds an object keyed by column/resource name,
  the Rust port must reproduce that ordering (use an ordered map with JS
  semantics).

---

## 1. Public API (`src/index.ts`)

### 1.1 Exports
- [x] **P-001** `ignite(options)` async → `{ App, logger, apolloServer, AppShortName, grpcService }` (`src/index.ts:43-178`).
- [x] **P-002** `StartupError` class: `name = "StartupError"`, `code: string`, `message`, `detail: Record<string, unknown>` (`src/setup.ts:37-47`). Codes: `UNSUPPORTED_CHARACTER_IN_DB`, `BAD_CONFIG_COMPLEX_RESOURCE`, `BAD_GRPC_BIND`, `SOFT_DELETE_REMOVED`.
- [x] **P-003** `permit()` builder (`src/utils.ts:945-1001`): `create() read() update() delete() crud() none()` chainable, `get()` → bitmask. Flags: create=1, read=2, update=4, delete=8, crud=15 (`src/const.ts:258-264`). `none()` resets to 0 (later calls in a chain still OR in).
- [x] **P-004** `initPostProcessing(knexConfig)` (`src/utils.ts:916-929`): non-mysql config returned unchanged; mysql adds `postProcessResponse` that unwraps `[rows, fields]` to `rows` when `result[0]` is an Array. AMBIGUOUS: knex-specific; the Rust equivalent must at least make mysql survey rows usable (Node **requires** this for mysql: without it `getRows` returns `[rows, fields]`, `src/setup.ts:75`).
- [x] **P-005** `genNextMigrationName({ date, id, args })` (`src/utils.ts:1242-1251`): `${YYYYMMDDHHMMSS from date.toISOString() digits[0..14]}_${id}_${snakeCase(args.length ? args.join("-") : "migration_by_sql_dir")}` (change-case v5 `snakeCase`).
- [x] **P-006** `modularMigration(dirname, filename)` (`src/utils.ts:1319-1326`): `id = filename.replace(dirname, "").split("_")[1]`; recursively lists `${dirname}/sql/${id}`; files whose path matches `/[\\/]up[\\/]/` go to `up`, everything else to `down`; each list sorted lexicographically; returns `{ up(knex), down(knex) }` that run each file's contents via `knex.schema.raw(...)` chained, or return `knex` unchanged when empty (`src/utils.ts:1259-1311`). AMBIGUOUS: knex-coupled; Rust needs an equivalent migration hook.
- [x] **P-007** Deep-import surface (`lib/const`, `lib/utils`, …) is consumed by `service-engine-docker`; deprecated aliases are kept explicitly for it (`SEPERATOR`, `PIPE_SEPERATOR`, `COMPLEX_RESOLVER_SEPERATOR`, `getFirstIfSeperated`, `seperateByKeyPrefix`, `DD_BASE`, `metersToDecimalDegrees`, `SYMBOL_SOFT_DELETE`, `JOI_SOFT_DELETE_FLAG`, `softDeleteFields`). AMBIGUOUS: decide in prompt 3 how much of the deep-import surface the Rust crate exposes. **DECIDED 2026-11-27: not mirrored.** The misspelled/deprecated aliases are not in the Rust API (`PIPE_SEPERATOR`, `COMPLEX_RESOLVER_SEPERATOR`, `DD_BASE`, `metersToDecimalDegrees`, `JOI_SOFT_DELETE_FLAG` removed; `SEPERATOR` is `LEGACY_SEPARATOR_KEY`). The `seperator` context key is still accepted on input (P-115). `constants::tests::NOT_PORTED` lists the golden exports left out.

### 1.2 `ignite` options (`src/index.ts:43-63`)
| option | type | default | notes |
|---|---|---|---|
| `db` | knex instance | required | client name read from `db.client.config.client`; `migrations.tableName` optional |
| `metadata` | object | required | **mutated**: adds `appName`, `routerPrefix`, `db_info` |
| `resourceSearchMiddleware` | `{ [resourceName]: (obj) => obj }` | none | search only |
| `complexResources` | `[{ topResourceName, subResourceName, calculatedFields, groupBy? }]` | `[]` | |
| `systemPermissions` | permit() | `PERMIT_CRUD` (15) | |
| `resourcePermissions` | `{ [name]: permit() }` | `{}` | overrides system **entirely** for that resource |
| `paginationLimit` | string \| number | 250 | `Number(x)`; `NaN` propagates (P-212) |
| `grpcPort` | string \| number | 50051 | falsy → default |
| `redactedFields` | `{ [resourceName]: string[] }` | `{}` | |
- [x] **P-010** Defaults and coercions as in the table (`src/index.ts:71-118`, `src/const.ts:1,219`).
- [x] **P-011** `metadata.appName = metadata.appShortName || "service-engine-app"`; `metadata.routerPrefix = "/" + appName` (`src/index.ts:79-80`).
- [x] **P-012** `AppShortName = pascalCase(metadata.appShortName)` (`src/setup.ts:283`) — uses `appShortName`, not `appName`. AMBIGUOUS: missing `appShortName` makes change-case throw at startup (no default). Replicate the failure.
- [x] **P-013** `metadata.servers` must be an array: OpenAPI generation calls `servers.map` (`src/rest/openapi.ts:535`) → startup throws `TypeError` if absent. Replicate. **Superseded by Node `abd70d8` (P22):** `servers` is optional (absent or falsy = empty list, OpenAPI keeps its default server; a single URL string is accepted).
- [x] **P-014** `metadata.db_info = { dialect: <knex client name>, version: <versionQuery row 0 .db_version>, pageLimit }` (`src/setup.ts:82-86`).
- [x] **P-015** `hardDelete` is always `true` (`src/index.ts:113`).
- [x] **P-016** Env `ENABLE_HARD_DELETE`: if defined and `castBoolean(value)` is false (`""`, `"f"`, `"false"`, `"0"`) → log fatal `{ summary: "soft delete removed", detail: SOFT_DELETE_REMOVED }` msg `startup_failed`, throw `StartupError("SOFT_DELETE_REMOVED", SOFT_DELETE_REMOVED, { ENABLE_HARD_DELETE })` (`src/index.ts:89-98`). Any other value (e.g. `"true"`, `"no"`) starts normally. This check runs **before** `prepare()` (no DB queries).
- [x] **P-017** Env `APP_VERSION` → else `npm_package_version` → else `"99.98.976"` is `SERVICE_VERSION` (`src/const.ts:221-222`). Rust: read the same env vars at startup.
- [x] **P-018** Supported clients: `pg`, `redshift`, `sqlite3`, `mysql`, `mysql2`, `mssql`, `oracledb`; anything else throws `Error("unsupported db engine: postgres, mysql, mssql, redshift, sqlite3, oracledb only")` (`src/dialects/index.ts:21-37`).
- [x] **P-019** `supportsReturn` (RETURNING on insert/update) only for `pg` and `mssql` (`src/utils.ts:936-937`).

### 1.3 Return value
- [x] **P-020** `App`: an HTTP app not yet listening (consumer calls `App.listen(port)`); `DEFAULT_REST_PORT = 8080` exists in const but is not applied by `ignite` (`src/const.ts:2`).
- [x] **P-021** `grpcService`: already bound and serving on `0.0.0.0:<grpcPort>`, insecure credentials, **before** `ignite` resolves (`src/setup.ts:328-351`).
- [x] **P-022** `apolloServer.graphqlPath = "/<appName>/graphql/"` (`src/index.ts:121-132`).
- [x] **P-023** `logger` is the bunyan logger (see §19). `AppShortName` string.

---

## 2. Startup sequence (`src/setup.ts:49-354`)
- [x] **P-030** Order: (1) pick dialect; (2) run `dbSurveyQuery` and `versionQuery` in parallel; rows = `.rows` if present else result (`src/setup.ts:64-80`); (3) set `metadata.db_info`; (4) unsupported-name check; (5) build validators + `dbResources`; (6) delete redacted columns from `dbResources`; (7) `mapSchemaResources`; (8) geometry columns (pg only); (9) construct Resources; (10) complex resources; (11) warn about held-back complex resources; (12) GraphQL module; (13) gRPC module; (14) REST routers (which builds GraphQL **again**); (15) write proto file; (16) bind gRPC.
- [x] **P-031** Unsupported-name check (`src/setup.ts:88-139`): for each survey row whose resource is published-or-used-by-complex, flag if any of `resource_schema`, `resource_name`, `resource_column_name` is non-empty **and** the count of `/[0-9a-zA-Z_]+/g` matches ≠ 1. "Unpublished" = not used by any complex resource **and** no `create/read/update/delete` permitted via `permitted()` (P-151). On failure: log fatal `{ summary: "unsupported character breaking GraphqL Schema", detail, problemResources, fieldsOfConcern }` msg `startup_failed`; throw `StartupError("UNSUPPORTED_CHARACTER_IN_DB", UNSUPPORTED_CHARACTER_IN_DB, { problemResources, fieldsOfConcern })`. `problemResources` are the raw survey rows.
- [x] **P-032** Resource name = `${resource_schema}_${resource_name}` everywhere (`src/utils.ts:705`). **SQLite schema is `''`, so names are `_<table>`** (`src/dialects/sqlite3.ts:165`). AMBIGUOUS: README permission examples (`'public.some_table'`, `'some_table'`) contradict the code; follow the code.
- [x] **P-033** Redacted columns are deleted from `dbResources` only (`src/setup.ts:149-157`); validators keep them (queryable, P-140).
- [x] **P-034** `mapSchemaResources[name] = { resource_schema, resource_name }` (`src/setup.ts:159-168`).
- [x] **P-035** Geometry columns: only when the dialect has `dbGeometryColumns` (pg only, `src/dialects/index.ts:15-18`) **and** a resource named `public_geometry_columns` exists in the survey. `geoFields[name][column] = { type, srid }` (`src/setup.ts:170-188`).
- [x] **P-036** Resources are built in survey order of first appearance; each gets `middlewareFn = middleware[name]`, `geoFields[name]`, `redactedFields[name] || []` (`src/setup.ts:191-209`).
- [x] **P-037** Complex resources (`src/setup.ts:212-252`): if top or sub missing from `dbResources` → fatal log `{ summary: "bad configuration", detail, complex_query: { topResourceName, subResourceName } }` + `StartupError("BAD_CONFIG_COMPLEX_RESOURCE", …, { complex_query })`. Name `"top:sub"`, validator & schemaResource of **top**, middleware `middleware["top:sub"]`, `geoFields["top:sub"]` (always undefined, see P-226), `redactedFields["top:sub"]`. Appended after all plain resources.
- [x] **P-038** Warning (`src/setup.ts:256-271`): for each complex resource not search-published whose own entry is absent, that is `permitted(name,"read")`, and whose sub is not search-published → `logger.warn({ complexResource, subResource }, 'complex resource not published: its subresource is not readable. Grant it explicitly to publish it: resourcePermissions: { "<name>": permit().read() }')`.
- [x] **P-039** `gqlSchema` and `grpcSchema` **mutate `dbResources`**: for every complex resource, `dbResources["top:sub"] = dbResources[top]` (same object) (`src/graphql/schema.ts:274-279`, `src/grpc/proto.ts:237-242`). This makes complex resources appear in `/db_resources` (P-064).
- [x] **P-040** Proto text written to `<package lib dir>/service.proto` then loaded with `keepCase: true, longs: String, enums: String, bytes: Array` (`src/setup.ts:29,316-322`). Rust: the file-write side effect is AMBIGUOUS (decide whether to keep it). **DECIDED 2026-11-27: not kept.** The proto is compiled in memory and served at `GET /proto`; a Rust crate has no package `lib/` directory to write to. **No longer a divergence:** Node `18c4883` (P14) builds the definition in memory too, resolving well-known imports (`google/protobuf/struct.proto`) from bundled definitions; Rust uses protox's `GoogleFileResolver` (test `service::tests::compiles_in_memory_with_bundled_well_known_types`). Only the error text for an unsupported import differs (protox "file not found" vs Node "unsupported proto import: X"); the generated proto never has one.
- [x] **P-041** gRPC bind failure → fatal log `{ summary: "gRPC service not bound to port", detail: BAD_GRPC_BIND, error, port }` + `StartupError("BAD_GRPC_BIND", BAD_GRPC_BIND, { port: grpcPort, error })` (`src/setup.ts:328-351`).
- [x] **P-042** After setup: `logger.info(author, "🤝 Let's do some work together!")` (`src/index.ts:176`, `src/credit.ts`).

---

## 3. HTTP server pipeline (`src/index.ts:135-173`)
Middleware order (each must be reproduced, including what runs before the request id is assigned):
1. CORS (`@koa/cors@5` defaults). AMBIGUOUS: capture default headers (`Access-Control-Allow-Origin`, allowed methods, preflight `204`) in fixtures.
2. Body parser (`@koa/bodyparser@6`), parsing **all** methods incl. GET/HEAD/OPTIONS/DELETE (`src/index.ts:141-149`). Default enabled types/limits per library (AMBIGUOUS: capture json/form behavior, size limits, strict-JSON).
   - [x] **P-050** On parse error: `logger.error({ err }, "body parse error")`, respond **422** with plaintext body `body parse error` (`ctx.throw` replaces the JSON body, `src/index.ts:150-164`). No `x-request-id` header (request id middleware has not run).
3. [ ] **P-051** Request id (`src/middleware.ts:11-29`): random UUID v4 → response header `x-request-id`; `ctx.state = { reqId }`; `logger.debug({ reqId, method, url }, "service_call")`.
4. Compression (`koa-compress@5` defaults: gzip/deflate/br negotiation, threshold). AMBIGUOUS: fixtures should send no `Accept-Encoding` by default and include one compressed case.
5. App router + `allowedMethods()` (P-060…).
6. Service router (prefix `/<appName>`) + `allowedMethods()` (P-070…).
7. GraphQL middleware (P-180…).
- [x] **P-052** Unmatched requests fall through to the framework default: **404**, body `Not Found`, `text/plain; charset=utf-8`.
- [x] **P-053** Koa response conventions: object/array body → `application/json; charset=utf-8`, compact `JSON.stringify` (no spaces, `undefined` keys dropped); string body → `text/plain; charset=utf-8` (Koa would use `text/html` if the string started with `<`); `Content-Length` set; explicit `ctx.status = 404` without body → `Not Found` text; 204 → no body.
- [x] **P-054** Uncaught exception inside a handler → **500**, body `Internal Server Error` (text), error printed to stderr by Koa's default `error` handler. Several paths reach this (P-121, P-125, P-226).
- [x] **P-055** `allowedMethods()` behavior from `@koa/router@15`: `HEAD` auto-served for `GET` routes; on a matched path with an unregistered method → **405** with `Allow` header; non-preflight `OPTIONS` on a matched path → **200** with `Allow` header and empty body. AMBIGUOUS: capture exact `Allow` values in fixtures.
- [x] **P-056** Router trailing-slash handling is non-strict: `/<app>/service/res/` matches `/:category/:resource` (search). `…/record/` matches the record route but is answered with the 404 checklist (P-073).

---

## 4. REST: app routes (`src/rest/routers.ts:90-135`, no prefix)
- [x] **P-060** `GET /proto` → proto text (byte-identical to §16), `text/plain`.
- [x] **P-061** `GET /schema` → full GraphQL SDL (byte-identical to §14), `text/plain`. Includes the `Mutation` block when any mutation exists.
- [x] **P-062** `GET /healthz` → `{ serviceVersion, timestamp: Date.now() ms, metadata: <metadata minus db_info>, db_info }`. `metadata` therefore includes `appName`, `routerPrefix` and every user key.
- [x] **P-063** `GET /openapi` → OpenAPI doc (§12); `?debug=<non-empty>` → debug variant. Both are computed once at startup.
- [x] **P-064** `GET /db_resources` → `{ [name]: { [column]: <raw survey row> } }` for **published** names (policy `.any`), including complex `top:sub` entries (P-039), redacted columns removed. `?resource=<name>` that is published → `{ [name]: … }`; otherwise the full map.
- [x] **P-065** `GET /db_resources/raw` → raw survey rows of published plain resources. AMBIGUOUS: rows are **not** filtered for redacted columns (leaks redacted column names/types). Replicate.
- [x] **P-066** `GET /resources` → `{ [published name]: report }` where `report = { create, read, update, delete, search }`, each `{ [field]: { type, required, keyComponent, geoqueryType, jsonType, softDeleteFlag, updateDisabled, createRequired, createDisabled } }` (functions `typecast`/`validate` are dropped by JSON) (`src/rest/routers.ts:49-53`, `src/utils.ts:215-250`).

---

## 5. REST: resource routes (`src/rest/routers.ts:148-154`, `src/rest/views.ts`)
Routes under prefix `/<appName>`: `GET|POST /:category/:resource`, `GET|POST|PUT|DELETE /:category/:resource/record`.

### 5.1 Routing & 404 checklist
- [x] **P-070** Operation map (`src/rest/routers.ts:12-17`): `POST` collection → create; `GET` collection → search; `GET` record → read; `PUT` record → update; `DELETE` record → delete. `POST` record has no operation.
- [x] **P-071** `record` = request path ends with `/record` (`src/rest/views.ts:10-11,43`).
- [x] **P-072** 404 with JSON body `SERVICE_RESOURCE_NOT_FOUND_BODY` (`src/const.ts:224-233`) when: category not `service`/`debug`; no operation; resource unknown; resource not published for that operation (policy, §10); record route on a resource with no key components; path ends with `/record/` (`src/rest/views.ts:57-68`).
- [x] **P-073** Body text of the checklist is exact (message + 5 checklist strings, in order).

### 5.2 Input assembly
- [x] **P-074** Query string → `{ payload, context, apiType: "REST" }`: keys starting with `|` go to context with the **first** `|` removed; all other keys (including `>x` and `]x`) go to payload (`src/rest/views.ts:14-22`). Query-string parsing is Node `querystring` semantics (`+` → space, percent-decoding; **repeated keys become arrays**, see P-118).
- [x] **P-075** `POST`: `payload = request body` (query-string payload keys are **discarded**; context still from query string) (`src/rest/views.ts:78-89`).
- [x] **P-076** `PUT`/`DELETE`: `payload = { ...body minus unique-key fields, ...query-string payload }` (keys come from the query string).
- [x] **P-077** `DELETE` sets `hardDelete = true` (`src/rest/views.ts:99-103`).
- [x] **P-078** Complex resources route through `callComplexResource` (P-160), others call `resource[operation]({ ...payload, requestId })`.

### 5.3 Responses
- [x] **P-079** Service error (validation/context) → **400**, body = `{ errorType, error }` (§8.4) (`src/rest/views.ts:177-181`).
- [x] **P-080** `x-get-sql` request header non-empty (any value, incl. `"false"`) → response header `x-sql: <sql string>`, for both `service` and `debug` (`src/rest/views.ts:118-120`).
- [x] **P-081** `category = service` executes the SQL and passes records through `transformRecords` (§9). DB error → **500**, `records = [{ error: <driver error object>, request_detail: { category, resource, method, record, reqId, operation, sql } }]`, logged `logger.error(records[0], "db_call_failed")` (`src/rest/views.ts:122-144`). AMBIGUOUS: the serialized `error` is driver-specific (enumerable props of the JS driver error); fixtures will show what is achievable.
- [x] **P-082** Output selection (`src/rest/views.ts:183-208`):
  - record route: records is array → `records[0]`; not array (delete count) → `{ "count": <n> }`.
  - collection `GET` → records array.
  - collection `POST`: array body → records array; object body → `records[0]`.
  - DB error case: the same selection applies to the error array (search → full array; record/POST-object → first element).
- [x] **P-083** Non-returning dialects (`supportsReturn = false`): `service` create/update that succeeded → **204** no body (`src/rest/views.ts:214-222`). Failure stays 500 (O20). `debug` never 204s.
- [x] **P-084** Output `null`/`undefined` (e.g. read with no match, or `records[0]` of empty insert result) → **404** plaintext `Not Found` (`src/rest/views.ts:224-227`).
- [x] **P-085** Successful create returns **200** (not 201; README is wrong).
- [x] **P-086** Delete returns `{ "count": n }` with 200 even when `n = 0`.
- [x] **P-087** `debug` category body: `{ now, reqId, url, record, method, category, resource, operation, input, serviceResponse }` (`src/rest/views.ts:196-207`); `serviceResponse = { result: { …, sqlString } }` with `sql` deleted. Key order differs: search result is `{ query, context, sqlString }` (`src/class.ts:395-399`); others `{ context, query, sqlString }` (`src/class.ts:131`). `input` is the `{ payload, context, apiType }` object after P-075/P-076 (complex splitting does not modify it).
- [x] **P-088** Count (`src/rest/views.ts:146-174`): only `service` + search + `x-get-count` header non-empty + DB call succeeded. Re-runs search with `orderBy`, `page`, `limit` removed from context, wraps with `genCountQuery` (P-130), sets `x-count: <count>` (stringified; pg returns a string, sqlite a number). **Superseded by P19 (Node `0eced3a`):** the count is built from the validated search query and runs concurrently with it (`tokio::try_join!`); either failure is the logged `db_call_failed` 500 without `x-count`.
- [x] **P-089** AMBIGUOUS (bug, replicate): for complex resources, the count call re-splits `payload.payload`, which the first call already replaced with the top-only payload, so the **count ignores subquery (`>`) filters and `]` context** (`src/utils.ts:798-811` + `src/rest/views.ts:152-166`). **Fixed by P19/P1 (Node `0eced3a`):** the count comes from the query that produced the rows.

---

## 6. Query language (`src/utils.ts`, `src/const.ts`)

### 6.1 Payload keys: `field.operation=value`
- [x] **P-100** `parseFieldAndOperation`: `key.split(".")` → `[field, op]`; missing op → `equal`. Only the first two segments are used (`a.b.c` → field `a`, op `b`) (`src/utils.ts:347-353`).
- [x] **P-101** Supported operations and multi-value flag (`src/const.ts:81-98`): `equal gt gte lt lte not like null not_null` (single); `in not_in range not_range geo_bbox geo_radius` (multi); `geo_polygon` (single).
- [x] **P-102** Required arg counts: `range 2, not_range 2, geo_bbox 4, geo_radius 3` (`src/const.ts:99-104`).
- [x] **P-103** SQL operators: `gt > · gte >= · lt < · lte <= · equal = · like like · not <>` (`src/const.ts:189-196`).
- [x] **P-104** Field type comes from the **unmodified** resource validator (includes redacted fields) (`src/utils.ts:411-413`, `src/utils.ts:587-593`).

### 6.2 Typecasting (`src/utils.ts:43-97`)
- [x] **P-105** `string` → `String(x)`; `number` → `Number(x)`, NaN → the string `number conversion failed to provide meaningful value (<x> = NaN)`; `boolean` → `false` if x ∈ `["", "f", "false", "0"]` else `Boolean(x)` (so `"no"`, `"FALSE"` → `true`); other → unchanged. JS `Number()` semantics apply (`""` → 0, `" 12 "` → 12, `"0x10"` → 16, `"1e3"` → 1000, `"Infinity"` → Infinity).

### 6.3 `searchQueryParser` (`src/utils.ts:398-459`)
- [x] **P-106** Separator = context `separator` (or legacy `seperator`) else `,`.
- [x] **P-107** Multi-value op on a known field: split raw value by separator, typecast each, push `{ field, error: "'<op>' operation requires <n> args. <m> were provided." }` when count is wrong (`src/utils.ts:302-303`), validate each value; failures produce **one** error `{ field, error }` whose text is the failed values' **original inputs** formatted `'<field>' argument #<i>: <original>` joined with `,`, where `<i>` is the index **within the failures list** (0-based), not the value position (`src/utils.ts:20-37,309-310,431-434`). The component value is the array of **successfully validated** values only.
- [x] **P-108** Single-value op: validate `typecast(raw)` against the field schema. Error text uses Joi's `_original` (the input value), **not** the Joi message: `'<field>': <original>` (`src/utils.ts:274-277,442-451`).
- [x] **P-109** Errors, in precedence: validation error → `'<field>': <original>`; unknown field → `'<field>' is not a supported property on this resource`; unknown op → `'<op>' operation not supported` (`src/utils.ts:284-294`). Unknown field with a multi-value op name goes through the single-value branch (schema missing).
- [x] **P-110** AMBIGUOUS (quirk, replicate): if validation fails but `_original` is falsy (`""`, `0`, `false`), **no error is recorded** and the component is pushed with `value: undefined` (`src/utils.ts:446`). E.g. `name=` on a string field (Joi rejects empty strings) → silent undefined binding → knex throws when building SQL → 500 (P-054). Note `age=` on a number field casts to `0` and **matches 0**.
- [x] **P-111** Every entry produces a component `{ field, rawValue, operation, type, value }` even when it also produced an error.
- [x] **P-112** AMBIGUOUS (ordering): entries are processed concurrently with `Promise.all`; `errors` and `components` are pushed as each async validation settles. Arg-count errors are pushed synchronously first; single-value and multi-value results settle after different numbers of microtask ticks. **Component order determines WHERE-clause order in the SQL** (visible via `x-sql`/debug). Fixtures must pin this; the Rust port must emulate the resulting order exactly. **Resolved (prompt 5):** with Joi 18 on Node 26 every entry settles after the same number of microtask ticks, so the order is deterministic: arg-count errors first (entry order), then each entry's other error and its component in entry order. Verified on 20,000 random queries against the real parser; pinned by `parity/fixtures/utils.json` (`searchQueryParser`).
- [x] **P-113** The returned error object list is returned as `error` with `errorType: "context_errors"` (logged as `validation_error`, P-127).

### 6.4 Context (`|key` in REST, `context` arg in GraphQL/gRPC)
- [x] **P-114** Recognized keys and defaults (`src/const.ts:142-151`): `fields` (undef), `separator` (`,`), `notWhere` (undef), `statementContext` (`"and"`), `orderBy` (undef), `distinct` (undef), `page` (undef), `limit` (undef). Unknown keys are ignored silently.
- [x] **P-115** Legacy alias `seperator` → `separator`; canonical wins if both present; alias key removed (`src/utils.ts:768-780`). Applied in `contextParser`, `queryContextParser`, GraphQL & gRPC resolvers.
- [x] **P-116** REST transforms only (`src/utils.ts:361-386,488-491`): `separator` → `String`; `fields` → split on `,`; `orderBy` → split on `,`, each `column[:dir]` → `{ column, order: dir === "desc" ? "desc" : "asc" }` (case-sensitive: `DESC` → asc); `distinct` → `castBoolean`; `page`/`limit` → `Number`; `notWhere` → `!castBoolean(x)` (inverted); any other → `false`. GraphQL/gRPC values are used as-is (their resolvers pre-transform `orderBy`, and gRPC `fields`).
- [x] **P-117** `fields`/`orderBy` columns are checked against the **unmodified** validator (redacted fields allowed). Unknown → error `{ field: "fields"|"orderBy", error: "'<key>' in context does not support submitted fields: a, b" }` (joined `", "`) and the key is left at its default (`src/utils.ts:494-510`). AMBIGUOUS (leak, replicate): `|fields=<redacted column>` returns the redacted column.
- [x] **P-118** AMBIGUOUS: duplicate query keys arrive as arrays. Single-value ops: `String(["a","b"])` → `"a,b"`; `Number([...])` → NaN path. Multi-value ops: `rawValue.split` throws → 500. Context: `Number([...])` → NaN; `fields`/`orderBy` → `.split` throws → 500.
- [x] **P-119** `notWhere` and `statementContext` are parsed and echoed (debug) but **not applied** to SQL.

### 6.5 Pagination (`src/class.ts:347-351`, `src/database.ts:172-177`)
- [x] **P-120** Search `limit = (context.limit && context.limit <= pageLimit) ? context.limit : pageLimit`. So 0/NaN/absent/over-limit → `pageLimit`; **negative** limits pass through (knex then drops an invalid limit → no LIMIT clause; AMBIGUOUS, fixture).
- [x] **P-121** `offset = ((page || 1) - 1) * (limit || 100)`. AMBIGUOUS: knex's rendering of `offset 0` and negative offsets — fixture.
- [x] **P-122** `orderBy` → `ORDER BY col asc|desc, …` in order; absent → no ORDER BY.
- [x] **P-123** `distinct` truthy → `SELECT DISTINCT <fields>`.

---

## 7. SQL generation (`src/database.ts`, `src/class.ts`)
All SQL text must be identical to what knex 3 produces for the given dialect (quoting, bindings, `?`/`$n`/`@pN`/`:n` placeholders, `limit`/`offset`/`top`/`fetch` syntax). `src/tests/database.spec.ts` pins much of it; prompt 7 snapshots the rest.

- [x] **P-124** Table reference: `schema.name`, or just `name` when schema is `''` (sqlite) (`src/database.ts:9-15`).
- [x] **P-125** Search (`src/database.ts:81-179`): `select|distinct <context.fields> from <table>`; WHERE clauses in component order: basic ops `andWhere(field, op, value)`; `range` → `whereBetween`; `not_range` → `whereNotBetween`; `in` → `whereIn([field], values)`; `not_in` → `whereNotIn`; `null` → `whereNull`; `not_null` → `whereNotNull`; geo ops as P-126…P-128. Then `orderBy`, `limit` (only when defined), `offset`.
  - AMBIGUOUS: `whereIn([field], …)` passes the column as a one-element **array** — knex renders a tuple form; fixture the exact SQL.
  - `null`/`not_null` ignore their value but the value is still validated against the field type.
- [x] **P-126** `geo_bbox`: values `parseFloat`'d → `ST_Intersects(<field>, ST_MakeEnvelope(xMin, yMin, xMax, yMax, <srid>))` via knex-postgis (`src/database.ts:143-154`).
- [x] **P-127** `geo_radius` `long,lat,meters` (`src/database.ts:33-79,155-158`): SRID 4326 → `?? && ST_Expand(ST_SetSRID(ST_MakePoint(?, ?), ?), ?)` with `degrees = 1.01 * max(m/110574, m/(111320 * max(cos(lat·π/180), 1e-6)))` **and** `ST_DWithin(??::geography, (ST_SetSRID(ST_MakePoint(?, ?), ?))::geography, ?)`; SRID > 0 → `ST_DWithin(ST_Transform(??, 4326)::geography, ST_Transform(ST_SetSRID(ST_MakePoint(?, ?), ?), 4326)::geography, ?)`; else `ST_DWithin(??, ST_SetSRID(ST_MakePoint(?, ?), ?), ?)`. Float formatting of `degrees` must match JS `Number#toString` when inlined in SQL text.
- [x] **P-128** `geo_polygon` (WKT) → `ST_Intersects(<field>, ST_GeomFromText(<wkt>, <srid>))`.
- [x] **P-129** Geo ops on a resource/field without a `geoFields` entry → `TypeError` → 500 (P-054). Includes **every** complex resource (P-226) and every non-pg dialect.
- [x] **P-130** `genCountQuery` (`src/database.ts:297-312`): clear LIMIT (keep OFFSET) and render `select count(*) as count from (<inner>) as count_query`; Oracle omits the alias entirely. **Superseded by P19/P20 (Node `0eced3a`, `42c3034`):** a copy without ORDER BY / LIMIT / OFFSET, nested as a query (values bound) `(<inner>) as "count_query"` (Oracle `(<inner>) "count_query"`); complex-resource subqueries nest the same way (`"top_main"`, `"top_complex"`).
- [x] **P-131** Create (`src/database.ts:181-193`): `insert(<validated payload object|array>)` into table; `returning <context.fields>` only when `supportsReturn`.
- [x] **P-132** Read (`src/database.ts:195-206`): `select <fields> from <table> where <all validated payload fields = value>` — non-key fields in the payload also filter.
- [x] **P-133** Update (`src/database.ts:208-235`): split validated payload into key fields / values; no key fields → throw `REFUSED_UNKEYED_WRITE`; `update <table> set <values> where <keys>` with `returning <fields>` when supported. AMBIGUOUS: empty `values` (only keys sent) → knex error at build time → 500.
- [x] **P-134** Delete (`src/database.ts:237-267`): only key fields used; `!hardDelete` → throw `SOFT_DELETE_REMOVED`; no keys → throw `REFUSED_UNKEYED_WRITE`; `delete from <table> where <keys>` → affected-row count.
- [x] **P-135** These throws happen inside query building, which is not caught by the resource layer → REST 500 (P-054); GraphQL/gRPC: see P-187 / P-207.

### 7.1 Complex resources (`src/database.ts:91-118,269-295`, `src/utils.ts:791-827`)
- [x] **P-136** Outer query with subquery: `select <fields> from (<subquery sql>) as top_main`; with `aggregationFn`: `select * from (<aggregated inner>) as top_complex`, WHERE/ORDER/LIMIT/OFFSET applied to the outer select. Oracle uses a space instead of ` as ` for these aliases.
- [x] **P-137** `aggregationFn`: in the inner select, each column that has a `calculatedFields` entry is replaced by raw `<expr> as <name>` (Oracle: `<expr> as "<name>"`); then `groupBy(groupBy)` if provided.
- [x] **P-138** Subquery search (`subqueryContext`) drops `separator, orderBy, distinct, page, limit` from its context (no LIMIT/ORDER), but still parses with the request separator (`src/class.ts:21-27,362-374`). Its log/operation name is `subquery`.

---

## 8. Validation (Joi replacement)

### 8.1 Base validators per column
- [x] **P-139** Each column validator comes from the dialect `joiBase(type)` (§17), plus `.invalid(SYMBOL_UNIQUE_KEY_COMPONENT)` when `primarykey` is truthy (`src/utils.ts:661-662,707-710`). The resource validator is `Joi.object({ column: validator, … })` (strict: unknown keys rejected).
- [x] **P-140** Joi defaults apply: `abortEarly: true` (first error only), `convert: true` (`"5"` → 5 for numbers; `"true"`/`"false"` case-insensitive → booleans; numbers are **not** converted to strings, so `Joi.string()` rejects `123`), empty strings rejected by `Joi.string()`, numbers must be safe (|n| ≤ 2^53−1) and finite.

### 8.2 Per-operation schemas (`src/utils.ts:105-170,560-597`)
- [x] **P-141** `create`: original (all optional). (`CREATE_REQUIRED`/`CREATE_DISABLED` symbols are never set by any dialect.)
- [x] **P-142** `read` and `update`: key components become **required**; everything else optional.
- [x] **P-143** `delete`: key components required; non-key fields are removed from the **reports and lookups only**. Payload validation still checks them and accepts them (corrected in prompt 5: `crud.delete-non-key-query` deletes with `handle` in the query and answers 200; see P-253). The earlier claim that sending them gives `"x" is not allowed` was wrong. **Superseded by Node `e2afc40` (P25):** the delete schema holds only the key in both views and is `.unknown(true)`, so other fields are accepted unvalidated and ignored.
- [x] **P-144** `search`: original (used only for reports; search validation is per field, §6.3).
- [x] **P-145** Reports (§4 P-066): computed from these schemas with redacted fields omitted. `required` = presence flag; `keyComponent`; `geoqueryType` = `"point"` if the point symbol is present, `"polygon"` for **any other** geo symbol (line, lseg, box, path, circle, polygon), else `null`; `jsonType`; the rest are always `false` in practice.
- [x] **P-146** `uniqueKeyComponents` = fields `required` in the read report (`src/utils.ts:537-541`) — so redacted key columns are **not** key components.
- [x] **P-147** Payload validation: object → validate object; array → `Joi.array().items(schema)` (`src/utils.ts:606-612`).
- [x] **P-148** Exported helper `validate.delete` uses the **read** modifier (`src/utils.ts:199-200`), unlike the class (which uses delete). Replicate if deep exports are kept.

### 8.3 Joi error output
- [x] **P-149** AMBIGUOUS (byte-exact via fixtures): Joi `ValidationError` serializes as `{ "_original": <input>, "details": [{ "message", "path", "type", "context": { … } }] }`. Message strings to reproduce include `"<label>" is not allowed`, `is required`, `must be a string`, `must be a number`, `must be an integer`, `must be a boolean`, `is not allowed to be empty`, `length must be less than or equal to <n> characters long`, `must be a safe number`, `must be of type object`, `must be an array`, and array-item labels like `"[0].name"`. `context` keys vary by rule (`label`, `key`, `value`, `limit`, …). **Resolved (prompt 6):** reproduced byte for byte. `context` = rule locals, then `label`, `value` (omitted when undefined), `key` (last path segment; a number for array items). Labels join keys with `.` and write indices as `[i]`; an empty label (key `""`) becomes `"value"`.

### 8.4 Error envelopes
- [x] **P-150** Resource layer rejections: `{ errorType: "context_errors", error: [{ field, error }] }` for context/search errors; `{ errorType: "validation_error", error: <Joi ValidationError> }` for payload errors (`src/class.ts:40-53,101-121`).

---

## 9. Record post-processing (`src/class.ts:141-186,408-417`)
- [x] **P-151** `pg`: fields whose search report has a `geoqueryType` are converted from hex WKB to GeoJSON (`wkx` `toGeoJSON`, no CRS member); null/empty → `null`. Field list taken from the **first** record's keys.
- [x] **P-152** `sqlite3`: fields typed `boolean` holding numbers → `value !== 0`.
- [x] **P-153** Every other dialect (incl. redshift, mysql geometry columns) → records unchanged. AMBIGUOUS: mysql geometry/Buffer values serialize as Node `Buffer` JSON (`{ "type": "Buffer", "data": [...] }`); capture in fixtures.
- [x] **P-154** Value serialization follows the JS drivers (pg: `bigint`/`numeric` → strings, `timestamp` → JS Date → ISO string with `Z`, `json/jsonb` → objects, `bytea` → Buffer JSON; mysql2/tedious/oracledb/sqlite3 types likewise). AMBIGUOUS: all value encodings must be pinned per dialect and per column type by fixtures.

---

## 10. Permissions & publication (`src/utils.ts:1003-1143`)
- [x] **P-155** `operationFlag`: create 1; read & search 2; update 4; delete 8; other 0.
- [x] **P-156** `permitted(name, op)`: resource entry present (including `0`) → `flag & resourcePerms`; else `flag & systemPerms`.
- [x] **P-157** `publicationPolicy(name)`:
  - complex `top:sub`: only `search`, = `permitted(name,"read") && (own entry exists || policy(sub).search)`; `any = search`.
  - plain: `keyed` = any column with truthy `primarykey`; `isView` = first column's `resource_type` ∈ {`view`, `materialized view`}; `writable = !isView || own entry exists`; `create = writable && C`; `search = R`; `read = keyed && R`; `update = keyed && writable && U`; `delete = keyed && writable && D`; `any` = OR of these.
- [x] **P-158** `subqueryInputResources`: subresources of published complex resources that are not themselves published → only their search **input** types are emitted (GraphQL `in<Sub>`; proto `search<Sub>`, `in<Sub>`, `in_arr_<Sub>`, `in_range<Sub>`, `st_<Sub>`).
- [x] **P-159** Every interface (REST routes, OpenAPI, GraphQL schema/resolvers, gRPC proto/methods, `/resources`, `/db_resources`, `/db_resources/raw`) uses the same policy.

## 11. Complex resources, middleware, redaction
- [x] **P-160** `callComplexResource` (`src/utils.ts:791-827`): REST (no subPayload given) splits payload: keys starting with `>` → sub payload (prefix removed), keys starting with `]` → sub context (prefix removed), rest → top payload. Sub search runs on the **subresource's** Resource (its own middleware) with `subqueryContext: true`; if it fails, its rejection is returned as-is; else the top search runs with `{ subquery: <sub sql>, aggregationFn }`. Non-search operations are never published for complex resources (§10).
- [x] **P-161** Middleware (`src/class.ts:357-374`): only in search (and therefore subquery and count calls), applied to the payload **after** array values are joined with the separator (`stringValues`, `src/utils.ts:1149-1157`); signature `obj → obj` with REST-form keys (`field.op`). Keyed by resource name (`top:sub` for complex).
- [x] **P-162** Redacted fields: removed from `dbResources` (so from GraphQL types, proto messages, OpenAPI, listings), reports, and default `fields`; still filterable and still requestable via `fields` (P-117).

---

## 12. OpenAPI (`src/rest/openapi.ts`)
- [x] **P-170** Top-level key order: `components`, `paths`, `openapi`, `info`, `servers` (`src/rest/openapi.ts:760-764`). `openapi: "3.0.0"`.
- [x] **P-171** `info = { version: SERVICE_VERSION, title: "Some Service Name", description: "Super Early (not fully functional yet) description of service resources.", termsOfService: "http://swagger.io/terms/", contact: {…}, ...metadata minus (name,email,url,servers) }`. `contact` = defaults `{ name: "Joe Wingard", email: "open-source@joewingard.com", url: "https://github.com/sudowing/service-engine" }` **overwritten by `metadata.name/email/url` even when those are undefined** (so they disappear from JSON). `metaInfo` includes `appShortName`, `appName`, `routerPrefix`, **`db_info`**, and any user keys, so metadata `title`/`description`/`termsOfService` override the defaults.
- [x] **P-172** `servers` = `metadata.servers.map(url => ({ url }))`, or `[{ url: "http://core-service" }]` when empty.
- [x] **P-173** `components.schemas` starts with `_service_count`, `_search_interfaces` (properties `field.<op>` for every supported op, in P-101 order), `_debug_resource_response`, then one schema per published resource named `pascalCase(resource)` (complex names via change-case on the whole `top:sub` string — AMBIGUOUS, fixture).
- [x] **P-174** Per-resource paths at `<routerPrefix>/service/<resource>` and `…/record`, built exactly per `src/rest/openapi.ts:232-520`, including: search params (one per search-report field, `description` = name, `in: "query"`, `required`, schema from `oa3DataSchema`), complex `>`-prefixed sub params, context params `|fields|separator|notWhere|statementContext|orderBy|distinct|page|limit` (`page`/`limit` typed `number`), complex also `]separator|]notWhere|]statementContext`, then header params `x-get-count`, `x-get-sql`.
- [x] **P-175** `oa3DataSchema` (`src/rest/openapi.ts:193-225`): `{ type: <report type>, nullable: true }` (nullable omitted when column is `notnull`); for `number`, merged with `{ type: "integer" }` if db type is exactly `integer`, otherwise `{ type: <raw db type> }` (e.g. `"smallint"`, `"real"` — invalid OpenAPI, replicate).
- [x] **P-176** Resource schema `properties` = the search params minus those starting with `|` and minus headers — so complex schemas **include** `>field` and `]…` entries.
- [x] **P-177** Operation removal by policy; record paths only when the search report has key components; `NO_BODY_204` replaces POST/PUT responses on non-returning dialects; delete response refs `_service_count`; POST `parameters: [<|fields param>]`; summaries/operationIds/tags/descriptions exactly as in source (including typos like "pagiation", "heathcheck", "blah blah blah", "A paged array of Account Records").
- [x] **P-178** Debug doc: for every path (excluding ones already under `/debug`), add a copy under `<prefix>/debug/<resource>…` with `summary: "debug <summary>"`, `operationId: "debug_<operationId>"`, `responses` → `_debug_resource_response`. Debug paths accumulate across the reduce and are merged after the resource paths.
- [x] **P-179** `paths` = resource paths (+debug) followed by the fixed service routes `/healthz`, `/schema`, `/proto`, `/openapi`, `/resources`, `/db_resources`, `/db_resources/raw` (not prefixed), exactly as `src/rest/openapi.ts:558-758`.

---

## 13. Naming
- [x] **P-185** `transformNameforResolver(name)` = split on `:`, `pascalCase` each part (change-case **v5**), join with `_subquery_` (`src/utils.ts:858-862`).
- [x] **P-186** change-case v5 `pascalCase` rules must be ported exactly: word splitting on non-alphanumerics and lower→upper / acronym boundaries (digits are **not** split off by default), each word capitalized with the rest lower-cased, and a word after the first that **starts with a digit is prefixed with `_`** (e.g. `public_a_1` → `PublicA_1`, `HTTPServer` → `HttpServer`). Same for `snakeCase` (P-005). AMBIGUOUS: verify against the library with a table of edge cases in prompt 5. **Resolved (prompt 5):** ported exactly (`core::naming`), pinned by 672 Node-generated cases (`changeCase` in `parity/fixtures/utils.json`).

---

## 14. GraphQL schema (`src/graphql/schema.ts`)
- [x] **P-190** `GET /schema` text and the executable schema come from the same SDL string; whitespace must be byte-identical (`NEW_LINE` = `"\n"` + 8 spaces, `src/const.ts:266-267`; template literals at `src/graphql/schema.ts:139-153,165-209,218-244,289-408`).
- [x] **P-191** Fixed types (exact text): `Query { service_healthz: serviceAppHealthz … }`, `serviceAppMetadata`, `serviceAppDataBaseInfo { dialect, version, pageLimit: Float }`, `NonReturningSuccessResponseData`, `NonReturningSuccessResponse`, `serviceAppHealthz`, `in_range_string`, `in_range_float`, `st_radius { long lat meters }`, `st_bbox { xMin yMin xMax yMax }`, `inputContext` (incl. `seperator: String @deprecated(reason: "misspelled; use separator")`), `serviceInputOptions { count: Boolean }`, `serviceResponseBase`, `scalar serviceCoordinates`, `servicePointGeometry`, `scalar JSONB` (with the `# these are for jsonb…` comment).
- [x] **P-192** Per resource (iteration = `dbResources` key order incl. appended complex names), skip unless published or inputs-only. Definitions, in this insertion order: `type <R>`, `input keys<R>`, `input in<R>`, `input in_arr_<R>`, `input in_range<R>`, `input st_<R>` (only if any geo field), `input input<R>`, `input in_subquery_<Sub>` (complex), `input search<R>`, `type resCreate<R>`, `type resRead<R>`, `type resUpdate<R>`, `type resDelete<R>`, `type resSearch<R>` (each only if permitted).
- [x] **P-193** Field lines per column (in `dbResources[name]` key order): `in<R>`: `col: Scalar`; `in_arr_<R>`: `col: [Scalar]`; `in_range<R>`: skipped for `Boolean`, else `in_range_string` if `String`, else `in_range_float`; `st_<R>` for geo fields: `radius_<col>: st_radius`, `bbox_<col>: st_bbox`, `polygon_<col>: String`; `type <R>`: `col: Scalar` + `!` if `notnull`; `input<R>`: `col: Scalar`; `keys<R>`: key columns.
- [x] **P-194** `search<R>`: `equal gt gte lt lte not null not_null like` → `in<R>`; `in not_in` → `in_arr_<R>`; `range not_range` → `in_range<R>`; `geo: st_<R>` only with geo fields.
- [x] **P-195** Query/Mutation fields (exact text): `Search<R>(payload, context, options[, subquery: in_subquery_<Sub>]): resSearch<R>`; `Read<R>(payload: keys<R>!)`; `Create<R>(payload: [input<R>!]!): resCreate<R> | NonReturningSuccessResponse`; `Update<R>(keys: keys<R>!, payload: in<R>!): resUpdate<R> | NonReturningSuccessResponse`; `Delete<R>(payload: keys<R>!): resDelete<R>`. Read/Update/Delete only when keyed.
- [x] **P-196** Unkeyed: delete `keys<R>`, `resRead`, `resUpdate`, `resDelete`. Inputs-only resources keep only `in<R>`.
- [x] **P-197** `type Mutation { … }` appended (with `NEW_LINE` joins) only when non-empty.
- [x] **P-198** Scalars: `toSchemaScalar` per dialect (§17); `JSONB` = graphql-scalars `GraphQLJSON`.
- [x] **P-199** AMBIGUOUS (quirk): pg `json/jsonb` columns are typed `String`, but the driver returns objects → GraphQL String serialization error when selected. Replicate.
- [x] **P-200** On SDL parse failure: write `schema.error.typeDefsString.txt` and `schema.error.json` to CWD, rethrow (`src/graphql/schema.ts:410-417`).

## 15. GraphQL execution (`src/graphql/resolvers.ts`, `src/graphql/index.ts`)
- [x] **P-180** Mounted at exactly `/<appName>/graphql/` (trailing slash; `/graphql` without it falls through to 404). `OPTIONS` on that path → `204` empty (unless the CORS preflight answered first). Any path equal to `/.well-known/apollo/server-health` → `{"status":"pass"}` JSON (`src/graphql/index.ts:202-227`).
- [x] **P-181** HTTP semantics of Apollo Server 5 `executeHTTPGraphQLRequest`: POST JSON, GET with query params (CSRF prevention **off**), mutation via GET → 405 JSON error, parse/validation errors → 400, resolver errors → 200 with `errors`; response content type negotiation (`application/json` vs `application/graphql-response+json`); landing page for browser GETs outside production. AMBIGUOUS: landing page HTML and graphql-js 16 error wording; fixtures decide what must match.
- [x] **P-182** Context `reqId` = the response's `x-request-id` (`src/graphql/index.ts:97-102`).
- [x] **P-183** Resolvers registered only for published operations: `Read<R>`, `Search<R>`, `Create<R>`, `Update<R>`, `Delete<R>`; `service_healthz` → same shape as `/healthz`.
- [x] **P-184** Field selection (`src/utils.ts:878-910`): `props` = top-level selected field names; `fields` = names selected under `data`. Fragment spreads count as names; inline fragments are ignored. AMBIGUOUS (quirk, replicate): `__typename` inside `data` becomes a requested column → `context_errors` "does not support submitted fields: __typename".
- [x] **P-187** Resolver flow (`src/graphql/resolvers.ts:26-193`): `input = { payload: {}, context: {}, options: {}, subquery: {}, ...args }`; normalize context aliases; `context.fields = fields` (forced `[]` for create/update on non-returning dialects); `orderBy` string → REST transform; payload: update → `{ ...payload, ...keys }`, search → `gqlParsePayload(payload, separator)` (P-188), else as-is; `hardDelete` true; subquery payload = `{ ...subquery, requestId, apiType: "GRAPHQL" }` (subquery payload is `in<Sub>` — **equality-only**, not parsed). DB is called only if `data` is selected (empty `fields` with no `data` → knex `select *` but never executed). Response `{ data, sql, debug, count? }`; `data`: read/update → first record or `null`; non-returning create → `{ success: true }`, update → `{ success: true }`; delete → count; search/create → array. `debug = { now, reqId, input: { payload, context, options, subPayload } , serviceResponse }` (`subPayload` always present). Count only when `data` selected and `options.count`: re-run search with context reduced to `{ separator, notWhere, statementContext, distinct, fields }`.
- [x] **P-188** `gqlParsePayload` / `parseGraphQLInput` (`src/utils.ts:1337-1369`): `geo.<op>_<col>` → `<col>.geo_<op>` (column names may contain `_`): polygon → `[wkt]`, radius → `[long, lat, meters]`, bbox → `[xMin, yMin, xMax, yMax]`; `range/not_range` → `{min,max}` → `[min,max]` (arrays pass through); `in/not_in` → array joined with separator; others → `<col>.<op>: value`.
- [x] **P-189** Errors: invalid request → `GraphQLError("Bad request: <errorType>", { extensions: { detail: <serviceResponse>, reqId, code: "BAD_USER_INPUT" } })`; DB/server fault → `"Internal server error"` with `code: "INTERNAL_SERVER_ERROR"` and logged `logger.error({ reqId, resource, operation, err }, "graphql resolver error")`. `formatLegacyError` rewrites every error's extensions to `{ ...rest, code, exception: { ...rest, stacktrace? } }`. AMBIGUOUS: `stacktrace` (present outside `NODE_ENV=production`) contains JS stack lines; cannot match byte-for-byte — decide policy.
- [x] **P-201** AMBIGUOUS: errors thrown while building SQL (P-133/P-134/P-129) happen outside the resolver's try/catch → surface as generic GraphQL errors (message = JS error text). Fixture.

---

## 16. gRPC proto (`src/grpc/proto.ts`)
- [x] **P-202** Proto text byte-identical (header with blank lines, `syntax = "proto3"; package service; import "google/protobuf/struct.proto";`, `service <AppShortName> { … }`, fixed messages `no_args`, `res_float { optional float number = 1; }`, `serviceAppMetadata` (non-optional fields 1–10), `serviceAppDataBaseInfo { dialect = 1; version = 2; }` (no pageLimit), `NonReturningSuccessResponse`, `serviceAppHealthz`, `in_range_string`, `in_range_float`, `st_radius`, `st_bbox`, `inputContext` (separator=1, notWhere=2, statementContext=3, orderBy=4, page=5 float, limit=6 float, fields=7 string, distinct=8 bool), `serviceInputOptions`, `servicePointGeometry`, then generated messages) — `src/grpc/proto.ts:275-376`.
- [x] **P-203** Generated messages per resource (insertion order): `resSearch<R>` (`repeated <R> data = 1; optional int32 count = 2;`), `resCreate<R>` (`repeated <R> data = 1;`), `<R>`, `keys<R>`, `in<R>`, `in_arr_<R>`, `in_range<R>`, `st_<R>` (geo only), `input<R>`, `search<R>`, `args_search_<R>` (if search; complex adds `optional search<Sub> subquery`), `args_create_<R>` (if create; `repeated input<R> payload`), `args_update_<R>` (if update & keyed; `optional keys<R> keys; optional input<R> payload`). Field numbers = position + 1 in column order.
- [x] **P-204** Field lines: `in<R>` / `<R>` / `keys<R>`: `optional <protoScalar> <col>`; `in_arr_<R>`: `repeated <scalar> <col>`; `in_range<R>`: `repeated string|float <col>` — the Boolean guard compares against `"Boolean"` so **bool columns get `repeated float`** (quirk); `input<R>`: Struct columns become `string`; `st_<R>`: `optional st_radius radius_<col>`, `optional st_bbox bbox_<col>`, `optional string polygon_<col>`.
- [x] **P-205** `search<R>` fields: `equal gt gte lt lte not like null not_null` (note `like` before `null`, unlike GraphQL) → `in<R>`; `in not_in` → `in_arr_<R>`; `range not_range` → `in_range<R>`; `geo` → `st_<R>` only with geo fields.
- [x] **P-206** RPCs (per resource: Search, Create, Read, Update, Delete; then `rpc service_healthz(no_args) returns (serviceAppHealthz)`): `Search<R>(args_search_<R>) → resSearch<R>`; `Create<R>(args_create_<R>) → resCreate<R> | NonReturningSuccessResponse`; `Read<R>(keys<R>) → <R>`; `Update<R>(args_update_<R>) → <R> | NonReturningSuccessResponse`; `Delete<R>(keys<R>) → res_float`. Unkeyed → no keys message and no Read/Update/Delete. Inputs-only resources keep `search/in/in_arr/in_range/st` only.

## 17. gRPC methods (`src/grpc/methods.ts`, `src/grpc/index.ts`)
- [x] **P-207** Request decoding matches `@grpc/proto-loader` (`keepCase`, `longs: String`, `enums: String`, `bytes: Array`, defaults off: unset fields absent, empty repeated absent). Read/Delete: whole request is the payload. Others: `{ payload: {}, context: {}, options: {}, subquery: {}, ...request }`.
- [x] **P-208** Fresh UUID per call (not tied to HTTP). `context.fields` = `fields` string split on `,`, else **all fields of the operation report** (forced `[]` for create/update on non-returning dialects); `orderBy` string transformed; search payload via `gqlParsePayload`; subquery payload = `gqlParsePayload(subquery)` (no sub context); `apiType = "GRPC"`.
- [x] **P-209** Response shaping: non-returning create → `{ success: !!result }`, update → `{ success: !!affected }` (0 rows → `false`); delete → `{ number: count }`; read → record or error NOT_FOUND (`UNIQUE_RECORD_NOT_FOUND_WITH_KEYS`); update → record; create → `{ data: [...] }`; search → `{ data: [...], count? }`. Geo/json fields (report `geoqueryType`/`jsonType`) re-encoded as `google.protobuf.Struct` via `encodeStruct` (`src/utils.ts:1179-1232`: null/undefined → `nullValue`, objects → `structValue`, arrays → `listValue`, numbers, booleans, strings, Dates → ISO string; anything else throws "not supported"). Count works like GraphQL (P-187) but runs whenever `options.count` is set.
- [x] **P-210** Errors: details = message = `JSON.stringify(body)`. Bad request → `INVALID_ARGUMENT` with `{ message: "BAD_REQUEST", detail: <serviceResponse>, reqId }`, logged `"grpc method call error: bad request"`; not found → `NOT_FOUND`; other failures → `INTERNAL`, both with `{ message: "BAD_REQUEST"|"INTERNAL_SERVER_ERROR", reqId, err, detail: err.message }`, logged `"grpc method call error"`. `err` serializes per JS (`Error` → `{}`). AMBIGUOUS: errors thrown before the try block (SQL build, P-135) escape the handler → grpc-js turns them into an UNKNOWN/INTERNAL status; fixture.
- [x] **P-211** `service_healthz` → `{ serviceVersion, timestamp, metadata, db_info }` encoded through the proto (extra keys dropped; `timestamp` becomes a 32-bit float).
- [x] **P-212** Outbound value coercion follows protobufjs `fromObject` (numeric strings into int fields, etc.). AMBIGUOUS: fixtures.

---

## 18. Dialects (`src/dialects/*.ts`)
- [x] **P-220** Survey and version SQL strings must be embedded **verbatim** (they are the introspection contract). The migration-table name is interpolated into them (`src/dialects/index.ts:13`; default `''`). Postgres/Redshift also exclude `knex_migrations` and `knex_migrations_lock`. Oracle's query has `\n\r\t` replaced by spaces (`src/dialects/oracle.ts:273`).
- [x] **P-221** Row order from the survey decides column order everywhere (GraphQL fields, **proto field numbers**, OpenAPI params). Postgres, Redshift, MySQL and SQLite order columns by **name**; MSSQL by schema, type, name, column id; Oracle by schema, type, name, column id. Never re-sort in Rust.
- [x] **P-222** AMBIGUOUS (replicate): Oracle compares the migration table names against `resource_schema` instead of the table name (`src/dialects/oracle.ts:266`). SQLite does not exclude `sqlite_sequence` or knex tables (only the configured migration table). MySQL/MSSQL survey joins can return several rows per column (one per index/constraint); the last row wins in `dbResources`/validators (`src/utils.ts:686-722`), so the order of those rows matters.
- [x] **P-223** Survey row fields used: `resource_schema, resource_type, resource_name, resource_column_id, resource_column_name, notnull, type, primarykey, uniquekey` (Oracle also `data_precision`, `data_length`). The types of `notnull`/`primarykey` differ per dialect (bool vs 0/1) and are echoed raw in `/db_resources`.
- [x] **P-224** Version queries: pg/redshift/mysql `select version() as db_version;`, sqlite `select sqlite_version() as db_version;`, mssql `select @@version as db_version;`, oracle `SELECT BANNER_FULL "db_version" FROM v$version`.

### 18.1 Type maps (Joi | GraphQL | proto)
`int` = `Joi.number().integer()`, `num` = `Joi.number()`, `str` = `Joi.string()`, `str(n)` = `Joi.string().max(n)` when type matches `/(character|varchar|nchar|varying)\((\d+)\)/`, geo X = `Joi.string()` + geo symbols, `json` = `Joi.string()` + JSON symbol.

**Postgres** (`src/dialects/postgres.ts:52-478`)
| db type | Joi | GraphQL | proto |
|---|---|---|---|
| smallint, integer | int | Float | uint32 |
| bigint | str | **Float** | string |
| decimal, numeric, real, double precision | str | String | string |
| smallserial, serial | int | Float | uint32 |
| bigserial | str | String | uint64 |
| int2, int4, int8 | int | Float | sint32 |
| money | str | String | string |
| character varying, text, `"char"`, name, bytea | str | String | string |
| timestamp without time zone, date, interval | str | String | string |
| boolean | boolean | Boolean | bool |
| point, geometry(Point) | geo point | JSONB | Struct |
| line, geometry(Line), geometry(MultiLineString) | geo line | JSONB | Struct |
| lseg / box / path / circle (+ `geometry(…)` forms) | geo lseg/box/path/circle | JSONB | Struct |
| polygon, geometry, geometry(Polygon), geometry(MultiPolygon) | geo polygon | JSONB | Struct |
| cidr, inet, macaddr, uuid, xml | str | String | string |
| json, jsonb, jsonpath | json | **String** | Struct |
| int4range, int8range | str | Float | string |
| numrange, `* float` | num | Float | double |
| tsrange, tstzrange, daterange | str | String | string |
| oid | int | Float | uint32 |
| regproc … regdictionary, pg_lsn | str | String | string |
| `string` (GraphQL map only) | — | String | — |
| default | `str(n)` if char-regex; else geo by prefix (`geometry(Point`, `geometry(Line`, `geometry(MultiLineString`, `geometry(Lseg`, `geometry(Box`, `geometry(Path`, `geometry(Polygon`, `geometry(MultiPolygon`, `geometry(Circle`); else str | JSONB if geo prefix, else String | Struct if geo prefix, else string |
Notes: `geometry(MultiPoint,…)`, `geography(…)` and `timestamp with time zone` fall to plain string.

**Redshift** (`src/dialects/redshift.ts:6-124`): smallint/int2/integer/int/int4 → int | Float | uint32; bigint/int8/decimal/numeric → str | String | string; real → num | Float | **string**; float4/double precision/float8/float → str | String | string; boolean/bool → boolean | Boolean | bool; everything else → str | String | string.

**MySQL** (`src/dialects/mysql.ts:7-236`): bit/tinyint/smallint/mediumint/int/integer/year → int | Float | uint32; geometry/polygon/multipolygon/geometrycollection → geo polygon | JSONB | Struct; point/multipoint → geo point | JSONB | Struct; linestring/multilinestring → geo line | JSONB | Struct; json/jsonb → json | **JSONB** | Struct; default → str | String | string.

**SQLite** (`src/dialects/sqlite3.ts:7-160`, type lower-cased by the survey): int/integer/tinyint/smallint/mediumint/bigint/unsigned big int/int2/int8 → int | Float | uint32; text/clob/blob/`""` → str | String | string; real/double/double precision/float → num | Float | **uint32**; boolean → `Joi.boolean().truthy(1,"1").falsy(0,"0")` | Boolean | bool; numeric/date/datetime → num | Float | uint32; default → `str(n)` if char-regex (GraphQL String/proto string), `decimal…` prefix → num | Float | uint32, else str | String | string.

**MSSQL** (`src/dialects/mssql.ts:6-178`): bit/smallint/int/tinyint → int | Float | uint32; real → num | Float | **string**; bigint/numeric/decimal/smallmoney/money/float → str | String | string; all date/time, char, binary, other types and default → str | String | string.

**Oracle** (`src/dialects/oracle.ts:6-34`): NUMBER/FLOAT → num | Float | **sint32**; default → str | String | string. (Type names are upper-case.)

- [x] **P-225** All type maps above, case-sensitive exact string matches.
- [x] **P-226** Geometry columns are only known on pg; complex resources never get `geoFields` (keyed `top:sub`, P-037). Geo **reports** (and GraphQL `st_` inputs) still appear for MySQL geometry columns and complex resources, but using them fails (P-129).

---

## 19. Logging (bunyan)
- [x] **P-230** Logger: `name = metadata.appName`, `level = 0` (everything), JSON lines on stdout with bunyan's core fields `{ name, hostname, pid, level, msg, time, v: 0, …fields }` (levels: trace 10, debug 20, info 30, warn 40, error 50, fatal 60). No serializers configured (`err` objects serialize via JSON). AMBIGUOUS: the Rust logger must reproduce bunyan's line format if consumers parse logs.
- [x] **P-231** Events: `service_call` (debug: reqId, method, url) · `resource_call` (debug: `...input, resource, operation`) · `resource_response` (info: requestId, resource, operation, sql) · rejections (error: requestId, resource, operation, errors|error; msg = errorType, search errors logged as `validation_error`) · `db_call_failed` · `body parse error` · `graphql resolver error` · `grpc method call error` · `grpc method call error: bad request` · `startup_failed` (fatal) · complex-resource warning · startup credit (info: author object fields, msg `🤝 Let's do some work together!`).
- [x] **P-232** `ignite()` returns the logger, so consumers log through it (README examples).

## 20. Credit (`src/credit.ts`)
- [x] **P-235** `author = { author, linkedin, github, docker, keybase, hat_tip: { venmo } }` with the exact URLs; logged at startup (P-042).

## 21. Constants & messages (`src/const.ts`)
- [x] **P-240** Exact strings: `SERVICE_RESOURCE_NOT_FOUND_BODY`, `UNSUPPORTED_CHARACTER_IN_DB`, `BAD_CONFIG_COMPLEX_RESOURCE`, `BAD_GRPC_BIND`, `REFUSED_UNKEYED_WRITE`, `SOFT_DELETE_REMOVED`, `UNIQUE_RECORD_NOT_FOUND_WITH_KEYS`, `SEARCH_QUERY_CONTEXT_DESCRIPTION` (OpenAPI descriptions), header names `x-request-id`, `x-get-sql`, `x-sql`, `x-get-count`, `x-count`, event names `context_errors`, `validation_error`, `resource_response`, `resource_call`, `db_call_failed`, `startup_failed`.
- [x] **P-241** Numeric constants: `SRID 4326`, `METERS_PER_DEGREE_LATITUDE_MIN 110574`, `METERS_PER_DEGREE_LONGITUDE_EQUATOR 111320`, deprecated `DD_BASE 1113200`, `DEFAULT_PAGINATION_LIMIT 250`, ports 50051 / 8080.

## 21a. Findings from the parity harness
- [x] **P-250** Startup crash: a complex resource whose **top** resource has `redactedFields` makes `ignite()` throw `TypeError: Cannot read properties of undefined (reading 'notnull')` in OpenAPI generation. The complex resource's report uses `redactedFields["top:sub"]` (normally absent, so nothing is omitted), but the redacted column was already deleted from `dbResources[top]` (`src/setup.ts:149-157,248`, `src/rest/openapi.ts:198`). Found with `users:users` + `redactedFields.users = ["secret"]`. Replicate (startup fails) unless a decision says otherwise. **DECIDED 2026-11-27: fixed, a deliberate divergence.** A complex resource `top:sub` inherits `redactedFields[top]` (`core::setup::redacted_for`), so startup succeeds and the redacted column stays out of the complex resource too. Test: `setup::tests::a_complex_resource_inherits_its_top_resources_redactions`. **No longer a divergence:** Node `b0b8946` (P10) made the same fix (`redactedFields[top] ∪ redactedFields["top:sub"]`, top first); Rust now matches that order.
- [x] **P-251** Oracle with no `migrations.tableName`: the survey's exclusion list becomes `…, '', '_lock'`; Oracle treats `''` as `NULL`, so `resource_schema NOT IN (…, NULL, …)` is never true and the survey returns **zero rows** (every resource is missing; complex resources then fail with `BAD_CONFIG_COMPLEX_RESOURCE`) (`src/dialects/index.ts:13`, `src/dialects/oracle.ts:266`). Falls out naturally if the Rust port runs the same SQL with the same interpolation.
- [x] **P-252** **gRPC requests whose SQL fails to build crash the whole Node process.** The query is built and logged (`result.sql.toString()`, `src/class.ts:75`) inside the resource call, which the gRPC handler awaits **outside** its try/catch (`src/grpc/methods.ts:98-108`). The rejection is unhandled, so Node exits; the client sees `UNAVAILABLE`. Reproduced on every dialect with `Search<R>({ payload: { equal: { handle: "" } } })` (an empty string passes validation as `undefined`, P-110 → knex "Undefined binding(s)"). REST answers 500 for the same input (Koa catches it), and GraphQL answers with a generic error (Apollo catches it). Fixture `grpc.search-invalid-value` is marked `nodeCrashed`. AMBIGUOUS: replicating a process crash is a denial-of-service bug. Recommended decision: return a gRPC error (`INTERNAL`) instead. **DECIDED 2026-11-27: confirmed, gRPC `INTERNAL`.** **No longer a divergence:** Node `a011b79` (P3) catches every handler error: the trigger above now fails when the query is executed, inside the method's inner try, so both answer `INTERNAL` `{ message, reqId, err, detail }`; a failure before the database call (middleware, context parsing) answers `INTERNAL` `{ message: "INTERNAL_SERVER_ERROR", reqId, detail }` (no `err`), and a generic guard (`methods::guard`, `withErrorGuard`) wraps every handler incl. `service_healthz` and `grpc.health.v1` with `{ message, detail }`. Rust has no unhandled rejection; the escaping failure is a panic, which is caught (`methods::catch_panic`) instead of resetting the stream. Fixture `grpc.search-invalid-value` was re-recorded on sqlite3 at Node `fd15605` (`INTERNAL`, no `nodeCrashed`); the other dialects' `1c0c73f` fixtures still carry the crash until a live re-record. On REST and GraphQL a panic is caught too (`core::unwind::catch_panic`): REST answers Koa's plain 500 `Internal Server Error` (with `x-served-by`), GraphQL answers the panic message with `INTERNAL_SERVER_ERROR`, and the server keeps serving (test `tests/panic_spec.rs`).

---

- [x] **P-253** `modifyValidator` deletes fields from Joi's `_ids._byKey` only (`src/utils.ts:111-168`). Joi validates payloads from `$_terms.keys`, which still holds them. A "removed" field (`delete`: every non-key field; `create`: `CREATE_DISABLED`; `update`: `UPDATE_DISABLED`) therefore vanishes from reports, `validatorInspector`, and the search/context field lookups, but payloads are still validated **and accepted** with it. The `required` flag is set on the shared child schema, so it does affect validation. Verified against Node; replicated in `core::validation` (`ResourceValidator { fields, ids }`). **Superseded by Node `e2afc40` (P25):** both views are pruned, so create-/update-disabled fields are rejected as `object.unknown`; delete is `.unknown(true)` (`ResourceValidator::allow_unknown`).

## 21b. Found by the coverage audit (prompt 19)

Each item has a parity case in `parity/corpus/95-audit.json` (recorded on all six dialects) or, where the behavior is not on the wire, a Rust test.

- [x] **P-260** Compression: koa-compress 5.3 on Node >= 24 prefers `zstd` (`zstd, br, gzip, deflate, identity`), and a compressed response has no `Content-Length` (it is streamed, so chunked). Cases `audit.zstd*`, `audit.compressed-is-chunked`.
- [x] **P-261** Body parser JSON types include `application/reports+json` (@koa/bodyparser 6 `getMimeTypes`). Cases `audit.body-reports-json*`.
- [x] **P-262** Request bodies are decoded by `inflation`: only a `Content-Encoding` of exactly `gzip`, `deflate` or `br` (no case folding) is decoded: gzip and deflate through `zlib.Unzip`, which picks gzip or zlib from the data, and `br` through `zlib.createBrotliDecompress` (inflation 2.1, which a fresh `npm install service-engine@2.0.0` resolves; inflation 2.0 refused `br`). Any other value (`GZIP`, `zstd`) is a 415 error, answered 422. The declared length is checked against the limit only for identity bodies. Cases `audit.body-*-encoded`, `audit.body-*-header-*-data`, `audit.body-encoding-uppercase`.
- [x] **P-263** JSON bodies are parsed by bourne with `protoAction: "error"`: a `__proto__` key at any depth is a parse error (422); `constructor` is allowed. Cases `audit.body-proto-key`, `audit.body-constructor-key`.
- [x] **P-264** Form bodies: co-body calls qs 6.17.1 with `allowDots: true` (`a.b=1` -> `{ a: { b: "1" } }`); qs drops keys naming `Object.prototype` members at any level, balances nested brackets, and turns arrays past 20 elements into objects. Ported in `rest::qs`; 1,286 inputs pinned in `parity/fixtures/querystring.json`; cases `audit.form-*`.
- [x] **P-265** Koa 3 builds `ctx.request.query` with `URLSearchParams` (`koa/lib/search-params.js`): no 1000-pair limit (it is not `querystring.parse`). Case `audit.query-over-1000-pairs`.
- [x] **P-266** `separateQueryAndContext` assigns into a plain object, so a `__proto__` (or `|__proto__`) query key disappears. Case `audit.query-proto-key`.
- [x] **P-267** `ctx.set("x-sql", sql)` throws `ERR_INVALID_CHAR` when the SQL holds a character outside `\t`, `\x20-\x7e`, `\x80-\xff` (a newline, an emoji): the request answers 500. Cases `audit.x-sql-*`.
- [x] **P-268** `/db_resources?resource=<name>` looks the name up on a plain object: `Object.prototype` members (`constructor`, `toString`, ...) give `{}`, `__proto__` gives `{"__proto__":{}}`. Cases `audit.db-resources-*`. The harness's JSON scrub turns an own `__proto__` key into a prototype, so the `__proto__` fixture records `{}` on both sides.
- [x] **P-269** Node's HTTP parser answers `400 Bad Request` (`Connection: close`, no body) for a method outside `http.METHODS` or in lowercase, before Koa runs. Case `audit.unknown-method`.
- [x] **P-270** GraphQL `context: null` throws `Cannot set properties of null (setting 'fields')`; `options: null` throws inside the resolver's `try` when `data` is selected (`Internal server error`); `subquery: null` leaves `debug.input.subPayload` out. Cases `audit.gql-*-null*`.
- [x] **P-271** The "graphql resolver error" and "body parse error" records log `err` as `JSON.stringify(err)` (bunyan has no serializers): the driver error's enumerable properties, `{}` for a plain Error; for the body parser `{status: 400, body}`, `{status: 415}`, `{errno, code}` (zlib) or raw-body's `{message, expected, length, limit, type}` / `{message, limit, received, type}`. Rust tests (`graphql_spec`, `server`).
- [x] **P-272** gRPC: a default grpc-js server accepts gzip and deflate requests, and answers a request over 4 MiB with `RESOURCE_EXHAUSTED` "Received message larger than max (N vs 4194304)". Cases `audit.grpc-*`.
- [x] **P-273** `pascalCase(metadata.appShortName)` throws for anything but a string (`Cannot read properties of undefined|null (reading 'length')`, `input.slice is not a function`, `input.charAt is not a function` for arrays); an empty name makes proto-loader throw `illegal service name '{'` before the bind. Rust tests (`setup::tests`).
- [x] **P-274** A gRPC bind failure logs `error: {}` and `port: 0` (grpc-js calls back `(err, 0)`). Rust test.
- [x] **P-275** `dbVersionRawRows[0].db_version`: no row is a TypeError at startup; a row without the column leaves `db_info.version` out. Rust test.
- [x] **P-276** REST `resource_call` records list `apiType` before `requestId` (views.ts builds `{ payload, context, apiType }` then adds `requestId`). Rust test (`class_spec`).
- [x] **P-277** `permit()` is one mutable object: methods change it and return it, so aliases share state. Rust test.
- [x] **P-278** `modularMigration` with no id in the filename surveys `<dir>/sql/` (`[dir, "sql", undefined].join("/")`); the knex migrator runs a migration in a transaction. Rust tests.

## 22. AMBIGUOUS summary (decide or pin with fixtures)
| ID | topic | default stance |
|---|---|---|
| P-004/P-006 | knex-coupled exports (`initPostProcessing`, `modularMigration`) | provide Rust equivalents; decide in prompt 3 |
| P-007 | deep-import surface | decided: not mirrored |
| P-012/P-013 | startup crashes when `appShortName`/`servers` missing | replicate (`servers` optional since Node P22) |
| P-040 | writing `service.proto` to the package dir | Node stopped too (P14); matches |
| P-050–P-056 | CORS / body-parser / compression / router defaults | fixtures |
| P-065, P-117 | redaction leaks via `/db_resources/raw` and `|fields` | replicate |
| P-081, P-149, P-154, P-210 | driver/Joi/JS error and value serialization | fixtures; Joi messages must match |
| P-089 | complex-resource count ignores subquery filters | replicate |
| P-110, P-118, P-120, P-121, P-133 | empty/duplicate/negative inputs | replicate via fixtures |
| P-112 | async ordering of search errors/components (affects SQL) | **resolved** (prompt 5): deterministic, emulated |
| P-125 | `whereIn([field])` tuple rendering | fixtures |
| P-153 | MySQL geometry as Buffer JSON | fixtures |
| P-173/P-186 | change-case v5 edge cases | **resolved** (prompt 5): exact port, 672 goldens |
| P-181, P-189 | Apollo landing page, graphql-js wording, stack traces | decide what parity means |
| P-199, P-184 | jsonb as String; `__typename` breaks queries | replicate |
| P-201, P-210 | errors thrown while building SQL | fixtures |
| P-222 | survey quirks (Oracle migration filter, duplicate index rows) | replicate (run the same SQL) |
| P-230 | bunyan line format | decided: `tracing` by default, `LogFormat::Bunyan` reproduces it |
| P-250 | redacted top resource of a complex resource crashes startup | fixed in Node too (P10); matches |
| P-252 | gRPC request crashes the Node process | fixed in Node too (P3); matches |
