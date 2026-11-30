#!/usr/bin/env bash
# Runs the k6 load test and asserts that the runtime wrote NOTHING to Postgres (spec §11.3, D12.1).
#
#   PGURL=postgres://postgres@127.0.0.1:55432/vexil_dev \
#   VEXIL_URL=http://127.0.0.1:8080 VEXIL_ENV_KEY=<client key> \
#   tests/load/assert-no-writes.sh [k6 args…]
#
# Compares tuple counters (inserts/updates/deletes) of the Vexil database before and after the
# run. `xact_commit` is NOT used: the runtime's 2 s revision poll is a read-only transaction and
# legitimately increments it. Do not use the admin (or let identity overrides expire) during the
# run: those are real writes and would fail the check.
set -euo pipefail

: "${PGURL:?set PGURL to the Vexil database (a superuser or pg_read_all_stats role)}"
here="$(cd "$(dirname "$0")" && pwd)"

snapshot() {
  psql "$PGURL" -XAtq -v ON_ERROR_STOP=1 <<'SQL'
SELECT pg_stat_force_next_flush();
SELECT json_build_object(
  'db_ins', d.tup_inserted, 'db_upd', d.tup_updated, 'db_del', d.tup_deleted,
  'tbl_ins', COALESCE(t.ins, 0), 'tbl_upd', COALESCE(t.upd, 0), 'tbl_del', COALESCE(t.del, 0),
  'xact_commit', d.xact_commit)
FROM pg_stat_database d
CROSS JOIN (SELECT sum(n_tup_ins) ins, sum(n_tup_upd) upd, sum(n_tup_del) del FROM pg_stat_user_tables) t
WHERE d.datname = current_database();
SQL
}

# Stats are flushed asynchronously (≤ ~1 s); wait for quiet before and after.
sleep 2
before="$(snapshot | tail -1)"
echo "before: $before"

if command -v k6 >/dev/null; then
  k6 run "$here/identities.js" "$@"
else
  echo "k6 not found; running it via nix" >&2
  nix shell nixpkgs#k6 -c k6 run "$here/identities.js" "$@"
fi

sleep 3
after="$(snapshot | tail -1)"
echo "after:  $after"

python3 - "$before" "$after" <<'PY'
import json, sys
b, a = json.loads(sys.argv[1]), json.loads(sys.argv[2])
writes = {k: a[k] - b[k] for k in b if k != 'xact_commit' and a[k] != b[k]}
print(f"xact_commit delta (reads, informational): {a['xact_commit'] - b['xact_commit']}")
if writes:
    print(f"FAIL: database writes during the load test: {writes}")
    sys.exit(1)
print("OK: zero inserts/updates/deletes during the load test")
PY
