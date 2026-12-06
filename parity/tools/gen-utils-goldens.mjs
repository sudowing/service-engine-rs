// Generates parity/fixtures/utils.json: goldens for the Rust port of
// service-engine's src/utils.ts, produced by the Node implementation itself
// (lib/utils.js, Joi, change-case, wkx, graphql from the service-engine
// checkout).
//
//   node parity/tools/gen-utils-goldens.mjs
//
// Values use the tagged encoding of gen-core-goldens.mjs, extended:
//   {"$num": "<literal>"}      NaN, ±Infinity, -0
//   {"$undefined": true}       undefined
//   {"$date": <ms>}            Date
//   {"$buffer": [bytes]}       Buffer
//   {"$function": true}        a function (only as an input)
//   {"$throws": "<message>"}   the call threw
// Objects are written with their keys in JS enumeration order. Random cases
// use a seeded PRNG, so the file is reproducible.

import { writeFileSync } from "node:fs";
import { join } from "node:path";

import { FIXTURES_DIR, SE_PKG, seRequire } from "../lib/env.mjs";

// the parity apps run with TZ=UTC (Date -> String uses local time)
process.env.TZ = "UTC";

const utils = seRequire(join(SE_PKG, "lib", "utils.js"));
const cnst = seRequire(join(SE_PKG, "lib", "const.js"));
const Joi = seRequire("joi");
const { pascalCase, snakeCase } = seRequire("change-case");
const wkx = seRequire("wkx");
const graphql = seRequire("graphql");

// ------------------------------------------------------------------ encoding
const enc = (v) => {
  if (v === undefined) return { $undefined: true };
  if (typeof v === "number") {
    if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) return { $num: String(Object.is(v, -0) ? "-0" : v) };
    return v;
  }
  if (typeof v === "function") return { $function: true };
  if (v instanceof Date) return { $date: v.getTime() };
  if (Buffer.isBuffer(v)) return { $buffer: [...v] };
  if (Array.isArray(v)) return v.map(enc);
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, enc(x)]));
  return v;
};
const dec = (v) => {
  if (Array.isArray(v)) return v.map(dec);
  if (v && typeof v === "object") {
    if ("$num" in v) return Number(v.$num);
    if ("$undefined" in v) return undefined;
    if ("$date" in v) return new Date(v.$date);
    if ("$buffer" in v) return Buffer.from(v.$buffer);
    if ("$function" in v) return () => true;
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, dec(x)]));
  }
  return v;
};
const attempt = (fn) => {
  try {
    return enc(fn());
  } catch (e) {
    return { $throws: e.message };
  }
};
const attemptAsync = async (fn) => {
  try {
    return enc(await fn());
  } catch (e) {
    return { $throws: e.message };
  }
};

// mulberry32
let seed = 0x5eed1234;
const rand = () => {
  seed |= 0;
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (a) => a[Math.floor(rand() * a.length)];

const out = {};

// ------------------------------------------------------------------ change-case
const CASE_EDGES = [
  "", " ", "_", "__", "a", "A", "1", "users", "public_users", "public_a_1", "public_1_a", "a1b", "a_1b",
  "HTTPServer", "XMLHttpRequest", "getHTTPResponseCode", "ABC", "ABCDef", "aBC", "aBc", "a1B", "A1b",
  "version 1.2.3", "foo--bar__baz", "  padded  ", "camelCase", "PascalCase", "snake_case", "kebab-case",
  "dot.case", "public_i001_post_counts", "public_i001_post_counts:public_posts", "PARITY_USERS",
  "dbo_typed_values", "se_parity_memberships", "_users", "x_1_2_3", "123abc", "abc123", "a 1", "1 a",
  "éclair_Ñandú", "straße", "ΣΙΣΥΦΟΣ_σοφός", "ǅungla", "İstanbul", "ﬀoo", "𝐀bc_𝐀BC", "tab\there",
  "nbsp x", " lead", "nel\u0085x", "zero​width", "a\u0000b", "ID", "Id", "id_", "IDs",
  "ioS", "MySQLDatabase", "geo_radius", "not_in", "Users:Posts", "a:b:c", "migration_by_sql_dir",
  "Add-Users", "add users table", "2fa_codes", "v2_api", "col$name", "ａｂｃ_ＤＥＦ", "١٢٣_x",
];
const CASE_CHARS = ["a", "b", "Z", "Q", "1", "9", "0", "_", "-", " ", ".", ":", "É", "é", "ß", "Σ", "σ", "ǅ", " ", "x", "Y", "𝐀", "ﬀ", "İ"];
const caseInputs = [...CASE_EDGES];
for (let i = 0; i < 600; i++) {
  let s = "";
  const n = Math.floor(rand() * 10);
  for (let j = 0; j < n; j++) s += pick(CASE_CHARS);
  caseInputs.push(s);
}
out.changeCase = caseInputs.map((input) => ({
  input,
  pascal: pascalCase(input),
  snake: snakeCase(input),
  resolver: utils.transformNameforResolver(input),
}));

// ------------------------------------------------------------------ Number() / casts / String()
const NUMBER_STRINGS = [
  "", " ", "0", "-0", "+0", "123", "-123", "12.34", "-0.978", "0b110011010", "0o4732", "0xb7e8", "0XB7E8",
  "0B11", "0O17", "2e3", "2e-3", "2E+3", "some_string", "1_000", "1e", "e1", ".", "1.", ".5", "-.5", "+.5",
  "0x", "0b", "0o", "-0x10", "+0x10", "0x1g", "0b102", "0o78", " 12 ", "\t\n12\r\n", " 12﻿",
  "  7  ", "\u0085 5", "​5", "1e400", "-1e400", "1e-400", "Infinity", "-Infinity", "+Infinity",
  "infinity", "INFINITY", "NaN", "nan", "00012", "0012.50", "1.7976931348623157e308", "5e-324",
  "9007199254740993", "0x" + "f".repeat(20), "0x1fffffffffffff", "0x20000000000001", "0x20000000000003",
  "0b" + "1".repeat(60), "0o" + "7".repeat(25), "١٢", "12abc", "abc12", "1 2", "--1", "+-1", "1e+", "1e-",
  "0.1000000000000000055511151231257827", "123456789012345678901234567890", "true", "false", "null",
];
out.jsNumber = NUMBER_STRINGS.map((input) => ({
  input,
  number: enc(Number(input)),
  castNumber: enc(utils.castNumber(input)),
  castBoolean: utils.castBoolean(input),
}));
const STRING_VALUES = [
  0, -0, 1.5, 1e21, 1e-7, NaN, Infinity, -Infinity, true, false, null, undefined, "x", "", [], [1, 2],
  [null, undefined, 1, "a", [2, [3]]], {}, { a: 1 }, new Date(0), new Date(1704164645123), Buffer.from("hé"),
];
out.jsString = STRING_VALUES.map((v) => ({
  value: enc(v),
  string: String(v),
  number: enc(Number(v)),
  boolean: Boolean(v),
  castBoolean: utils.castBoolean(v),
  castNumber: enc(utils.castNumber(v)),
}));

// ------------------------------------------------------------------ Joi scalars
const SCHEMAS = {
  string: Joi.string(),
  "string.max(3)": Joi.string().max(3),
  number: Joi.number(),
  "number.integer": Joi.number().integer(),
  boolean: Joi.boolean(),
  "boolean.truthy(1,'1').falsy(0,'0')": Joi.boolean().truthy(1, "1").falsy(0, "0"),
  "string.required": Joi.string().required(),
  "number.required": Joi.number().required(),
};
const SCALAR_INPUTS = [
  "", " ", "abc", "abcd", "abé", "a𝐀", "a𝐀b", "12", " 12 ", "+5", "-0", "0.10", "1.0", "007", ".5", "5.",
  "1e3", "1E3", "1e400", "1.5e3", "12e-1", "0x10", "1_0", "9007199254740991", "9007199254740993",
  "1.0000000000000001", "0.1000000000000000055511151231257827", "123456789012345678901234567890", "1e21",
  "true", "false", " TRUE ", "False", "1", "0", "yes", "no", "t", "f",
  0, -0, 1, 1.5, -2, 9007199254740992, 9007199254740993, 1e21, NaN, Infinity, -Infinity,
  true, false, null, undefined, [], ["a"], {}, { a: 1 },
];
out.joiScalar = [];
for (const [name, schema] of Object.entries(SCHEMAS)) {
  for (const input of SCALAR_INPUTS) {
    const r = schema.validate(input);
    out.joiScalar.push({
      schema: name,
      input: enc(input),
      ...(r.error
        ? { error: { type: r.error.details[0].type, message: r.error.details[0].message, original: enc(r.error._original) } }
        : { value: enc(r.value) }),
    });
  }
}

// ------------------------------------------------------------------ searchQueryParser
// Field set shared with the Rust test (utils/tests.rs SEARCH_FIELDS).
const searchValidator = Joi.object({
  alpha: Joi.string().required(),
  bravo: Joi.string(),
  charlie: Joi.number(),
  delta: Joi.number().integer(),
  echo: Joi.boolean(),
  sqlite_bool: Joi.boolean().truthy(1, "1").falsy(0, "0"),
  short: Joi.string().max(3),
  mike: Joi.number().invalid(...cnst.SYMBOLS_GEO_POINT),
  zulu: Joi.boolean().invalid(cnst.SYMBOL_SOFT_DELETE),
});
const S_FIELDS = ["alpha", "bravo", "charlie", "delta", "echo", "sqlite_bool", "short", "mike", "zulu", "nope", "7"];
const S_OPS = ["", "", "equal", "gt", "lte", "not", "like", "null", "not_null", "in", "not_in", "range", "not_range",
  "geo_bbox", "geo_radius", "geo_polygon", "foo", "in.extra"];
const S_VALUES = ["", "1", "x", "1,2", "1,x", "a,b,c", "1,2,3,4", "1|2", "1;2|3", "true", "0", "f", "abcd", "-0",
  "1e400", "9007199254740993", "1.5", " 2 ", "0x1f", "Infinity", "1,,2", ",", "abc,abcd", "1.2,3.4,111000"];
const S_RAW = [...S_VALUES, ...S_VALUES, ["a", "b"], ["1", "x"], 5, null, true];
const searchCases = [];
const searchQuery = (pairs) => Object.fromEntries(pairs);
// the spec's example query (mocks.exampleSearchQuery) on mocks.testTable is
// covered in Rust by porting the spec test itself
for (let i = 0; i < 1500; i++) {
  const n = 1 + Math.floor(rand() * 7);
  const pairs = [];
  for (let k = 0; k < n; k++) {
    const op = pick(S_OPS);
    pairs.push([pick(S_FIELDS) + (op ? "." + op : ""), pick(i % 5 === 0 ? S_RAW : S_VALUES)]);
  }
  const separator = pick([undefined, undefined, ",", "|", ";", ""]);
  const result = await attemptAsync(() => utils.searchQueryParser(searchValidator, searchQuery(pairs), "REST", separator));
  searchCases.push({ pairs: pairs.map(([k, v]) => [k, enc(v)]), separator: enc(separator), result });
}
out.searchQueryParser = searchCases;

// ------------------------------------------------------------------ queryContextParser / contextTransformer
const C_KEYS = ["fields", "orderBy", "separator", "seperator", "notWhere", "statementContext", "distinct", "page", "limit", "bogus", "7"];
const C_VALUES = ["alpha", "alpha,bravo", "alpha,nope", "nope,zip", "alpha:desc", "alpha:DESC,bravo:asc", "alpha:desc,nope:asc",
  "", "1", "x", "true", "false", "0", "f", "-1", " 3 ", "2.5", "|", ";", "1e3"];
const C_RAW = [...C_VALUES, ["alpha", "bravo"], ["1", "2"], 3, null];
const contextCases = [];
for (let i = 0; i < 600; i++) {
  const n = Math.floor(rand() * 5);
  const pairs = [];
  for (let k = 0; k < n; k++) pairs.push([pick(C_KEYS), pick(i % 4 === 0 ? C_RAW : C_VALUES)]);
  contextCases.push({
    apiType: "REST",
    pairs: pairs.map(([k, v]) => [k, enc(v)]),
    result: attempt(() => utils.queryContextParser(searchValidator, Object.fromEntries(pairs), "REST")),
  });
}
for (const pairs of [
  [["fields", ["alpha", "bravo"]]],
  [["fields", ["alpha", "nope"]], ["orderBy", [{ column: "alpha", order: "desc" }]]],
  [["orderBy", [{ column: "nope", order: "asc" }]], ["page", 2], ["limit", "5"]],
  [["seperator", "|"], ["separator", ";"], ["distinct", true], ["notWhere", "x"]],
  [["fields", []], ["orderBy", []]],
  [["fields", "alpha"]],
  [["orderBy", "alpha:desc"]],
  [["fields", null]],
  [["statementContext", "or"], ["bogus", 1]],
]) {
  for (const apiType of ["GRAPHQL", "GRPC"]) {
    contextCases.push({
      apiType,
      pairs: pairs.map(([k, v]) => [k, enc(v)]),
      result: attempt(() => utils.queryContextParser(searchValidator, Object.fromEntries(pairs), apiType)),
    });
  }
}
out.queryContextParser = contextCases;

out.contextTransformer = [];
for (const key of ["separator", "seperator", "fields", "orderBy", "distinct", "page", "limit", "notWhere", "statementContext", "other"]) {
  for (const value of ["", "a", "a,b", "a:desc,b:asc,c:DESC,d:", "a:desc:x", ":desc", ",", "true", "false", "0", "f", "3", " 3 ", "x", ["a", "b"], 5, true, null]) {
    out.contextTransformer.push({ key, value: enc(value), result: attempt(() => utils.contextTransformer(key, value)) });
  }
}

out.normalizeContextAliases = [
  { seperator: "|", page: 2 },
  { seperator: "|", separator: ";" },
  { separator: undefined, seperator: "|" },
  { separator: null, seperator: "|" },
  { a: 1, seperator: undefined },
  {},
].map((input) => ({ input: enc(input), result: enc(utils.normalizeContextAliases(input)) }));

// ------------------------------------------------------------------ GraphQL / gRPC payload
const GQL = [
  [{ equal: { a: 1 }, in: { b: [1, 2] }, not_range: { c: { min: 1, max: 5 } } }, undefined],
  [{ geo: { radius_pt: { long: 1, lat: 2, meters: 3 }, bbox_area: { xMin: 1, yMin: 2, xMax: 3, yMax: 4 }, polygon_area: "POLYGON((0 0,1 1,1 0,0 0))" } }, undefined],
  [{ geo: { radius_home_pt: { long: 1, lat: 2 }, bbox_x: {}, polygon_a_b: null, other_q: 5 } }, undefined],
  [{ in: { a: [1, 2] }, not_in: { b: ["x", "y"] } }, ";"],
  [{ in: { a: [null, undefined, "z", [1, 2]] } }, "|"],
  [{ in: { a: "1,2" } }, undefined],
  [{ range: { a: [1, 5] }, not_range: { b: { min: 1 } } }, undefined],
  [{ range: { a: null } }, undefined],
  [{ equal: { a: 1 }, gt: { a: 2 } }, undefined],
  [{ equal: { 1: "x", b: "y" } }, undefined],
  [{ like: { a: "x%" }, null: { b: true }, not_null: { c: false } }, ""],
  [{ geo: { radius: { long: 1, lat: 2, meters: 3 } } }, undefined],
  [{}, undefined],
  [{ equal: null }, undefined],
  [{ equal: "ab" }, undefined],
];
out.gqlParsePayload = GQL.map(([input, separator]) => ({
  input: enc(input),
  separator: enc(separator),
  result: attempt(() => utils.gqlParsePayload(input, separator)),
}));

out.stringValues = [
  ["|", { a: [1, 2], b: "x" }],
  [undefined, { a: [1, 2] }],
  [",", undefined],
  ["", { a: ["x", "y"], b: [], c: [null, undefined, [1, [2]]], d: 5, e: null }],
  [";", { 3: [1], a: { b: [1] } }],
].map(([sep, obj]) => ({ separator: enc(sep), input: enc(obj), result: enc(utils.stringValues(sep)(obj)) }));

// ------------------------------------------------------------------ encodeStruct
out.encodeStruct = [
  { n: 1, s: "x", b: true, z: null, u: undefined, d: new Date("2020-01-02T03:04:05.000Z"), o: { k: "v" }, l: [1, "a"] },
  { nested: { deeper: { list: [[], {}, [null, undefined]] } }, nan: NaN, neg: -0 },
  { 2: "b", 1: "a", x: 1 },
  { bad: Buffer.from("x") },
  { bad: () => 1 },
  { bad: new Date(NaN) },
  {},
  null,
  undefined,
].map((input) => ({ input: enc(input), result: attempt(() => utils.encodeStruct(input)) }));

// ------------------------------------------------------------------ WKB -> GeoJSON
const WKT = [
  "POINT(1 2)", "POINT(-71.0603 42.3583)", "POINT Z(1 2 3)", "POINT M(1 2 4)", "POINT ZM(1 2 3 4)", "POINT EMPTY",
  "LINESTRING(0 0,1 1,2 1)", "LINESTRING Z(0 0 1,1 1 2)", "LINESTRING EMPTY",
  "POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,2 1,2 2,1 1))", "POLYGON EMPTY",
  "MULTIPOINT(1 2,3 4)", "MULTIPOINT Z(1 2 3,4 5 6)", "MULTILINESTRING((0 0,1 1),(2 2,3 3))",
  "MULTIPOLYGON(((0 0,1 0,1 1,0 0)),((5 5,6 5,6 6,5 5)))", "MULTIPOINT EMPTY",
  "GEOMETRYCOLLECTION(POINT(1 2),LINESTRING(0 0,1 1))", "GEOMETRYCOLLECTION EMPTY",
  "POINT(0.1 0.30000000000000004)", "POINT(1e21 -1e-7)",
];
out.wktToGeoJSON = [];
for (const wkt of WKT) {
  const g = wkx.Geometry.parse(wkt);
  for (const [form, hex] of [
    ["wkb", g.toWkb().toString("hex")],
    ["ewkb4326", ((g.srid = 4326), g.toEwkb().toString("hex"))],
    ["wkbUpper", g.toWkb().toString("hex").toUpperCase()],
  ]) {
    out.wktToGeoJSON.push({ wkt, form, hex, result: attempt(() => utils.wktToGeoJSON(hex)) });
  }
}
// big-endian (as some drivers return) and edge inputs
out.wktToGeoJSON.push({ wkt: "POINT(1 2) big-endian", form: "xdr", hex: "00000000013ff00000000000004000000000000000", result: attempt(() => utils.wktToGeoJSON("00000000013ff00000000000004000000000000000")) });
for (const hex of ["", null, undefined]) {
  out.wktToGeoJSON.push({ wkt: null, form: "falsy", hex: enc(hex), result: attempt(() => utils.wktToGeoJSON(hex)) });
}

// ------------------------------------------------------------------ migration names
out.genNextMigrationName = [
  ["2021-02-03T04:05:06.789Z", "abc123", ["Add", "Users"]],
  ["2021-02-03T04:05:06.789Z", "abc123", []],
  ["1999-12-31T23:59:59.999Z", "x", ["create users table"]],
  ["2024-01-01T00:00:00.000Z", "id", ["HTTPServer", "v2"]],
  ["2024-01-01T00:00:00.000Z", "id", ["", ""]],
  ["+010000-01-01T00:00:00.000Z", "id", ["far"]],
].map(([iso, id, args]) => ({ date: new Date(iso).getTime(), id, args, result: utils.genNextMigrationName({ date: new Date(iso), id, args }) }));

// ------------------------------------------------------------------ extractSelectedFields
const astSelections = (selectionSet) =>
  selectionSet
    ? selectionSet.selections.map((s) => ({
        kind: s.kind,
        name: s.name ? s.name.value : null,
        selections: astSelections(s.selectionSet),
      }))
    : null;
const QUERIES = [
  "{ r { data { a b } sql count } }",
  "{ r { sql } }",
  "{ r { data { a ...F } debug } } fragment F on T { b }",
  "{ r { ...G data { a } } } fragment G on T { sql }",
  "{ r { ... on T { sql } data { a } } }",
  "{ r { data { ... on T { a } } } }",
  "{ r { data { a } data2: data { b } } }",
  "{ r { __typename data { __typename a } } }",
  "{ r }",
  "{ r { data { } } }".replace("{ }", "{ x { y } }"),
];
out.extractSelectedFields = QUERIES.map((q) => {
  const doc = graphql.parse(q);
  const op = doc.definitions.find((d) => d.kind === "OperationDefinition");
  const fieldNodes = op.selectionSet.selections;
  return {
    query: q,
    fieldNodes: fieldNodes.map((f) => ({ kind: f.kind, name: f.name.value, selections: astSelections(f.selectionSet) })),
    result: attempt(() => utils.extractSelectedFields({ fieldNodes })),
  };
});

// ------------------------------------------------------------------ publication policy
const col = (resource_type, primarykey) => ({ resource_type, primarykey });
const dbResources = {
  t_keyed: { id: col("table", true), a: col("table", false) },
  t_nokey: { a: col("table", false) },
  v_keyed: { id: col("view", true) },
  v_plain: { a: col("view", false) },
  mv: { a: col("materialized view", false) },
  t_pk_second: { a: col("table", false), id: col("table", true) },
};
const NAMES = [...Object.keys(dbResources), "t_keyed:t_nokey", "v_plain:t_keyed", "t_nokey:mv", "t_keyed:ghost", "ghost", "a:b:c"];
const PERMS = [0, 1, 2, 3, 4, 8, 15];
out.publicationPolicy = [];
for (let i = 0; i < 60; i++) {
  const resourcePermissions = {};
  for (const name of NAMES) if (rand() < 0.3) resourcePermissions[name] = pick(PERMS);
  const permissions = { systemPermissions: pick(PERMS), resourcePermissions };
  const policy = utils.publicationPolicy(permissions, dbResources);
  out.publicationPolicy.push({
    permissions,
    policies: Object.fromEntries(NAMES.map((n) => [n, policy(n)])),
    subqueryInputResources: [...utils.subqueryInputResources(policy, NAMES)],
  });
}
out.publicationPolicyDbResources = dbResources;
out.publicationPolicyNames = NAMES;

writeFileSync(join(FIXTURES_DIR, "utils.json"), `${JSON.stringify(out, null, 1)}\n`);
console.log(
  Object.entries(out)
    .map(([k, v]) => `${k}: ${Array.isArray(v) ? v.length : Object.keys(v).length}`)
    .join("\n")
);
