// Structural diff of normalized fixtures. Object key order is part of the
// contract (JSON bodies are compared as the Node implementation serializes
// them), reported as `order` differences unless ignored.

const isObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

const show = (v) => {
  const s = JSON.stringify(v);
  return s === undefined ? "<absent>" : s.length > 300 ? `${s.slice(0, 300)}…` : s;
};

export const diff = (expected, actual, { ignoreKeyOrder = false } = {}) => {
  const out = [];
  const walk = (e, a, path) => {
    if (Array.isArray(e) && Array.isArray(a)) {
      if (e.length !== a.length) {
        out.push({ path, kind: "length", expected: e.length, actual: a.length });
      }
      for (let i = 0; i < Math.min(e.length, a.length); i++) walk(e[i], a[i], `${path}[${i}]`);
      return;
    }
    if (isObject(e) && isObject(a)) {
      const ek = Object.keys(e);
      const ak = Object.keys(a);
      for (const k of ek) {
        if (!(k in a)) out.push({ path: `${path}.${k}`, kind: "missing", expected: show(e[k]) });
      }
      for (const k of ak) {
        if (!(k in e)) out.push({ path: `${path}.${k}`, kind: "extra", actual: show(a[k]) });
      }
      for (const k of ek) if (k in a) walk(e[k], a[k], `${path}.${k}`);
      if (!ignoreKeyOrder) {
        const shared = ek.filter((k) => k in a);
        const actualOrder = ak.filter((k) => k in e);
        if (shared.join("\u0000") !== actualOrder.join("\u0000")) {
          out.push({ path, kind: "order", expected: shared.join(","), actual: actualOrder.join(",") });
        }
      }
      return;
    }
    if (e !== a && !(Number.isNaN(e) && Number.isNaN(a))) {
      out.push({ path, kind: "value", expected: show(e), actual: show(a) });
    }
  };
  walk(expected, actual, "$");
  return out;
};
