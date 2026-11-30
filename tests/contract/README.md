# SDK contract tests

Runs the real `@flagsmith/flagsmith` 12.2.0, 12.3.0 and 12.4.0 (npm aliases `sdk122`/`sdk123`/`sdk124`) against a running Vexil, per [04-runtime-api.md §12](../../docs/design/04-runtime-api.md).

```bash
scripts/e2e.sh                       # builds vexil, fresh DB, starts it, runs everything
scripts/e2e.sh --no-build -- -t C4   # one case
```

Against an already running instance:

```bash
cd tests/contract && npm ci
VEXIL_URL=http://127.0.0.1:8080 VEXIL_ADMIN_URL=http://127.0.0.1:8081 VEXIL_TOKEN=vx_t_… npx vitest run
```

The global setup seeds a fresh project (`ct-<id>`) through the Admin API with the bearer token, waits until the runtime serves it, and deletes it afterwards (`VEXIL_KEEP_FIXTURE=1` keeps it). The fixture is in `src/fixture.ts`. `tests/sdk.test.ts` drives the SDK (cases C1–C14) through a recording `fetch`; `tests/http.test.ts` checks the wire directly (shapes, ETag/304, limits, CORS, health).

Note on C5b: in every 12.x version `init({ api, state })` lets `state.api` win over `options.api` (`setState` runs after `api` is set). Server-side rendering must therefore produce `serverState` from an instance whose `api` is the public runtime URL.
