#!/usr/bin/env bash
# End to end: build vexil, start it on a fresh database, run the SDK contract tests against it.
#
#   scripts/e2e.sh               # build + run everything
#   scripts/e2e.sh --no-build    # use an existing binary ($VEXIL_BIN, default target/debug/vexil)
#   scripts/e2e.sh -- -t C4      # pass extra args to vitest after --
#
# Env:
#   VEXIL_BIN                  binary to run (default target/debug/vexil)
#   VEXIL_TEST_DATABASE_URL    a Postgres server URL with CREATE DATABASE rights; default: the local
#                              dev Postgres from scripts/dev-db.sh (started if needed)
#   VEXIL_TOKEN                skip token creation and use this admin bearer token
#   KEEP=1                     keep the database and the server log after the run
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export PATH="$HOME/.nix-profile/bin:$HOME/.cargo/bin:$PATH"

build=1
vitest_args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-build) build=0 ;;
    --) shift; vitest_args=("$@"); break ;;
    *) echo "unknown arg $1" >&2; exit 2 ;;
  esac
  shift
done

bin="${VEXIL_BIN:-target/debug/vexil}"
if [[ $build == 1 ]]; then
  cargo build -p vexil
fi
[[ -x "$bin" ]] || { echo "binary not found: $bin" >&2; exit 1; }

# ---- database --------------------------------------------------------------------
server_url="${VEXIL_TEST_DATABASE_URL:-}"
if [[ -z "$server_url" ]]; then
  scripts/dev-db.sh start >/dev/null
  server_url="$(scripts/dev-db.sh url)"
fi
db="vexil_e2e_$(date +%s)_$RANDOM"
base="${server_url%/*}"
query="" ; [[ "$server_url" == *\?* ]] && query="?${server_url#*\?}"
db_url="${base}/${db}${query}"
psql "$server_url" -Xqc "CREATE DATABASE $db"

workdir="$(mktemp -d "${TMPDIR:-/tmp}/vexil-e2e.XXXXXX")"
log="$workdir/vexil.log"
pid=""
cleanup() {
  local code=$?
  [[ -n "$pid" ]] && kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true
  if [[ "${KEEP:-0}" == 1 ]]; then
    echo "kept database $db and log $log"
  else
    psql "$server_url" -Xqc "DROP DATABASE IF EXISTS $db WITH (FORCE)" || true
    [[ $code -ne 0 ]] && { echo "---- vexil log (tail) ----"; tail -n 80 "$log" 2>/dev/null || true; }
    rm -rf "$workdir"
  fi
  exit $code
}
trap cleanup EXIT INT TERM

free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'; }
rt_port="$(free_port)"; ad_port="$(free_port)"; me_port="$(free_port)"

export VEXIL_DATABASE_URL="$db_url"
export VEXIL_RUNTIME_DATABASE_URL="$db_url"
export VEXIL_RUNTIME_LISTEN="127.0.0.1:$rt_port"
export VEXIL_ADMIN_LISTEN="127.0.0.1:$ad_port"
export VEXIL_METRICS_LISTEN="127.0.0.1:$me_port"
export VEXIL_PUBLIC_ADMIN_URL="http://127.0.0.1:$ad_port"
export VEXIL_SECRET_KEY="e2e-only-secret-key-0123456789abcdef0123456789"
export VEXIL_LOG_FORMAT="${VEXIL_LOG_FORMAT:-pretty}"
export VEXIL_SNAPSHOT_POLL_INTERVAL="${VEXIL_SNAPSHOT_POLL_INTERVAL:-1s}"

# ---- migrate + token ---------------------------------------------------------------
"$bin" migrate
if [[ -z "${VEXIL_TOKEN:-}" ]]; then
  out="$("$bin" token create-service --name contract-tests --max-role admin)"
  VEXIL_TOKEN="$(grep -oE 'vx_t_[A-Za-z0-9]+' <<<"$out" | tail -1)"
  [[ -n "$VEXIL_TOKEN" ]] || { echo "could not parse a token from: $out" >&2; exit 1; }
fi
export VEXIL_TOKEN

# ---- serve ---------------------------------------------------------------------------
"$bin" serve --mode all >"$log" 2>&1 &
pid=$!
for _ in $(seq 1 150); do
  curl -fsS "http://127.0.0.1:$rt_port/ready" >/dev/null 2>&1 && break
  kill -0 "$pid" 2>/dev/null || { echo "vexil exited early" >&2; exit 1; }
  sleep 0.2
done
curl -fsS "http://127.0.0.1:$rt_port/ready" >/dev/null || { echo "vexil not ready" >&2; exit 1; }
echo "vexil up: runtime :$rt_port, admin :$ad_port, metrics :$me_port (db $db)"

# ---- contract tests --------------------------------------------------------------------
cd tests/contract
[[ -d node_modules ]] || npm ci --no-audit --no-fund
VEXIL_URL="http://127.0.0.1:$rt_port" VEXIL_ADMIN_URL="http://127.0.0.1:$ad_port" \
  npx vitest run "${vitest_args[@]}"
