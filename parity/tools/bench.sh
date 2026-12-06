#!/usr/bin/env bash
# Node vs Rust throughput on the parity reference app (Postgres).
# Requests come from the parity corpus; HTTP load uses oha,
# gRPC load the `grpc_load` example.
#
#   cargo build --release --features oracle --example parity_target --example grpc_load
#   parity/tools/bench.sh [seconds] [concurrency] > results.jsonl
#
# TARGETS="rust" limits the run to one target; TOKIO_WORKER_THREADS=1 runs
# the Rust server on one worker thread (Node serves on one event loop).
#
# Each target runs alone (the other is stopped) against the same freshly
# seeded database; both write their logs to /dev/null.
set -euo pipefail

cd "$(dirname "$0")/../.."
SECONDS_PER_RUN=${1:-10}
CONCURRENCY=${2:-50}
DIALECT=pg
APP=parity-app
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"; kill $(jobs -p) 2>/dev/null || true' EXIT

# name | method | path?query | extra header | body
SCENARIOS=(
  "healthz|GET|/healthz||"
  "openapi|GET|/openapi||"
  "openapi-gzip|GET|/openapi|accept-encoding: gzip|"
  "rest-search|GET|/$APP/service/public_users?%7CorderBy=id||"
  "rest-search-filters|GET|/$APP/service/public_users?score.gt=1&handle.not=bravo&id.in=1,2,3&email.not_null=1&id.range=1,3&handle.like=%25a%25||"
  "rest-read|GET|/$APP/service/public_users/record?id=1||"
  "rest-search-count|GET|/$APP/service/public_users?%7Climit=1&%7CorderBy=id|x-get-count: 1|"
  "rest-complex|GET|/$APP/service/public_i001_post_counts:public_posts?%7CorderBy=user_id||"
  "graphql-search|POST|/$APP/graphql/|content-type: application/json|{\"query\":\"{ SearchPublicUsers(payload: { equal: { handle: \\\"alpha\\\" } }) { data { id handle email } sql } }\"}"
)
GRPC_SCENARIOS=(
  'grpc-search|SearchPublicUsers|{"payload":{"equal":{"handle":"alpha"}}}'
  'grpc-search-all|SearchPublicUsers|{"context":{"orderBy":"id"}}'
)

wait_port() {
  for _ in $(seq 1 2400); do nc -z 127.0.0.1 "$1" 2>/dev/null && return 0; sleep 0.05; done
  echo "port $1 never opened" >&2
  return 1
}

run_target() {
  local target=$1 rest=$2 grpc=$3
  node parity/bin/parity.mjs seed --dialect $DIALECT > /dev/null
  local t0
  t0=$(node -e 'console.log(Date.now())')
  if [ "$target" = node ]; then
    APP_VERSION=0.0.0-parity TZ=UTC node parity/node-app/server.mjs $DIALECT > /dev/null 2>&1 &
  else
    APP_VERSION=0.0.0-parity TZ=UTC ./target/release/examples/parity_target $DIALECT "$rest" "$grpc" > /dev/null 2>&1 &
  fi
  local pid=$!
  wait_port "$rest"
  wait_port "$grpc"
  # startup: launch until both ports accept connections (survey included)
  echo "{\"target\":\"$target\",\"scenario\":\"startup\",\"ms\":$(( $(node -e 'console.log(Date.now())') - t0 ))}"
  echo "{\"target\":\"$target\",\"scenario\":\"rss-idle\",\"mb\":$(( $(ps -o rss= -p "$pid") / 1024 ))}"
  sleep 1
  curl -s "http://127.0.0.1:$rest/proto" > "$WORK/service.proto"

  for scenario in "${SCENARIOS[@]}"; do
    IFS='|' read -r name method path header body <<< "$scenario"
    local args=(-z "${SECONDS_PER_RUN}s" -c "$CONCURRENCY" --no-tui --output-format json -m "$method")
    [ -n "$header" ] && args+=(-H "$header")
    [ -n "$body" ] && args+=(-d "$body")
    # warm-up (JIT, pools, caches), not recorded
    oha -z 2s -c "$CONCURRENCY" --no-tui --output-format json -m "$method" \
      ${header:+-H "$header"} ${body:+-d "$body"} "http://127.0.0.1:$rest$path" > /dev/null
    oha "${args[@]}" "http://127.0.0.1:$rest$path" > "$WORK/out.json"
    node -e '
      const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
      const codes = r.statusCodeDistribution || {};
      console.log(JSON.stringify({
        target: process.argv[2], scenario: process.argv[3],
        rps: r.summary.requestsPerSec,
        p50_ms: r.latencyPercentiles.p50 * 1000,
        p99_ms: r.latencyPercentiles.p99 * 1000,
        success: r.summary.successRate, codes,
      }));' "$WORK/out.json" "$target" "$name"
  done

  for scenario in "${GRPC_SCENARIOS[@]}"; do
    IFS='|' read -r name method request <<< "$scenario"
    ./target/release/examples/grpc_load "127.0.0.1:$grpc" "$WORK/service.proto" "$method" "$request" \
      "$CONCURRENCY" "$SECONDS_PER_RUN" |
      node -e '
        let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
          const r = JSON.parse(s);
          console.log(JSON.stringify({ target: process.argv[1], scenario: process.argv[2], ...r }));
        });' "$target" "$name"
  done

  echo "{\"target\":\"$target\",\"scenario\":\"rss-after-load\",\"mb\":$(( $(ps -o rss= -p "$pid") / 1024 ))}"
  kill "$pid"
  wait "$pid" 2>/dev/null || true
}

for target in ${TARGETS:-node rust}; do
  case $target in
    node) run_target node 18080 15051 ;;
    rust) run_target rust 18081 15052 ;;
  esac
done
