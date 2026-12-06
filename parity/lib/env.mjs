// Shared configuration for the parity harness.
//
// The reference implementation is the published `service-engine` npm package,
// installed with its database drivers in parity/reference (`npm ci --prefix
// parity/reference`). The harness also borrows that install's dependencies
// (knex, drivers, grpc, graphql, change-case), so it needs no install of its own.
//
// Set SE_PKG to a service-engine checkout (built, with node_modules) to record
// from unreleased Node changes instead.

import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const PARITY_DIR = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const REFERENCE_DIR = join(PARITY_DIR, "reference");
export const WORK_DIR = join(PARITY_DIR, ".work");
export const FIXTURES_DIR = join(PARITY_DIR, "fixtures");
export const CORPUS_DIR = join(PARITY_DIR, "corpus");

const resolvePackage = () => {
  if (process.env.SE_PKG) return { dir: resolve(process.env.SE_PKG), source: "repo" };
  const dir = join(REFERENCE_DIR, "node_modules", "service-engine");
  if (!existsSync(join(dir, "package.json"))) {
    throw new Error(
      "the reference service-engine package is not installed: run `npm ci --prefix parity/reference` " +
        "(or set SE_PKG to a service-engine checkout)"
    );
  }
  return { dir, source: "npm" };
};

const pkg = resolvePackage();

/** directory of the service-engine package the harness records from */
export const SE_PKG = pkg.dir;
/** "npm" (parity/reference) or "repo" (SE_PKG) */
export const SE_SOURCE = pkg.source;
export const SE_VERSION = JSON.parse(readFileSync(join(SE_PKG, "package.json"), "utf8")).version;

/** require() resolved from the service-engine package */
export const seRequire = createRequire(join(SE_PKG, "package.json"));

export const DIALECTS = ["sqlite3", "pg", "redshift", "mysql2", "mssql", "oracledb"];

// Values the reference app is configured with (see parity/README.md). A target
// implementation must be started with the same configuration.
export const APP_SHORT_NAME = "parity-app";
export const APP_VERSION = "0.0.0-parity";
export const NODE_REST_PORT = Number(process.env.PARITY_NODE_REST_PORT || 18080);
export const NODE_GRPC_PORT = Number(process.env.PARITY_NODE_GRPC_PORT || 15051);
export const PAGINATION_LIMIT = 100;

/** `<schema>_` prefix the survey gives resource names on each dialect */
export const RESOURCE_PREFIX = {
  sqlite3: "_",
  pg: "public_",
  redshift: "public_",
  mysql2: "se_parity_",
  mssql: "dbo_",
  oracledb: "PARITY_",
};

const host = "127.0.0.1";

/** knex configs for the parity databases (admin = provisioning account) */
export const connection = (dialect, { admin = false } = {}) => {
  switch (dialect) {
    case "sqlite3":
      return {
        client: "sqlite3",
        connection: { filename: join(WORK_DIR, "parity.sqlite3") },
        useNullAsDefault: true,
      };
    case "pg":
      return {
        client: "pg",
        connection: { host, port: 15432, user: "postgres", password: "sepass", database: admin ? "postgres" : "se_parity" },
      };
    case "redshift":
      return {
        client: "redshift",
        connection: { host, port: 15432, user: "postgres", password: "sepass", database: admin ? "postgres" : "se_parity_redshift" },
      };
    case "mysql2":
      return {
        client: "mysql2",
        // mysql2 >= 3.26 will not fetch MySQL 8's caching_sha2_password RSA key
        // over plain TCP unless allowed; fine for a local throwaway container
        connection: admin
          ? { host, port: 13306, user: "root", password: "sepass", database: "mysql", allowPublicKeyRetrieval: true }
          : { host, port: 13306, user: "parity", password: "sepass", database: "se_parity", allowPublicKeyRetrieval: true },
      };
    case "mssql":
      return {
        client: "mssql",
        connection: {
          server: host,
          port: 11433,
          user: "sa",
          password: "Se_Pass_2026!",
          database: admin ? "master" : "se_parity",
          options: { encrypt: false, trustServerCertificate: true },
        },
      };
    case "oracledb":
      return {
        client: "oracledb",
        connection: admin
          ? { connectString: `${host}:11521/FREEPDB1`, user: "system", password: "sepass" }
          : { connectString: `${host}:11521/FREEPDB1`, user: "parity", password: "sepass" },
      };
    default:
      throw new Error(`unknown dialect ${dialect}; expected one of ${DIALECTS.join(", ")}`);
  }
};

export const knexFor = (dialect, opts) => {
  const knex = seRequire("knex");
  let config = connection(dialect, opts);
  if (dialect === "mysql2") {
    const { initPostProcessing } = seRequire(SE_PKG);
    config = initPostProcessing(config);
  }
  return knex({ ...config, pool: { min: 0, max: 4 } });
};

/** resource name for a table/view on a dialect (complex: "top:sub") */
export const resourceName = (dialect, table) =>
  table
    .split(":")
    .map((part) => RESOURCE_PREFIX[dialect] + part)
    .join(":");

/** GraphQL / gRPC operation suffix (transformNameforResolver) */
export const operationName = (dialect, table) => {
  const { pascalCase } = seRequire("change-case");
  return resourceName(dialect, table)
    .split(":")
    .map((part) => pascalCase(part))
    .join("_subquery_");
};
