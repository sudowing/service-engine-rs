// Database containers and provisioning for the parity databases.
//
// Containers: the same ones the Node test suite uses (ports 15432, 13306,
// 11433, 11521). `parity db up` delegates to tools/test-databases.mjs
// (a copy of service-engine's script), which drives Apple `container`, Docker or
// Podman. Docker users can use parity/docker-compose.yml instead.
//
// The parity databases are separate from the Node suite's (`se_test`, `se`)
// so neither run disturbs the other. MySQL and Oracle use dedicated users
// because their survey queries list every schema the user can see.

import { spawnSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { join } from "node:path";

import { PARITY_DIR, WORK_DIR, knexFor } from "./env.mjs";

export const containers = (action) => {
  const script = join(PARITY_DIR, "tools", "test-databases.mjs");
  const result = spawnSync(process.execPath, [script, action], { stdio: "inherit" });
  if (result.status !== 0) throw new Error(`test-databases.mjs ${action} failed`);
};

const quiet = { warn() {}, error() {}, debug() {}, deprecate() {} };

const withAdmin = async (dialect, fn) => {
  const db = knexFor(dialect, { admin: true });
  db.client.logger = { ...db.client.logger, ...quiet };
  try {
    return await fn(db);
  } finally {
    await db.destroy();
  }
};

/** create the parity databases / users (idempotent) */
export const prepare = async (dialect) => {
  switch (dialect) {
    case "sqlite3":
      mkdirSync(WORK_DIR, { recursive: true });
      return;
    case "pg":
    case "redshift": {
      const name = dialect === "pg" ? "se_parity" : "se_parity_redshift";
      await withAdmin(dialect, async (db) => {
        const { rows } = await db.raw("select 1 from pg_database where datname = ?", [name]);
        if (!rows.length) await db.raw(`create database ${name} template template0`);
      });
      if (dialect === "pg") {
        const db = knexFor("pg");
        try {
          await db.raw("create extension if not exists postgis");
        } finally {
          await db.destroy();
        }
      }
      return;
    }
    case "mysql2":
      await withAdmin(dialect, async (db) => {
        await db.raw("create database if not exists se_parity");
        await db.raw("create user if not exists 'parity'@'%' identified by 'sepass'");
        await db.raw("grant all privileges on se_parity.* to 'parity'@'%'");
        await db.raw("flush privileges");
      });
      return;
    case "mssql":
      await withAdmin(dialect, (db) => db.raw("if db_id('se_parity') is null create database se_parity"));
      return;
    case "oracledb":
      await withAdmin(dialect, async (db) => {
        const rows = await db.raw("select 1 as x from all_users where username = 'PARITY'");
        if (!rows.length) {
          await db.raw("create user parity identified by sepass quota unlimited on users");
        }
        await db.raw(
          "grant create session, create table, create view, create materialized view, create sequence to parity"
        );
      });
      return;
    default:
      throw new Error(`unknown dialect ${dialect}`);
  }
};
