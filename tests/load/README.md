# Load tests

Acceptance (spec §11.3): 500 rps of `POST /api/v1/identities/`, server-side p99 < 20 ms, zero database writes.

```bash
# k6 thresholds + the zero-writes check (tuple counters of the Vexil database)
PGURL=postgres://postgres@127.0.0.1:55432/vexil_dev \
VEXIL_URL=http://127.0.0.1:8080 VEXIL_ENV_KEY=<client key> \
tests/load/assert-no-writes.sh

# shorter smoke run
RATE=200 DURATION=30s VEXIL_URL=… VEXIL_ENV_KEY=… k6 run tests/load/identities.js
```

To measure the 2 vCPU target, pin the runtime: `taskset -c 0,1 vexil serve --mode runtime`, or `--cpus 2` in Docker, and run k6 on other cores or another host. The server-side p99 is `histogram_quantile(0.99, rate(vexil_runtime_request_duration_seconds_bucket[1m]))` on `:9090/metrics`.

`xact_commit` is printed but not asserted: the runtime's safety-net revision poll is a read-only transaction every 2 s.
