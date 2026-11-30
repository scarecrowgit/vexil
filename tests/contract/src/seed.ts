// Seeds the fixture through the Admin API (bearer token). Returns the env client keys.
import { admin, paths } from './admin.ts';
import { ENVS, FEATURES, IDENTITY_OVERRIDES, SEGMENTS, SEGMENT_OVERRIDES, type SeededFixture } from './fixture.ts';

const { enc } = paths;

export async function seed(project = `ct-${Date.now().toString(36)}`): Promise<SeededFixture> {
  await admin('POST', '/projects', { slug: project, name: `Contract tests ${project}` });
  for (const env of ENVS) {
    await admin('POST', `/projects/${enc(project)}/environments`, { slug: env, name: env });
  }
  for (const f of FEATURES) {
    const initial_states: Record<string, unknown> = {};
    for (const env of ENVS) {
      const s = f.states[env];
      initial_states[env] = f.kind === 'boolean_only' ? { enabled: s.enabled } : { enabled: s.enabled, value: s.value };
    }
    await admin('POST', `/projects/${enc(project)}/features`, {
      name: f.name, description: f.description, value_kind: f.kind, initial_states, comment: 'contract-test seed',
    });
  }
  for (const s of SEGMENTS) {
    await admin('POST', `/projects/${enc(project)}/segments`, { name: s.name, description: 'contract test', rules: s.rules });
  }
  for (const env of ENVS) {
    for (const o of SEGMENT_OVERRIDES) {
      const body: Record<string, unknown> = { enabled: o.enabled, priority: o.priority };
      if ('value' in o) body.value = o.value;
      await admin('PUT',
        `/projects/${enc(project)}/features/${enc(o.feature)}/states/${enc(env)}/segment-overrides/${enc(o.segment)}`,
        body);
    }
  }
  const seededAt = Date.now();
  for (const o of IDENTITY_OVERRIDES) {
    const body: Record<string, unknown> = {
      enabled: o.enabled,
      comment: 'contract test',
      expires_at: new Date(seededAt + o.ttl_s * 1000).toISOString(),
    };
    if ('value' in o) body.value = o.value;
    await admin('PUT',
      `/projects/${enc(project)}/features/${enc(o.feature)}/states/${enc(o.env)}/identity-overrides/${enc(o.identifier)}`,
      body);
  }
  const keys = {} as SeededFixture['keys'];
  for (const env of ENVS) {
    const k = await admin<{ client_key: string }>('GET', `/projects/${enc(project)}/environments/${enc(env)}/keys`);
    keys[env] = k.body.client_key;
  }
  return { project, keys, seededAt };
}

export async function teardown(project: string): Promise<void> {
  try {
    const cur = await admin('GET', `/projects/${enc(project)}`);
    const version = (cur.body as any)?.version ?? cur.etag?.replace(/"/g, '');
    await admin('DELETE', `/projects/${enc(project)}?confirm=${enc(project)}&force=true`, undefined, {
      'If-Match': `"${version}"`,
    });
  } catch (e) {
    console.warn(`teardown of ${project} failed (left in place): ${(e as Error).message}`);
  }
}
