// Records how Node parses query strings (Koa 3 `ctx.request.query`) and
// urlencoded form bodies (co-body -> qs) for a fixed set of tricky inputs
// plus a seeded random sample. Output: parity/fixtures/querystring.json.
//
//   node parity/tools/gen-querystring-goldens.mjs

import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { createRequire } from "node:module";

import { FIXTURES_DIR, SE_PKG } from "../lib/env.mjs";

const req = createRequire(join(SE_PKG, "package.json"));
const koaSp = createRequire(req.resolve("koa"))("./search-params.js");
const qs = createRequire(req.resolve("co-body"))("qs");

const fixed = [
  "a=1&a=2", "a[]=1&a[]=2", "a[b]=c", "a[1]=x", "a[25]=x", "=x", "a", "a=%zz",
  "a[b][c][d][e][f][g]=1", "a.b=1", "toString=1&handle=x", "__proto__=1&handle=x",
  "a[constructor]=1&handle=x", "handle[toString]=y", "hasOwnProperty=z",
  "a[b[c]]=1", "a[b=1", "a]=1", "[a]=1", "[]=1", "a[]=1&a[0]=2", "a[0]=1&a[b]=2",
  "a=1&a[b]=2", "a[b]=2&a=1", "a[21]=1&a[0]=2", "a[0]=1&a[21]=2", "a%5Bb%5D=1",
  "a[%5D=1", "a+b=c+d", "a=b=c", "a[]=1&a[]=2&a[5]=3", "a[1]=1&a[0]=0",
  "a[x]=1&a[x]=2", "handle.x=1", "a[][b]=1", "a[0][b]=1&a[0][c]=2", "a[0][b]=1&a[1][b]=2",
  "a=&b=", "&&a=1&&", "a[__proto__]=1", "a[__proto__][b]=1", "__proto__[a]=1",
  "a[[]]=1", "a[[b]]=1", "a[b]c=1", "a[b]c[d]=1", "a[]b=1", "[[a]]=1",
  "a[20]=1", "a[19]=1&a[20]=2", "a[-1]=1", "a[01]=1", "a[1e1]=1", " a = 1 ",
  "%E4%B8=1", "a=%E4%B8", "a[b]=1&a[]=2", "a[]=1&a[b]=2", "a=1&a[]=2", "a[]=1&a=2",
  "1=x&b=y&0=z", "a[1]=x&a[0]=y", "%7Ca=1", "|a=1", "a=%F0%9F%98%80",
  "valueOf=1", "a[valueOf]=1", "a[b][toString]=1", "a[0][toString]=1",
];

// seeded random inputs over the troublesome alphabet
let seed = 42;
const rand = (n) => {
  seed = (seed * 1103515245 + 12345) & 0x7fffffff;
  return seed % n;
};
const atoms = ["a", "b", "0", "1", "21", "[", "]", "[]", "=", "&", "%5B", "%5D", "+", ".", "%zz",
  "toString", "__proto__", "x", "%", "%20", "[0]", "[b]", "[21]"];
const random = [];
for (let i = 0; i < 1500; i++) {
  let s = "";
  const len = 1 + rand(10);
  for (let j = 0; j < len; j++) s += atoms[rand(atoms.length)];
  random.push(s);
}
// over the parameter limits
fixed.push("&".repeat(1000) + "a=1", Array.from({ length: 1001 }, (_, i) => `k${i}=${i}`).join("&"));

const safe = (fn) => {
  try {
    return { json: JSON.stringify(fn()) };
  } catch (err) {
    return { error: String(err.message) };
  }
};

const cases = [...new Set([...fixed, ...random])].map((input) => ({
  input,
  query: safe(() => koaSp.parse(input)),
  // co-body form.js: `queryString.allowDots = true`
  form: safe(() => qs.parse(input, { allowDots: true })),
}));

writeFileSync(join(FIXTURES_DIR, "querystring.json"), JSON.stringify({ cases }, null, 1) + "\n");
console.log(`${cases.length} cases`);
