// Wire clients. Plain node:http so the harness controls every request header
// (fetch would add accept-encoding etc.). gRPC loads the target's own /proto.

import http from "node:http";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import zlib from "node:zlib";

import { WORK_DIR, seRequire } from "./env.mjs";

const TIMEOUT_MS = 30000;

const decode = (buffer, encoding) => {
  switch ((encoding || "").toLowerCase()) {
    case "gzip":
      return zlib.gunzipSync(buffer);
    case "deflate":
      return zlib.inflateSync(buffer);
    case "br":
      return zlib.brotliDecompressSync(buffer);
    case "zstd":
      return zlib.zstdDecompressSync(buffer);
    default:
      return buffer;
  }
};

/**
 * @returns {Promise<{ status: number, headers: Record<string,string|string[]>, body: Buffer }>}
 */
export const httpRequest = (baseUrl, { method, path, headers = {}, body }) =>
  new Promise((resolve, reject) => {
    const url = new URL(path, baseUrl);
    const payload = body === undefined ? undefined : Buffer.from(body);
    const req = http.request(
      url,
      {
        method,
        headers: {
          ...(payload ? { "content-length": String(payload.length) } : {}),
          ...headers,
        },
        timeout: TIMEOUT_MS,
      },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          try {
            resolve({
              status: res.statusCode,
              headers: res.headers,
              body: decode(Buffer.concat(chunks), res.headers["content-encoding"]),
            });
          } catch (err) {
            reject(err);
          }
        });
        res.on("error", reject);
      }
    );
    req.on("timeout", () => req.destroy(new Error(`timeout after ${TIMEOUT_MS}ms`)));
    req.on("error", reject);
    if (payload) req.write(payload);
    req.end();
  });

/** query pairs -> "?k=v&..." (percent-encoded; `rawQuery` bypasses encoding) */
export const buildPath = (path, query, rawQuery) => {
  if (rawQuery !== undefined) return `${path}?${rawQuery}`;
  if (!query || !query.length) return path;
  const qs = query
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`)
    .join("&");
  return `${path}?${qs}`;
};

export class GrpcTarget {
  /** @param {object} [channelOptions] grpc-js channel options (e.g. compression) */
  constructor(httpBase, grpcAddress, channelOptions) {
    this.httpBase = httpBase;
    this.grpcAddress = grpcAddress;
    this.channelOptions = channelOptions;
    this.client = null;
    this.methods = new Set();
  }

  async connect() {
    const grpc = seRequire("@grpc/grpc-js");
    const protoLoader = seRequire("@grpc/proto-loader");
    const res = await httpRequest(this.httpBase, { method: "GET", path: "/proto" });
    if (res.status !== 200) throw new Error(`GET /proto answered ${res.status}`);
    const protoText = res.body.toString("utf8");
    const serviceName = /service\s+(\w+)\s*\{/.exec(protoText)?.[1];
    if (!serviceName) throw new Error("no service in /proto");
    mkdirSync(WORK_DIR, { recursive: true });
    const file = join(WORK_DIR, `target-${process.pid}.proto`);
    writeFileSync(file, protoText);
    const definition = protoLoader.loadSync(file, {
      keepCase: true,
      longs: String,
      enums: String,
      bytes: Array,
      // presence = key presence; no synthetic `_field` oneof members
      defaults: false,
      oneofs: false,
    });
    const Service = grpc.loadPackageDefinition(definition).service[serviceName];
    this.client = new Service(this.grpcAddress, grpc.credentials.createInsecure(), this.channelOptions);
    this.methods = new Set(Object.keys(Service.service));
  }

  async call(method, request) {
    // connect on the first gRPC case, so HTTP-only targets can be compared
    if (!this.client) {
      try {
        await this.connect();
      } catch (err) {
        return { ok: false, unavailable: `gRPC target unavailable: ${err.message}` };
      }
    }
    if (!this.methods.has(method)) {
      return Promise.resolve({ ok: false, unavailable: `method ${method} not in /proto` });
    }
    return new Promise((resolve) => {
      const deadline = new Date(Date.now() + TIMEOUT_MS);
      this.client[method](request, { deadline }, (err, response) => {
        if (err) {
          resolve({ ok: false, code: err.code, details: err.details });
        } else {
          resolve({ ok: true, response });
        }
      });
    });
  }

  close() {
    this.client?.close();
  }
}
