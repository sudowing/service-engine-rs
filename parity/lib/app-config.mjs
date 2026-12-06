// The reference app configuration. A target under comparison must be booted
// with the equivalent configuration (see parity/README.md "Target app").

import {
  APP_SHORT_NAME,
  PAGINATION_LIMIT,
  resourceName as rn,
} from "./env.mjs";

/** Oracle upper-cases unquoted identifiers; knex created lowercase quoted columns */
const col = (dialect, name) => (dialect === "oracledb" ? `"${name}"` : name);

export const metadata = () => ({
  appShortName: APP_SHORT_NAME,
  title: "Parity App",
  description: "service-engine parity reference app",
  termsOfService: "http://example.com/terms",
  name: "Parity",
  email: "parity@example.com",
  url: "http://example.com",
  servers: ["http://localhost:18080"],
});

/**
 * @param {string} dialect
 * @param {() => any} permit service-engine's permit()
 */
export const igniteOptions = (dialect, permit) => ({
  metadata: metadata(),
  paginationLimit: PAGINATION_LIMIT,
  resourcePermissions: {
    [rn(dialect, "ro_items")]: permit().read(),
    [rn(dialect, "hidden_items")]: permit().none(),
  },
  redactedFields: {
    [rn(dialect, "users")]: ["secret"],
  },
  resourceSearchMiddleware: {
    // observable rewrite: title=magic searches for p1
    [rn(dialect, "posts")]: (payload) =>
      payload.title === "magic" ? { ...payload, title: "p1" } : payload,
  },
  complexResources: [
    {
      topResourceName: rn(dialect, "i001_post_counts"),
      subResourceName: rn(dialect, "posts"),
      groupBy: ["user_id"],
      calculatedFields: { n: `count(${col(dialect, "id")})` },
    },
    {
      // not users:users — a redacted top resource crashes ignite() (PARITY P-250)
      topResourceName: rn(dialect, "posts"),
      subResourceName: rn(dialect, "posts"),
      calculatedFields: { title: `LOWER(${col(dialect, "title")})` },
    },
    {
      // held back: its subresource is hidden and it has no permission entry
      topResourceName: rn(dialect, "ro_items"),
      subResourceName: rn(dialect, "hidden_items"),
      calculatedFields: {},
    },
  ],
});

/** plain-language description for README / target implementers */
export const describeConfig = () => `
- metadata: ${JSON.stringify(metadata())}
- env: APP_VERSION=0.0.0-parity, TZ=UTC
- knex migrations.tableName: knex_migrations (interpolated into the survey queries)
- paginationLimit: ${PAGINATION_LIMIT}
- resourcePermissions: <prefix>ro_items = read; <prefix>hidden_items = none
- redactedFields: <prefix>users = [secret]
- resourceSearchMiddleware: <prefix>posts: if payload.title == "magic" then payload.title = "p1"
- complexResources:
  1. top <prefix>i001_post_counts, sub <prefix>posts, groupBy [user_id], calculatedFields { n: count(id) }
  2. top <prefix>posts, sub <prefix>posts, calculatedFields { title: LOWER(title) }
  3. top <prefix>ro_items, sub <prefix>hidden_items, calculatedFields {}
  (on Oracle the column names inside calculatedFields are double-quoted)
`;
