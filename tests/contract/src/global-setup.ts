// Vitest global setup: wait for Vexil, seed the fixture, wait until the runtime serves it.
import type { TestProject } from 'vitest/node';
import { RUNTIME_URL, PROPAGATION_MS } from './env.ts';
import { seed, teardown } from './seed.ts';
import type { SeededFixture } from './fixture.ts';

declare module 'vitest' {
  export interface ProvidedContext { fixture: SeededFixture }
}

async function waitFor(what: string, fn: () => Promise<boolean>, timeoutMs: number) {
  const until = Date.now() + timeoutMs;
  let last: unknown;
  while (Date.now() < until) {
    try { if (await fn()) return; } catch (e) { last = e; }
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(`timed out waiting for ${what}${last ? `: ${(last as Error).message}` : ''}`);
}

let seeded: SeededFixture | undefined;

export async function setup(project: TestProject) {
  await waitFor(`${RUNTIME_URL}/ready`, async () => (await fetch(`${RUNTIME_URL}/ready`)).ok, 60_000);
  seeded = await seed();
  // The runtime picks the new environments up via LISTEN/NOTIFY (≤ 5 s).
  for (const key of Object.values(seeded.keys)) {
    await waitFor('runtime to serve the seeded environment', async () => {
      const r = await fetch(`${RUNTIME_URL}/api/v1/flags/`, { headers: { 'X-Environment-Key': key } });
      if (!r.ok) return false;
      const flags = (await r.json()) as unknown[];
      return flags.length > 0;
    }, PROPAGATION_MS + 5_000);
  }
  project.provide('fixture', seeded);
}

export async function teardownGlobal() {
  if (seeded && !process.env.VEXIL_KEEP_FIXTURE) await teardown(seeded.project);
}
export { teardownGlobal as teardown };
