/**
 * The one-port production runner (`tools/standalone-server.mjs` — the VM
 * target): every Vercel function surface answers on a single listener,
 * routed by whole path segments, with the WebSocket upgrade confined to
 * `/api/signal`. Runs against the REAL service code and the local store
 * emulator; the signaling contract itself is covered by contract.test.ts
 * against the same `lib/` modules — and under CONTRACT_TARGET through this
 * runner too (tests/one-port.ts). `CONTRACT_TARGET=bundle` runs these same
 * tests against `dist/standalone.cjs`, the artifact the VM ships.
 *
 * Every surface shares one process here, so this file also pins what must
 * NOT take that process down: an oversize body, a client that disconnects
 * mid-upload.
 */
import { spawn, spawnSync } from 'node:child_process';
import { connect } from 'node:net';
import http from 'node:http';
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import WebSocket from 'ws';

import { runnerArgs } from './one-port.ts';

const ROOT = new URL('..', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');
const EMU = 38031;
const PORT = 38036;
const BASE = `http://127.0.0.1:${PORT}`;
const STORE = { url: `http://127.0.0.1:${EMU}`, token: 'local-standalone-token' };

type Child = ReturnType<typeof spawnNode>;

const children: Array<{ pid?: number | undefined; proc?: ReturnType<typeof spawn> | undefined }> =
  [];

function spawnNode(args: string[], env: Record<string, string>, label: string) {
  const proc = spawn(process.execPath, args, {
    cwd: ROOT,
    env: { ...process.env, ...env },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let out = '';
  proc.stdout?.on('data', (c) => (out += c));
  proc.stderr?.on('data', (c) => (out += c));
  children.push({ pid: proc.pid, proc });
  return { proc, output: () => `[${label}] ${out}` };
}

function stopAll() {
  for (const c of children) {
    if (c.pid && process.platform === 'win32') {
      spawnSync('taskkill', ['/pid', String(c.pid), '/T', '/F'], { stdio: 'ignore' });
    } else {
      c.proc?.kill('SIGTERM');
    }
  }
}

async function waitUntil<T>(
  f: () => Promise<T | undefined | false>,
  timeoutMs: number,
  what: string,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const last = await f();
    if (last) return last as T;
    await delay(120);
  }
  throw new Error(`timeout waiting for ${what}`);
}

const storeEnv = {
  UPSTASH_REDIS_REST_URL: STORE.url,
  UPSTASH_REDIS_REST_TOKEN: STORE.token,
};
// The bind is pinned here: the runner would otherwise take SIGNALING_HOST /
// SIGNALING_PORT from the inherited environment.
const serviceArgs = [...runnerArgs(ROOT, String(PORT)), '--host', '127.0.0.1'];

let service: Child | undefined;

before(async () => {
  spawnNode([`${ROOT}tools/upstash-emulator.mjs`, '--port', String(EMU)], storeEnv, 'emulator');
  await waitUntil(async () => {
    try {
      const r = await fetch(`${STORE.url}/health`, { signal: AbortSignal.timeout(2000) });
      return r.ok;
    } catch {
      return false;
    }
  }, 8000, 'emulator');

  service = spawnNode(serviceArgs, storeEnv, 'service');
  await waitUntil(async () => {
    try {
      const r = await fetch(`${BASE}/api/health`, { signal: AbortSignal.timeout(2000) });
      return r.ok;
    } catch {
      return false;
    }
  }, 15000, 'standalone service');
});

after(() => {
  stopAll();
});

async function getJson(path: string, init?: RequestInit) {
  const r = await fetch(`${BASE}${path}`, { ...init, signal: AbortSignal.timeout(5000) });
  return { status: r.status, body: (await r.json()) as Record<string, unknown> };
}

test('each surface answers on the one port, routed by path', async () => {
  const health = await getJson('/api/health');
  assert.equal(health.status, 200);
  assert.equal(health.body['ok'], true);
  assert.equal(health.body['service'], 'signaling');
  assert.equal(typeof health.body['protocol_version'], 'number');
  assert.equal(typeof health.body['svc_version'], 'number');
  // The signaling GET answers the same shape plus service_id: its absence
  // is what tells the probe (api/health.ts) apart from the fallback.
  assert.equal('service_id' in health.body, false);

  const signal = await getJson('/api/signal');
  assert.equal(signal.status, 200);
  assert.equal(signal.body['ok'], true);
  assert.equal(signal.body['service'], 'signaling');
  assert.equal(signal.body['service_id'], 'signaling');

  const account = await getJson('/api/account');
  assert.equal(account.status, 200);
  assert.equal(account.body['service'], 'account');

  const directory = await getJson('/api/directory');
  assert.equal(directory.status, 200);
  assert.equal(directory.body['service'], 'directory');

  // The chat drain is Bearer-authenticated: no header, typed 401 from the
  // chat handler (not the signaling one).
  const chat = await getJson('/api/chat?device=0123456789abcdef');
  assert.equal(chat.status, 401);
  assert.deepEqual(chat.body, { ok: false, error: 'unauthorized' });

  // The signaling HTTP fallback is reachable on the same port.
  const send = await getJson('/api/signal', { method: 'POST', body: '{}' });
  assert.equal(send.status, 401);
  assert.deepEqual(send.body, { ok: false, error: 'unauthorized' });
});

test('unknown paths get a typed 404; segments match whole', async () => {
  for (const path of ['/api/nope', '/api/chatx', '/', '/api']) {
    const r = await getJson(path);
    assert.equal(r.status, 404, path);
    assert.deepEqual(r.body, { ok: false, error: 'not_found' }, path);
  }
});

test('WebSocket on /api/signal reaches the signaling service', async () => {
  // Unauthorized by the service's own rules (no device_id, no Bearer): the
  // typed error frame and the 4001 close prove the upgrade was handed to
  // lib/server.ts, not answered by the router.
  const ws = new WebSocket(`${BASE.replace('http:', 'ws:')}/api/signal`);
  const frames: Array<Record<string, unknown>> = [];
  ws.on('message', (data) => frames.push(JSON.parse(String(data)) as Record<string, unknown>));
  const closeCode = await new Promise<number | undefined>((resolve) => {
    ws.on('close', (code) => resolve(code));
    ws.on('error', () => resolve(undefined));
  });
  assert.equal(closeCode, 4001);
  assert.equal(frames.length, 1);
  assert.equal(frames[0]?.['op'], 'error');
  assert.equal(frames[0]?.['error'], 'unauthorized');

  // With a device id and a token the session sits in its hello wait: the
  // socket stays open instead of closing 4001.
  const ws2 = new WebSocket(`${BASE.replace('http:', 'ws:')}/api/signal?device_id=standalone-a`, {
    headers: { authorization: 'Bearer tok-standalone-a' },
  });
  let closed = false;
  const early: string[] = [];
  ws2.on('message', (data) => early.push(String(data)));
  ws2.on('close', () => (closed = true));
  await delay(700);
  assert.equal(closed, false, `session socket closed early: ${early.join(' ')}`);
  ws2.terminate();
});

test('WebSocket upgrade is refused off /api/signal', async () => {
  const status = await new Promise<number | undefined>((resolve) => {
    const ws = new WebSocket(`${BASE.replace('http:', 'ws:')}/api/chat`);
    ws.on('unexpected-response', (_req, res) => {
      resolve(res.statusCode ?? undefined);
      res.resume();
    });
    ws.on('error', () => resolve(undefined));
  });
  assert.equal(status, 404);
});

test('an invalid port is refused, not silently replaced', () => {
  const run = spawnSync(process.execPath, [...runnerArgs(ROOT, 'abc'), '--host', '127.0.0.1'], {
    cwd: ROOT,
    env: { ...process.env, ...storeEnv },
    encoding: 'utf8',
    timeout: 15_000,
  });
  assert.equal(run.status, 2, run.stderr);
  assert.match(run.stderr, /invalid port "abc"/);
});

test('an idle upstream connection outlives the proxy pool', async () => {
  // Caddy keeps idle upstream connections for 2 minutes. A connection it is
  // still holding must not have been closed by the service (Node's default
  // is 5 s): sending on a socket the service is already closing is a 502
  // for the next non-idempotent request.
  const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
  const get = () =>
    new Promise<boolean>((resolve, reject) => {
      const req = http.request(`${BASE}/api/health`, { agent }, (res) => {
        res.resume();
        res.on('end', () => resolve(req.reusedSocket === true));
      });
      req.on('error', reject);
      req.end();
    });
  try {
    assert.equal(await get(), false, 'the first request opens the connection');
    await delay(6_500);
    assert.equal(await get(), true, 'the idle connection was reused');
  } finally {
    agent.destroy();
  }
});

// Found in the 2026-12-06 security review of the VM move: the chat handler
// answered 413 on every chunk past the cap and once more at `end`; the
// second writeHead throws. Inside one Vercel invocation that was one failed
// request — in this single process it took every surface down.
test('an oversize chat body is a typed 413 and the process survives it', async () => {
  const r = await fetch(`${BASE}/api/chat`, {
    method: 'PUT',
    body: Buffer.alloc(2 << 20),
    signal: AbortSignal.timeout(15000),
  });
  assert.equal(r.status, 413);
  assert.deepEqual(await r.json(), { ok: false, error: 'too_large' });
  const health = await getJson('/api/health').catch((e: Error) => {
    assert.fail(`service down after an oversize chat body: ${e.message} ${service?.output()}`);
  });
  assert.equal(health.status, 200);
});

// Every body-reading surface, because they now share one process: a client
// that drops the connection mid-upload must not surface as an unhandled
// 'error' on the request stream.
test('a client that disconnects mid-upload does not take the process down', async () => {
  for (const [method, path] of [
    ['POST', '/api/signal'],
    ['PUT', '/api/chat'],
    ['POST', '/api/account'],
    ['POST', '/api/directory'],
  ]) {
    const socket = connect(PORT, '127.0.0.1');
    socket.write(`${method} ${path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 400\r\n\r\n{"partial":`);
    await delay(150);
    socket.destroy();
    await delay(150);
    const health = await getJson('/api/health').catch((e: Error) => {
      assert.fail(`service down after ${method} ${path} was cut off mid-body: ${e.message} ${service?.output()}`);
    });
    assert.equal(health.status, 200, `${method} ${path}`);
  }
});

// Windows-only skip: `kill()` there terminates the process without
// delivering SIGTERM, so the graceful path can only be observed on Linux
// (the deployment target), where systemd stops the unit with SIGTERM.
test('SIGTERM stops the service, live sockets included', { skip: process.platform === 'win32' }, async () => {
  const proc = service?.proc;
  if (!proc || proc.exitCode !== null) assert.fail('the service is not running');
  // A session sitting in its hello wait: shutdown must not hang on it.
  const ws = new WebSocket(`${BASE.replace('http:', 'ws:')}/api/signal?device_id=standalone-term`, {
    headers: { authorization: 'Bearer tok-standalone-term' },
  });
  await new Promise<void>((resolve, reject) => {
    ws.on('open', () => resolve());
    ws.on('error', reject);
  });
  const exited = new Promise<number | null>((resolve) => proc.once('exit', (code) => resolve(code)));
  proc.kill('SIGTERM');
  const code = await Promise.race([exited, delay(5000).then(() => 'timeout')]);
  assert.equal(code, 0, `service exit on SIGTERM: ${String(code)} ${service?.output()}`);
});
