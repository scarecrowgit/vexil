// Contract tests: the real @flagsmith/flagsmith SDK against Vexil (04-runtime-api.md §12.2).
import { inject } from 'vitest';
import { SDKS } from '../src/sdks.ts';
import { recorder, withTimeout } from '../src/recorder.ts';
import { SDK_API, RUNTIME_URL, PROPAGATION_MS } from '../src/env.ts';
import { FEATURES, QA_USER, SHORT_LIVED_USER, SHORT_LIVED_TTL_S, feature, wireValue } from '../src/fixture.ts';
import { setState } from '../src/admin.ts';

const fx = inject('fixture');
const API_PATH = new URL(SDK_API).pathname; // "/api/v1/"

describe.each(SDKS)('@flagsmith/flagsmith $version', (sdk) => {
  let rec: ReturnType<typeof recorder>;
  beforeEach(() => { rec = recorder(); });

  const init = (fs: any, opts: Record<string, unknown> = {}) =>
    fs.init({ environmentID: fx.keys.dev, api: SDK_API, fetch: rec.fetch, ...opts });

  it('C1 init without identity: one GET flags/, every value kind matches', async () => {
    const fs = sdk.create();
    await init(fs);
    expect(rec.calls).toHaveLength(1);
    expect(rec.calls[0]).toMatchObject({ method: 'GET', path: `${API_PATH}flags/` });
    expect(rec.calls[0].headers['x-environment-key']).toBe(fx.keys.dev);
    expect(rec.calls[0].status).toBe(200);
    for (const f of FEATURES) {
      const s = f.states.dev;
      expect(fs.hasFeature(f.name), f.name).toBe(s.enabled);
      expect(fs.getValue(f.name), f.name).toEqual(wireValue(f.kind, s.value));
    }
    expect(fs.getValue('plan_weights', { json: true })).toEqual(feature('plan_weights').states.dev.value);
    expect(typeof fs.getValue('max_items')).toBe('number');
    expect(typeof fs.getValue('legacy_bool')).toBe('boolean');
  });

  it('C2 init with identity + traits: POST identities/, segment override applied, traits echoed', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.prod, identity: 'brand:a', traits: { brand: 'a' } });
    expect(rec.calls).toHaveLength(1);
    expect(rec.calls[0]).toMatchObject({ method: 'POST', path: `${API_PATH}identities/` });
    expect(rec.calls[0].headers['content-type']).toMatch(/application\/json/);
    expect(rec.calls[0].body.identifier).toBe('brand:a');
    expect(rec.calls[0].body.traits).toEqual(expect.arrayContaining([expect.objectContaining({ trait_key: 'brand', trait_value: 'a' })]));
    expect(fs.getValue('brand_banner')).toBe('banner-a');
    expect(fs.hasFeature('kill_switch')).toBe(true); // brand-a segment override; prod default is off
    expect(fs.getAllTraits()).toEqual({ brand: 'a' });
  });

  it('C3 refresh after an identity call is again a POST with the echoed traits (S8)', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.prod, identity: 'brand:a', traits: { brand: 'a' } });
    await fs.getFlags();
    expect(rec.calls).toHaveLength(2);
    expect(rec.calls[1].method).toBe('POST');
    expect(rec.calls[1].body.traits).toEqual(expect.arrayContaining([expect.objectContaining({ trait_key: 'brand', trait_value: 'a' })]));
    expect(fs.getValue('brand_banner')).toBe('banner-a');
  });

  it('C4 identify with an account switch: fresh traits, stale response discarded', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.prod });
    await fs.identify('user:1', { brand: 'a' });
    expect(fs.getValue('brand_banner')).toBe('banner-a');
    await fs.identify('user:2', { brand: 'b' });
    const last = rec.calls.at(-1)!;
    expect(last.body.identifier).toBe('user:2');
    expect(last.body.traits.map((t: any) => t.trait_key)).toEqual(['brand']);
    expect(last.body.traits[0].trait_value).toBe('b');
    expect(fs.getValue('brand_banner')).toBe('banner-b');

    // Overlapping switch: user:3 (brand a) is slow, user:4 (brand b) wins.
    rec.delay((i, r) => (r.body?.identifier === 'user:3' ? 1_500 : 0));
    const slow = fs.identify('user:3', { brand: 'a' }).catch(() => undefined);
    const fast = fs.identify('user:4', { brand: 'b' });
    await Promise.all([slow, fast]);
    expect(fs.getContext().identity.identifier).toBe('user:4');
    expect(fs.getValue('brand_banner')).toBe('banner-b');
  });

  it('C5a serverState hydration: useFlags renders server flags without a fetch', async () => {
    const React = await import('react');
    const { renderToString } = await import('react-dom/server');
    const server = sdk.create();
    await server.init({ environmentID: fx.keys.prod, api: SDK_API, fetch: rec.fetch, identity: 'brand:a', traits: { brand: 'a' } });
    const state = server.getState();
    const serverCalls = rec.calls.length;

    const client = sdk.create();
    const { FlagsmithProvider, useFlags } = sdk.react;
    const Banner = () => {
      const flags = useFlags(['brand_banner', 'kill_switch']);
      return React.createElement('p', null, `${flags.brand_banner.value}|${flags.kill_switch.enabled}`);
    };
    const html = renderToString(
      React.createElement(FlagsmithProvider, { flagsmith: client, serverState: state }, React.createElement(Banner)),
    );
    expect(html).toContain('banner-a|true');
    expect(rec.calls.length).toBe(serverCalls); // no client fetch during hydration
  });

  it('C5b browser init with serverState refreshes against state.api, not options.api (S14)', async () => {
    // SDK behaviour, all 12.x versions: init() sets this.api from options, then setState(state)
    // overwrites it with state.api. So SSR must call getState() on an instance whose `api` is the
    // PUBLIC runtime URL; an internal URL in serverState would leak to browsers.
    const internalApi = SDK_API.replace('127.0.0.1', 'localhost');
    const server = sdk.create();
    await server.init({ environmentID: fx.keys.prod, api: internalApi, fetch: rec.fetch, identity: 'brand:a', traits: { brand: 'a' } });
    const state = server.getState();
    rec.reset();
    const client = sdk.create();
    await client.init({ environmentID: fx.keys.prod, api: SDK_API, fetch: rec.fetch, state });
    expect(rec.calls).toHaveLength(1);
    expect(rec.calls[0].url.startsWith(state.api)).toBe(true);
    expect(client.getValue('brand_banner')).toBe('banner-a');
  });

  it('C6 hasFeature fallback applies only when the flag is absent', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.prod });
    expect(fs.hasFeature('default_on_flag', { fallback: true })).toBe(true);
    expect(fs.hasFeature('new_locales', { fallback: true })).toBe(false); // present, disabled in prod
    expect(fs.hasFeature('no_such_flag', { fallback: true })).toBe(true);

    // Service unreachable: init rejects, the consumer's fallback keeps default-on flags on.
    const down = sdk.create();
    rec.fail(true);
    await expect(init(down, { environmentID: fx.keys.prod })).rejects.toBeTruthy();
    expect(down.hasFeature('default_on_flag', { fallback: true })).toBe(true);
    expect(down.hasFeature('kill_switch')).toBe(false);
  });

  it('C7 timeout fail-soft: a 3 s consumer timeout rejects init, flags read as off', async () => {
    const fs = sdk.create();
    rec.delay(5_000);
    const onError = vi.fn();
    const started = Date.now();
    await expect(
      fs.init({ environmentID: fx.keys.dev, api: SDK_API, fetch: withTimeout(rec.fetch, 3_000), onError }),
    ).rejects.toBeTruthy();
    expect(Date.now() - started).toBeLessThan(4_500);
    expect(onError).toHaveBeenCalled();
    expect(fs.hasFeature('kill_switch')).toBe(false);
    expect(fs.hasFeature('default_on_flag', { fallback: true })).toBe(true);
  }, 15_000);

  it('C8 identity override beats segments; lower segment priority wins', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.prod, identity: QA_USER, traits: { brand: 'a' } });
    expect(fs.getValue('brand_banner')).toBe('qa-banner');
    expect(fs.getValue('checkout_ab')).toBe(100);

    await fs.identify('user:c', { brand: 'c' }); // only has-brand matches
    expect(fs.getValue('brand_banner')).toBe('branded');
    await fs.identify('user:none', { plan: 'free' }); // no brand trait → default
    expect(fs.getValue('brand_banner')).toBe('generic');
  });

  it('C9 identify without traits uses GET identities/ and returns traits: [] (§3.3)', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.prod });
    await fs.identify(QA_USER);
    const last = rec.calls.at(-1)!;
    expect(last.method).toBe('GET');
    expect(last.path).toBe(`${API_PATH}identities/?identifier=${encodeURIComponent(QA_USER)}`);
    expect(fs.getValue('brand_banner')).toBe('qa-banner'); // identity override still applies
    expect(fs.getAllTraits()).toEqual({});
  });

  it('C10 traits without identifier: POST without identifier, generated identifier adopted', async () => {
    const fs = sdk.create();
    await init(fs, { environmentID: fx.keys.dev });
    await fs.setTraits({ brand: 'b' });
    const last = rec.calls.at(-1)!;
    expect(last.method).toBe('POST');
    expect(last.body.identifier ?? null).toBeNull();
    const id = fs.getContext().identity?.identifier;
    expect(typeof id).toBe('string');
    expect(id.length).toBeGreaterThan(0);
    expect(fs.getValue('brand_banner')).toBe('banner-b');
  });

  it('C11 X-Flagsmith-Document-Updated-At parses as a float (S11)', async () => {
    const r = await fetch(`${SDK_API}flags/`, { headers: { 'X-Environment-Key': fx.keys.dev } });
    const h = r.headers.get('x-flagsmith-document-updated-at');
    if (h !== null) expect(Number.isNaN(parseFloat(h))).toBe(false);
    const fs = sdk.create();
    await expect(init(fs)).resolves.toBeUndefined();
  });

  it('C13 rejected requests leave the SDK on defaults', async () => {
    const fs = sdk.create();
    const traits = Object.fromEntries(Array.from({ length: 21 }, (_, i) => [`t${i}`, i]));
    await expect(init(fs, { identity: 'user:many', traits })).rejects.toBeTruthy();
    expect(rec.calls[0].status).toBe(400);
    expect(fs.hasFeature('kill_switch')).toBe(false);

    const bad = sdk.create();
    await expect(init(bad, { environmentID: 'not-a-real-key' })).rejects.toBeTruthy();
    expect(rec.calls.at(-1)!.status).toBe(403);
  });
});

describe('expiry and propagation', () => {
  const create = SDKS.at(-1)!.create;

  it('C8b a short-lived identity override stops applying after expires_at', async () => {
    const fs = create();
    await fs.init({ environmentID: fx.keys.prod, api: SDK_API, identity: SHORT_LIVED_USER, traits: { plan: 'x' } });
    const waitUntil = fx.seededAt + SHORT_LIVED_TTL_S * 1000 + PROPAGATION_MS;
    if (Date.now() < fx.seededAt + SHORT_LIVED_TTL_S * 1000) {
      expect(fs.hasFeature('kill_switch')).toBe(true);
    }
    await new Promise((r) => setTimeout(r, Math.max(0, waitUntil - Date.now())));
    await fs.getFlags();
    expect(fs.hasFeature('kill_switch')).toBe(false);
  }, 30_000);

  it('C14 an admin change reaches the runtime within the propagation budget', async () => {
    const fs = create();
    await fs.init({ environmentID: fx.keys.dev, api: SDK_API });
    expect(fs.getValue('max_items')).toBe(7);
    const waitFor = async (want: number) => {
      const deadline = Date.now() + PROPAGATION_MS;
      let seen: unknown;
      do {
        await fs.getFlags();
        seen = fs.getValue('max_items');
        if (seen === want) break;
        await new Promise((r) => setTimeout(r, 100));
      } while (Date.now() < deadline);
      return seen;
    };
    await setState(fx.project, 'max_items', 'dev', { value: 42, comment: 'contract test C14' });
    try {
      expect(await waitFor(42)).toBe(42);
    } finally {
      // Restore and wait for it to propagate, so later tests see the seeded value.
      await setState(fx.project, 'max_items', 'dev', { value: 7, comment: 'contract test C14 revert' });
      expect(await waitFor(7)).toBe(7);
    }
  });

  it('serves the runtime under the configured base URL', () => {
    expect(SDK_API).toBe(`${RUNTIME_URL}/api/v1/`);
  });
});
