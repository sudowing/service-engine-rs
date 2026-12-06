// Runs a corpus against a target and records or compares the results.

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { GrpcTarget, buildPath, httpRequest } from "./clients.mjs";
import { loadCorpus } from "./corpus.mjs";
import { diff } from "./diff.mjs";
import {
  APP_SHORT_NAME,
  APP_VERSION,
  FIXTURES_DIR,
  NODE_GRPC_PORT,
  NODE_REST_PORT,
  PARITY_DIR,
  SE_PKG,
  SE_SOURCE,
  SE_VERSION,
  WORK_DIR,
} from "./env.mjs";
import { normalizeGrpc, normalizeHttp, sortRows } from "./normalize.mjs";
import { prepare } from "./db.mjs";
import { seed } from "./seed.mjs";

const restRequest = (c) => {
  const headers = { ...(c.headers || {}) };
  let body;
  if (c.rawBodyBase64 !== undefined) {
    body = Buffer.from(c.rawBodyBase64, "base64");
  } else if (c.rawBody !== undefined) {
    body = c.rawBody;
  } else if (c.body !== undefined) {
    body = JSON.stringify(c.body);
    headers["content-type"] ??= "application/json";
  }
  return { method: c.method, path: buildPath(c.path, c.query, c.rawQuery), headers, body };
};

const graphqlRequest = (c) => {
  const path = c.path || `/${APP_SHORT_NAME}/graphql/`;
  const method = c.method || "POST";
  const headers = { ...(c.headers || {}) };
  const params = { query: c.query, variables: c.variables, operationName: c.operationName };
  if (method === "GET") {
    const query = Object.entries(params)
      .filter(([, v]) => v !== undefined)
      .map(([k, v]) => [k, typeof v === "string" ? v : JSON.stringify(v)]);
    return { method, path: buildPath(path, query), headers };
  }
  headers["content-type"] ??= "application/json";
  return { method, path, headers, body: JSON.stringify(params) };
};

/** @returns {Promise<object>} normalized response for one case */
const execute = async (c, target) => {
  try {
    switch (c.kind) {
      case "rest":
        return normalizeHttp(await httpRequest(target.http, restRequest(c)), c.recordHeaders);
      case "graphql":
        return normalizeHttp(await httpRequest(target.http, graphqlRequest(c)), c.recordHeaders);
      case "grpc": {
        if (!c.grpcOptions) return normalizeGrpc(await target.grpc.call(c.method, c.request || {}));
        // a client of its own for cases that need channel options
        const own = new GrpcTarget(target.http, target.grpc.grpcAddress, c.grpcOptions);
        try {
          return normalizeGrpc(await own.call(c.method, c.request || {}));
        } finally {
          own.close();
        }
      }
      default:
        throw new Error(`unknown case kind ${c.kind}`);
    }
  } catch (err) {
    return { transportError: String(err.message || err) };
  }
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const looksLikeLostServer = (response) =>
  !!response.transportError || response.code === 14; // grpc UNAVAILABLE

/**
 * run every case in order; returns [{ case, response, nodeCrashed? }]
 * @param {object} target { http, grpcAddress } or a supervised Node app
 *   (startNodeApp result): when the Node app dies during a case, the case is
 *   marked `nodeCrashed`, the app is restarted and the run continues.
 */
export const runCorpus = async (dialect, target, { only, skip } = {}) => {
  const cases = loadCorpus(dialect).filter((c) => (!only || only.test(c.id)) && !(skip && skip.has(c.id)));
  let grpc = new GrpcTarget(target.http, target.grpcAddress);
  const results = [];
  try {
    for (const c of cases) {
      const raw = await execute(c, { http: target.http, grpc });
      const response = c.unorderedRows ? sortRows(raw) : raw;
      const entry = { case: c, response };
      if (target.supervised && (looksLikeLostServer(response) || !target.alive())) {
        // give a dying process a moment to exit before deciding
        for (let i = 0; i < 30 && target.alive(); i++) await sleep(100);
        if (!target.alive()) {
          entry.nodeCrashed = target.crashSummary();
          console.log(`  ${c.id}: the Node app crashed (${entry.nodeCrashed}); restarting`);
          grpc.close();
          await target.restart();
          grpc = new GrpcTarget(target.http, target.grpcAddress);
        }
      }
      results.push(entry);
    }
  } finally {
    grpc.close();
  }
  return results;
};

const fixturePath = (dialect, id) => join(FIXTURES_DIR, dialect, `${id}.json`);

/** spawn the Node reference app once; resolves when it listens */
const spawnNodeApp = (dialect) =>
  new Promise((resolve, reject) => {
    mkdirSync(WORK_DIR, { recursive: true });
    const child = spawn(process.execPath, [join(PARITY_DIR, "node-app", "server.mjs"), dialect], {
      env: { ...process.env, TZ: "UTC", APP_VERSION },
      stdio: ["ignore", "pipe", "pipe"],
    });
    const proc = { child, log: [], stderr: "", exited: false };
    child.stdout.on("data", (d) => proc.log.push(d));
    proc.exitPromise = new Promise((done) => child.once("exit", done)).then(() => {
      proc.exited = true;
    });
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`node app (${dialect}) not ready after 180s:\n${proc.stderr}`));
    }, 180000);
    child.stderr.on("data", (d) => {
      const ready = proc.stderr.includes("PARITY_READY");
      proc.stderr += d;
      if (!ready && proc.stderr.includes("PARITY_READY")) {
        clearTimeout(timer);
        resolve(proc);
      }
    });
    proc.exitPromise.then(() => {
      clearTimeout(timer);
      if (!proc.stderr.includes("PARITY_READY")) {
        reject(new Error(`node app (${dialect}) exited:\n${proc.stderr}`));
      }
    });
  });

/** first `Error:` line the crashed process printed */
const crashLine = (stderr) =>
  (stderr.split("\n").find((l) => /^\w*Error\b/.test(l.trim())) || "exited").trim().slice(0, 300);

/**
 * start the Node reference app for a dialect, supervised: `restart()` after
 * a crash, `stop()` is safe even if the process already exited
 */
export const startNodeApp = async (dialect) => {
  const logFile = join(WORK_DIR, `node-${dialect}.log`);
  const logs = [];
  let proc = await spawnNodeApp(dialect);
  return {
    http: `http://127.0.0.1:${NODE_REST_PORT}`,
    grpcAddress: `127.0.0.1:${NODE_GRPC_PORT}`,
    supervised: true,
    alive: () => !proc.exited,
    crashSummary: () => crashLine(proc.stderr),
    restart: async () => {
      logs.push(...proc.log);
      proc = await spawnNodeApp(dialect);
    },
    stop: async () => {
      if (!proc.exited) {
        proc.child.kill("SIGTERM");
        await proc.exitPromise;
      }
      writeFileSync(logFile, Buffer.concat([...logs, ...proc.log]));
    },
  };
};

const seCommit = () => {
  if (SE_SOURCE !== "repo") return undefined;
  try {
    const head = readFileSync(join(SE_PKG, ".git", "HEAD"), "utf8").trim();
    if (!head.startsWith("ref:")) return head;
    return readFileSync(join(SE_PKG, ".git", head.slice(5).trim()), "utf8").trim();
  } catch {
    return "unknown";
  }
};

/** compare results against stored fixtures; returns a report */
/** ids of cases whose fixture records a crash of the Node implementation */
export const crashingCases = (dialect) => {
  const ids = new Set();
  for (const c of loadCorpus(dialect)) {
    const file = fixturePath(dialect, c.id);
    if (existsSync(file) && JSON.parse(readFileSync(file, "utf8")).nodeCrashed) ids.add(c.id);
  }
  return ids;
};

export const compareResults = (dialect, results, { ignoreKeyOrder = false } = {}) => {
  const report = { dialect, total: 0, ok: 0, diff: 0, missing: 0, cases: [] };
  for (const { case: c, response } of results) {
    report.total++;
    const file = fixturePath(dialect, c.id);
    if (!existsSync(file)) {
      report.missing++;
      report.cases.push({ id: c.id, status: "no-fixture" });
      continue;
    }
    const expected = JSON.parse(readFileSync(file, "utf8")).response;
    const diffs = diff(expected, response, { ignoreKeyOrder });
    if (diffs.length) {
      report.diff++;
      report.cases.push({ id: c.id, status: "diff", diffs });
    } else {
      report.ok++;
      report.cases.push({ id: c.id, status: "ok" });
    }
  }
  return report;
};

export const printReport = (report, { maxDiffs = 10, verbose = false } = {}) => {
  for (const c of report.cases) {
    if (c.status === "ok") {
      if (verbose) console.log(`  ok    ${c.id}`);
      continue;
    }
    if (c.status === "no-fixture") {
      console.log(`  ????  ${c.id} (no fixture recorded)`);
      continue;
    }
    console.log(`  DIFF  ${c.id}`);
    for (const d of c.diffs.slice(0, maxDiffs)) {
      const detail =
        d.kind === "missing"
          ? `missing (expected ${d.expected})`
          : d.kind === "extra"
            ? `unexpected (got ${d.actual})`
            : `${d.kind}: expected ${d.expected} got ${d.actual}`;
      console.log(`        ${d.path}  ${detail}`);
    }
    if (c.diffs.length > maxDiffs) console.log(`        … ${c.diffs.length - maxDiffs} more`);
  }
  console.log(
    `${report.dialect}: ${report.ok}/${report.total} match, ${report.diff} differ, ${report.missing} without fixture`
  );
};

/** record fixtures for a dialect from the Node reference app */
export const record = async (dialect, { verify = true } = {}) => {
  await prepare(dialect);
  await seed(dialect, { schema: true });
  const app = await startNodeApp(dialect);
  try {
    const results = await runCorpus(dialect, app);
    const dir = join(FIXTURES_DIR, dialect);
    rmSync(dir, { recursive: true, force: true });
    mkdirSync(dir, { recursive: true });
    for (const { case: c, response, nodeCrashed } of results) {
      const { file, ...request } = c;
      const fixture = { id: c.id, corpus: file, request, response };
      // the Node process died serving this case (PARITY P-252); the response
      // is what the client saw. compare skips these unless --include-crashers
      if (nodeCrashed) fixture.nodeCrashed = nodeCrashed;
      writeFileSync(fixturePath(dialect, c.id), `${JSON.stringify(fixture, null, 2)}\n`);
    }
    writeFileSync(
      join(dir, "_index.json"),
      `${JSON.stringify(
        {
          dialect,
          serviceEngine: { source: SE_SOURCE, version: SE_VERSION, commit: seCommit() },
          node: process.version,
          cases: results.map(({ case: c }) => c.id),
          nodeCrashed: results.filter((r) => r.nodeCrashed).map(({ case: c }) => c.id),
        },
        null,
        2
      )}\n`
    );
    console.log(`${dialect}: recorded ${results.length} fixtures`);

    let unstable = [];
    if (verify) {
      // replay against the same app after a data reset: anything that differs
      // is non-deterministic and cannot be used as a parity oracle as-is
      await seed(dialect);
      const replay = await runCorpus(dialect, app);
      const report = compareResults(dialect, replay);
      unstable = report.cases.filter((c) => c.status !== "ok");
      if (unstable.length) {
        console.log(`${dialect}: ${unstable.length} NON-DETERMINISTIC case(s) on replay:`);
        printReport({ ...report, cases: unstable });
      } else {
        console.log(`${dialect}: replay matched every fixture (deterministic)`);
      }
    }
    return { count: results.length, unstable: unstable.map((c) => c.id) };
  } finally {
    await app.stop();
  }
};
