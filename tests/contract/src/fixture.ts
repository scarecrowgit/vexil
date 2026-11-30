// The contract-test fixture: one project, two environments, every value kind, brand segments
// with priorities, and identity overrides (one of them short-lived). Generic names only (D11).
//
// Expected SDK-visible values are derived from this table in the tests, so changing the
// fixture keeps the tests consistent.

export type Kind = 'boolean_only' | 'bool' | 'int' | 'percent' | 'string' | 'json';

export interface FeatureDef {
  name: string;
  kind: Kind;
  description: string;
  /** Environment defaults. */
  states: Record<'dev' | 'prod', { enabled: boolean; value?: unknown }>;
}

export const ENVS = ['dev', 'prod'] as const;

export const FEATURES: FeatureDef[] = [
  { name: 'kill_switch', kind: 'boolean_only', description: 'Plain on/off',
    states: { dev: { enabled: true }, prod: { enabled: false } } },
  { name: 'default_on_flag', kind: 'boolean_only', description: 'Read with hasFeature(…, {fallback:true})',
    states: { dev: { enabled: true }, prod: { enabled: true } } },
  { name: 'checkout_ab', kind: 'percent', description: 'A/B percent, bucketing happens in the consumer',
    states: { dev: { enabled: true, value: 50 }, prod: { enabled: true, value: 20 } } },
  { name: 'max_items', kind: 'int', description: 'Integer config',
    states: { dev: { enabled: true, value: 7 }, prod: { enabled: true, value: 3 } } },
  { name: 'promo_video_url', kind: 'string', description: 'String config',
    states: { dev: { enabled: true, value: 'https://cdn.example.com/a.mp4' },
              prod: { enabled: true, value: 'https://cdn.example.com/b.mp4' } } },
  { name: 'new_locales', kind: 'string', description: 'Comma-separated list',
    states: { dev: { enabled: true, value: 'de,fr,es' }, prod: { enabled: false, value: 'de' } } },
  { name: 'plan_weights', kind: 'json', description: 'A/B weights object',
    states: { dev: { enabled: true, value: { year_1: 0, month_1: 0, month_3: 100 } },
              prod: { enabled: true, value: { year_1: 10, month_1: 40, month_3: 50 } } } },
  { name: 'legacy_bool', kind: 'bool', description: 'Imported boolean value',
    states: { dev: { enabled: true, value: true }, prod: { enabled: true, value: false } } },
  { name: 'brand_banner', kind: 'string', description: 'Segment overrides with priorities',
    states: { dev: { enabled: true, value: 'generic' }, prod: { enabled: true, value: 'generic' } } },
];

const cond = (trait: string, operator: string, value?: string) =>
  value === undefined ? { trait, operator } : { trait, operator, value };

export const SEGMENTS = [
  { name: 'brand-a', rules: { type: 'ALL', rules: [{ type: 'ANY', conditions: [cond('brand', 'EQUAL', 'a')] }] } },
  { name: 'brand-b', rules: { type: 'ALL', rules: [{ type: 'ANY', conditions: [cond('brand', 'EQUAL', 'b')] }] } },
  { name: 'has-brand', rules: { type: 'ALL', rules: [{ type: 'ALL', conditions: [cond('brand', 'IS_SET')] }] } },
];

/** brand_banner overrides, in both environments. Lower priority wins. */
export const SEGMENT_OVERRIDES = [
  { feature: 'brand_banner', segment: 'brand-a', priority: 1, enabled: true, value: 'banner-a' },
  { feature: 'brand_banner', segment: 'brand-b', priority: 2, enabled: true, value: 'banner-b' },
  { feature: 'brand_banner', segment: 'has-brand', priority: 3, enabled: true, value: 'branded' },
  // brand-a users also get kill_switch on in prod.
  { feature: 'kill_switch', segment: 'brand-a', priority: 1, enabled: true },
];

export const QA_USER = 'user:qa';
export const SHORT_LIVED_USER = 'user:short';
/** Seconds the short-lived override lives; the C8 test waits for it to expire. */
export const SHORT_LIVED_TTL_S = 8;

export const IDENTITY_OVERRIDES = [
  // QA forces the identity into group B in prod, beating the brand-a segment override.
  { env: 'prod', identifier: QA_USER, feature: 'brand_banner', enabled: true, value: 'qa-banner', ttl_s: 3600 },
  { env: 'prod', identifier: QA_USER, feature: 'checkout_ab', enabled: true, value: 100, ttl_s: 3600 },
  { env: 'prod', identifier: SHORT_LIVED_USER, feature: 'kill_switch', enabled: true, ttl_s: SHORT_LIVED_TTL_S },
];

/** What the provided fixture looks like at test time (written by global-setup). */
export interface SeededFixture {
  project: string;
  keys: Record<'dev' | 'prod', string>;
  seededAt: number;
}

/** The Flagsmith wire value the SDK should see (D8). */
export function wireValue(kind: Kind, value: unknown): unknown {
  if (kind === 'boolean_only' || value === undefined) return null;
  if (kind === 'json') return JSON.stringify(value);
  return value;
}

export function feature(name: string): FeatureDef {
  const f = FEATURES.find((x) => x.name === name);
  if (!f) throw new Error(`unknown fixture feature ${name}`);
  return f;
}
