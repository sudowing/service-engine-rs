// Generates parity/fixtures/dialect-queries.json: every dialect's survey,
// version and geometry-columns SQL exactly as service-engine builds it
// (dialect({ migrationTable }) for a set of table names, and
// getDatabaseResources for every knex client).
//
//   node parity/tools/gen-dialect-goldens.mjs

import { writeFileSync } from "node:fs";
import { join } from "node:path";

import { FIXTURES_DIR, SE_PKG, seRequire } from "../lib/env.mjs";

const MODULES = ["postgres", "redshift", "sqlite3", "mysql", "mssql", "oracle"];
const TABLES = ["", "custom_migrations", "knex_migrations", "it's"];
const out = { dialects: {}, clients: {} };
for (const name of MODULES) {
  const mod = seRequire(join(SE_PKG, "lib", "dialects", `${name}.js`));
  out.dialects[name] = Object.fromEntries(
    TABLES.map((t) => {
      const d = mod.dialect({ migrationTable: t });
      return [t, { dbSurveyQuery: d.dbSurveyQuery, versionQuery: d.versionQuery, dbGeometryColumns: d.dbGeometryColumns ?? null }];
    })
  );
}
const { getDatabaseResources } = seRequire(join(SE_PKG, "lib", "dialects", "index.js"));
for (const client of ["pg", "redshift", "sqlite3", "mysql", "mysql2", "mssql", "oracledb", "cockroachdb"]) {
  for (const tableName of [undefined, "migrations"]) {
    const db = { client: { config: { client, ...(tableName ? { migrations: { tableName } } : {}) } } };
    let r;
    try {
      const res = getDatabaseResources({ db });
      r = { dbSurveyQuery: res.dbSurveyQuery, versionQuery: res.versionQuery, dbGeometryColumns: res.dbGeometryColumns ?? null };
    } catch (e) {
      r = { throws: e.message };
    }
    out.clients[`${client}:${tableName ?? ""}`] = r;
  }
}
writeFileSync(join(FIXTURES_DIR, "dialect-queries.json"), `${JSON.stringify(out, null, 1)}\n`);
console.log("wrote dialect-queries.json");
