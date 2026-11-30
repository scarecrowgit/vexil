#!/usr/bin/env bash
# Local throwaway Postgres 18 for development and tests (data in .dev/, gitignored).
#
#   scripts/dev-db.sh start     # init on first use, then start on 127.0.0.1:55432 (trust auth)
#   scripts/dev-db.sh stop
#   scripts/dev-db.sh status
#   scripts/dev-db.sh url       # prints postgres://postgres@127.0.0.1:55432/vexil_dev
#   scripts/dev-db.sh psql [args]
#   scripts/dev-db.sh reset     # stop and delete the data directory
#
# Uses Postgres from nixpkgs (built into .dev/pgbin) when available, otherwise the pg_ctl on PATH.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
dev="$root/.dev"
data="$dev/pg"
port="${VEXIL_DEV_PG_PORT:-55432}"
url="postgres://postgres@127.0.0.1:${port}/vexil_dev"

pgbin() {
  if [[ -x "$dev/pgbin/bin/pg_ctl" ]]; then
    readlink -f "$dev/pgbin/bin"
  elif command -v nix >/dev/null; then
    mkdir -p "$dev"
    nix build nixpkgs#postgresql_18 -o "$dev/pgbin" >&2
    readlink -f "$dev/pgbin/bin"
  else
    dirname "$(command -v pg_ctl)"
  fi
}

running() { [[ -f "$data/postmaster.pid" ]] && "$(pgbin)/pg_ctl" -D "$data" status >/dev/null 2>&1; }

cmd="${1:-status}"; shift || true
case "$cmd" in
  start)
    bin="$(pgbin)"
    if [[ ! -d "$data" ]]; then
      mkdir -p "$dev"
      "$bin/initdb" -D "$data" -U postgres --auth=trust -E UTF8 >/dev/null
    fi
    if running; then
      echo "already running on :$port"
    else
      "$bin/pg_ctl" -D "$data" -l "$dev/pg.log" -w start \
        -o "-p $port -k $dev -c listen_addresses=127.0.0.1 -c max_connections=300" >/dev/null
      echo "started on :$port"
    fi
    psql "postgres://postgres@127.0.0.1:${port}/postgres" -XAtqc \
      "SELECT 1 FROM pg_database WHERE datname='vexil_dev'" | grep -q 1 \
      || psql "postgres://postgres@127.0.0.1:${port}/postgres" -Xqc 'CREATE DATABASE vexil_dev'
    echo "$url"
    ;;
  stop)   running && "$(pgbin)/pg_ctl" -D "$data" -m fast stop || echo "not running" ;;
  status) running && echo "running on :$port ($url)" || { echo "not running"; exit 1; } ;;
  url)    echo "$url" ;;
  psql)   exec psql "$url" "$@" ;;
  reset)  running && "$(pgbin)/pg_ctl" -D "$data" -m fast stop || true; rm -rf "$data"; echo "data removed" ;;
  *) echo "usage: $0 start|stop|status|url|psql|reset" >&2; exit 2 ;;
esac
