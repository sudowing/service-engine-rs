// Generates parity/fixtures/sql-snapshots.json: the SQL knex 3 builds for
// service-engine's src/database.ts, on every knex client, for the spec's
// cases plus seeded random ones. The oracle for the Rust knex compiler
// (service-engine-dialects::knex) and core::database.
//
//   node parity/tools/gen-sql-snapshots.mjs
//
// Each case is the arguments of one database.ts call. For every client the
// result is {string, sql, native, bindings} (knex toString(), toSQL().sql,
// toSQL().toNative().sql, toSQL().bindings), or {buildThrows} when building
// the query threw, or {throws} when compiling it did. Search cases also
// record genCountQuery over the built search. Values are tagged as in
// gen-utils-goldens.mjs. knex is configured like the parity apps
// (`useNullAsDefault` on sqlite3 only).

import { writeFileSync } from "node:fs";
import { join } from "node:path";

import { FIXTURES_DIR, SE_PKG, seRequire } from "../lib/env.mjs";

process.env.TZ = "UTC";

const database = seRequire(join(SE_PKG, "lib", "database.js"));
const { knex } = seRequire("knex");
const knexPostgis = seRequire("knex-postgis");

const CLIENTS = ["pg", "redshift", "sqlite3", "mysql2", "mssql", "oracledb"];

const enc = (v) => {
  if (v === undefined) return { $undefined: true };
  if (typeof v === "number") {
    if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) return { $num: Object.is(v, -0) ? "-0" : String(v) };
    return v;
  }
  if (Array.isArray(v)) return v.map(enc);
  if (v && typeof v === "object" && v.constructor === Object) return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, enc(x)]));
  if (v && typeof v === "object" && v.isRawInstance) return { $raw: v.toString() };
  return v;
};

const dbs = Object.fromEntries(
  CLIENTS.map((client) => {
    // as the parity apps configure knex (lib/env.mjs): only sqlite sets it
    const db = knex({ client, useNullAsDefault: client === "sqlite3" });
    db.client.logger.warn = () => {}; // limit/offset warnings
    return [client, { db, st: knexPostgis(db) }];
  })
);

const compile = (builder) => {
  try {
    const q = builder.toSQL();
    const native = q.toNative();
    return { string: builder.toString(), sql: q.sql, native: native.sql, bindings: enc(q.bindings) };
  } catch (e) {
    return { throws: e.message };
  }
};

const run = (c, client) => {
  const { db, st } = dbs[client];
  const base = { db, st, resource: "r", schemaResource: c.schemaResource, geoFields: c.geoFields };
  let builder;
  try {
    switch (c.kind) {
      case "search": {
        let subqueryOptions = {};
        if (c.subquery) {
          const subquery = database.toSearchQuery({
            ...base,
            schemaResource: c.subquery.schemaResource,
            geoFields: c.subquery.geoFields,
            components: c.subquery.components,
            context: c.subquery.context,
            subqueryOptions: {},
          });
          const aggregationFn = c.aggregation
            ? database.aggregationFnBuilder(db)(c.aggregation.calculatedFields, c.aggregation.groupBy)
            : undefined;
          subqueryOptions = { subquery, aggregationFn };
        }
        builder = database.toSearchQuery({ ...base, components: c.components, context: c.context, subqueryOptions });
        const search = compile(builder);
        let count;
        try {
          count = compile(database.genCountQuery(db, builder));
        } catch (e) {
          count = { buildThrows: e.message };
        }
        return { ...search, count };
      }
      case "create":
        builder = database.toCreateQuery({ ...base, query: c.query, context: c.context, supportsReturn: c.supportsReturn });
        break;
      case "read":
        builder = database.toReadQuery({ ...base, query: c.query, context: c.context });
        break;
      case "update":
        builder = database.toUpdateQuery(c.keys)({ ...base, query: c.query, context: c.context, supportsReturn: c.supportsReturn });
        break;
      case "delete":
        builder = database.toDeleteQuery(c.keys)({ ...base, query: c.query, hardDelete: c.hardDelete });
        break;
      default:
        throw new Error(`unknown case kind ${c.kind}`);
    }
  } catch (e) {
    return { buildThrows: e.message };
  }
  return compile(builder);
};

// ------------------------------------------------------------------ cases
const places = { resource_schema: "public", resource_name: "places" };
const geoFields = { geom: { srid: 4326, type: "POLYGON" }, pt: { srid: 4326, type: "POINT" } };
const specComponents = [
  { field: "name", operation: "equal", value: "x" },
  { field: "n", operation: "gt", value: 1 },
  { field: "n", operation: "gte", value: 1 },
  { field: "n", operation: "lt", value: 9 },
  { field: "n", operation: "lte", value: 9 },
  { field: "name", operation: "like", value: "a%" },
  { field: "name", operation: "not", value: "b" },
  { field: "n", operation: "range", value: [1, 5] },
  { field: "n", operation: "not_range", value: [6, 7] },
  { field: "n", operation: "in", value: [1, 2] },
  { field: "n", operation: "not_in", value: [3] },
  { field: "d", operation: "null" },
  { field: "e", operation: "not_null" },
];
const specContext = { fields: ["name", "n"], orderBy: [{ column: "n", order: "desc" }], limit: 10, page: 3 };

const cases = [
  { name: "spec: every operation", kind: "search", schemaResource: places, geoFields, components: specComponents, context: specContext },
  {
    name: "spec: postgis",
    kind: "search",
    schemaResource: places,
    geoFields,
    components: [
      { field: "geom", operation: "geo_bbox", value: ["-1", "-2", "3", "4"] },
      { field: "pt", operation: "geo_radius", value: [-77.1, 38.9, 1000] },
      { field: "geom", operation: "geo_polygon", value: "POLYGON((0 0,1 1,1 0,0 0))" },
    ],
    context: specContext,
  },
  ...[3857, 0, "4326", "0", -1].map((srid) => ({
    name: `spec: radius srid ${srid}`,
    kind: "search",
    schemaResource: places,
    geoFields: { pt: { srid, type: "POINT" } },
    components: [{ field: "pt", operation: "geo_radius", value: [1, 2, 500] }],
    context: { fields: ["name"] },
  })),
  {
    name: "spec: distinct without paging",
    kind: "search",
    schemaResource: places,
    geoFields,
    components: [],
    context: { ...specContext, distinct: true, orderBy: undefined, page: undefined },
  },
  { name: "spec: subquery shape", kind: "search", schemaResource: places, geoFields, components: specComponents.slice(0, 1), context: { fields: ["name"] } },
  {
    name: "spec: complex",
    kind: "search",
    schemaResource: places,
    geoFields,
    subquery: { schemaResource: places, geoFields, components: specComponents.slice(0, 2), context: { fields: ["name", "n"] } },
    aggregation: { calculatedFields: { n: "count(id)" }, groupBy: ["name"] },
    components: [{ field: "n", operation: "gte", value: 2 }],
    context: specContext,
  },
  { name: "spec: create returning", kind: "create", schemaResource: places, query: [{ name: "a", n: 1 }], context: { fields: ["name", "n"] }, supportsReturn: true },
  { name: "spec: update", kind: "update", keys: ["id"], schemaResource: places, query: { id: 1, name: "z" }, context: { fields: ["id", "name"] }, supportsReturn: false },
  { name: "spec: read", kind: "read", schemaResource: places, query: { id: 1 }, context: { fields: ["name"] } },
  { name: "spec: update without keys", kind: "update", keys: [], schemaResource: places, query: { name: "z" }, context: { fields: ["name"] } },
  { name: "spec: delete without keys", kind: "delete", keys: [], schemaResource: places, query: { name: "z" }, hardDelete: true },
  { name: "spec: hard delete", kind: "delete", keys: ["id"], schemaResource: places, query: { id: 1, name: "ignored" }, hardDelete: true },
  { name: "spec: soft delete false", kind: "delete", keys: ["id"], schemaResource: places, query: { id: 1 }, hardDelete: false },
  { name: "spec: soft delete undefined", kind: "delete", keys: ["id"], schemaResource: places, query: { id: 1 } },
];

// seeded random cases
let seed = 0x5a1;
const rand = () => {
  seed |= 0;
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (a) => a[Math.floor(rand() * a.length)];
const maybe = (p, f) => (rand() < p ? f() : undefined);

const RESOURCES = [places, { resource_schema: "", resource_name: "places" }, { resource_schema: "my schema", resource_name: 't"x' }, { resource_schema: "dbo", resource_name: "a.b" }];
const FIELDS = ["name", "n", "geom", "pt", "a.b", "x as y", "X AS Y", 'q"uote', "1", "über", "*", " sp "];
const SCALARS = ["x", "it's", "back\\slash", "q?", "a??b", "", "日本", "tab\tnl\n", 1, -2.5, 0, 1e21, 1e-7, 0.1, true, false, null];
const GEO_STRINGS = ["-1", "2.5", "1abc", "abc", " 3 ", "1e2", "Infinity"];
const OPS = ["equal", "gt", "gte", "lt", "lte", "not", "like", "null", "not_null", "in", "not_in", "range", "not_range", "geo_bbox", "geo_radius", "geo_polygon"];
const component = () => {
  const operation = pick(OPS);
  const field = pick(FIELDS);
  let value;
  switch (operation) {
    case "in":
    case "not_in":
      value = rand() < 0.1 ? [] : Array.from({ length: 1 + Math.floor(rand() * 3) }, () => pick(SCALARS));
      break;
    case "range":
    case "not_range":
      value = [pick(SCALARS), pick(SCALARS)];
      break;
    case "geo_bbox":
      value = Array.from({ length: 4 }, () => (rand() < 0.6 ? pick(GEO_STRINGS) : pick([1, -2.5, 0])));
      break;
    case "geo_radius":
      value = [pick([1, -77.1, "2", "x"]), pick([38.9, 0, 89.9999, -45]), pick([500, 0, 1e6, "10"])];
      break;
    case "geo_polygon":
      value = pick(["POLYGON((0 0,1 1,1 0,0 0))", "point(1 2)", "SRID=4326;POINT(1 2)", "not wkt", "col_name", 7]);
      break;
    case "null":
    case "not_null":
      value = undefined;
      break;
    default:
      value = rand() < 0.04 ? undefined : pick(SCALARS);
  }
  return { field, operation, value };
};
const LIMITS = [undefined, undefined, 0, 1, 10, -3, 2.5, "7", NaN, 1e21, null, "x"];
const PAGES = [undefined, undefined, 0, 1, 3, -1, 2.5, NaN, null, "2"];
const context = () => ({
  fields: pick([undefined, [], ["name"], ["name", "n"], ["a.b", "x as y", "*"], ["n", 'q"uote']]),
  orderBy: pick([undefined, [], [{ column: "n", order: "desc" }], [{ column: "name", order: "DESC" }, { column: "n", order: "asc" }], [{ column: "n", order: "sideways" }], [{ column: "n" }], ["name"]]),
  distinct: pick([undefined, true, false]),
  limit: pick(LIMITS),
  page: pick(PAGES),
});
const GEOS = [geoFields, { pt: { srid: 3857, type: "POINT" }, geom: { srid: 0, type: "POLYGON" } }, undefined, {}];
const row = () => {
  const o = {};
  const n = Math.floor(rand() * 4);
  for (let i = 0; i < n; i++) o[pick(["name", "n", "id", "b", "a", "Z", "1", "x as y", "a.b"])] = pick([...SCALARS, { k: [1] }, undefined]);
  return o;
};

for (let i = 0; i < 700; i++) {
  const kind = pick(["search", "search", "search", "search", "create", "read", "update", "delete"]);
  const schemaResource = pick(RESOURCES);
  const geo = pick(GEOS);
  const c = { name: `random ${i}`, kind, schemaResource, geoFields: geo };
  if (kind === "search") {
    c.components = Array.from({ length: Math.floor(rand() * 5) }, component);
    c.context = context();
    if (rand() < 0.25) {
      c.subquery = {
        schemaResource: pick(RESOURCES),
        geoFields: geo,
        components: Array.from({ length: Math.floor(rand() * 3) }, component),
        context: { fields: pick([undefined, ["name", "n"], ["name", "total", "n"]]) },
      };
      c.aggregation = maybe(0.85, () => ({
        calculatedFields: pick([{ n: "count(id)" }, { total: "sum(n)", n: "max(n)" }, {}, { n: "count(?)" }]),
        groupBy: pick([undefined, ["name"], ["name", "a.b"], []]),
      }));
    }
  } else if (kind === "create") {
    c.query = rand() < 0.3 ? row() : Array.from({ length: Math.floor(rand() * 4) }, row);
    c.context = { fields: pick([["name", "n"], ["*"], [], ["x as y"]]) };
    c.supportsReturn = pick([true, false]);
  } else if (kind === "read") {
    c.query = row();
    c.context = { fields: pick([["name"], undefined, ["name", "a.b"]]) };
  } else {
    c.keys = pick([["id"], ["id", "a"], [], ["1"]]);
    c.query = row();
    if (kind === "update") {
      c.context = { fields: pick([["name"], ["id", "name"]]) };
      c.supportsReturn = pick([true, false]);
    } else {
      c.hardDelete = pick([true, true, false, undefined]);
    }
  }
  cases.push(c);
}

const out = cases.map((c) => ({
  ...enc(c),
  results: Object.fromEntries(CLIENTS.map((client) => [client, run(c, client)])),
}));
writeFileSync(join(FIXTURES_DIR, "sql-snapshots.json"), `${JSON.stringify(out, null, 1)}\n`);
await Promise.all(Object.values(dbs).map(({ db }) => db.destroy()));
console.log(`${out.length} cases x ${CLIENTS.length} clients`);
