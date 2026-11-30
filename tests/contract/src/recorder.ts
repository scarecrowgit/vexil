// A fetch wrapper passed to `flagsmith.init({ fetch })`. It records the wire traffic so tests
// can assert on requests (method, path, headers, body), and can inject delays or failures.

export interface Recorded {
  method: string;
  url: string;
  path: string;
  headers: Record<string, string>;
  body: any;
  status?: number;
}

export interface Recorder {
  fetch: typeof fetch;
  calls: Recorded[];
  /** Delay (ms) applied before the request is sent, per call index or for all calls. */
  delay: (ms: number | ((i: number, r: Recorded) => number)) => void;
  /** Replace the network with a failure (rejects like a refused connection). */
  fail: (on: boolean) => void;
  reset: () => void;
}

export function recorder(): Recorder {
  const calls: Recorded[] = [];
  let delay: number | ((i: number, r: Recorded) => number) = 0;
  let failing = false;
  const wrapped = (async (input: any, init: any = {}) => {
    const url = typeof input === 'string' ? input : input.url;
    const headers: Record<string, string> = {};
    for (const [k, v] of Object.entries(init.headers ?? {})) headers[k.toLowerCase()] = String(v);
    let body: any = init.body;
    try { body = body ? JSON.parse(body) : undefined; } catch { /* raw */ }
    const rec: Recorded = { method: (init.method ?? 'GET').toUpperCase(), url, path: new URL(url).pathname + new URL(url).search, headers, body };
    const i = calls.push(rec) - 1;
    const d = typeof delay === 'function' ? delay(i, rec) : delay;
    if (d > 0) await new Promise((r) => setTimeout(r, d));
    if (failing) throw new TypeError('fetch failed (injected)');
    const res = await fetch(input, init);
    rec.status = res.status;
    return res;
  }) as typeof fetch;
  return {
    fetch: wrapped,
    calls,
    delay: (d) => { delay = d; },
    fail: (on) => { failing = on; },
    reset: () => { calls.length = 0; delay = 0; failing = false; },
  };
}

/** A consumer-style fetch with an AbortController timeout (the consumers use 3 s). */
export function withTimeout(inner: typeof fetch, ms: number): typeof fetch {
  return (async (input: any, init: any = {}) => {
    const ac = new AbortController();
    const t = setTimeout(() => ac.abort(new Error(`timeout after ${ms} ms`)), ms);
    try {
      return await Promise.race([
        inner(input, { ...init, signal: ac.signal }),
        new Promise<never>((_, rej) => ac.signal.addEventListener('abort', () => rej(ac.signal.reason))),
      ]);
    } finally {
      clearTimeout(t);
    }
  }) as typeof fetch;
}
