/**
 * Upstash REST driver, transport side: a store that stops answering is
 * abandoned after the round-trip timeout instead of hanging the caller, and
 * a rejected request surfaces as the HTTP status (the two facts the deploy
 * probe and the 503 `store_unavailable` path rest on). The timeout was
 * added in the 2026-12-06 review of the VM move: Vercel's `maxDuration` used
 * to be the only bound.
 *
 * Run: node --import tsx --test tests/unit/upstash.test.ts
 */
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';

import { UpstashRestStore } from '../../lib/upstash.ts';

// Accepts the request and never answers it.
const stalled = http.createServer(() => {
  /* never respond */
});
// Answers every request with 401, as Upstash does for a bad token.
const rejecting = http.createServer((_req, res) => {
  res.writeHead(401);
  res.end();
});

after(() => {
  for (const server of [stalled, rejecting]) {
    server.closeAllConnections();
    server.close();
  }
});

async function urlOf(server: http.Server): Promise<string> {
  if (!server.listening) {
    await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  }
  const { port } = server.address() as { port: number };
  return `http://127.0.0.1:${port}`;
}

test('a store that never answers is abandoned after the round-trip timeout', async () => {
  const store = new UpstashRestStore(await urlOf(stalled), 'token', 150);
  const started = Date.now();
  await assert.rejects(store.get('sg1:p:device'), (err: unknown) => {
    assert.ok(err instanceof Error);
    return err.name === 'TimeoutError' || err.name === 'AbortError';
  });
  assert.ok(Date.now() - started < 2_000, 'gave up long before any platform bound');
});

test('a rejected request throws with the HTTP status', async () => {
  const store = new UpstashRestStore(await urlOf(rejecting), 'not-a-real-token', 2_000);
  await assert.rejects(store.get('sg1:p:device'), /store pipeline http 401/);
});
