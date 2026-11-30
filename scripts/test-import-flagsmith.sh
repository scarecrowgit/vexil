#!/usr/bin/env bash
# Integration test of `vexil-import` against a real Flagsmith (docker).
#
# Starts flagsmith/flagsmith:<pinned> + postgres:16 in an isolated network, seeds it through the
# Flagsmith Admin API (scripts/flagsmith-seed.py), runs the ignored tests of vexil-import, then
# removes the containers. Needs: docker, python3, cargo, and a Vexil test Postgres
# (VEXIL_TEST_PG, default postgres://postgres@127.0.0.1:55432/postgres — see docs/dev/crates.md).
#
# Optional: VEXIL_TEST_VEXIL_API=http://127.0.0.1:8080/api/v1/ (a running Vexil runtime on the
# imported test DB) also runs the Flagsmith-vs-Vexil shadow test. KEEP=1 keeps the containers.
set -euo pipefail
cd "$(dirname "$0")/.."

FLAGSMITH_IMAGE="${FLAGSMITH_IMAGE:-flagsmith/flagsmith:2.295.2}"
PG_IMAGE="${PG_IMAGE:-postgres:16-alpine}"
NET=vexil-test-net
FS_PORT="${FS_PORT:-58000}"
DB_PORT="${DB_PORT:-55433}"
WORK="$(mktemp -d)"

cleanup() {
  if [[ "${KEEP:-0}" != 1 ]]; then
    docker rm -f vexil-test-flagsmith vexil-test-fsdb >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

docker rm -f vexil-test-flagsmith vexil-test-fsdb >/dev/null 2>&1 || true
docker network create "$NET" >/dev/null 2>&1 || true
docker run -d --name vexil-test-fsdb --network "$NET" -e POSTGRES_PASSWORD=fs -e POSTGRES_DB=flagsmith \
  -p "127.0.0.1:${DB_PORT}:5432" "$PG_IMAGE" >/dev/null
until docker exec vexil-test-fsdb pg_isready -U postgres >/dev/null 2>&1; do sleep 1; done
docker run -d --name vexil-test-flagsmith --network "$NET" -p "127.0.0.1:${FS_PORT}:8000" \
  -e DATABASE_URL=postgresql://postgres:fs@vexil-test-fsdb:5432/flagsmith \
  -e DJANGO_ALLOWED_HOSTS='*' -e DJANGO_SECRET_KEY=vexil-test-only -e ENVIRONMENT=local \
  -e ALLOW_REGISTRATION_WITHOUT_INVITE=true -e PREVENT_SIGNUP=false -e E2E_TEST_AUTH_TOKEN=vexil-e2e-test \
  "$FLAGSMITH_IMAGE" >/dev/null
echo "waiting for Flagsmith ($FLAGSMITH_IMAGE)…"
for _ in $(seq 1 120); do curl -sf "http://127.0.0.1:${FS_PORT}/health/liveness/" >/dev/null && break; sleep 2; done

SEED_E2E_TOKEN=vexil-e2e-test SEED_SQL_CMD="docker exec -i vexil-test-fsdb psql -U postgres -d flagsmith" \
  python3 scripts/flagsmith-seed.py "http://127.0.0.1:${FS_PORT}/api/v1/" "$WORK/seed.json"

export VEXIL_TEST_FLAGSMITH_DB="postgres://postgres:fs@127.0.0.1:${DB_PORT}/flagsmith"
export VEXIL_TEST_FLAGSMITH_API="http://127.0.0.1:${FS_PORT}/api/v1/"
export VEXIL_TEST_SEED="$WORK/seed.json"
cargo test -p vexil-import --features runtime-shadow --test flagsmith --test shadow_runtime -- --ignored --nocapture --test-threads=1 "$@"
