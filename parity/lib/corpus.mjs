// Loads the request corpus and resolves its templates for one dialect.
//
// Case files: parity/corpus/*.json, run in file-name order, cases in file
// order (CRUD cases mutate state, so order is part of the contract).
//
// Templates (in any string of a case):
//   {app}          app short name (URL prefix)
//   {R:users}      resource name on the dialect, e.g. public_users / _users
//   {R:a:b}        complex resource name, e.g. public_a:public_b
//   {O:users}      GraphQL / gRPC operation suffix, e.g. PublicUsers
//   "@introspection" as a GraphQL `query` -> graphql-js getIntrospectionQuery()
//
// Case fields: id (unique), kind (rest | graphql | grpc), dialects /
// skipDialects (optional filters), note (free text).
//   rest:    method, path, query [[k, v], ...] | rawQuery, headers,
//            body (JSON) | rawBody | rawBodyBase64, recordHeaders (extra response
//            headers to record, e.g. transfer-encoding)
//   graphql: method (POST|GET, default POST), path (default /{app}/graphql/), query,
//            variables, operationName, headers, recordHeaders
//   grpc:    method, request, grpcOptions (grpc-js channel options for this case)
//
//   {repeat:N:text}  `text` repeated N times (large inputs)

import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { APP_SHORT_NAME, CORPUS_DIR, operationName, resourceName, seRequire } from "./env.mjs";

const TEMPLATE = /\{(?:(app)|([RO]):([A-Za-z0-9_:]+))\}/g;

const REPEAT = /\{repeat:(\d+):([^}]*)\}/g;

const resolveString = (dialect, s) =>
  s
    .replace(TEMPLATE, (_, app, kind, name) =>
      app ? APP_SHORT_NAME : kind === "R" ? resourceName(dialect, name) : operationName(dialect, name)
    )
    .replace(REPEAT, (_, n, text) => text.repeat(Number(n)));

const resolve = (dialect, value) => {
  if (typeof value === "string") return resolveString(dialect, value);
  if (Array.isArray(value)) return value.map((v) => resolve(dialect, v));
  if (value && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).map(([k, v]) => [resolveString(dialect, k), resolve(dialect, v)])
    );
  }
  return value;
};

export const loadCorpus = (dialect) => {
  const files = readdirSync(CORPUS_DIR)
    .filter((f) => f.endsWith(".json"))
    .sort();
  const cases = [];
  const ids = new Set();
  for (const file of files) {
    const { cases: fileCases } = JSON.parse(readFileSync(join(CORPUS_DIR, file), "utf8"));
    for (const c of fileCases) {
      if (ids.has(c.id)) throw new Error(`duplicate case id ${c.id} (${file})`);
      ids.add(c.id);
      if (c.dialects && !c.dialects.includes(dialect)) continue;
      if (c.skipDialects && c.skipDialects.includes(dialect)) continue;
      const { dialects, skipDialects, ...rest } = c;
      const resolved = resolve(dialect, rest);
      if (resolved.kind === "graphql" && resolved.query === "@introspection") {
        resolved.query = seRequire("graphql").getIntrospectionQuery();
      }
      cases.push({ ...resolved, file });
    }
  }
  return cases;
};
