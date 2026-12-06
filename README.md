# Service-Engine

Service-Engine auto provisions **`REST`**, **`GraphQL`** & **`gRPC`** services that support CRUD operations (with full validation) to _tables_, _views_ and _materialized views_ of several popular databases: PostgreSQL (+ PostGIS), MySQL, SQLite, SQL Server, Redshift and Oracle.

![service-engine promo-art](https://raw.githubusercontent.com/sudowing/service-engine-rs/refs/heads/develop/assets/img/readme/service-engine_art.png "Service-Engine | Promo Poster (GraphQL, gRPC & REST")

#  <a id="table-of-contents"></a>Table of Contents

* [Design Philosophy](#design-philosophy)
    * [Who it's for](#design-philosophy_who-its-for)
    * [The database is the contract](#design-philosophy_database-is-the-contract)
    * [Authentication & authorization live in your gateway](#design-philosophy_auth-in-the-gateway)
    * [Deployment requirements](#design-philosophy_deployment-requirements)
* [Overview](#overview)
    * [REST **and** GraphQL **and** gRPC](#overview_rest-graphql-grpc)
    * [Auto Inspection](#overview_auto-inspection)
    * [Validation at the Source](#overview_validation-at-the-source)
        * [Overview](#overview_validation-at-the-source_overview)
        * [How it works](#overview_validation-at-the-source_how-it-works)
        * [Why this is positive](#overview_validation-at-the-source_why-this-is-positive)
    * [Database Migrations](#overview_database-migrations)
    * [GIS Support](#overview_gis-support)
    * [Enable Future Migration of Database Environments](#overview_enable-future-migration-of-database-environments)
    * [Reduce Dependencies Across Ecosystem](#overview_reduce-dependencies-across-ecosystem)
* [Key Concepts & Interfaces](#key-concepts-interfaces)
    * [SQL - From Afar](#key-concepts-interfaces_sql-from-afar)
    * [Standardized Query = Payload + Context](#key-concepts-interfaces_standardized-query-payload-context)
    * [Standardized Query to SQL](#key-concepts-interfaces_standardized-query-to-sql)
    * [Supported SQL Operators](#key-concepts-interfaces_supported-sql-operators)
    * [Supported Context Keys](#key-concepts-interfaces_supported-context-keys)
    * [Query Metadata](#key-concepts-interfaces_query-metadata)
        * [Request Id](#key-concepts-interfaces_query-metadata_request-id)
        * [SQL](#key-concepts-interfaces_query-metadata_sql)
        * [Search Counts](#key-concepts-interfaces_query-metadata_search-counts)
    * [Debug Mode](#key-concepts-interfaces_debug-mode)
        * [Example URLs](#key-concepts-interfaces_debug-mode_example-urls)
* [Application Considerations](#application-considerations)
    * [Unsupported Characters in GraphQL](#application-considerations_unsupported-characters-in-graphql)
    * [DB Permissions](#application-considerations_db-permissions)
    * [Returning Fields on CREATE & UPDATE](#application-considerations_returning-fields-on-create-update)
    * [Supported DB Engines Respective Data Types](#application-considerations_supported-db-engines-respective-data-types)
* [Application Configurations](#application-configurations)
    * [Default & Max Page Limit](#application-configurations_default-page-limit)
    * [gRPC Service Port](#application-configurations_grpc_port)
    * [Permissions](#application-configurations_permissions)
    * [Middleware](#application-configurations_middleware)
    * [Examples of Middleware Functionality](#application-configurations_examples-of-middleware-functionality)
    * [Complex Resources (subqueries)](#application-configurations_complex-resources-subqueries)
    * [Redacted Fields](#application-configurations_redacted_fields)
* [Key REST Endpoints](#rest-endpoints)
    * [Health Check (liveness)](#rest-endpoints_health_check)
    * [Readiness Check](#rest-endpoints_readiness_check)
    * [`x-served-by` header](#rest-endpoints_served_by)
    * [OpenAPI 3](#rest-endpoints_open_api_3)
    * [.proto file](#rest-endpoints_proto_file)
    * [GraphQL SDL](#rest-endpoints_graph_ql_sdl)
* [Application Recommendations](#application-recommendations)
    * [Database | PostgreSQL](#application-recommendations_database-postgre-sql)
    * [Change Management | DB Migrations](#application-recommendations_change-management-db-migrations)
    * [Soft Delete](#application-recommendations_soft-delete)
    * [Health Probes: `/healthz` vs `/readyz`](#application-recommendations_health-probes)
* [Quick Start](#quick-start)
    * [Prebuilt Docker Container](#quick-start_prebuilt-docker-container)
    * [Install from crates.io](#quick-start_install-from-crates-io)
    * [Hello, service](#quick-start_hello-service)
* [Connecting to the Database](#connecting)
    * [TLS](#connecting_tls)
    * [Oracle Instant Client](#connecting_oracle-instant-client)
* [Schema Migrations](#schema-migrations)
    * [Layout](#schema-migrations_layout)
    * [Running migrations on startup](#schema-migrations_on-startup)
    * [Library](#schema-migrations_library)
    * [Command line](#schema-migrations_command-line)
        * [Examples](#schema-migrations_cli-examples)
    * [Several replicas starting at once](#schema-migrations_replicas)
    * [When something goes wrong](#schema-migrations_errors)
    * [knex migrations](#schema-migrations_knex)
* [Embedding in a Rust Application](#embedding)
    * [What `ignite()` returns](#embedding_ignited)
    * [Extra routes and middleware](#embedding_routes-and-layers)
    * [Logging](#embedding_logging)
    * [Helpers](#embedding_helpers)
    * [Environment variables](#embedding_environment-variables)
* [Development Notes](#development-notes)
    * [Toolchain](#development-notes_toolchain)
    * [Commands](#development-notes_commands)
    * [Testing every dialect](#testing-every-dialect)
    * [Compatibility tests](#development-notes_parity)
    * [Publishing](#development-notes_publishing)
* [Related projects](#related-projects)
* [Setup & Feature Video Walkthrough](#video-walkthrough-setup-and-features)
* [Versioning](#versioning)
* [License](#license)


# <a id="design-philosophy"></a>Design Philosophy

Every service that sits on a database needs the same core: typed, validated, documented access to its tables and views, with filtering, paging, counts and aggregates. Service-Engine provides that core off the shelf, on three protocols at once. It deliberately leaves out the concerns that are specific to each organization, so that the core can be generic, dependable and available on day one.

## <a id="design-philosophy_who-its-for"></a>Who it's for

- **MVPs.** Design the schema, run the migrations, and you have a REST, GraphQL and gRPC backend with OpenAPI, a GraphQL schema and a `.proto`. The team spends its time on the product, not on CRUD endpoints.
- **Existing and acquired databases.** Point it at a PostgreSQL, MySQL, SQL Server, Oracle, SQLite or Redshift database and get a modern API over it, without rewriting the system that owns the data:
  - [permissions](#application-configurations_permissions) decide what is published;
  - [redacted fields](#application-configurations_redacted_fields) stay out of responses;
  - [complex resources](#application-configurations_complex-resources-subqueries) serve the aggregate views people need first.
- **Internal platforms** that want one consistent query language across REST, GraphQL and gRPC for many data sources.

## <a id="design-philosophy_database-is-the-contract"></a>The database is the contract

The API is derived from the database's own catalog every time the service starts. Tables, views, columns, types, keys and nullability become the resources, fields and validation rules, with no second schema to keep in sync.

That is the point: **the database is the single source of truth.** It also means a schema change is an API change. Renaming or dropping a column changes the API on the next start. Treat migrations with the review you would give an API change, and keep them under change management (see [Change Management | DB Migrations](#application-recommendations_change-management-db-migrations)).

## <a id="design-philosophy_auth-in-the-gateway"></a>Authentication & authorization live in your gateway

Service-Engine has no authentication or user-level authorization, by design.

Auth must be handled, but it is the part of a system that varies most between organizations: identity providers, tokens, roles, tenants, policies. Built into every service, it tends to consume most of a project's time and most of its design discussions. Isolated in a gateway, it is solved once and shared by every service behind it. It can also arrive when the product needs it, which is not always before the MVP.

So the responsibilities split cleanly:

| Layer | Owns |
|---|---|
| **Gateway** (or service mesh / proxy) | who the caller is, whether they may call this route or method, rate limits, TLS |
| **Service-Engine** | what is published (permissions per resource and operation), validation, query building, documentation, observability |

Permissions decide **what exists** in the API, not **who may call it**. Per-caller data rules (for example a tenant filter) belong in the gateway too:

- rewrite the request (append or overwrite `tenant_id=<caller's tenant>` on searches);
- restrict the keyed routes and operations for such callers: `/record` on REST, `Read*` / `Update*` / `Delete*` on GraphQL and gRPC.

[Middleware](#application-configurations_middleware) is not a caller-isolation tool: it sees only the search's filters (no request, headers or identity), and runs for searches only.

## <a id="design-philosophy_deployment-requirements"></a>Deployment requirements

These follow directly from the two decisions above:

1. **Only the gateway may reach the service.** With no auth in the engine, any other path is fully open. Restrict, with a Kubernetes NetworkPolicy, a security group or a private interface:
   - the HTTP port, including the `/debug/` category, which returns SQL;
   - the documentation endpoints: `/openapi`, `/schema`, `/proto`, `/resources`, `/db_resources`;
   - **the gRPC port** (50051 by default), which is easy to forget because it isn't on the HTTP port.
2. **Your gateway must proxy gRPC** (HTTP/2) if you use the gRPC interface. Envoy, Kong, NGINX and most cloud load balancers can.
3. **Probe the service directly**, not through the gateway: [`/healthz` for liveness and `/readyz` for readiness](#application-recommendations_health-probes).
4. **Consider `served_by_header: false`** if responses leave your network: the [`x-served-by`](#rest-endpoints_served_by) header names the instance.
5. **Review migrations as API changes** (see above).

# <a id="overview"></a>Overview

The unique features that make your product(s) stand out in the market deserve the lion's share of your bandwidth. As such, it's unlikely you have much _sincere_ interest in dedicating time building `REST` endpoints that map 1-to-1 to DB tables.

These tasks are tedious and unchallenging -- as the specs for the work are fully derived from DB DDLs -- but if you desire `REST` access... it must be accomplished.

This Framework aims to solve that.

## <a id="overview_rest-graphql-grpc"></a>REST **and** GraphQL **and** gRPC

I've worked in multiple shops where some subset of engineers had an interest in utilizing `GraphQL` or `gRPC`, while others were hesitant as `REST` was the office standard and learning any new tech takes time. A primary goal of this project is to support all three so that the `REST` needs of today are satisfied, while enabling `GraphQL` & `gRPC` evaluation/adoption.

## <a id="overview_auto-inspection"></a>Auto Inspection

The resources provisioned by the server for the various services (`REST` endpoints, `GraphQL` resolvers & `gRPC` methods) are built based on the results of a query that surveys the DB and returns back a list of all fields within all tables, views or materialized views for all schemas.

## <a id="overview_validation-at-the-source"></a>Validation at the Source

### <a id="overview_validation-at-the-source_overview"></a>Overview
A core benefit of implementing this framework is offloading the **`validation`** of a given DB request from other backend processes.

This is beneficial for a few reasons, but before we discuss let's consider how a basic request to a `REST` endpoint would get handled.

1. A user calls a `REST` endpoint
2. The **view** processing the request assembles an object from headers, query string and body.
3. **This object gets validated to ensure it will do no harm and should be executed**
4. The object is transformed to `SQL` and gets sent to the DB for execution.

The example above shows some general processing that occurs before a `REST` request gets sent to a DB. The same steps exist in GraphQL and gRPC -- so we'll just focus on **#3** as we discuss the value of this feature.

### <a id="overview_validation-at-the-source_how-it-works"></a>How it works

When the server starts, the following tasks get executed:

1. Run DB Migrations (if your application does so; see [Schema Migrations](#schema-migrations))
2. Autodetects DB resources (table, view or materialized view) via inspection
3. Builds validators for all DB resources (a distinct validator for each supported DQL & DML operation). They apply the same rules as the [Joi](https://joi.dev) validators of the Node package and return the same error bodies.
4. Publishes `REST`, `GraphQL` & `gRPC` services that apply the appropriate validator for different `CRUD` operations

### <a id="overview_validation-at-the-source_why-this-is-positive"></a>Why this is positive

If you've got multiple applications calling the same DB, each application will need to implement validation. If you are doing your best to follow the [DRY principle](https://en.wikipedia.org/wiki/Don%27t_repeat_yourself), one option would be to place the validators inside a dedicated package, then implement that within each app calling the service (this would also be a fine place to share SQL queries).

While this is a fine strategy, the package holding these validators would be a code dependency (across multiple applications), which would require updates with each modification to the database.

Instead, the approach provided here is to simply offload the validation to the server implementing this `service-engine`, which would respond to the caller with either the query results (for valid requests) or a verbose error message (for invalid requests).

## <a id="overview_database-migrations"></a>Database Migrations

##### [Video Overview](https://youtu.be/84D8_--K5cs) (recorded with the Node package and knex)

Database migrations (a.k.a. [Schema Migrations](https://en.wikipedia.org/wiki/Schema_migration)) are an awesome way for managing changes to db state and since this project will act as the DAL for a specific DB, it makes a logical place to also hold migration files.

The crate includes a migrator for SQL kept in plain `.sql` files, so your IDE treats it as SQL rather than strings in code. It works as a library call on startup and as a `service-engine migrate` command. See [Schema Migrations](#schema-migrations).

If implementing this service by forking the [Dockerized Template project](https://github.com/sudowing/service-engine-template), you will just be building the migration files manually and placing them in the appropriate directory; that image runs them with knex.

## <a id="overview_gis-support"></a>GIS Support

If the DB powering this service is `PostgreSQL` with the `postgis` extension enabled, spatial queries will be enabled on geometric fields.

This feature works by identifying any fields of a geometric type (as reported in the initial DB survey on startup) and enabling various spatial type functions (`st_*`) via **SEARCH methods**.

Additionally, any fields of this type are published as GeoJSON (after being transformed from WKT).

Current support for spatial search functions include:
- Radius ([ST_DWithin](https://postgis.net/docs/ST_DWithin.html) on `geography`): `field.geo_radius=long,lat,meters`, distance in meters
- Bounding Box ([ST_Intersects](https://postgis.net/docs/ST_Intersects.html) & [ST_MakeEnvelope](http://www.postgis.net/docs/ST_MakeEnvelope.html))
- Custom Polygon ([ST_Intersects](https://postgis.net/docs/ST_Intersects.html) & [ST_GeomFromText](http://www.postgis.net/docs/ST_GeomFromText.html))

## <a id="overview_enable-future-migration-of-database-environments"></a>Enable Future Migration of Database Environments

By abstracting the DB, you make it easier to manage changes to DB versions or introduce optimizations like DB partitioning. This is possible because if applications are calling this service instead of the DB directly, you reduce the number of places where the DB changes need to be introduced.

If you haven't been a part of a DB to DB migration - you haven't lived. These are complicated projects requiring a fair amount of planning and coordination before finally flipping the switch.

## <a id="overview_reduce-dependencies-across-ecosystem"></a>Reduce Dependencies Across Ecosystem

The need for jdbc/odbc drivers, and the packages that leverage them, goes away because this application exposes `REST`, `GraphQL` & `gRPC` Services for interacting with the DB.

As a result, native features (like [fetch](https://developer.mozilla.org/en-US/docs/Web/API/Fetch_API)) or lighter dependencies (like a [gRPC](https://grpc.io/docs/languages/) client) can be used instead.

# <a id="key-concepts-interfaces"></a>Key Concepts & Interfaces

## <a id="key-concepts-interfaces_sql-from-afar"></a>SQL - From Afar

Requests to this server are used to build SQL queries. The Node package uses the SQL Query Builder [knex.js](http://knexjs.org); this crate compiles queries the same way for each dialect, so both build the same SQL. While the call signatures for `REST`, `GraphQL` or `gRPC` each differ, each received request gets transformed to a common standard before validation and execution.

And if you understand how each request gets processed after getting standardized, it should help you understand the various interfaces.

## <a id="key-concepts-interfaces_standardized-query-payload-context"></a>Standardized Query = Payload + Context

Standardized API Requests are comprised of (among other things) a `payload` & `context`. Below is an example of what this standardized object looks like after it's been standardized.

```json
{
	"payload": {
		"occupation": "engineer",
		"state.in": "NJ|PA",
		"handle.like": "sudo%"
	},
	"context": {
		"page": 5,
		"limit": 30,
		"orderBy": "handle,name_last:desc",
		"fields": "id,handle,email,name_first",
		"separator": "|"
	}
}
```

The **`query`** object above would get validated to ensure all fields requested to be returned and all used for ordering exist on the target resource, the `keys` in the `payload` are fields in the target table, and that the `values` in `payload` are **[A]** of the correct data type and **[B]** the operators used on fields (ex `.like` or `.in`) have the correct number of args and type if the operator has requirements (range, geoquery, etc. have these kinds of requirements).

If **invalid**, the application will respond with a meaningful, verbose message indicating what the issue was with the request.

If **valid**, the **`query`** would get passed to a function that would build `SQL` to be executed against the DB.

## <a id="key-concepts-interfaces_standardized-query-to-sql"></a>Standardized Query to SQL

As an example, the **`query`** object above would produce the `SQL` below:

```sql
select
	  id
	, handle
	, email
	, name_first
from
	public.some_table -- REST call made to /public_some_table
where
	occupation = 'engineer'
	and
	state in ('NJ', 'PA')
	and
	handle like 'sudo%'
order by
	  handle
	, name_last desc
limit 30
offset 120
```

## <a id="key-concepts-interfaces_supported-sql-operators"></a>Supported SQL Operators

##### [Video Overview](https://youtu.be/698lXrclFIs)

The example above uses three **operators** (`equal`, `in`, `like`); this Framework supports sixteen `operators`. The table below details each supported **operator**, how it's implemented in `REST`, if it will support multiple separated values and if the operator has a fixed number of arguments.

|field.**`operator`**|sql operator|multiple separated args|# of args|
|---|:-:|:-:|:-:|
|field|= (default)|false||
|field.`equal`|=|false||
|field.`gt`|>|false||
|field.`gte`|>=|false||
|field.`lt`|<|false||
|field.`lte`|<=|false||
|field.`not`|<>|false||
|field.`like`|like|false||
|field.`null`|is null|false||
|field.`not_null`|is not null|false||
|field.`in`|in (...values)|true||
|field.`not_in`|not in (...values)|true||
|field.`range`|between `x` and `y`|true|2|
|field.`not_range`|not between `x` and `y`|true|2|
|field.`geo_bbox`|geo_bbox|true|4|
|field.`geo_radius`|geo_radius|true|3|
|field.`geo_polygon`|geo_polygon|false||

##### **NOTE 1:** Geoqueries (bbox & radius) use long/lat formatted arguments.

##### **NOTE 2:** Subquery Payload parameters in REST (which are available on defined **complex resources**) use the Greater-than sign (`>`) as a prefix.
> Example, `|page` & `>state` are the query string parameters for context option `page` on the **`top_resource_name`** and sub query **`state`** on the **`sub_resource_name`**.

## <a id="key-concepts-interfaces_supported-context-keys"></a>Supported Context Keys

##### [Video Overview](https://youtu.be/wITo_oHjSvM)

Inbound calls for Search Resources (REST, GraphQL & gRPC) accept a query context that is used to define the sql to be executed. Additionally -- all resources support `fields` context, meaning no matter what operation you are executing, you can limit the fields being returned.

Below are all the supported `context` keys available for use within a query:

|key|description|
|---|:--|
|fields|fields to return from the SQL query|
|separator|character used to separate multiple values submitted in a request (default is `","`)|
|orderBy|fields to order results by. can accept multiple values separated by `","`. Format: `field:desc` (`:asc` is default so you can omit)|
|page|Pagination page: a whole number of 1 or more (default 1)|
|limit|Pagination limit: a whole number of 1 or more (default and maximum: `pagination_limit`; larger values are capped)|
|distinct|used to select distinct records from a resultset. (any truthy value is respected)|
|notWhere|used to determine if `WHERE` or `NOT WHERE` is used when applying filters. **NOT IMPLEMENTED**|
|statementContext|used to determine how filters should be applied together (AND, OR, and NOT operators) **NOT IMPLEMENTED**|

##### **NOTE 1:** Context in REST is always in query string. This is useful for returning fields on `CREATE` & `UPDATE`.

##### **NOTE 2:** Context parameters in REST use the pipe (`|`) as a prefix. Example, `|page` & `|limit` are the query string parameters for context options `page` & `limit`.

## <a id="key-concepts-interfaces_query-metadata"></a>Query Metadata

##### [Video Overview](https://youtu.be/fjuTBT08ELE)

There are several standardized components that exist in both `REST` & `GraphQL` interfaces.
`REST` data returns in Response Headers, while `GraphQL` data is returned in response types. `gRPC` currently does not support these features.

### <a id="key-concepts-interfaces_query-metadata_request-id"></a>Request Id

Each request gets a Request ID (uuid) assigned, which is attached to the response header and also injected into any log statements during the fulfillment of the request. This `reqId` should make searching for events related to a single call in your logs trivial.

|request-header|value|response-header|description|
|---|---|---|---|
|N/A|N/A|`x-request-id`|UUID assigned to request for injection into logs and troubleshooting of calls.|

### <a id="key-concepts-interfaces_query-metadata_sql"></a>SQL

Each call (`REST`, `GraphQL` or `gRPC`) ends up building a SQL query that in most cases gets executed (see [**debug mode**](#key-concepts-interfaces_debug-mode)). The actual SQL query is available via a response header on `REST` calls (as `x-sql`) and another way via GraphQL.

|request-header|value|response-header|description|
|---|---|---|---|
|`x-get-sql`|truthy|`x-sql`|SQL built by service|

Rendering a query to text costs CPU, so the service does it only when the SQL is requested:

| Interface | How to request it |
|---|---|
| REST | the `x-get-sql` header, or any `/debug/` request (whose body includes it as `sqlString`) |
| GraphQL | select the `sql` field |
| gRPC | not available |

When it's requested, the `resource_response` log line includes the same SQL; otherwise that log line omits it.

A header value must be plain ASCII to arrive intact. When the SQL contains other characters (for example `handle = '日'`), `x-sql` carries it percent-encoded, and the response adds `x-sql-encoding: uri-component`; decode it with `decodeURIComponent` (JavaScript) or any percent-decoder. ASCII SQL is sent as is, without that header.

### <a id="key-concepts-interfaces_query-metadata_search-counts"></a>Search Counts

Executing a paginated search is a standard operation, and in order to save an additional service call to request the count for a search query (in addition to the actual search providing results) -- the unpaginated count is available via the response header.

This way -- you can choose to request the count for the first page, which does result in 2 DB calls -- but then omit that flag for subsequent pages. `GraphQL` and `gRPC` handle this a bit differently, but they function in very similar manners.

|request-header|value|response-header|description|
|---|---|---|---|
|`x-get-count`|truthy|`x-count`|unpaginated count for submitted query (even if request was paginated)|

## <a id="key-concepts-interfaces_debug-mode"></a>Debug Mode

##### [Video Overview](https://youtu.be/LjRpv6JZxhI)
Every resource can be called in a normal mode, which submits valid queries to the DB, and debug mode -- which stops at the DB's door. If you are interested in seeing how a given REST/GraphQL query was parsed, validation responses and the SQL query built (before it's executed) -- you can do so via debug mode in REST & GraphQL.

### <a id="key-concepts-interfaces_debug-mode_example-urls"></a>Example URLs
```text
# service_call
http://localhost:8080/sample-app-name/service/${schema}_${table}/?|orderBy=uuid:desc&|limit=3&|page=10&|fields=id,uuid&active=truthy

# debug mode (no db call)
http://localhost:8080/sample-app-name/debug/${schema}_${table}/?|orderBy=uuid:desc&|limit=3&|page=10&|fields=id,uuid&active=falsey


# service call for example given above in
# Standardized Query = Payload + Context
http://localhost:8080/sample-app-name/service/${schema}_${table}/?occupation=engineer&state.in=NJ|PA&handle.like=sudo%&|page=5&|limit=3&|orderBy=handle,name_last:desc&|fields=id,handle,email,name_first&|separator=|
```

# <a id="application-considerations"></a>Application Considerations

The service _should_ work out-of-the-box with minimal configuration. There are however a couple key requirements that must be satisfied before this service will function.

## <a id="application-considerations_unsupported-characters-in-graphql"></a>Unsupported Characters in GraphQL
All schema names, resource names and field names must adhere to GraphQL SDL -- which limits supported characters to a very small subset of ascii chars (`[a-zA-Z0-9-]`). It is possible your db uses unsupported characters and any differences will need to be resolved before you can get this service to run.

Either update the names, or keep the resource out of the service with `permit().none()`: a resource with no permitted operation is not published anywhere (GraphQL, gRPC, OpenAPI, listings), so its names are not checked. Resources used by a complex resource are always checked.

## <a id="application-considerations_db-permissions"></a>DB Permissions

Migration support is optional -- however if you want to use it you'll need to ensure the service account being used by the app has appropriate permissions to create objects and write records.

Additionally, if the service account lacks permissions to CRUD to specific objects, the endpoints, resolvers and methods *will* get created -- but calls to the db will result in 500 level errors in `REST` and similar things in `GraphQL` or `gRPC`.
The supported method for resolving this is to define service [permissions](#application-configurations_permissions), which will prevent the publication of REST endpoints & resolvers.

## <a id="application-considerations_returning-fields-on-create-update"></a>Returning Fields on CREATE & UPDATE
Not all DBs support returning fields on INSERT & UPDATE statements.

Postgres does and it's the recommended engine for new projects implementing this library. SQL Server does too.

##### **NOTE**: MySQL, SQLite3 and Oracle return 201s with no-body in REST and other payloads in GraphQL & gRPC.

## <a id="application-considerations_supported-db-engines-respective-data-types"></a>Supported DB Engines Respective Data Types

Resources provisioned in this application are based upon the tables, views and materialized views -- and the fields and respective data types they contain -- reported on a **DB survey query**.

While this application currently supports six database engines -- the survey query and various Data Type mappings are based upon recent full versions of the engine.

What this means practically is that the application may work on lower versions, but the DB data types supported in the application may differ between versions. It's also possible (although not expected) that the survey query itself would not work for all versions. Anyone noticing an issue is encouraged to open an [issue](https://github.com/sudowing/service-engine-rs/issues) and roll up their sleeves to take the first swing at proposing a resolution.

Each dialect lives in a single file under [`crates/service-engine-dialects/src/`](crates/service-engine-dialects/src/). Each holds `survey_query` and the version query, `joi_base` (DB Data Type -> validation), `to_schema_scalar` (-> GraphQL Schema) and `to_proto_scalar` (-> gRPC Proto Scalar). The integration suite runs against every one of them (see [Testing every dialect](#testing-every-dialect)).

| Engine | Dialect | Data Types | Verified with |
|---|---|---|---|
| PostgreSQL (+ PostGIS) | [postgres.rs](crates/service-engine-dialects/src/postgres.rs) | [docs](https://www.postgresql.org/docs/current/datatype.html) | PostgreSQL 17.5 with PostGIS 3.5 |
| MySQL | [mysql.rs](crates/service-engine-dialects/src/mysql.rs) | [docs](https://dev.mysql.com/doc/refman/8.4/en/data-types.html) | MySQL 8.4 |
| SQLite | [sqlite.rs](crates/service-engine-dialects/src/sqlite.rs) | [docs](https://www.sqlite.org/datatype3.html) | the bundled SQLite 3.54 |
| SQL Server | [mssql.rs](crates/service-engine-dialects/src/mssql.rs) | [docs](https://learn.microsoft.com/en-us/sql/t-sql/data-types/data-types-transact-sql) | SQL Server 2022 |
| Redshift | [redshift.rs](crates/service-engine-dialects/src/redshift.rs) | [docs](https://docs.aws.amazon.com/redshift/latest/dg/c_Supported_data_types.html) | the survey query and type maps against PostgreSQL 17.5 (no local Redshift exists) |
| Oracle | [oracle.rs](crates/service-engine-dialects/src/oracle.rs) | [docs](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlqr/Data-Types.html) | Oracle Database Free 23 |

Engine notes:

- **SQLite views:** SQLite reports no type for a view's expression columns (`count(id) as n`). Filter values for those columns are compared as numbers when they are plain numbers (`2`, `-1`, `2.5`) and as text otherwise (`007`, `abc`), so `n.gte=2` works. Untyped columns in tables stay text.
- **SQL Server paging:** SQL Server only accepts an offset with an `ORDER BY`. When a page past the first is requested without `orderBy`, the service orders by the primary key, or, when there is no key (or for `distinct` and complex-resource queries, where only selected columns can be used), by the first selected column. Send `orderBy` for an order you control.
- **Oracle** needs [Instant Client](#connecting_oracle-instant-client) and a migrations table name.

# <a id="application-configurations"></a>Application Configurations

Every option is a field of `IgniteOptions`. Start from `IgniteOptions::new(db, metadata)`, which sets the defaults, and change what you need. [examples/basic](examples/basic/src/main.rs) uses all of them.

## <a id="application-configurations_default-page-limit"></a>Default & Max Page Limit

The page limitation used as the default and max for any request to the server (default 250).

A request's `page` and `limit` must be whole numbers of 1 or more, on REST, GraphQL and gRPC alike. A `limit` above `pagination_limit` is capped at it. Anything else is rejected with a 400 (`context_errors`), GraphQL `BAD_USER_INPUT` or gRPC `INVALID_ARGUMENT`: zero, a negative number, a fraction or text. The error body names the rule, the value received and the cap:

```json
{
  "errorType": "context_errors",
  "error": [
    {
      "field": "limit",
      "error": "'limit' must be a whole number of 1 or more (received \"-1\"). Values above 250 are capped at 250."
    }
  ]
}
```

```rust,ignore
options.pagination_limit = Some(250_i64.into());
```

## <a id="application-configurations_grpc_port"></a>`gRPC` Service Port

The port that the `gRPC` service will listen on (default 50051).

```rust,ignore
options.grpc_port = Some(50051_u16.into());
```

## <a id="application-configurations_permissions"></a>Permissions

##### [Video Overview](https://youtu.be/4ptSSnaqvqw)

Service permissions are managed via permissions objects defined at the system & resource levels:

- `system_permissions` apply to all db resources published on the service (default: create, read, update and delete).
- `resource_permissions` can be used to modify/override permissions set for the system. Keys are resource names: `<schema>_<name>`, or `<name>` on SQLite, which has no schemas.

Below is an example of how to configure permissions for the service:

```rust,ignore
use service_engine::permit;

options.system_permissions = Some(permit().none());
options.resource_permissions.insert(
    "public_some_table".into(),
    permit().create().read().update().delete(),
);
options.resource_permissions.insert("some_schema_some_view_name".into(), permit().read());
options.resource_permissions.insert("some_schema_some_mat_view".into(), permit().read());
// sqlite3 has no schemas
options.resource_permissions.insert("some_table".into(), permit().crud());
```

As in Node, a permission is one shared object: calling a method on an alias changes every alias.

## <a id="application-configurations_middleware"></a>Middleware

##### [Video Overview](https://youtu.be/AopYx2XM3yc)

Sometimes it can be useful to intercept an inbound query before submitting for processing. To accomplish this, this framework supports middleware -- functions that take as `input` a **`query object`** and return a new **`query object`** (that will still pass the validation).

This can be useful for appending submitted queries with additional search criteria deriving from the request **on-the-fly** -- like adding a partition key to a query or by appending a max bbox for a query using a geo point & zoom level.

In Rust a middleware is a closure over the search's filters (`SearchPayload`, an ordered map of values). `search_middleware` wraps it for `IgniteOptions`. Keys are resource names, as listed in the OpenAPI document at `/openapi`:

```rust
use service_engine::{IgniteOptions, JsValue, search_middleware};

fn add_partition_key(options: &mut IgniteOptions) {
    options.resource_search_middleware.insert(
        "public_accounts".into(),
        search_middleware(|mut payload| {
            let key = match payload.get("email") {
                Some(JsValue::String(email)) if !email.is_empty() => {
                    JsValue::String(email.to_lowercase().chars().take(1).collect())
                }
                _ => JsValue::Null,
            };
            payload.insert("partition_key".into(), key);
            payload
        }),
    );
}
```

**Middleware applies to searches only, by design.** It exists to append conditions that the data and API teams know how to derive, but that the teams calling the service don't know about: typically a partition key derived from other filters, or a default bounding box from a point and zoom level. It runs for searches on REST, GraphQL and gRPC, including the search behind a complex resource, and its conditions apply to the search's count too.

It does **not** run for:

- **keyed operations:** read, update and delete by primary key (`/record` on REST; `Read*`, `Update*`, `Delete*` on GraphQL and gRPC). A primary key already identifies a single row;
- **creates.**

It receives only the search's filters, not the request, its headers or the caller's identity. Don't use it to isolate callers from each other: a keyed read of a known id doesn't pass through it. That belongs in the [gateway](#design-philosophy_auth-in-the-gateway).

**List values differ by interface.** For multi-value operators (`in`, `not_in`, `range`, `not_range`, `geo_bbox`, `geo_radius`):

- **REST** values are text joined by the separator (`{ "id.in": "1,2" }`).
- **GraphQL and gRPC** values are arrays (`{ "id.in": [1, 2] }`), so an element that contains the separator is still one value.

Middleware that only adds conditions doesn't need to care.

A panic in the closure is answered like a throwing Node middleware: REST 500, GraphQL `INTERNAL_SERVER_ERROR`, gRPC `INTERNAL`. The server keeps serving.

## <a id="application-configurations_examples-of-middleware-functionality"></a>Examples of Middleware Functionality
```sh
# REST call to /public_accounts or
# GRAPHQL query SearchPublicAccounts

# before middleware applied (raw query)
{
  'email': 'clark.kent@dailyplanet.com'
}
# after middleware applied (transformed query)
{
  'email': 'clark.kent@dailyplanet.com',
  'partition_key': 'c'
}
```

## <a id="application-configurations_complex-resources-subqueries"></a>Complex Resources (subqueries)

##### [Video Overview](https://youtu.be/rzhQlPAoVeI)

Subqueries & Aggregate functions in SQL are fully supported in this framework. The configuration of these features is a little clunky, but once set up they support the same common interfaces as all other resources (full validation, middleware support, REST query standards, OpenAPI generation, GraphQL support, etc).

The reason I describe them as _clunky_ is because you will often have to create a new view that matches the data structure of the query result you want to expose. This is because the validation and interface auto provisioning is based on the results of the DB survey query, which means if you want access to data in a particular format from a server resource (think `REST` endpoint)... it must be represented in that format in a table, view or materialized view.

The way I've built the feature is to define two (2) resources that exist in the survey -- which means that validators have been provisioned.

You name the resources as follows:

- `top_resource_name`
- `sub_resource_name`

The `sub_resource_name` is the real DB object that gets queried. The `top_resource_name` is the result of any *grouping* && *aggregation* _functions_.

Below is an example of how to configure complex resources for the service:

```rust,ignore
use indexmap::IndexMap;
use service_engine::ComplexResourceConfig;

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
```

In the first example `cms_providers` (schema: `cms` & view: `providers`) is named as both the `top_resource_name` && `sub_resource_name`, which is fine as there are no aggregations resulting in changes to field names or data types. The use of *calculated_fields* is only used to transform the data within the confines of the original datatype of the field (notice the key name in `calculated_fields` hasn't changed from the original field). You would likely never do this, as a normal view would be a better place to store such a query -- but I've placed it here only to help highlight how the feature works.

In the second example, there are both **groupings** and **aggregation functions** that change the name and/or data type of the fields reported in the survey. This is a problem because the result structure doesn't exist and won't be automatically provisioned as a validator.

To solve this.... I intentionally create a view that exists only for reference here in this complex query configuration. This resource, referenced as *top_resource_name*, `public_i001_city_state_entity_provider_n` is/could be a view I created specifically for the purpose of use in this complex resource (schema: `public` & view: `i001_city_state_entity_provider_n`). I use the `i`+`#` prefix to identify DB objects that "are not real".

##### **Permissions**: a complex resource only publishes search (its other operations would act on the top resource's table). Because it exposes the subresource's data, it is published only when the subresource is readable, unless the complex resource has its own permission entry, e.g. `resource_permissions` key `"public_i001_city_state_entity_provider_n:cms_providers"` with `permit().read()`, which publishes aggregates over a subresource that is itself hidden. Startup logs a warning for any complex resource held back by this rule.

##### **NOTE**: I know this is a bit clunky. I'll buy a beer for the person who comes up with something more elegant. But it works. And that's not nothing. :fire:

## <a id="application-configurations_redacted_fields"></a>Redacted Fields

In some situations, it may be useful to redact columns from database records -- while still maintaining the ability to support querying that dimension.

This feature works best when paired with a middleware function that derives query conditions from a submitted query on the fly.

A typical use is a **partition key**. The engineers who build against the service know the column exists, but it isn't advertised to everyone else:

| | Redacted field |
|---|---|
| Returned in responses | **Never**, on REST, GraphQL or gRPC. Selecting it (`\|fields=id,partition_key`) answers 400, the same error as a column that doesn't exist. This includes the `RETURNING` columns of create and update. |
| Published in OpenAPI, the GraphQL schema or the `.proto` | No |
| Filter on it: `partition_key=abc`, `partition_key.in=a,b` | **Yes** |
| Use it as a keyed-read condition: `/record?id=1&partition_key=abc` | **Yes** |
| Order by it: `\|orderBy=partition_key` | **Yes** |
| Set by middleware, as in the example below | **Yes** |
| Written on create / update | **Yes** |

Redaction hides a column from **output**; it is not access control. A caller who knows the name can still filter on it, so don't redact a column whose values must stay secret (a password hash, a token). Leave such a column out of the database view you publish instead.

Below is an example of how to redact fields for a given db resource:

```rust,ignore
use service_engine::{JsValue, search_middleware};

// removed from api responses and not published in OpenAPI3, gRPC proto or GraphQL Schema,
// BUT... can be used in queries
options.redacted_fields.insert(
    "public_people".into(),
    vec!["this".into(), "that".into(), "the_other".into(), "partition_key".into()],
);

// append the `partition_key` -- which has been redacted and the user doesn't know -- on the fly
options.resource_search_middleware.insert(
    "public_people".into(),
    search_middleware(|mut query| {
        let key = match query.get("last_name") {
            Some(JsValue::String(name)) if !name.is_empty() => {
                JsValue::String(name.to_lowercase().chars().take(3).collect())
            }
            _ => JsValue::Null,
        };
        query.insert("partition_key".into(), key);
        query
    }),
);
```

A complex resource inherits its top resource's redacted fields.

#  <a id="rest-endpoints"></a>Key REST Endpoints

##### [Video Overview](https://youtu.be/sfmAO4pWC14)

## <a id="rest-endpoints_health_check"></a>Health Check (liveness)
**endpoint**: `/healthz`

A health check route is available at this endpoint. The response provides metadata for the service, the `hostname` of the instance, and some information about the DB dialect that is powering the server. It answers 200 whenever the process is up and **never checks the database**, so use it as the liveness probe: restarting a container can't fix a database outage.

## <a id="rest-endpoints_readiness_check"></a>Readiness Check
**endpoint**: `/readyz`

Answers whether this instance should receive traffic. It runs `select 1` with a timeout and reports the connection pool and the gRPC server:

| `status` | HTTP | When |
|---|---|---|
| `ready` | 200 | everything answers |
| `degraded` | 200 | the database is slower than `warn_after_ms`, or the pool is saturated. The instance stays in rotation, so a traffic spike can't take every instance out at once. |
| `not_ready` | 503 | the database errors or doesn't answer within `timeout_ms`, or the gRPC server stopped |

```json
{
  "status": "ready",
  "hostname": "orders-api-7d9f8c6b5-x2k4p",
  "serviceVersion": "2.0.0",
  "timestamp": 1764255998123,
  "uptimeMs": 86400512,
  "checks": {
    "database": { "status": "up", "latencyMs": 3, "dialect": "pg" },
    "pool": { "status": "up", "used": 2, "free": 8, "pending": 0, "max": 10 },
    "grpc": { "status": "up", "port": 50051 }
  }
}
```

A failing database check carries `error: { code, message }`, where `code` is one of `DB_UNREACHABLE`, `DB_TIMEOUT` or `POOL_SATURATED`. The message never contains hosts, users or database names; the full driver error is logged when readiness changes. Probes within `cache_ms` share one check.

```rust,ignore
use service_engine::ReadinessOptions;

// the defaults
options.readiness = ReadinessOptions { timeout_ms: 2000, warn_after_ms: 500, cache_ms: 1000 };
```

The gRPC port also serves the standard health service, `grpc.health.v1.Health` (`Check` and `Watch`), backed by the same check: `ready` and `degraded` answer `SERVING`, `not_ready` answers `NOT_SERVING`. The service names are `""` (the whole server) and `service.<AppShortName>`.

```yaml
# Kubernetes
livenessProbe:  { httpGet: { path: /healthz, port: 8080 } }
readinessProbe: { httpGet: { path: /readyz, port: 8080 } }
# or, for gRPC: readinessProbe: { grpc: { port: 50051 } }
```

## <a id="rest-endpoints_served_by"></a>`x-served-by` header

Every HTTP response, error responses included, carries `x-served-by: <hostname>`, and every gRPC response carries the same key as initial metadata. In Kubernetes the hostname is the pod name, in Docker the container id, so any response tells you which instance served it. On a public API this reveals internal instance names; turn it off with `options.served_by_header = false`.

## <a id="rest-endpoints_open_api_3"></a>OpenAPI 3
**endpoint**: `/openapi`

OpenAPI3 definitions for the REST service are available at this endpoint.

## <a id="rest-endpoints_proto_file"></a>.proto file
**endpoint**: `/proto`

The contents of the `.proto` file that is needed to make gRPC calls to this service is available at this endpoint.

## <a id="rest-endpoints_graph_ql_sdl"></a>GraphQL SDL
**endpoint**: `/schema`

The GraphQL schema used by this service is available at this endpoint.

## Development Resources

**endpoint**: `/resources`  
**endpoint**: `/db_resources`  
**endpoint**: `/db_resources/raw`  

The resources above were used repeatedly during development to get an idea of what DB resources were being reported by the survey query and how they are being transformed for use by the *Resource* objects.

# <a id="application-recommendations"></a>Application Recommendations

## <a id="application-recommendations_database-postgre-sql"></a>Database | PostgreSQL

If you have the option -- I recommend PostgreSQL. Not only does it support [PostGIS](https://postgis.net/), but it's got great support for [table partitioning](https://www.postgresql.org/docs/current/ddl-partitioning.html) and [partial indexes](https://www.postgresql.org/docs/current/indexes-partial.html).
Additionally, a detail relevant to this project, PostgreSQL supports **returning** on [data manipulation](https://www.postgresql.org/docs/current/dml-returning.html) (CREATE + UPDATE) -- which means you'll get records back, including fields that the db created (like ids) upon creation.

MySQL, SQLite3 and Oracle do not support this feature, and as a result `REST` Create & Update calls serve 201s with no body. `GraphQL` and `gRPC` calls function in a similar manner.

## <a id="application-recommendations_change-management-db-migrations"></a>Change Management | DB Migrations

Database migrations (a.k.a. [Schema Migrations](https://en.wikipedia.org/wiki/Schema_migration)) are the best way to manage modifications to the DB state in deployed environments.

In environments above `development`, I would limit the creation of new db objects to the service account to be used by this service -- and I would remove permissions for destructive activities from standard users.

If engineers want to hack or iterate through some ideas, local is the place to do so. Once things get created and owned by the service account, an entire class of problems disappear.

## <a id="application-recommendations_soft-delete"></a>Soft Delete

Removing user data is dangerous.

If you give users features to delete records in bulk -- they'll misuse it. And if you give engineers permission to execute destructive operations in the DB -- they will use them.

`DELETE` always removes records. To keep records instead, use features the service already has; they work with whatever column your schema uses (`active`, `is_deleted`, `deleted_at`, `status`, ...), per resource, on REST, GraphQL and gRPC:

| Goal | How |
|---|---|
| Forbid permanent deletes on a resource | Leave `.delete()` out of its permission: `resource_permissions` entry `"public_users"` → `permit().create().read().update()` |
| "Delete" a record | Update its flag: `PUT /<app>/service/public_users/record?id=1` with `{ "active": false }` (or `UpdatePublicUsers` / gRPC `UpdatePublicUsers`) |
| Hide "deleted" records | A database view that filters them, published as its own resource (hides them from every operation). Or a [middleware](#application-configurations_middleware) that adds the condition (e.g. `active=true`): middleware applies to searches only, so a keyed read (`/record?id=…`) still returns a flagged record |
| Purge them later | An async worker that removes flagged records (also the right place to satisfy GDPR / CCPA erasure) |

##### **NOTE**: 1.x had an undocumented `ENABLE_HARD_DELETE=false` mode that flipped a hard-coded `active` column server-wide. It was removed in 2.0; setting it now stops the service at startup (`StartupError` code `SOFT_DELETE_REMOVED`) with instructions, so deletes can never silently become permanent.

## <a id="application-recommendations_health-probes"></a>Health Probes: `/healthz` vs `/readyz`

The service has two health endpoints because they answer different questions, and the platform reacts differently when each one fails:

| Endpoint | Question | Checks the database? | On failure, the platform should... |
|---|---|---|---|
| [`/healthz`](#rest-endpoints_health_check) (liveness) | Is the process up? | **No** | restart the container |
| [`/readyz`](#rest-endpoints_readiness_check) (readiness) | Can this instance serve traffic right now? | Yes, with a timeout | stop routing requests to it, and leave it running |

**Don't point a restart policy at `/readyz`.** During a database outage every instance fails readiness at once. If that restarts containers, the whole service restarts in a loop, the restarts can't fix the database, and every pod reconnects at once when it recovers. Kept separate, instances stay up and out of rotation with warm pools, and return within a second of the database coming back.

`/readyz` also stays `200` (status `degraded`) when the database is only slow or the connection pool is saturated, so a traffic spike can't take every instance out of rotation at the same time.

| Platform | Liveness / restart | Readiness / routing |
|---|---|---|
| Kubernetes | `livenessProbe` (`httpGet`) → `/healthz` | `readinessProbe` (`httpGet`) → `/readyz`, or a `grpc` probe on the gRPC port |
| Docker `HEALTHCHECK`, Swarm | `/healthz` (Swarm replaces unhealthy containers) | — |
| Docker Compose `depends_on: condition: service_healthy` | — | `/readyz`, so dependents wait until the database answers |
| AWS ECS container health check | `/healthz` (ECS replaces unhealthy tasks) | — |
| AWS ALB / NLB target group | — | `/readyz` |

**Rust images are often distroless** (or `scratch`): there is no shell, `curl` or `node` to run a command-style check. Prefer the orchestrator's own HTTP or gRPC probe (Kubernetes `httpGet` / `grpc`, load-balancer target-group checks), which needs nothing inside the image. Docker `HEALTHCHECK` and ECS container health checks run a command inside the container; for those, use an image that has an HTTP client, or give your own binary a small check mode (for example a `--healthcheck` argument that requests `http://127.0.0.1:<port>/healthz` and exits 0 on a 200) and point `HEALTHCHECK CMD ["/app", "--healthcheck"]` at it. The crate does not ship such a subcommand: the binary is yours.

When something misbehaves behind a load balancer, the [`x-served-by`](#rest-endpoints_served_by) header (and `hostname` in both health bodies) names the instance that answered, so you can find its logs without guessing.

# <a id="quick-start"></a>Quick Start

## <a id="quick-start_prebuilt-docker-container"></a>Prebuilt Docker Container

The fastest way to get up and running is to fork a [prebuilt docker app](https://github.com/sudowing/service-engine-template) that implements the framework. That project runs the [public Docker container](https://hub.docker.com/r/sudowing/service-engine) and contains only migrations and related configurations.

The public container runs the Node package today. The REST, GraphQL and gRPC interfaces it serves are the same as this crate's, so everything in this README about using the service applies to it.

## <a id="quick-start_install-from-crates-io"></a>Install from crates.io

```toml
[dependencies]
service-engine = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
serde_json = "1"
```

Rust 1.100 or newer (edition 2024). Every database driver is behind a feature. All are on by default except `oracle`:

| feature | databases | driver |
|---|---|---|
| `postgres` | PostgreSQL (+ PostGIS), Redshift | built-in text-protocol client (behaves like node-pg) |
| `mysql` | MySQL, MariaDB | sqlx |
| `sqlite` | SQLite | sqlx, SQLite bundled |
| `mssql` | SQL Server | tiberius |
| `oracle` | Oracle | `oracle` crate (ODPI-C); needs [Oracle Instant Client](#connecting_oracle-instant-client) at runtime |

To add Oracle:

```toml
service-engine = { version = "2", features = ["oracle"] }
```

Without the feature, connecting with `Client::Oracledb` fails with an error that names the missing feature. (The Node package supports Oracle out of the box. Here it is opt-in, so most users don't compile ODPI-C or need Instant Client.)

## <a id="quick-start_hello-service"></a>Hello, service

Describe the database with a `DbConfig` and pass it to `ignite()`:

```rust,no_run
use service_engine::{
    Client, ConnectionConfig, DbConfig, IgniteError, IgniteOptions, Metadata, SslConfig, ignite,
    permit,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = DbConfig {
        client: Client::Pg,
        connection: ConnectionConfig::Network {
            host: "localhost".into(),
            port: 5432,
            user: "postgres".into(),
            password: "secret".into(),
            database: "app".into(),
            ssl: None, // or Some(SslConfig::default()) for TLS
        },
        migrations: None,
        pool_max: None,
        use_null_as_default: false,
    };
    let metadata = Metadata::new()
        .with("appShortName", "sample-app")
        .with("title", "Sample App")
        .with("servers", serde_json::json!(["http://localhost:8080"]));

    let mut options = IgniteOptions::new(db, metadata);
    options.resource_permissions.insert("public_audit_log".into(), permit().read());

    let ignited = match ignite(options).await {
        Ok(ignited) => ignited,
        Err(IgniteError::Startup(e)) => {
            eprintln!("{}: {} {}", e.code.as_str(), e.message, e.detail);
            std::process::exit(1);
        }
        Err(e) => return Err(e.into()),
    };
    // gRPC is already listening on 50051; REST and GraphQL on 8080
    ignited.listen(8080).await?;
    Ok(())
}
```

- **Root routes:** `/healthz`, `/readyz`, `/openapi`, `/schema`, `/proto` and `/resources` are served at the root.
- **Resource routes** are under `/<appShortName>`, for example `GET /sample-app/service/public_users`.
- **GraphQL** is at `/<appShortName>/graphql/`. The trailing slash is required.
- **`serviceVersion`** in `/healthz` comes from the `APP_VERSION` environment variable. Without it, it reports the placeholder `99.98.976`.

[examples/basic](examples/basic/src/main.rs) shows every configuration option in this README in one program. [Application Configurations](#application-configurations) covers each of them.

# <a id="connecting"></a>Connecting to the Database

`DbConfig` takes the same settings as a knex config: `client`, `connection`, `pool_max` (knex's `pool.max`, default 10), `use_null_as_default` and `migrations.table_name`.

| Database | `client` | `connection` |
|---|---|---|
| PostgreSQL, Redshift | `Client::Pg`, `Client::Redshift` | `ConnectionConfig::Network { host, port, user, password, database, ssl }` |
| MySQL | `Client::Mysql2` | `ConnectionConfig::Network { .. }` |
| SQL Server | `Client::Mssql` | `ConnectionConfig::Mssql { server, port, user, password, database, encrypt, trust_server_certificate }` |
| Oracle | `Client::Oracledb` | `ConnectionConfig::Oracle { connect_string, user, password }` |
| SQLite | `Client::Sqlite3` | `ConnectionConfig::Sqlite { filename }`, with `use_null_as_default: true` |

`Client::from_knex_name("pg")` accepts the knex client names.

## <a id="connecting_tls"></a>TLS

TLS settings use the same options as the Node drivers, so existing knex configs carry over:

| database | knex config | Rust |
|---|---|---|
| Postgres, Redshift, MySQL | `ssl: true` | `ssl: Some(SslConfig::default())`: verify the certificate and host name |
| | `ssl: { rejectUnauthorized: false }` | `ssl: Some(SslConfig::no_verify())`: encrypt, don't verify |
| | `ssl: { ca: fs.readFileSync("ca.pem") }` | `ssl: Some(SslConfig::default().with_ca(pem))`: also trust this CA (e.g. the AWS RDS bundle) |
| | no `ssl` | `ssl: None`: plain TCP |
| SQL Server | `options: { encrypt: true }` | `encrypt: true`: verify the certificate |
| | `options: { encrypt: true, trustServerCertificate: true }` | `encrypt: true, trust_server_certificate: true` |
| | `options: { encrypt: false }` | `encrypt: false`: plain TCP |

Certificates are checked against Mozilla's root certificates (the set Node trusts) using rustls. Postgres authentication over TLS doesn't use SCRAM channel binding, which is node-pg's default too. Oracle connections go through Instant Client, which has its own TLS settings.

## <a id="connecting_oracle-instant-client"></a>Oracle Instant Client

The `oracle` driver uses the [`oracle`](https://crates.io/crates/oracle) crate (ODPI-C), which loads Oracle Instant Client at **runtime**; building does not need it. Node's `oracledb` runs in "thin" mode without a client, and there is no Rust equivalent.

1. Download **Instant Client Basic** or **Basic Light** for your platform from <https://www.oracle.com/database/technologies/instant-client/downloads.html> (macOS arm64: `instantclient-basiclite-macos.arm64-*.dmg`; Linux: the `.zip` or the RPM).
2. Unpack it somewhere, for example `~/oracle/instantclient_23_26`. On macOS, mount the `.dmg` and copy its files; no `sudo` is needed.
3. Make the libraries findable when the program runs:
   - macOS: `export DYLD_LIBRARY_PATH=~/oracle/instantclient_23_26`, or copy or symlink the `.dylib`s into `~/lib`, which macOS searches by default. Launch the program from a shell that has the variable; macOS drops `DYLD_*` variables across `nohup` and other protected launchers.
   - Linux: `export LD_LIBRARY_PATH=/opt/oracle/instantclient_23_26`, or register the directory with `ldconfig`. It also needs `libaio` (`libaio1` / `libaio1t64` on Debian and Ubuntu).
   - Containers: install Instant Client in the runtime image (or copy its libraries in) and set `LD_LIBRARY_PATH`.

Without it, connecting fails with `DPI-1047: Cannot locate a 64-bit Oracle Client library`.

Connect with `connect_string: "<host>:<port>/<service name>"`, for example `localhost:1521/FREEPDB1`. Set `migrations: Some(MigrationsConfig { table_name: Some(..) })`: without a migrations table name, the Oracle survey query matches nothing and no resource is published (the Node package behaves the same way).

# <a id="schema-migrations"></a>Schema Migrations

The crate includes a migrator for SQL kept in plain `.sql` files: `create`, `latest`, `up`, `down`, `rollback`, `rollback-all`, `list`, `status` and `unlock`, both as a library (`service_engine::migrate::Migrator`) and as a command-line tool.

## <a id="schema-migrations_layout"></a>Layout

```text
migrations/
  template/                               optional: copied into each new migration
  20261205120000_0001_create_users/
    up/    001_create_users.sql  002_index.sql
    down/  001_drop_users.sql
```

- A migration is a directory named `<UTC timestamp, 14 digits>_<id>_<name>`; migrations run in name order. Other directories, such as `template/`, are ignored. Names use ASCII letters, digits, `_`, `-` and `.`.
- Only `.sql` files run, from `up/` or `down/` (subdirectories included), in plain-text order of their paths (compared by UTF-16 code unit). `10_x.sql` runs before `2_x.sql`, and `B.sql` before `a.sql`. Zero-pad numeric prefixes (`002_`, `010_`) and keep one letter case: file browsers and IDEs that sort "naturally" can list unpadded numbers differently, but zero-padded names appear in the same order everywhere.
- Each file is sent as one query. One statement per file works on every database; Oracle accepts only one, without a trailing `;` (PL/SQL blocks keep theirs).
- Each migration runs in its own transaction with its tracking row: a failing file rolls the migration back and leaves it pending. Oracle and MySQL commit DDL immediately, so there a failed migration can leave its earlier statements applied.
- Applied migrations are recorded in a table named `migrations` (the same default as the `service-engine-docker` image; change it with `DB_MIGRATIONS_TABLE` or `DbConfig.migrations.table_name`), with a lock in `<table>_lock` so two processes never migrate at once. Both tables are created on first use. `latest` applies everything pending as one batch, and `rollback` undoes the last batch.

## <a id="schema-migrations_on-startup"></a>Running migrations on startup

Run pending migrations before `ignite()`, and set `migrations.table_name` to the tracking table so it isn't published as an API resource. The library reads no environment variables itself; this snippet wires up the same ones as the command line (`MIGRATIONS`, `MIGRATIONS_DIR`, `MIGRATIONS_LOCK_TIMEOUT`):

```rust,ignore
use std::time::Duration;
use service_engine::migrate::{DEFAULT_LOCK_TIMEOUT, Migrator};

let db = DbConfig {
    migrations: Some(MigrationsConfig { table_name: Some("migrations".into()) }),
    ..db
};
// on by default; MIGRATIONS=false skips it
if std::env::var("MIGRATIONS").as_deref() != Ok("false") {
    let dir = std::env::var("MIGRATIONS_DIR").unwrap_or_else(|_| "migrations".into());
    // seconds to wait for another replica's lock; 0 waits indefinitely
    let lock_timeout = match std::env::var("MIGRATIONS_LOCK_TIMEOUT").ok().and_then(|v| v.parse().ok()) {
        Some(0) => None,
        Some(secs) => Some(Duration::from_secs(secs)),
        None => Some(DEFAULT_LOCK_TIMEOUT),
    };
    let applied = Migrator::new(&db, dir)?
        .with_lock_timeout(lock_timeout)
        .latest()
        .await?;
    tracing::info!(?applied, "migrations applied");
}
let ignited = ignite(IgniteOptions { db, ..options }).await?;
```

A failed migration returns an error that explains the cause (see [When something goes wrong](#schema-migrations_errors)); returning it from `main` stops the service before it serves a half-migrated schema.

In a container, copy the `migrations/` directory into the image: the files are read at run time.

## <a id="schema-migrations_library"></a>Library

`Migrator::new(&db, dir)` uses the tracking table named in `db.migrations.table_name` (default `migrations`); `.with_table(name)?` overrides it. Every command of the command line is a method:

| method | returns |
|---|---|
| `latest()` | the names applied, as one batch |
| `up(None)` / `up(Some(name))` | the name applied, if any: the next pending migration, or `name` |
| `down(None)` / `down(Some(name))` | the name reverted, if any: the last applied migration, or `name` |
| `rollback()` | the names reverted from the last batch |
| `rollback_all()` | every name reverted, newest first |
| `list()` | a `MigrationList`: `completed` (name and batch), `pending`, `missing`, and `lock` (who holds it, if anyone) |
| `status()` | the number of pending migrations |
| `unlock()` | clears a lock left by a killed process |
| `create(&["add".into(), "users".into()])` | the path of the new `<timestamp>_<id>_add_users/` directory (no database needed) |
| `discover()` | the migrations on disk, in the order they run |

The methods that change the database (`latest`, `up`, `down`, `rollback`, `rollback_all`) take the lock first, waiting up to `with_lock_timeout(..)` (default 60 s, `None` waits indefinitely). Errors are `MigrateError` values whose `Display` is the explanation shown in the table below.

## <a id="schema-migrations_command-line"></a>Command line

`cargo install service-engine` installs the `service-engine` binary (add `--features oracle` for Oracle). It reads the database from the same environment variables as the `service-engine-docker` image:

```sh
export DB_CLIENT=pg DB_HOST=localhost DB_PORT=5432 DB_USER=postgres DB_PASSWORD=secret DB_DATABASE=app

service-engine migrate create add users   # migrations/<timestamp>_0001_add_users/{up,down}
service-engine migrate latest             # apply everything pending, as one batch
service-engine migrate list               # applied (with batch), pending, missing, lock holder
service-engine migrate status             # exit 0 when up to date, 1 when pending
service-engine migrate up [NAME]          # apply the next pending migration (or NAME)
service-engine migrate down [NAME]        # undo the last applied migration (or NAME)
service-engine migrate rollback           # undo the last batch
service-engine migrate rollback-all       # undo everything
service-engine migrate unlock             # clear a lock left by a killed process
```

`--dir` (or `MIGRATIONS_DIR`) sets the directory, default `./migrations`; `--table` (or `DB_MIGRATIONS_TABLE`) the tracking table; `--lock-timeout` (or `MIGRATIONS_LOCK_TIMEOUT`) how long to wait for another process's lock. `service-engine --help` lists every variable (`DB_FILENAME` for SQLite, `DB_SSL`, `DB_ENCRYPT`, `DB_CONNECT_STRING`, ...).

### <a id="schema-migrations_cli-examples"></a>Examples

The examples use SQLite so they run anywhere; set `DB_CLIENT` and the other `DB_*` variables for your database. The output is the tool's own.

```sh
export DB_CLIENT=sqlite3 DB_FILENAME=./app.sqlite3
```

**`create`**: a new migration directory, numbered after the last one. It needs no database.

```console
$ service-engine migrate create create users
created migrations/20261205120000_0001_create_users
$ service-engine migrate create add email index
created migrations/20261205120500_0002_add_email_index
```

Each has empty `up/` and `down/` directories. Put the SQL in `.sql` files:

```sh
echo "create table users (id integer primary key, email varchar(255) not null)" \
  > migrations/20261205120000_0001_create_users/up/001_create_users.sql
echo "drop table users" > migrations/20261205120000_0001_create_users/down/001_drop_users.sql
echo "create index users_email on users (email)" > migrations/20261205120500_0002_add_email_index/up/001_index.sql
echo "drop index users_email" > migrations/20261205120500_0002_add_email_index/down/001_drop_index.sql
```

**`status`**: exits 1 while migrations are pending, so a deploy script or CI job can check a database.

```console
$ service-engine migrate status
2 pending migration(s)
$ echo $?
1
```

**`latest`**: applies everything pending, as one batch.

```console
$ service-engine migrate latest
applied: 20261205120000_0001_create_users
applied: 20261205120500_0002_add_email_index
$ service-engine migrate latest
nothing to apply
$ service-engine migrate status
up to date
```

**`list`**: applied migrations with their batch, then pending ones. It also shows migrations missing from the directory and who holds the lock, when either applies.

```console
$ service-engine migrate list
completed (2):
  [batch 1] 20261205120000_0001_create_users
  [batch 1] 20261205120500_0002_add_email_index
pending (0):
```

**`rollback`**: undoes the last batch, newest first.

```console
$ service-engine migrate rollback
reverted: 20261205120500_0002_add_email_index
reverted: 20261205120000_0001_create_users
```

**`up`**: applies the next pending migration, or the one you name. Each `up` is a batch of its own.

```console
$ service-engine migrate up
applied: 20261205120000_0001_create_users
$ service-engine migrate up 20261205120500_0002_add_email_index
applied: 20261205120500_0002_add_email_index
$ service-engine migrate up
nothing to apply
$ service-engine migrate up 20261205120000_0001_create_users
error: 20261205120000_0001_create_users is not a pending migration
```

**`down`**: undoes the last applied migration, or the one you name.

```console
$ service-engine migrate down
reverted: 20261205120500_0002_add_email_index
$ service-engine migrate down 20261205120000_0001_create_users
reverted: 20261205120000_0001_create_users
$ service-engine migrate down
nothing to revert
```

A named `down` runs out of order if you ask it to: undoing `create_users` while `add_email_index` is still applied would leave that migration's `down/` with nothing to drop.

**`rollback-all`**: undoes every applied migration, newest first.

```console
$ service-engine migrate latest
applied: 20261205120000_0001_create_users
applied: 20261205120500_0002_add_email_index
$ service-engine migrate rollback-all
reverted: 20261205120500_0002_add_email_index
reverted: 20261205120000_0001_create_users
```

**`unlock`**: clears a lock left by a process that was killed while migrating. While another process holds the lock, `list` shows the holder, and a command waits up to the lock timeout:

```console
$ service-engine migrate list
completed (0):
pending (2):
  20261205120000_0001_create_users
  20261205120500_0002_add_email_index
locked by api-7d9f8c6b5-x2k4p (pid 1) since 2026-12-05 21:14:03 (a migration is running, or that process died: see `migrate unlock`)
$ service-engine migrate rollback --lock-timeout 3
waiting up to 3s for the migration lock, held by api-7d9f8c6b5-x2k4p (pid 1) since 2026-12-05 21:14:03
error: the migration lock (`migrations_lock`) was still held after waiting 3s, by `api-7d9f8c6b5-x2k4p (pid 1)` since 2026-12-05 21:14:03. Nothing was changed.
Possible causes:
  - another process is running a long migration (e.g. another replica that started first): wait for it, or raise the timeout (MIGRATIONS_LOCK_TIMEOUT, in seconds; 0 waits indefinitely).
  - the process holding it was killed before it released the lock: if that process is gone and no migration is running, clear the lock with `service-engine migrate unlock` (library: Migrator::unlock), then retry.
```

Once you're sure that process is gone:

```console
$ service-engine migrate unlock
unlocked
$ service-engine migrate latest
applied: 20261205120000_0001_create_users
applied: 20261205120500_0002_add_email_index
```

**A failing migration** is rolled back and stays pending; the error names the file and the database's message.

```console
$ service-engine migrate create seed roles
created migrations/20261205121000_0003_seed_roles
$ echo "insert into roles (name) values ('admin')" > migrations/20261205121000_0003_seed_roles/up/001_seed.sql
$ service-engine migrate latest
error: migration `20261205121000_0003_seed_roles` failed while applying `migrations/20261205121000_0003_seed_roles/up/001_seed.sql`:
  SQLITE_ERROR: no such table: roles
The migration was rolled back and is still pending; migrations completed before it in this run stay as they are. Fix the file, then run `latest` again.
$ service-engine migrate status
1 pending migration(s)
```

**A migration missing from the directory** (renamed, deleted, or a wrong `--dir`) stops every change, and `list` names it:

```console
$ service-engine migrate list
completed (2):
  [batch 1] 20261205120000_0001_create_users
  [batch 1] 20261205120500_0002_add_email_index
pending (1):
  20261205121000_0003_seed_roles
missing from migrations (1):
  20261205120500_0002_add_email_index
$ service-engine migrate latest
error: the tracking table `migrations` lists 1 applied migration(s) that are not in the migrations directory `migrations`, so nothing was changed:
  - 20261205120500_0002_add_email_index
Possible causes:
  - the directory is wrong: check MIGRATIONS_DIR (CLI: --dir).
  - in a container, an older image or a different migrations directory is in use.
  - a migration directory was renamed or deleted after it was applied: restore it (its down/ files are needed to roll it back).
  - another app tracks its migrations in the same table: set DB_MIGRATIONS_TABLE (CLI: --table; library: DbConfig.migrations.table_name) to a name of its own, e.g. `rs_migrations`.
```

**A template.** If `migrations/template/` exists, `create` copies it into each new migration, for example a header comment or a standard first file. Other directories in `migrations/` that aren't named like a migration are ignored.

```console
$ service-engine migrate create add orders
created migrations/20261205121500_0004_add_orders
$ find migrations/20261205121500_0004_add_orders -type f
migrations/20261205121500_0004_add_orders/up/001.sql
migrations/20261205121500_0004_add_orders/down/001.sql
```

**Options** go before or after the command, and override the environment:

```sh
service-engine migrate latest --dir db/migrations             # or MIGRATIONS_DIR=db/migrations
service-engine migrate list --table app_migrations            # or DB_MIGRATIONS_TABLE=app_migrations
service-engine migrate latest --lock-timeout 300              # or MIGRATIONS_LOCK_TIMEOUT=300; 0 waits indefinitely
DB_CLIENT=pg DB_HOST=db.internal DB_USER=app DB_PASSWORD=... DB_DATABASE=app service-engine migrate status
```

## <a id="schema-migrations_replicas"></a>Several replicas starting at once

The first replica to take the lock migrates. The others wait for it, then find nothing pending and start:

- A waiting process retries every second, up to the lock timeout: `MIGRATIONS_LOCK_TIMEOUT` seconds on the command line and in the startup snippet above (default 60; `0` waits indefinitely), `Migrator::with_lock_timeout` in the library. Waiting is logged through `tracing`.
- The lock records who holds it (`<hostname> (pid N)`) and since when. `migrate list` and the timeout error show both.
- If a migration takes longer than the timeout, the waiting replicas fail to start. An orchestrator that restarts them will find nothing pending on the next try. Raise the timeout for long migrations.
- If the migrating process is killed while holding the lock, the others time out with an error naming it. Run `migrate unlock`.

Give liveness probes a start-up grace period that covers your longest migration: the server doesn't answer health checks until migrations finish.

## <a id="schema-migrations_errors"></a>When something goes wrong

The error says what happened, the likely causes and the fix:

| situation | what the error explains |
|---|---|
| a `.sql` file fails | the migration, the file and the database error. The migration is rolled back and stays pending. On Oracle, and for DDL on MySQL, earlier statements may remain applied; the message says so. |
| the lock was still held after the timeout | who holds it and since when; raise `MIGRATIONS_LOCK_TIMEOUT` for a long migration, or run `migrate unlock` if that process was killed mid-migration |
| applied migrations are missing from the directory | which ones, and the usual causes: a wrong `MIGRATIONS_DIR`, an old image, a renamed or deleted migration directory |
| the tracking table belongs to another tool | `migrations` is a common default name (Laravel, TypeORM and others); the error names the table and the fix |
| the migrations directory doesn't exist | the path it looked in and the working directory |

## <a id="schema-migrations_knex"></a>knex migrations

The migrator above keeps its own tracking table and does not read knex's, so one database is migrated by one of them. Run the other with migrations off (`MIGRATIONS=false`).

- **A database migrated by knex** (for example by the Node `service-engine-docker` image, whose knex table is also named `migrations`): the migrator recognizes the table by its `.js` migration names and stops with an explanation. Give this migrator a table of its own with `DB_MIGRATIONS_TABLE` or `DbConfig.migrations.table_name` (e.g. `rs_migrations`).
- **File order** is the same as knex's: knex sorts a migration's `.sql` files with JavaScript's default sort, which compares by UTF-16 code unit.

For migrations that the knex CLI still runs, in knex's `sql/<id>/up|down` layout, the crate keeps the Node package's helpers:

| Node | Rust |
|---|---|
| `genNextMigrationName({ date, id, args })` | `gen_next_migration_name(date, id, &args)` |
| `modularMigration(__dirname, __filename)` in a knex migration file | `modular_migration(dir, file)?` returns `ModularMigration { up, down }`, the SQL files in order |
| knex migrator running `up(knex)` / `down(knex)` | `migration.run_up(&db).await` / `run_down`: each file in one transaction, rolled back if a file fails (not on Oracle, where DDL commits anyway) |

# <a id="embedding"></a>Embedding in a Rust Application

## <a id="embedding_ignited"></a>What `ignite()` returns

`ignite(options).await` returns an `Ignited` once the gRPC port is bound:

| Field / method | What it is |
|---|---|
| `app` | an `axum::Router` with every REST and GraphQL route, not yet listening |
| `listen(port).await` | serves `app` on IPv4 and IPv6 |
| `grpc_service` | the running gRPC server: `local_addr` and `shutdown()` |
| `logger` | the service logger (`set_level`, `info(fields, msg)`, ...) |
| `apollo_server.graphql_path` | where GraphQL is served |
| `app_short_name` | the `appShortName` the routes use |
| `metadata` | the metadata, with `appName`, `routerPrefix` and `db_info` filled in |

Startup failures are `Err(IgniteError::Startup(StartupError { code, message, detail }))`; `code.as_str()` gives a stable code (`BAD_GRPC_BIND`, `UNSUPPORTED_CHARACTER_IN_DB`, ...). Invalid options are `IgniteError::Config(message)` and connection failures `IgniteError::Database`.

## <a id="embedding_routes-and-layers"></a>Extra routes and middleware

`Ignited.app` is an axum `Router`. Add routes by merging a router, and add HTTP middleware as `tower` layers (axum's `middleware::from_fn` and `map_response`, or `tower-http` layers). Then serve it with `axum::serve`:

```rust,no_run
use axum::routing::get;

async fn serve(ignited: service_engine::Ignited) -> std::io::Result<()> {
    let app = axum::Router::new()
        .route("/custom", get(|| async { "custom" }))
        .merge(ignited.app)
        .layer(axum::middleware::map_response(
            |mut res: axum::response::Response| async move {
                res.headers_mut().insert("x-powered-by", "rust".parse().unwrap());
                res
            },
        ));
    let listener = tokio::net::TcpListener::bind("[::]:8080").await?;
    axum::serve(listener, app).await
}
```

## <a id="embedding_logging"></a>Logging

The service logs through [`tracing`](https://docs.rs/tracing), like other Rust libraries, so nothing is printed until the application installs a subscriber (for example `tracing_subscriber::fmt().json().init()`). Events have target `service_engine` and keep the Node package's messages (`resource_call`, `resource_response`, `validation_error`, ...). `app`, `resource`, `operation` and `request_id` are event fields, and `fields` holds the whole record as JSON.

For a log pipeline that parses the Node package's bunyan JSON lines, set `options.log_format = LogFormat::Bunyan`: the output is then the same as the Node package's. A custom destination for those lines is `Logger::new("app").with_sink(...)`, passed to `setup::prepare_service_with`.

## <a id="embedding_helpers"></a>Helpers

| Helper | What it does |
|---|---|
| `cast_boolean(&JsValue)` | `""`, `"f"`, `"false"`, `"0"` are false; anything else is its JS truthiness |
| `extract_permissions(&permissions)` | resource name → permission bitmask |
| `client.supports_return()` | true for `Client::Pg` and `Client::Mssql` (see [Returning Fields](#application-considerations_returning-fields-on-create-update)) |
| `init_post_processing(db)` | the identity; kept so code written against the Node package reads the same |

## <a id="embedding_environment-variables"></a>Environment variables

The engine itself reads only these, exactly as the Node package does:

- `APP_VERSION` (or `npm_package_version`): the service version in `/healthz`;
- `ENABLE_HARD_DELETE`: a false value is a `SOFT_DELETE_REMOVED` startup error;
- `NODE_ENV`: `production` hides GraphQL stack traces, turns off introspection and serves the production landing page.

The `DB_*`, `MIGRATIONS_*` and `MIGRATIONS` variables are read by the `service-engine` command and by your own startup code (see [Schema Migrations](#schema-migrations)), not by `ignite()`.

# <a id="development-notes"></a>Development Notes

## <a id="development-notes_toolchain"></a>Toolchain

Rust 1.100 or newer, edition 2024. The toolchain is pinned in [`rust-toolchain.toml`](rust-toolchain.toml), so `rustup` picks it up. The workspace has six crates:

| crate | what it holds |
|---|---|
| `service-engine` | `ignite()`, the server, the migrator and the CLI (the crate to depend on) |
| `service-engine-core` | configuration, validation, query building, resources, logging, health |
| `service-engine-dialects` | the six dialects: survey queries, type maps, knex's SQL compiler and the drivers |
| `service-engine-rest` | REST routes and OpenAPI |
| `service-engine-graphql` | the GraphQL schema and resolvers |
| `service-engine-grpc` | the `.proto` and the gRPC server |

## <a id="development-notes_commands"></a>Commands

```sh
cargo build --workspace --all-features
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all
```

## <a id="testing-every-dialect"></a>Testing every dialect

SQLite always runs. Postgres (with PostGIS), Redshift, MySQL, SQL Server and Oracle run against local containers (Docker, Podman or Apple `container`):

```sh
node parity/bin/parity.mjs db up
for d in sqlite3 pg redshift mysql2 mssql oracledb; do node parity/bin/parity.mjs seed --dialect $d; done
DYLD_LIBRARY_PATH=~/oracle/instantclient_23_26 cargo test -p service-engine-dialects --all-features -- --include-ignored
SE_TEST_DIALECTS=all DYLD_LIBRARY_PATH=~/oracle/instantclient_23_26 \
  cargo test -p service-engine --all-features --test integration_spec --test migrate_spec
```

On Linux use `LD_LIBRARY_PATH` for Instant Client. There is no local Redshift; the Redshift dialect is exercised against Postgres. Connections can be pointed elsewhere with `SE_TEST_<DIALECT>_HOST|PORT|USER|PASSWORD|DATABASE`.

## <a id="development-notes_parity"></a>Compatibility tests

`parity compare` replays responses recorded from the published npm package against this server (`cargo run --features oracle --example parity_target -- <dialect> <rest-port> <grpc-port>`), on all six databases. See [parity/README.md](parity/README.md). To benchmark against the npm package, run `parity/tools/bench.sh`.

## <a id="development-notes_publishing"></a>Publishing

The crates depend on each other, so they are packaged together: `cargo publish --workspace --dry-run` packages and verifies all six. A plain `cargo publish -p <crate>` can't resolve sibling crates until they are on crates.io. They publish in dependency order: `service-engine-core`, `-dialects`, `-rest`, `-graphql`, `-grpc`, then `service-engine`.

# <a id="related-projects"></a>Related projects

## <a id="related-projects_npm-package"></a>Node Package (the original Service-Engine)

##### [GitHub Repo](https://github.com/sudowing/service-engine) | [npm Package](https://www.npmjs.com/package/service-engine)

The original implementation, on Node.js. This crate is mostly a port of that project: it serves the same REST, GraphQL and gRPC interfaces, and clients work with either. Install it with `npm install service-engine`.

## <a id="related-projects_public-docker-image"></a>Public Docker Image

##### [GitHub Repo](https://github.com/sudowing/service-engine-docker) | [Docker Hub](https://hub.docker.com/r/sudowing/service-engine)

A ready-to-run Service-Engine application, published as a public Docker image. Configure it with environment variables, add your migrations, and run it: no application code needed. It's also a good starting point if you want something easily forkable.

The images are built for multiple architectures and come in two forms:

- **one image per database**, the smallest image for a single dialect;
- **an all-dialects image**, which supports every database in one image, for the fastest start.

## <a id="related-projects_forkable-service-template"></a>Forkable Service Template
##### [GitHub Repo](https://github.com/sudowing/service-engine-template)

Instead of having to actually implement this within an app, you can simply skip that step and run the app as a Docker container, using the public docker image.

The repo above is a minimalistic project that implements the public Docker Container -- containing only the resources unique to an implementation (metadata, migration files, middleware, complex resources, permissions and env vars).

## <a id="related-projects_local-db-development-guide"></a>Local DB Development Guide
##### [GitHub Repo](https://github.com/sudowing/guide-local-databases)

Developing this project required working with multiple DBs and learning to stand up and load PostGIS.

There are several guides spread around the internet explaining how to run various DBs via containers, so I've simply aggregated the steps and published them here.

Additionally, the process of loading spatial data into PostGIS was completely new to me. I have worked with these types of systems, benefiting greatly from the work of some awesome data folks, but I'd never been required to dive into that myself. **This project changed that.**

In [this repo](https://github.com/sudowing/guide-local-databases#postgis-local-development-guide)
I've included instructions on how to run PostGIS via a container **AND** I've provided the steps needed to load it. From downloading source material (shapefiles), to converting them to `SQL` insert statements and using the `CLI` to import the data -- every step is documented.

# <a id="video-walkthrough-setup-and-features"></a>Setup & Feature Video Walkthrough

A series of videos, showing how to configure the application and how several features work, have been published as a [playlist on YouTube](https://www.youtube.com/playlist?list=PLxiODQNSQfKOVmNZ1ZPXbPh6LeVDWtDRc).

The videos were recorded with the Node package. The REST, GraphQL and gRPC interfaces they show are the ones this crate serves; the setup steps differ, and this README covers the Rust ones.

Videos have been produced covering the following topics related to setup & Features:
- [GIS DB Setup & Load](https://youtu.be/UjvvPgdT_Y8)
- [Quick Start](https://youtu.be/zwpPLM5LPgo)
- [Insomnia Import](https://youtu.be/PzV19iHs-IU)
- [Key REST Endpoints](https://youtu.be/sfmAO4pWC14)
- [Permissions](https://youtu.be/4ptSSnaqvqw)
- [API Response Metadata](https://youtu.be/fjuTBT08ELE)
- [Query Context](https://youtu.be/wITo_oHjSvM)
- [SQL Operators](https://youtu.be/698lXrclFIs)
- [CRUD Operations](https://youtu.be/KUDqqlxb26M)
- [Debug Mode](https://youtu.be/LjRpv6JZxhI)
- [Complex Resources (subqueries & aggregate queries)](https://youtu.be/rzhQlPAoVeI)
- [Middleware & Redactions](https://youtu.be/AopYx2XM3yc)
- [GraphQL Playground and Geoqueries](https://youtu.be/8y5BMjHVRUA)
- [gRPC Service (CRUD & Geoqueries)](https://youtu.be/HFzwwLIqrfQ)
- [DB Schema Migrations](https://youtu.be/84D8_--K5cs) (knex migrations; see [Schema Migrations](#schema-migrations) for this crate's)

#  <a id="versioning"></a>Versioning

[SemVer](http://semver.org/) is used for versioning. The crate's major version follows the npm package's: 2.x of both serve the same interfaces. For the versions available, see [crates.io](https://crates.io/crates/service-engine/versions) and the [tags on this repository](https://github.com/sudowing/service-engine-rs/tags).

#  <a id="license"></a>License

This project is licensed under the MIT License - see the [LICENSE](LICENSE) file for details.
