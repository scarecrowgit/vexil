// Minimal Admin API client for seeding (docs/design/05-admin-api.md). Bearer token only.
import { ADMIN_TOKEN, ADMIN_URL } from './env.ts';

export class AdminError extends Error {
  constructor(public status: number, public body: unknown, what: string) {
    super(`${what} → ${status} ${typeof body === 'string' ? body : JSON.stringify(body)}`);
  }
}

export async function admin<T = any>(
  method: string,
  path: string,
  body?: unknown,
  headers: Record<string, string> = {},
): Promise<{ status: number; body: T; etag: string | null }> {
  if (!ADMIN_TOKEN) throw new Error('VEXIL_TOKEN is not set (see scripts/e2e.sh)');
  const res = await fetch(`${ADMIN_URL}/admin/api/v1${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${ADMIN_TOKEN}`,
      Accept: 'application/json',
      ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
      ...headers,
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  let parsed: unknown = text;
  try { parsed = text ? JSON.parse(text) : null; } catch { /* keep text */ }
  if (res.status >= 400) throw new AdminError(res.status, parsed, `${method} ${path}`);
  return { status: res.status, body: parsed as T, etag: res.headers.get('etag') };
}

const enc = encodeURIComponent;

/** PATCH a feature state with optimistic concurrency (reads the version first). */
export async function setState(
  project: string, feature: string, env: string,
  patch: { enabled?: boolean; value?: unknown; comment?: string },
) {
  const cur = await admin('GET', `/projects/${enc(project)}/features/${enc(feature)}/states/${enc(env)}`);
  const version = (cur.body as any)?.version ?? cur.etag?.replace(/"/g, '');
  return admin('PATCH', `/projects/${enc(project)}/features/${enc(feature)}/states/${enc(env)}`, patch, {
    'If-Match': `"${version}"`,
  });
}

export const paths = { enc };
