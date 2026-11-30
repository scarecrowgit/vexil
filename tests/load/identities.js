// k6 load test — spec §11.3: 500 rps of POST /api/v1/identities/, p99 < 20 ms, no errors.
//
//   VEXIL_URL=http://127.0.0.1:8080 VEXIL_ENV_KEY=<client key> k6 run tests/load/identities.js
//   RATE=500 DURATION=10m … (defaults below)
//
// k6 measures client-side latency (network included). The acceptance number is the server-side
// p99 from vexil_runtime_request_duration_seconds; run k6 from a host close to the runtime.
import http from 'k6/http';
import { check } from 'k6';

const BASE = (__ENV.VEXIL_URL || 'http://127.0.0.1:8080').replace(/\/+$/, '');
const KEY = __ENV.VEXIL_ENV_KEY;
const RATE = Number(__ENV.RATE || 500);
const DURATION = __ENV.DURATION || '10m';
const USERS = Number(__ENV.USERS || 200000);
const BRANDS = ['a', 'b', 'c'];

if (!KEY) throw new Error('set VEXIL_ENV_KEY to an environment client key');

export const options = {
  discardResponseBodies: false,
  scenarios: {
    identities: {
      executor: 'constant-arrival-rate',
      rate: RATE,
      timeUnit: '1s',
      duration: DURATION,
      preAllocatedVUs: Math.max(50, Math.ceil(RATE / 10)),
      maxVUs: RATE * 2,
    },
  },
  thresholds: {
    'http_req_duration{endpoint:identities}': ['p(99)<20', 'p(95)<10'],
    'http_req_failed{endpoint:identities}': ['rate<0.001'],
    checks: ['rate>0.999'],
  },
};

const params = {
  headers: { 'X-Environment-Key': KEY, 'Content-Type': 'application/json; charset=utf-8' },
  tags: { endpoint: 'identities' },
};

export default function () {
  const id = Math.floor(Math.random() * USERS);
  const body = JSON.stringify({
    identifier: `user:${id}`,
    traits: [
      { trait_key: 'brand', trait_value: BRANDS[id % BRANDS.length] },
      { trait_key: 'plan', trait_value: id % 7 },
    ],
  });
  const res = http.post(`${BASE}/api/v1/identities/`, body, params);
  check(res, {
    'status 200': (r) => r.status === 200,
    'has flags': (r) => r.body && r.body.indexOf('"flags"') !== -1,
  });
}
