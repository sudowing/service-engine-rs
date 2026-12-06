// Generates parity/fixtures/validation.json: goldens for the Rust Joi
// replacement (service-engine-core::validation), produced by Joi itself.
//
//   node parity/tools/gen-validation-goldens.mjs
//
// - validators: for every dialect, the resource validators the Node app
//   builds at startup (genDatabaseResourceValidators with the dialect's own
//   joiBase over the recorded raw survey, fixtures/<d>/svc.db_resources.raw),
//   described column by column. The Rust replay test rebuilds them from this
//   and re-validates every recorded `validation_error` body; the Rust
//   dialects' joiBase (prompts 7-12) must reproduce these descriptions.
// - cases: validateOneOrMany(modifyValidator(v, op), payload) for random
//   payloads, recorded as JSON.stringify(error) or the validated value
//   (tagged as in gen-utils-goldens.mjs).

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { FIXTURES_DIR, SE_PKG, seRequire } from "../lib/env.mjs";

process.env.TZ = "UTC";

const utils = seRequire(join(SE_PKG, "lib", "utils.js"));
const cnst = seRequire(join(SE_PKG, "lib", "const.js"));
const Joi = seRequire("joi");

const DIALECT_MODULES = { sqlite3: "sqlite3", pg: "postgres", redshift: "redshift", mysql2: "mysql", mssql: "mssql", oracledb: "oracle" };

const enc = (v) => {
  if (v === undefined) return { $undefined: true };
  if (typeof v === "number") {
    if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) return { $num: Object.is(v, -0) ? "-0" : String(v) };
    return v;
  }
  if (Array.isArray(v)) return v.map(enc);
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, enc(x)]));
  return v;
};

const describeSchema = (s) => ({
  type: s.type,
  rules: s._rules.map((r) => ({ name: r.name, args: r.args ?? null })),
  invalid: s._invalids ? [...s._invalids.values()].map((x) => (typeof x === "symbol" ? x.description : x)) : [],
  truthy: s.$_terms.truthy ? [...s.$_terms.truthy.values()] : [],
  falsy: s.$_terms.falsy ? [...s.$_terms.falsy.values()] : [],
  required: s._flags.presence === "required",
});
const describeValidator = (v) => Object.fromEntries([...v._ids._byKey.values()].map(({ id, schema }) => [id, describeSchema(schema)]));

// ------------------------------------------------------------------ real validators
const validators = {};
for (const [dialect, mod] of Object.entries(DIALECT_MODULES)) {
  const rows = JSON.parse(readFileSync(join(FIXTURES_DIR, dialect, "svc.db_resources.raw.json"), "utf8")).response.body.json;
  const { joiBase } = seRequire(join(SE_PKG, "lib", "dialects", `${mod}.js`));
  const { validators: vs } = await utils.genDatabaseResourceValidators({ dbResourceRawRows: rows, joiBase });
  validators[dialect] = Object.fromEntries(Object.entries(vs).map(([name, v]) => [name, describeValidator(v)]));
}

// ------------------------------------------------------------------ random cases
let seed = 0x7a11d;
const rand = () => {
  seed |= 0;
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (a) => a[Math.floor(rand() * a.length)];

const key = [cnst.SYMBOL_UNIQUE_KEY_COMPONENT];
const synthetic = Joi.object({
  id: Joi.number().integer().invalid(...key),
  code: Joi.string().max(4).invalid(...key),
  name: Joi.string(),
  score: Joi.number(),
  active: Joi.boolean(),
  flag: Joi.boolean().truthy(1, "1").falsy(0, "0"),
  pt: Joi.string().invalid(...cnst.SYMBOLS_GEO_POINT),
});
const FIELDS = ["id", "code", "name", "score", "active", "flag", "pt", "nope", "7", "a.b", ""];
const VALUES = [1, 2.5, -0, 0, 9007199254740993, "1", " 2 ", "x", "", "abcd", "abcde", "a𝐀𝐀", "true", "FALSE", "1e3", true, false, null, [], ["a"], {}, { k: 1 }];
const randomObject = () => {
  const o = {};
  const n = Math.floor(rand() * 5);
  for (let i = 0; i < n; i++) o[pick(FIELDS)] = pick(VALUES);
  return o;
};
const randomPayload = () => {
  const r = rand();
  if (r < 0.65) return randomObject();
  if (r < 0.93) return Array.from({ length: Math.floor(rand() * 4) }, () => (rand() < 0.1 ? pick([null, "x", 5, []]) : randomObject()));
  return pick([null, "x", 5, true, "{\"id\":1}"]);
};
const OPS = ["create", "read", "update", "delete", "search"];
const cases = [];
for (let i = 0; i < 2000; i++) {
  const operation = pick(OPS);
  const payload = randomPayload();
  const schema = utils.modifyValidator(synthetic, operation);
  let result;
  try {
    result = { value: enc(await utils.validateOneOrMany(schema, payload)) };
  } catch (e) {
    result = { error: JSON.stringify(e), message: e.message };
  }
  cases.push({ operation, payload: enc(payload), ...result });
}

writeFileSync(
  join(FIXTURES_DIR, "validation.json"),
  `${JSON.stringify({ synthetic: describeValidator(synthetic), cases, validators }, null, 1)}\n`
);
console.log(`validators for ${Object.keys(validators).length} dialects, ${cases.length} cases`);
