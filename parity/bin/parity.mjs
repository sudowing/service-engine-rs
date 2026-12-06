#!/usr/bin/env node
// service-engine parity harness. See parity/README.md.

import { parseArgs } from "node:util";
import { writeFileSync } from "node:fs";

import { containers, prepare } from "../lib/db.mjs";
import { DIALECTS } from "../lib/env.mjs";
import { loadCorpus } from "../lib/corpus.mjs";
import { compareResults, crashingCases, printReport, record, runCorpus, startNodeApp } from "../lib/runner.mjs";
import { seed } from "../lib/seed.mjs";
import { describeConfig } from "../lib/app-config.mjs";

const USAGE = `usage: parity <command> [options]

  db up|down|status            start/stop the database containers (service-engine's script)
  db prepare --dialect D|all   create the parity databases / users
  seed --dialect D [--schema]  reset data (and with --schema, recreate the DDL)
  serve-node --dialect D       run the Node reference app in the foreground
  record --dialect D|all [--no-verify]
                               record fixtures from the Node reference app
  compare --dialect D --target http://HOST:PORT --grpc HOST:PORT
          [--only REGEX] [--no-seed] [--ignore-key-order] [--include-crashers]
          [--max-diffs N] [--verbose] [--json FILE]
                               replay the corpus against any implementation and diff
  list --dialect D             list the cases that apply to a dialect
  config                       print the reference app configuration a target must use
`;

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    dialect: { type: "string" },
    target: { type: "string" },
    grpc: { type: "string" },
    only: { type: "string" },
    schema: { type: "boolean", default: false },
    "no-seed": { type: "boolean", default: false },
    "no-verify": { type: "boolean", default: false },
    "ignore-key-order": { type: "boolean", default: false },
    "include-crashers": { type: "boolean", default: false },
    "max-diffs": { type: "string", default: "10" },
    verbose: { type: "boolean", default: false },
    json: { type: "string" },
    help: { type: "boolean", short: "h", default: false },
  },
});

const [command, sub] = positionals;
if (values.help || !command) {
  console.log(USAGE);
  process.exit(command ? 0 : 2);
}

process.env.TZ = "UTC";

const dialects = () => {
  const d = values.dialect;
  if (!d) throw new Error("--dialect is required");
  if (d === "all") return DIALECTS;
  for (const one of d.split(",")) {
    if (!DIALECTS.includes(one)) throw new Error(`unknown dialect ${one}; expected ${DIALECTS.join(", ")} or all`);
  }
  return d.split(",");
};

const main = async () => {
  switch (command) {
    case "db":
      if (sub === "prepare") {
        for (const d of dialects()) {
          await prepare(d);
          console.log(`prepared ${d}`);
        }
      } else {
        containers(sub || "status");
      }
      return 0;
    case "seed":
      for (const d of dialects()) {
        await prepare(d);
        await seed(d, { schema: values.schema });
        console.log(`seeded ${d}${values.schema ? " (schema + data)" : " (data)"}`);
      }
      return 0;
    case "serve-node": {
      const [d] = dialects();
      await prepare(d);
      await seed(d, { schema: true });
      const app = await startNodeApp(d);
      console.log(`Node reference app (${d}) on ${app.http}, gRPC ${app.grpcAddress}; Ctrl-C to stop`);
      await new Promise((resolve) => process.once("SIGINT", resolve));
      await app.stop();
      return 0;
    }
    case "record": {
      let failed = 0;
      const unstable = {};
      for (const d of dialects()) {
        try {
          const result = await record(d, { verify: !values["no-verify"] });
          if (result.unstable.length) unstable[d] = result.unstable;
        } catch (err) {
          failed++;
          console.error(`${d}: recording failed: ${err.message}`);
        }
      }
      if (Object.keys(unstable).length) console.log(`non-deterministic: ${JSON.stringify(unstable)}`);
      return failed ? 1 : 0;
    }
    case "compare": {
      const [d] = dialects();
      if (!values.target || !values.grpc) throw new Error("--target and --grpc are required");
      if (!values["no-seed"]) await seed(d);
      const only = values.only ? new RegExp(values.only) : undefined;
      const skip = values["include-crashers"] ? undefined : crashingCases(d);
      if (skip?.size) {
        console.log(`skipping ${skip.size} case(s) that crash the Node implementation (P-252): ${[...skip].join(", ")}`);
      }
      const results = await runCorpus(d, { http: values.target.replace(/\/$/, ""), grpcAddress: values.grpc }, { only, skip });
      const report = compareResults(d, results, { ignoreKeyOrder: values["ignore-key-order"] });
      printReport(report, { maxDiffs: Number(values["max-diffs"]), verbose: values.verbose });
      if (values.json) {
        writeFileSync(values.json, `${JSON.stringify({ report, results }, null, 2)}\n`);
      }
      return report.diff || report.missing ? 1 : 0;
    }
    case "list": {
      const [d] = dialects();
      for (const c of loadCorpus(d)) console.log(`${c.id}\t${c.kind}\t${c.file}`);
      return 0;
    }
    case "config":
      console.log(describeConfig());
      return 0;
    default:
      console.log(USAGE);
      return 2;
  }
};

// never exit silently with 0 if a promise is left unsettled (event loop drained)
let finished = false;
process.on("exit", (code) => {
  if (!finished && code === 0) {
    console.error("parity: exited before finishing (unsettled promise) — treat as failure");
    process.exitCode = 1;
  }
});

main().then(
  (code) => {
    finished = true;
    process.exit(code);
  },
  (err) => {
    console.error(err.stack || err.message);
    process.exit(1);
  }
);
