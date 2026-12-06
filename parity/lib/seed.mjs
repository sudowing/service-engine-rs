// Fixture schema & data for every dialect.
//
// Common to all dialects (built with knex's schema builder, like the Node
// suite's seed): keyed tables (`users`, `posts`), a composite-key table
// (`memberships`), an unkeyed table (`logs`), a read-only table (`ro_items`),
// a hidden table (`hidden_items`), views (`i001_post_counts` — top resource
// of a complex resource — and `v_users`).
//
// Per dialect: `typed_values`, one column per notable database type (row 1
// populated, row 2 nulls), and on postgres PostGIS `places`, native geometric
// types (`pg_geom_native`) and a materialized view. Oracle also gets a
// materialized view.
//
// `schema` drops & recreates everything. `data` deletes and re-inserts the
// rows, so a corpus run always starts from the same state without touching
// DDL (a running target keeps its startup survey valid).

import { knexFor } from "./env.mjs";

const COMMON_TABLES = ["memberships", "hidden_items", "ro_items", "logs", "posts", "users"];
const EXTRA_TABLES = {
  pg: ["typed_values", "pg_geom_native", "places"],
  redshift: ["typed_values"],
  sqlite3: ["typed_values"],
  mysql2: ["typed_values"],
  mssql: ["typed_values"],
  oracledb: ["typed_values"],
};
const VIEWS = ["i001_post_counts", "v_users"];

const plsqlIgnore = (statement) =>
  `BEGIN EXECUTE IMMEDIATE '${statement.replace(/'/g, "''")}'; EXCEPTION WHEN OTHERS THEN NULL; END;`;

const dropView = (db, dialect, name) =>
  dialect === "oracledb"
    ? db.raw(plsqlIgnore(`DROP VIEW "${name}"`))
    : db.raw("drop view if exists ??", [name]);

const dropAll = async (db, dialect) => {
  if (dialect === "pg") await db.raw("drop materialized view if exists mv_post_counts");
  if (dialect === "oracledb") await db.raw(plsqlIgnore('DROP MATERIALIZED VIEW "mv_post_counts"'));
  for (const view of VIEWS) await dropView(db, dialect, view);
  for (const table of [...EXTRA_TABLES[dialect], ...COMMON_TABLES]) {
    await db.schema.dropTableIfExists(table);
  }
  if (dialect === "pg") await db.raw("drop type if exists mood");
};

const createCommon = async (db) => {
  await db.schema.createTable("users", (t) => {
    t.integer("id").primary();
    t.string("handle", 50).notNullable();
    t.string("email", 100);
    t.float("score");
    t.boolean("active");
    t.string("secret", 20); // redacted
  });
  await db.schema.createTable("posts", (t) => {
    t.integer("id").primary();
    t.integer("user_id");
    t.string("title", 100);
    t.integer("views");
  });
  await db.schema.createTable("logs", (t) => {
    t.string("msg", 20);
    t.integer("level");
  });
  await db.schema.createTable("ro_items", (t) => {
    t.integer("id").primary();
    t.string("name", 50);
  });
  await db.schema.createTable("hidden_items", (t) => {
    t.integer("id").primary();
    t.string("name", 50);
  });
  await db.schema.createTable("memberships", (t) => {
    t.integer("user_id").notNullable();
    t.integer("group_id").notNullable();
    t.string("role", 20);
    t.primary(["user_id", "group_id"]);
  });
  const counts = db("posts")
    .select("user_id", db.raw("count(??) as ??", ["id", "n"]))
    .groupBy("user_id");
  await db.raw(`create view ?? as ${counts.toString()}`, ["i001_post_counts"]);
  const users = db("users").select("id", "handle");
  await db.raw(`create view ?? as ${users.toString()}`, ["v_users"]);
};

const TYPED_DDL = {
  pg: [
    "create type mood as enum ('sad', 'ok', 'happy')",
    `create table typed_values (
      id integer primary key,
      c_smallint smallint, c_integer integer, c_bigint bigint, c_numeric numeric(10,2),
      c_real real, c_double double precision,
      c_smallserial smallserial, c_serial serial, c_bigserial bigserial,
      c_money money, c_varchar varchar(20), c_char char(5), c_text text, c_name name,
      c_bytea bytea, c_timestamp timestamp, c_timestamptz timestamptz, c_date date,
      c_time time, c_interval interval, c_boolean boolean,
      c_cidr cidr, c_inet inet, c_macaddr macaddr, c_uuid uuid, c_xml xml,
      c_json json, c_jsonb jsonb,
      c_int4range int4range, c_int8range int8range, c_numrange numrange,
      c_tsrange tsrange, c_daterange daterange,
      c_oid oid, c_int_array integer[], c_text_array text[], c_mood mood,
      c_bit bit(3), c_varbit bit varying(5), c_tsvector tsvector
    )`,
    `create table pg_geom_native (
      id integer primary key, c_point point, c_line line, c_lseg lseg, c_box box,
      c_path path, c_polygon polygon, c_circle circle
    )`,
    `create table places (
      id integer primary key, name varchar(50),
      pt geometry(Point, 4326), area geometry(Polygon, 4326), home_pt geometry(Point, 4326),
      pt_3857 geometry(Point, 3857), pt_nosrid geometry(Point),
      multi_pt geometry(MultiPoint, 4326), geog geography(Point, 4326)
    )`,
    "create materialized view mv_post_counts as select user_id, count(id) as n from posts group by user_id",
  ],
  redshift: [
    `create table typed_values (
      id integer primary key,
      c_smallint smallint, c_integer integer, c_bigint bigint, c_decimal decimal(10,2),
      c_real real, c_double double precision, c_boolean boolean,
      c_char char(5), c_varchar varchar(20), c_text text,
      c_date date, c_timestamp timestamp, c_timestamptz timestamptz
    )`,
  ],
  sqlite3: [
    `create table typed_values (
      id integer primary key,
      c_int int, c_integer integer, c_tinyint tinyint, c_bigint bigint,
      c_unsigned_big_int unsigned big int, c_text text, c_clob clob, c_blob blob,
      c_real real, c_double double, c_float float, c_numeric numeric,
      c_decimal decimal(10,2), c_boolean boolean, c_date date, c_datetime datetime,
      c_varchar varchar(20), c_character character(5), c_nvarchar nvarchar(10),
      c_untyped
    )`,
  ],
  mysql2: [
    `create table typed_values (
      id int primary key,
      c_bit bit(1), c_tinyint tinyint, c_smallint smallint, c_mediumint mediumint,
      c_int int, c_bigint bigint, c_decimal decimal(10,2), c_float float, c_double double,
      c_date date, c_datetime datetime, c_timestamp timestamp null, c_time time, c_year year,
      c_char char(5), c_varchar varchar(20), c_binary binary(4), c_varbinary varbinary(8),
      c_blob blob, c_text text, c_enum enum('a','b'), c_set set('x','y'), c_json json,
      c_point point, c_geometry geometry
    )`,
  ],
  mssql: [
    `create table typed_values (
      id int primary key,
      c_bit bit, c_tinyint tinyint, c_smallint smallint, c_int int, c_bigint bigint,
      c_decimal decimal(10,2), c_numeric numeric(10,2), c_money money, c_smallmoney smallmoney,
      c_float float, c_real real, c_date date, c_datetime datetime, c_datetime2 datetime2,
      c_smalldatetime smalldatetime, c_datetimeoffset datetimeoffset, c_time time,
      c_char char(5), c_varchar varchar(20), c_nchar nchar(5), c_nvarchar nvarchar(20),
      c_text text, c_ntext ntext, c_binary binary(4), c_varbinary varbinary(8),
      c_uniqueidentifier uniqueidentifier, c_xml xml
    )`,
  ],
  oracledb: [
    `create table "typed_values" (
      "id" number(10) primary key,
      "c_number" number, "c_number_10" number(10), "c_number_dec" number(10,2),
      "c_float" float, "c_binary_float" binary_float, "c_binary_double" binary_double,
      "c_varchar2" varchar2(20), "c_nvarchar2" nvarchar2(20), "c_char" char(5), "c_nchar" nchar(5),
      "c_clob" clob, "c_date" date, "c_timestamp" timestamp,
      "c_timestamptz" timestamp with time zone, "c_raw" raw(8)
    )`,
    `create materialized view "mv_post_counts" as select "user_id", count("id") as "n" from "posts" group by "user_id"`,
  ],
};

// non-v4 uuid on purpose: the normalizer masks v4 uuids (request ids)
const UUID = "a0eebc99-9c0b-1ef8-0b6d-6bb9bd380a11";

const typedRows = (db, dialect) => {
  switch (dialect) {
    case "pg":
      return [
        {
          id: 1, c_smallint: 1, c_integer: 2, c_bigint: "9007199254740993", c_numeric: "1234.56",
          c_real: 1.5, c_double: 2.25, c_smallserial: 1, c_serial: 1, c_bigserial: 1,
          c_money: "12.34", c_varchar: "hello", c_char: "abc", c_text: "some text", c_name: "aname",
          c_bytea: "\\xdeadbeef", c_timestamp: "2024-01-02 03:04:05", c_timestamptz: "2024-01-02 03:04:05+00",
          c_date: "2024-01-02", c_time: "03:04:05", c_interval: "1 day 02:03:04", c_boolean: true,
          c_cidr: "10.0.0.0/8", c_inet: "10.1.2.3", c_macaddr: "08:00:2b:01:02:03", c_uuid: UUID,
          c_xml: "<a>1</a>", c_json: '{"a":1}', c_jsonb: '{"b":[1,2]}',
          c_int4range: "[1,10)", c_int8range: "[1,10)", c_numrange: "[1.5,2.5)",
          c_tsrange: "[2024-01-01,2024-02-01)", c_daterange: "[2024-01-01,2024-02-01)",
          c_oid: 1234, c_int_array: "{1,2,3}", c_text_array: '{"x","y"}', c_mood: "happy",
          c_bit: "101", c_varbit: "11", c_tsvector: "a fat cat",
        },
        { id: 2, c_smallserial: 2, c_serial: 2, c_bigserial: 2 },
      ];
    case "redshift":
      return [
        {
          id: 1, c_smallint: 1, c_integer: 2, c_bigint: "9007199254740993", c_decimal: "1234.56",
          c_real: 1.5, c_double: 2.25, c_boolean: true, c_char: "abc", c_varchar: "hello",
          c_text: "some text", c_date: "2024-01-02", c_timestamp: "2024-01-02 03:04:05",
          c_timestamptz: "2024-01-02 03:04:05+00",
        },
        { id: 2 },
      ];
    case "sqlite3":
      return [
        {
          id: 1, c_int: 1, c_integer: 2, c_tinyint: 3, c_bigint: 9007199254740991,
          c_unsigned_big_int: 5, c_text: "some text", c_clob: "clob text", c_blob: Buffer.from("deadbeef", "hex"),
          c_real: 1.5, c_double: 2.25, c_float: 3.5, c_numeric: 42, c_decimal: 1234.56, c_boolean: 1,
          c_date: "2024-01-02", c_datetime: "2024-01-02 03:04:05", c_varchar: "hello",
          c_character: "abc", c_nvarchar: "nv", c_untyped: "anything",
        },
        { id: 2 },
      ];
    case "mysql2":
      return [
        {
          id: 1, c_bit: 1, c_tinyint: 1, c_smallint: 2, c_mediumint: 3, c_int: 4,
          c_bigint: "9007199254740993", c_decimal: "1234.56", c_float: 1.5, c_double: 2.25,
          c_date: "2024-01-02", c_datetime: "2024-01-02 03:04:05", c_timestamp: "2024-01-02 03:04:05",
          c_time: "03:04:05", c_year: 2024, c_char: "abc", c_varchar: "hello",
          c_binary: Buffer.from("abcd"), c_varbinary: Buffer.from("deadbeef", "hex"),
          c_blob: Buffer.from("blob"), c_text: "some text", c_enum: "a", c_set: "x,y", c_json: '{"a":1}',
          c_point: db.raw("ST_GeomFromText('POINT(1 2)')"),
          c_geometry: db.raw("ST_GeomFromText('POLYGON((0 0, 1 0, 1 1, 0 0))')"),
        },
        { id: 2 },
      ];
    case "mssql":
      return [
        {
          id: 1, c_bit: true, c_tinyint: 1, c_smallint: 2, c_int: 3, c_bigint: "9007199254740993",
          c_decimal: "1234.56", c_numeric: "99.5", c_money: "12.34", c_smallmoney: "1.25",
          c_float: 2.25, c_real: 1.5, c_date: "2024-01-02", c_datetime: "2024-01-02 03:04:05",
          c_datetime2: "2024-01-02 03:04:05.1234567", c_smalldatetime: "2024-01-02 03:04:00",
          c_datetimeoffset: "2024-01-02 03:04:05 +00:00", c_time: "03:04:05", c_char: "abc",
          c_varchar: "hello", c_nchar: "nc", c_nvarchar: "nvarchar", c_text: "some text",
          c_ntext: "some ntext", c_binary: Buffer.from("abcd"), c_varbinary: Buffer.from("deadbeef", "hex"),
          c_uniqueidentifier: UUID, c_xml: "<a>1</a>",
        },
        { id: 2 },
      ];
    case "oracledb":
      return [
        {
          id: 1, c_number: 42, c_number_10: 7, c_number_dec: 1234.56, c_float: 2.25,
          c_binary_float: 1.5, c_binary_double: 2.5, c_varchar2: "hello", c_nvarchar2: "nvarchar",
          c_char: "abc", c_nchar: "nc", c_clob: "clob text",
          c_date: db.raw("DATE '2024-01-02'"), c_timestamp: db.raw("TIMESTAMP '2024-01-02 03:04:05'"),
          c_timestamptz: db.raw("TIMESTAMP '2024-01-02 03:04:05 +00:00'"), c_raw: db.raw("HEXTORAW('deadbeef')"),
        },
        { id: 2 },
      ];
  }
};

const insertData = async (db, dialect) => {
  await db("users").insert([
    { id: 1, handle: "alpha", email: "a@x.io", score: 1.5, active: true, secret: "s1" },
    { id: 2, handle: "bravo", email: "b@x.io", score: 2.5, active: false, secret: "s2" },
    { id: 3, handle: "charlie", email: null, score: 3.5, active: true, secret: "s3" },
  ]);
  await db("posts").insert([
    { id: 1, user_id: 1, title: "p1", views: 10 },
    { id: 2, user_id: 1, title: "p2", views: 0 },
    { id: 3, user_id: 2, title: "p3", views: 5 },
  ]);
  await db("logs").insert([
    { msg: "m1", level: 1 },
    { msg: "m2", level: 2 },
    { msg: "m0", level: 0 },
  ]);
  await db("ro_items").insert([{ id: 1, name: "thing" }]);
  await db("hidden_items").insert([{ id: 1, name: "secret thing" }]);
  await db("memberships").insert([
    { user_id: 1, group_id: 10, role: "owner" },
    { user_id: 1, group_id: 20, role: "member" },
    { user_id: 2, group_id: 10, role: "member" },
  ]);
  for (const row of typedRows(db, dialect)) await db("typed_values").insert(row);

  if (dialect === "pg") {
    await db.raw(`insert into pg_geom_native values
      (1, '(1,2)', '{1,-1,0}', '[(0,0),(1,1)]', '((1,1),(0,0))', '[(0,0),(1,1),(2,0)]', '((0,0),(1,1),(1,0))', '<(1,1),2>'),
      (2, null, null, null, null, null, null, null)`);
    const pt = (lng, lat) => `ST_SetSRID(ST_MakePoint(${lng}, ${lat}), 4326)`;
    const row = (id, name, lng, lat, poly) =>
      `(${id}, '${name}', ${pt(lng, lat)}, ST_GeomFromText('${poly}', 4326), ${pt(lng, lat)},
        ST_Transform(${pt(lng, lat)}, 3857), ST_MakePoint(${lng}, ${lat}),
        ST_Multi(${pt(lng, lat)}), ${pt(lng, lat)}::geography)`;
    await db.raw(`insert into places values
      ${row(1, "white house", -77.0365, 38.8977, "POLYGON((-77.04 38.89, -77.03 38.89, -77.03 38.90, -77.04 38.90, -77.04 38.89))")},
      ${row(2, "capitol", -77.0091, 38.8899, "POLYGON((-77.02 38.88, -77.00 38.88, -77.00 38.90, -77.02 38.90, -77.02 38.88))")},
      ${row(3, "times square", -73.9855, 40.758, "POLYGON((-73.99 40.75, -73.98 40.75, -73.98 40.76, -73.99 40.76, -73.99 40.75))")},
      (4, 'nowhere', null, null, null, null, null, null, null)`);
    await db.raw("refresh materialized view mv_post_counts");
  }
  if (dialect === "oracledb") {
    await db.raw(`BEGIN DBMS_MVIEW.REFRESH('PARITY."mv_post_counts"'); END;`);
  }
};

const deleteData = async (db, dialect) => {
  for (const table of [...EXTRA_TABLES[dialect], ...COMMON_TABLES]) await db(table).del();
};

/** @param {{ schema?: boolean }} opts schema: drop & recreate DDL first */
export const seed = async (dialect, { schema = false } = {}) => {
  const db = knexFor(dialect);
  try {
    if (schema) {
      await dropAll(db, dialect);
      await createCommon(db);
      for (const ddl of TYPED_DDL[dialect]) await db.raw(ddl);
    } else {
      await deleteData(db, dialect);
    }
    await insertData(db, dialect);
  } finally {
    await db.destroy();
  }
};
