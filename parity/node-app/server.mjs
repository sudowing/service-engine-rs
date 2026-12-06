// Boots the Node implementation (service-engine) against a parity database.
//
//   node parity/node-app/server.mjs <dialect>
//
// Prints `PARITY_READY rest=<port> grpc=<port>` on stderr once both servers
// listen. bunyan logs go to stdout.

import { igniteOptions } from "../lib/app-config.mjs";
import {
  APP_VERSION,
  NODE_GRPC_PORT,
  NODE_REST_PORT,
  SE_PKG,
  connection,
  seRequire,
} from "../lib/env.mjs";

const dialect = process.argv[2];
if (!dialect) {
  console.error("usage: server.mjs <dialect>");
  process.exit(2);
}

process.env.APP_VERSION ??= APP_VERSION;

const knex = seRequire("knex");
const { ignite, initPostProcessing, permit } = seRequire(SE_PKG);

// a migrations table name is part of the reference config: without one the
// Oracle survey returns no rows at all (PARITY P-251)
const config = { ...connection(dialect), migrations: { tableName: "knex_migrations" } };
const db = knex(dialect === "mysql2" ? initPostProcessing(config) : config);

const { App } = await ignite({
  db,
  ...igniteOptions(dialect, permit),
  grpcPort: NODE_GRPC_PORT,
});

const server = App.listen(NODE_REST_PORT, "127.0.0.1", () => {
  console.error(`PARITY_READY rest=${NODE_REST_PORT} grpc=${NODE_GRPC_PORT}`);
});

const shutdown = () => {
  server.close();
  db.destroy().finally(() => process.exit(0));
};
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
