#!/usr/bin/env bash
# SoMov container smoke test.
#
# Requires a working Docker CLI. It builds the image, starts a container, and
# verifies liveness/readiness/auth, non-root execution, volume persistence,
# SIGTERM graceful shutdown, and fail-fast configuration.
#
# This script performs real container operations. Do not claim it passed in an
# environment without Docker.
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE="${IMAGE:-somov:smoke}"
CONTAINER="${CONTAINER:-somov-smoke-$$}"
VOLUME="${VOLUME:-somov-smoke-data-$$}"
API_KEY="${SOMOV_SMOKE_API_KEY:-smoke-test-key}"
SKIP_BUILD="${SKIP_BUILD:-0}"

pass() { printf 'PASS: %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

command -v docker >/dev/null 2>&1 || {
  printf 'BLOCKED: docker CLI is not installed; container smoke was NOT RUN.\n' >&2
  exit 2
}

cleanup() {
  docker rm --force "$CONTAINER" >/dev/null 2>&1 || true
  docker rm --force "${CONTAINER}-persist" >/dev/null 2>&1 || true
  docker volume rm "$VOLUME" >/dev/null 2>&1 || true
}
trap cleanup EXIT

if [ "$SKIP_BUILD" != "1" ]; then
  printf 'Building %s from %s\n' "$IMAGE" "$ROOT_DIR"
  docker build --tag "$IMAGE" "$ROOT_DIR"
else
  docker image inspect "$IMAGE" >/dev/null 2>&1 || fail "image $IMAGE not found and SKIP_BUILD=1"
fi

docker volume create "$VOLUME" >/dev/null

printf 'Starting container %s\n' "$CONTAINER"
docker run --detach --name "$CONTAINER" \
  --init \
  --env SOMOV_BIND=0.0.0.0:3000 \
  --env SOMOV_LOG=info \
  --env SOMOV_API_KEY="$API_KEY" \
  --env SOMOV_ALLOW_ANONYMOUS=false \
  --env SOMOV_QOBUZ_ALLOW_EXPERIMENTAL=false \
  --env SOMOV_TIDAL_ALLOW_EXPERIMENTAL=false \
  --env SOMOV_TOKEN_STORAGE_DIR=/data/tokens \
  --volume "$VOLUME:/data" \
  "$IMAGE" >/dev/null

wait_healthy() {
  local healthy=0
  local running
  for _ in $(seq 1 60); do
    if docker exec "$CONTAINER" curl --noproxy '*' --fail --silent --show-error --max-time 2 \
        http://127.0.0.1:3000/health >/dev/null 2>&1; then
      healthy=1
      break
    fi
    running="$(docker inspect --format '{{.State.Running}}' "$CONTAINER" 2>/dev/null || printf false)"
    if [ "$running" != "true" ]; then
      docker logs "$CONTAINER" >&2 || true
      fail "container exited before serving /health"
    fi
    sleep 0.5
  done
  if [ "$healthy" != "1" ]; then
    docker logs "$CONTAINER" >&2 || true
    fail "timed out waiting for /health"
  fi
}

wait_healthy
pass "GET /health returns 200"

healthcheck="$(docker image inspect --format '{{json .Config.Healthcheck}}' "$IMAGE")"
[ "$healthcheck" != "null" ] || fail "image has no HEALTHCHECK"
case "$healthcheck" in
  *"/health"*) ;;
  *) fail "HEALTHCHECK does not target /health" ;;
esac
pass "image HEALTHCHECK is configured for /health"

image_env="$(docker image inspect --format '{{json .Config.Env}}' "$IMAGE")"
for secret in SOMOV_API_KEY SOMOV_TOKEN_ENCRYPTION_KEY QOBUZ_APP_SECRET TIDAL_CLIENT_SECRET; do
  case "$image_env" in
    *"$secret"*) fail "image bakes $secret into its environment" ;;
  esac
done
pass "image environment contains no API, token-encryption, or provider secrets"

docker run --rm --entrypoint sh "$IMAGE" -c \
  'test -x /usr/local/bin/somov-server && test ! -e /build && test ! -e /home/somov/.env' \
  || fail "runtime image contains build artifacts, a .env file, or no server binary"
pass "runtime image has the server binary and no build stage/.env file"

uid="$(docker exec "$CONTAINER" id -u)"
[ "$uid" = "10001" ] || fail "expected uid 10001, got $uid"
pass "container runs as non-root uid 10001"

configured_user="$(docker inspect --format '{{.Config.User}}' "$CONTAINER")"
[ "$configured_user" = "somov" ] || fail "expected Config.User=somov, got $configured_user"
pass "image USER is somov"

ready_status="$(docker exec "$CONTAINER" curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' \
  http://127.0.0.1:3000/ready)"
[ "$ready_status" = "503" ] || fail "expected /ready 503 without providers, got $ready_status"
pass "GET /ready is 503 without configured providers"

unauthorized="$(docker exec "$CONTAINER" curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' \
  http://127.0.0.1:3000/api/v1/providers)"
[ "$unauthorized" = "401" ] || fail "expected protected route 401 without key, got $unauthorized"
invalid="$(docker exec "$CONTAINER" curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' \
  --header "X-API-Key: invalid-smoke-key" http://127.0.0.1:3000/api/v1/providers)"
[ "$invalid" = "401" ] || fail "expected protected route 401 with invalid key, got $invalid"
authorized="$(docker exec "$CONTAINER" curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' \
  --header "X-API-Key: $API_KEY" http://127.0.0.1:3000/api/v1/providers)"
[ "$authorized" = "200" ] || fail "expected protected route 200 with key, got $authorized"
bearer="$(docker exec "$CONTAINER" curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' \
  --header "Authorization: Bearer $API_KEY" http://127.0.0.1:3000/api/v1/providers)"
[ "$bearer" = "200" ] || fail "expected protected route 200 with Bearer key, got $bearer"
pass "protected route enforces API key and Bearer (401/200)"

docker exec "$CONTAINER" sh -c \
  'mkdir -p /data/tokens && printf "persisted\n" > /data/tokens/smoke-marker && chmod 600 /data/tokens/smoke-marker && test "$(stat -c %a /data/tokens/smoke-marker)" = "600"'
pass "/data/tokens is writable by the non-root user with mode 0600"

docker restart --time 40 "$CONTAINER" >/dev/null
wait_healthy
pass "container restarts and becomes healthy"

docker stop --time 40 "$CONTAINER" >/dev/null
exit_code="$(docker inspect --format '{{.State.ExitCode}}' "$CONTAINER")"
[ "$exit_code" = "0" ] || fail "expected graceful shutdown exit code 0, got $exit_code"
shutdown_logs="$(docker logs "$CONTAINER" 2>&1)"
case "$shutdown_logs" in
  *"shutdown signal received"*) ;;
  *) fail "server did not log shutdown signal receipt" ;;
esac
case "$shutdown_logs" in
  *"$API_KEY"*) fail "API key leaked into container logs" ;;
esac
pass "SIGTERM drains, exits 0, and logs no API key"

docker run --rm --name "${CONTAINER}-persist" --entrypoint sh \
  --volume "$VOLUME:/data" "$IMAGE" -c 'test "$(cat /data/tokens/smoke-marker)" = "persisted"'
pass "named volume persists data across container replacement"

set +e
missing_key_output="$(docker run --rm \
  --env SOMOV_BIND=0.0.0.0:3000 \
  --env SOMOV_ALLOW_ANONYMOUS=false \
  "$IMAGE" 2>&1)"
missing_key_status=$?
set -e
[ "$missing_key_status" -eq 1 ] || fail "expected missing API key to exit 1, got $missing_key_status"
case "$missing_key_output" in
  *"public bind requires SOMOV_API_KEY"*) ;;
  *)
    printf '%s\n' "$missing_key_output" >&2
    fail "missing API key error not reported"
    ;;
esac
pass "public bind fails fast without SOMOV_API_KEY"

set +e
missing_encryption_output="$(docker run --rm \
  --env SOMOV_BIND=0.0.0.0:3000 \
  --env SOMOV_API_KEY="$API_KEY" \
  --env QOBUZ_APP_ID=smoke-app \
  --env QOBUZ_APP_SECRET=smoke-secret \
  --env QOBUZ_USER_ID=smoke-user \
  "$IMAGE" 2>&1)"
missing_encryption_status=$?
set -e
[ "$missing_encryption_status" -eq 1 ] \
  || fail "expected missing token encryption key to exit 1, got $missing_encryption_status"
case "$missing_encryption_output" in
  *"token encryption"*|*"Token encryption"*|*"TOKEN_ENCRYPTION"*) ;;
  *)
    printf '%s\n' "$missing_encryption_output" >&2
    fail "missing token encryption key error not reported"
    ;;
esac
pass "provider credentials fail fast without SOMOV_TOKEN_ENCRYPTION_KEY"

printf 'Container smoke test passed for %s\n' "$IMAGE"
