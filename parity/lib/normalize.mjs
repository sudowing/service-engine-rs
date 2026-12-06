// Turns raw responses into stable, comparable fixtures. Only genuinely
// volatile values are scrubbed; everything else must match exactly.
//
//  - v4 UUIDs (request ids) -> "<uuid>"      (seed data uses non-v4 uuids)
//  - numeric `now` / `timestamp` fields      -> "<ts>"
//  - `stacktrace` (Apollo, non-production)   -> "<stack>"
//  - numeric `latencyMs` / `uptimeMs` (/readyz) -> "<ms>"
//  - the host name (`hostname` field, `x-served-by` header) -> "<hostname>"
//  - date headers are not recorded

const UUID_V4 = /[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}/gi;
const VOLATILE_NUMBER_KEYS = new Set(["now", "timestamp"]);
const DURATION_KEYS = new Set(["latencyMs", "uptimeMs"]);
// headers whose value is the host name (recorded per case via recordHeaders)
const HOSTNAME_HEADERS = new Set(["x-served-by"]);

export const RECORDED_HEADERS = [
  "content-type",
  "content-encoding",
  "x-request-id",
  "x-sql",
  "x-count",
  "allow",
  "vary",
  "cache-control",
  "access-control-allow-origin",
  "access-control-allow-methods",
  "access-control-allow-headers",
  "access-control-allow-credentials",
  "access-control-expose-headers",
];

const scrubString = (s) => s.replace(UUID_V4, "<uuid>");

export const scrub = (value, key) => {
  if (key === "stacktrace" && value !== undefined) return "<stack>";
  if (VOLATILE_NUMBER_KEYS.has(key) && typeof value === "number") return "<ts>";
  if (DURATION_KEYS.has(key) && typeof value === "number") return "<ms>";
  if (key === "hostname" && typeof value === "string") return "<hostname>";
  // JSON cannot hold these; keep them distinguishable from null
  if (typeof value === "number" && !Number.isFinite(value)) return `<${value}>`;
  if (typeof value === "string") return scrubString(value);
  if (Array.isArray(value)) return value.map((v) => scrub(v));
  if (value && typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) out[k] = scrub(v, k);
    return out;
  }
  return value;
};

const parseMaybeJson = (text) => {
  try {
    return { json: JSON.parse(text) };
  } catch {
    return null;
  }
};

/** HTTP response (REST, GraphQL, service routes) */
export const normalizeHttp = (res, extraHeaders = []) => {
  const headers = {};
  for (const name of [...RECORDED_HEADERS, ...extraHeaders]) {
    const value = res.headers[name];
    if (value === undefined) continue;
    headers[name] = HOSTNAME_HEADERS.has(name)
      ? "<hostname>"
      : scrub(Array.isArray(value) ? value.join(", ") : value);
  }
  const text = res.body.toString("utf8");
  let body = null;
  if (text.length) {
    const type = String(res.headers["content-type"] || "");
    const parsed = /json/.test(type) ? parseMaybeJson(text) : null;
    body = parsed ? { json: scrub(parsed.json) } : { text: scrubString(text) };
  }
  return { status: res.status, headers, body };
};

const byJson = (a, b) => {
  const x = JSON.stringify(a);
  const y = JSON.stringify(b);
  return x < y ? -1 : x > y ? 1 : 0;
};

/**
 * For cases flagged `unorderedRows` (no ORDER BY, so row order is the
 * database's choice): sort record arrays — a top-level JSON array body, any
 * `data` array (GraphQL / gRPC) — so only row content is compared.
 */
export const sortRows = (normalized) => {
  // walk objects only; sort arrays found under a `data` key
  const visit = (v) => {
    if (!v || typeof v !== "object" || Array.isArray(v)) return v;
    const out = {};
    for (const [k, x] of Object.entries(v)) {
      out[k] = k === "data" && Array.isArray(x) ? [...x].sort(byJson) : visit(x);
    }
    return out;
  };
  const json = normalized.body?.json;
  if (json !== undefined) {
    return { ...normalized, body: { json: Array.isArray(json) ? [...json].sort(byJson) : visit(json) } };
  }
  if (normalized.response !== undefined) return { ...normalized, response: visit(normalized.response) };
  return normalized;
};

/** gRPC result */
export const normalizeGrpc = (result) => {
  if (result.unavailable) return { unavailable: result.unavailable };
  if (result.ok) return { ok: true, response: scrub(result.response) };
  const parsed = typeof result.details === "string" ? parseMaybeJson(result.details) : null;
  return {
    ok: false,
    code: result.code,
    details: parsed ? scrub(parsed.json) : scrub(result.details ?? null),
  };
};
