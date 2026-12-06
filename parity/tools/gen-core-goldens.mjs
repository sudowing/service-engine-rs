// Generates goldens for service-engine-core unit tests from the Node
// implementation itself:
//
//   parity/fixtures/constants.json  every export of service-engine's lib/const.js
//   parity/fixtures/js-json.json    JSON.stringify of tagged JS values (numbers,
//                                   Dates, Buffers, undefined, key order, strings)
//
//   node parity/tools/gen-core-goldens.mjs
//
// Tagged values (shared with the Rust tests in value.rs):
//   {"$num": "<JS number literal>"}   e.g. "NaN", "-0", "1e21"
//   {"$date": <ms> | "invalid"}       new Date(ms)
//   {"$buffer": [bytes]}              Buffer.from(bytes)
//   {"$undefined": true}              undefined
//   {"$object": [[key, value], ...]}  object built by inserting keys in order
//   any other JSON value              itself (objects recursively decoded)

import { writeFileSync } from "node:fs";
import { join } from "node:path";

import { FIXTURES_DIR, SE_PKG, seRequire } from "../lib/env.mjs";

// ---------------------------------------------------------------- constants
const cnst = seRequire(join(SE_PKG, "lib", "const.js"));
const describe = (value) => {
  if (typeof value === "symbol") return { kind: "symbol", value: value.description };
  if (value instanceof Map) return { kind: "map", value: [...value.entries()] };
  if (value instanceof RegExp) return { kind: "regexp", value: { source: value.source, flags: value.flags } };
  if (Array.isArray(value)) {
    return { kind: "array", value: value.map((v) => (typeof v === "symbol" ? `Symbol(${v.description})` : v)) };
  }
  if (value === undefined) return { kind: "undefined", value: null };
  if (value && typeof value === "object") {
    // keep undefined members visible (JSON would drop them)
    return {
      kind: "object",
      value: Object.entries(value).map(([k, v]) => [k, v === undefined ? { $undefined: true } : v]),
    };
  }
  return { kind: typeof value, value };
};
const constants = Object.fromEntries(
  Object.keys(cnst)
    .sort()
    .map((name) => [name, describe(cnst[name])])
);
writeFileSync(join(FIXTURES_DIR, "constants.json"), `${JSON.stringify(constants, null, 2)}\n`);

// ---------------------------------------------------------------- JSON.stringify
const decode = (v) => {
  if (Array.isArray(v)) return v.map(decode);
  if (v && typeof v === "object") {
    if ("$num" in v) return Number(v.$num);
    if ("$date" in v) return new Date(v.$date === "invalid" ? NaN : v.$date);
    if ("$buffer" in v) return Buffer.from(v.$buffer);
    if ("$undefined" in v) return undefined;
    if ("$object" in v) {
      const o = {};
      for (const [k, x] of v.$object) o[k] = decode(x);
      return o;
    }
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, decode(x)]));
  }
  return v;
};

const n = (s) => ({ $num: s });
const CASES = [
  ...[
    "0", "-0", "1", "-1", "1.5", "0.1", "0.30000000000000004", "100", "1234.56", "2.25",
    "1e21", "-1e21", "1e20", "123456789012345680000", "999999999999999900000", "1.5e21",
    "1e-6", "1e-7", "1.5e-7", "0.000001234", "5e-324", "1.7976931348623157e308",
    "9007199254740991", "9007199254740992", "9007199254740993", "4294967296.5",
    "NaN", "Infinity", "-Infinity", "3.14159", "1e100", "123e-20",
  ].map((s) => ({ name: `number ${s}`, value: n(s) })),
  { name: "date epoch", value: { $date: 0 } },
  { name: "date 2024", value: { $date: 1704164645000 } },
  { name: "date millis", value: { $date: 1704164645123 } },
  { name: "date before epoch", value: { $date: -1 } },
  { name: "date year 10000", value: { $date: 253402300800000 } },
  { name: "date year -1", value: { $date: -62198755200000 } },
  { name: "date year 0", value: { $date: -62167219200000 } },
  { name: "date invalid", value: { $date: "invalid" } },
  { name: "buffer", value: { $buffer: [222, 173, 190, 239] } },
  { name: "buffer empty", value: { $buffer: [] } },
  { name: "top-level undefined", value: { $undefined: true } },
  { name: "null", value: null },
  { name: "booleans", value: [true, false] },
  { name: "undefined in array", value: [1, { $undefined: true }, n("NaN"), null] },
  { name: "undefined in object", value: { $object: [["a", 1], ["b", { $undefined: true }], ["c", null]] } },
  {
    name: "integer-like keys first",
    value: {
      $object: [
        ["b", 1], ["2", 2], ["a", 3], ["1", 4], ["01", 5], ["-1", 6],
        ["4294967295", 7], ["4294967294", 8], ["1.5", 9], ["0", 10], ["", 11],
      ],
    },
  },
  { name: "nested", value: { $object: [["data", [{ $object: [["id", 1], ["at", { $date: 0 }]] }]], ["count", n("3")]] } },
  { name: "strings", value: ["plain", "quote \" backslash \\ slash /", "tab\t nl\n cr\r ff\f bs\b", "\u0000\u0001\u001f\u007f", "é ü 中文 😀", "  ", "<a>1</a>"] },
  { name: "empty", value: [[], { $object: [] }, ""] },
];
const goldens = CASES.map(({ name, value }) => ({ name, value, json: JSON.stringify(decode(value)) ?? null }));
writeFileSync(join(FIXTURES_DIR, "js-json.json"), `${JSON.stringify(goldens, null, 2)}\n`);
console.log(`wrote constants.json (${Object.keys(constants).length} exports) and js-json.json (${goldens.length} cases)`);
