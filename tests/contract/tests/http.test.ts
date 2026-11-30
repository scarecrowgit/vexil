// Wire-level checks of the runtime API (04-runtime-api.md §1–§7, §11), independent of the SDK.
import { inject } from 'vitest';
import { RUNTIME_URL, SDK_API } from '../src/env.ts';
import { FEATURES, wireValue } from '../src/fixture.ts';

const fx = inject('fixture');
const key = () => ({ 'X-Environment-Key': fx.keys.dev });
const post = (path: string, body: unknown, headers: Record<string, string> = {}) =>
  fetch(`${SDK_API}${path}`, {
    method: 'POST',
    headers: { ...key(), 'Content-Type': 'application/json; charset=utf-8', ...headers },
    body: typeof body === 'string' ? body : JSON.stringify(body),
  });

describe('GET /api/v1/flags/', () => {
  it('returns the Flagsmith flag array for every feature', async () => {
    const r = await fetch(`${SDK_API}flags/`, { headers: key() });
    expect(r.status).toBe(200);
    expect(r.headers.get('content-type')).toMatch(/application\/json/);
    const flags = (await r.json()) as any[];
    expect(flags.map((f) => f.feature.name).sort()).toEqual(FEATURES.map((f) => f.name).sort());
    for (const flag of flags) {
      expect(flag).toMatchObject({
        feature: { id: expect.any(Number), name: expect.any(String), type: 'STANDARD' },
        enabled: expect.any(Boolean),
      });
      const def = FEATURES.find((f) => f.name === flag.feature.name)!;
      expect(flag.feature_state_value, def.name).toEqual(wireValue(def.kind, def.states.dev.value));
    }
  });

  it('serves the route without the trailing slash too', async () => {
    const r = await fetch(`${RUNTIME_URL}/api/v1/flags`, { headers: key(), redirect: 'manual' });
    expect(r.status).toBe(200);
  });

  it('sends an ETag and answers If-None-Match with 304', async () => {
    const r1 = await fetch(`${SDK_API}flags/`, { headers: key() });
    const etag = r1.headers.get('etag');
    expect(etag).toBeTruthy();
    const r2 = await fetch(`${SDK_API}flags/`, { headers: { ...key(), 'If-None-Match': etag! } });
    expect(r2.status).toBe(304);
  });

  it('rejects a missing or unknown key with 403 and a DRF-style body', async () => {
    for (const headers of [{}, { 'X-Environment-Key': 'definitely-not-a-key' }] as Record<string, string>[]) {
      const r = await fetch(`${SDK_API}flags/`, { headers });
      expect(r.status).toBe(403);
      expect(await r.json()).toHaveProperty('detail');
    }
  });
});

describe('/api/v1/identities/', () => {
  it('POST evaluates with request traits and echoes them', async () => {
    const r = await post('identities/', {
      identifier: 'user:42',
      traits: [
        { trait_key: 'brand', trait_value: 'a' },
        { trait_key: 'plan', trait_value: 3, transient: true },
      ],
    });
    expect(r.status).toBe(200);
    expect(r.headers.get('cache-control') ?? '').toMatch(/no-store/);
    const body = (await r.json()) as any;
    expect(body.identifier).toBe('user:42');
    expect(body.traits).toEqual([
      { trait_key: 'brand', trait_value: 'a' },
      { trait_key: 'plan', trait_value: 3, transient: true },
    ]);
    const banner = body.flags.find((f: any) => f.feature.name === 'brand_banner');
    expect(banner.feature_state_value).toBe('banner-a');
  });

  it('POST without identifier gets a generated one', async () => {
    const body = (await (await post('identities/', { traits: [{ trait_key: 'brand', trait_value: 'b' }] })).json()) as any;
    expect(typeof body.identifier).toBe('string');
    expect(body.identifier.length).toBeGreaterThan(0);
  });

  it('GET evaluates with no traits', async () => {
    const r = await fetch(`${SDK_API}identities/?identifier=${encodeURIComponent('user:7')}`, { headers: key() });
    expect(r.status).toBe(200);
    const body = (await r.json()) as any;
    expect(body).toMatchObject({ identifier: 'user:7', traits: [] });
    expect(body.flags.find((f: any) => f.feature.name === 'brand_banner').feature_state_value).toBe('generic');
  });

  it('GET without identifier → 400', async () => {
    expect((await fetch(`${SDK_API}identities/`, { headers: key() })).status).toBe(400);
  });

  it('enforces the input limits (§3.4)', async () => {
    expect((await post('identities/', { identifier: 'x'.repeat(201), traits: [] })).status).toBe(400);
    const many = Array.from({ length: 21 }, (_, i) => ({ trait_key: `t${i}`, trait_value: i }));
    expect((await post('identities/', { identifier: 'user:1', traits: many })).status).toBe(400);
    expect((await post('identities/', { identifier: 'user:1', traits: [{ trait_key: 'k'.repeat(65), trait_value: 1 }] })).status).toBe(400);
    expect((await post('identities/', { identifier: 'user:1', traits: [{ trait_key: 'k', trait_value: 'v'.repeat(1025) }] })).status).toBe(400);
    expect((await post('identities/', { identifier: 'user:1', traits: [{ trait_key: 'k', trait_value: { a: 1 } }] })).status).toBe(400);
    const big = JSON.stringify({ identifier: 'user:1', traits: [], pad: 'p'.repeat(17 * 1024) });
    expect((await post('identities/', big)).status).toBe(413);
    expect((await post('identities/', '{not json')).status).toBe(400);
  });
});

describe('CORS (§6)', () => {
  const origin = 'https://site.example.com';

  it('answers the SDK preflight', async () => {
    const r = await fetch(`${SDK_API}identities/`, {
      method: 'OPTIONS',
      headers: {
        Origin: origin,
        'Access-Control-Request-Method': 'POST',
        'Access-Control-Request-Headers': 'x-environment-key,content-type,flagsmith-sdk-user-agent,flagsmith-application-name,flagsmith-application-version',
      },
    });
    expect([200, 204]).toContain(r.status);
    const allowOrigin = r.headers.get('access-control-allow-origin');
    expect([origin, '*']).toContain(allowOrigin);
    const allowHeaders = (r.headers.get('access-control-allow-headers') ?? '').toLowerCase();
    for (const h of ['x-environment-key', 'content-type', 'flagsmith-sdk-user-agent', 'flagsmith-application-name', 'flagsmith-application-version']) {
      expect(allowHeaders === '*' || allowHeaders.includes(h), h).toBe(true);
    }
    expect((r.headers.get('access-control-allow-methods') ?? '').toUpperCase()).toMatch(/POST/);
    expect(r.headers.get('access-control-allow-credentials')).toBeNull();
    expect(Number(r.headers.get('access-control-max-age') ?? 0)).toBeGreaterThan(0);
  });

  it('adds CORS headers to the actual request and exposes ETag', async () => {
    const r = await fetch(`${SDK_API}flags/`, { headers: { ...key(), Origin: origin } });
    expect([origin, '*']).toContain(r.headers.get('access-control-allow-origin'));
    expect((r.headers.get('access-control-expose-headers') ?? '').toLowerCase()).toMatch(/etag/);
  });
});

describe('other endpoints', () => {
  it('accepts SDK analytics', async () => {
    const r = await post('analytics/flags/', { kill_switch: 3 });
    expect(r.status).toBeLessThan(300);
  });

  it('health and readiness', async () => {
    expect((await fetch(`${RUNTIME_URL}/health`)).status).toBe(200);
    const ready = await fetch(`${RUNTIME_URL}/ready`);
    expect(ready.status).toBe(200);
    expect(await ready.json()).toMatchObject({ status: 'ready' });
  });
});
