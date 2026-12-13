#!/usr/bin/env bash
# Native Linux server smoke test.
#
# Builds and starts somov-server on Linux, verifies health/readiness/auth, sends
# SIGTERM, and requires an exit code of 0. This must run on Linux; it does not
# fake a Linux or container run on another host.
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
SERVER_BIN="${SERVER_BIN:-$ROOT_DIR/target/debug/somov-server}"
PORT="${SOMOV_SMOKE_PORT:-3900}"
API_KEY="${SOMOV_SMOKE_API_KEY:-smoke-test-key}"
SKIP_BUILD="${SKIP_BUILD:-0}"
BASE_URL="http://127.0.0.1:$PORT"
LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/somov-linux-smoke.XXXXXX")"
PID=""

pass() { printf 'PASS: %s\n' "$*"; }

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
    kill -TERM "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
  fi
  rm -f "$LOG_FILE"
}
trap cleanup EXIT

if [ "$(uname -s)" != "Linux" ]; then
  printf 'BLOCKED: native Linux smoke requires Linux; host is %s. NOT RUN.\n' "$(uname -s)" >&2
  exit 2
fi

command -v curl >/dev/null 2>&1 || fail "curl is required"

if [ "$SKIP_BUILD" != "1" ]; then
  cargo build -p somov-server
fi
[ -x "$SERVER_BIN" ] || fail "server binary not found at $SERVER_BIN"

printf 'Starting %s on %s\n' "$SERVER_BIN" "$BASE_URL"
env -u SOMOV_TOKEN_STORAGE_DIR \
    -u SOMOV_TOKEN_ENCRYPTION_KEY \
    -u SOMOV_TOKEN_ENCRYPTION_KEY_ID \
    -u SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS \
    -u QOBUZ_APP_ID \
    -u QOBUZ_APP_SECRET \
    -u QOBUZ_USER_AUTH_TOKEN \
    -u QOBUZ_USER_ID \
    -u TIDAL_CLIENT_ID \
    -u TIDAL_CLIENT_SECRET \
    SOMOV_BIND="127.0.0.1:$PORT" \
    SOMOV_LOG=info \
    SOMOV_API_KEY="$API_KEY" \
    SOMOV_ALLOW_ANONYMOUS=false \
    "$SERVER_BIN" >"$LOG_FILE" 2>&1 &
PID=$!

healthy=0
for _ in $(seq 1 40); do
  if curl --fail --silent --show-error --max-time 1 "$BASE_URL/health" >/dev/null 2>&1; then
    healthy=1
    break
  fi
  if ! kill -0 "$PID" 2>/dev/null; then
    cat "$LOG_FILE" >&2
    PID=""
    fail "server exited before serving /health"
  fi
  sleep 0.25
done
if [ "$healthy" != "1" ]; then
  cat "$LOG_FILE" >&2
  fail "timed out waiting for /health"
fi
pass "GET /health returns 200"

ready_status="$(curl --silent --output /dev/null --write-out '%{http_code}' "$BASE_URL/ready")"
[ "$ready_status" = "503" ] || fail "expected /ready 503 without providers, got $ready_status"
pass "GET /ready is 503 without configured providers"

unauthorized="$(curl --silent --output /dev/null --write-out '%{http_code}' "$BASE_URL/api/v1/providers")"
[ "$unauthorized" = "401" ] || fail "expected protected route 401 without key, got $unauthorized"
invalid="$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --header "X-API-Key: invalid-smoke-key" "$BASE_URL/api/v1/providers")"
[ "$invalid" = "401" ] || fail "expected protected route 401 with invalid key, got $invalid"
authorized="$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --header "X-API-Key: $API_KEY" "$BASE_URL/api/v1/providers")"
[ "$authorized" = "200" ] || fail "expected protected route 200 with key, got $authorized"
bearer="$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --header "Authorization: Bearer $API_KEY" "$BASE_URL/api/v1/providers")"
[ "$bearer" = "200" ] || fail "expected protected route 200 with Bearer key, got $bearer"
pass "protected route enforces API key and Bearer (401/200)"

if grep -q -F -- "$API_KEY" "$LOG_FILE"; then
  fail "API key leaked into server logs"
fi
pass "server logs do not contain the API key"

kill -TERM "$PID"
set +e
wait "$PID"
status=$?
set -e
PID=""
[ "$status" -eq 0 ] || { cat "$LOG_FILE" >&2; fail "expected graceful shutdown exit 0, got $status"; }
grep -q "shutdown signal received" "$LOG_FILE" || { cat "$LOG_FILE" >&2; fail "shutdown signal was not logged"; }
pass "SIGTERM drains and exits 0"

printf 'Native Linux server smoke test passed\n'
