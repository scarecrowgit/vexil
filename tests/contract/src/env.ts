// Where the Vexil under test lives. scripts/e2e.sh sets these; they can also point at any
// running instance (docker compose, a staging host).
export const RUNTIME_URL = (process.env.VEXIL_URL ?? 'http://127.0.0.1:8080').replace(/\/+$/, '');
export const ADMIN_URL = (process.env.VEXIL_ADMIN_URL ?? 'http://127.0.0.1:8081').replace(/\/+$/, '');
/** Bearer token with project-create rights (a service account with org role admin). */
export const ADMIN_TOKEN = process.env.VEXIL_TOKEN ?? '';
/** SDK `api` option: the runtime base path with the trailing slash the SDK expects. */
export const SDK_API = `${RUNTIME_URL}/api/v1/`;
/** Propagation budget from the spec (admin write → every replica). */
export const PROPAGATION_MS = Number(process.env.VEXIL_PROPAGATION_MS ?? 5_000);
