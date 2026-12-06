#!/usr/bin/env node
/**
 * Production standalone runner: EVERY service surface on ONE listener — the
 * VM deployment target (2026-12-06; docs/reports/hosting-cost-2026-12-06.md).
 *
 * On Vercel each surface is its own function behind the platform's router:
 * `/api/signal`, `/api/health`, `/api/account`, `/api/chat`,
 * `/api/directory`. This runner mounts the SAME servers on one port, so the
 * reverse proxy in front (TLS termination) needs a single upstream:
 *
 *   - health:     `api/health.ts`                   (probe, no store access)
 *   - signaling:  `lib/server.ts`  (HTTP fallback + WS upgrade)
 *   - account:    `lib/account-server.ts` (POST /api/account)
 *   - chat:       `lib/chat-server.ts` (PUT/GET/POST /api/chat)
 *   - directory:  `lib/directory-server.ts` (POST /api/directory)
 *
 * The inner servers are created exactly as the functions create them and
 * never listen: their `request` listeners (and the signaling server's
 * `upgrade` listener) are invoked with this listener's req/res/socket, so no
 * request handling is reimplemented here. Only `/api/signal` (and paths
 * under it) accepts a WebSocket upgrade.
 *
 * Usage:
 *   node --import tsx tools/standalone-server.mjs [--port 38016] [--host 127.0.0.1]
 *   node dist/standalone.cjs     (bundled form for the VM; scripts/bundle-standalone.mjs)
 * Binds loopback by default — it is meant to sit behind a reverse proxy,
 * which sets the `x-forwarded-for` hop closest to the service (Caddy does
 * this from the client address itself; the per-IP rate limits read the last
 * hop).
 * Env: same as the functions (UPSTASH_REDIS_REST_URL/TOKEN or the
 * marketplace KV_REST_API_URL/KV_REST_API_TOKEN, SIGNALING_*), plus
 * SIGNALING_HOST / SIGNALING_PORT for the bind (the flags win).
 */
import http from 'node:http';
import { createSignalingServer } from '../lib/server.ts';
import { createAccountServer } from '../lib/account-server.ts';
import { createChatServer } from '../lib/chat-server.ts';
import { createDirectoryServer } from '../lib/directory-server.ts';
import health from '../api/health.ts';

const args = process.argv.slice(2);

function argValue(name, def) {
  // --name=value form first, then --name value (when the value exists and is
  // not itself a flag). An empty `--name=` counts as not given.
  const eq = args.find((a) => a.startsWith(`--${name}=`));
  if (eq !== undefined) return eq.slice(name.length + 3) || def;
  const i = args.indexOf(`--${name}`);
  if (i === -1) return def;
  const v = args[i + 1];
  return v && !v.startsWith('--') ? v : def;
}

const host = argValue('host', process.env.SIGNALING_HOST || '127.0.0.1');
const portArg = argValue('port', process.env.SIGNALING_PORT || '38016');
const port = Number(portArg);
// An unparsable port would otherwise fall back to an ephemeral one.
if (!/^\d{1,5}$/.test(portArg) || port > 65535) {
  process.stderr.write(`standalone-server: invalid port "${portArg}"\n`);
  process.exit(2);
}

const signaling = createSignalingServer();
const account = createAccountServer();
const chat = createChatServer();
const directory = createDirectoryServer();

// `null` marks the health probe (a plain handler, not a server). A path
// matches on whole segments: `/api/chat` and `/api/chat/…` are the chat
// surface, `/api/chatx` is not.
const surfaces = [
  ['/api/health', null],
  ['/api/signal', signaling.server],
  ['/api/account', account.server],
  ['/api/chat', chat.server],
  ['/api/directory', directory.server],
];

for (const [path, inner] of surfaces) {
  if (inner !== null && inner.listenerCount('request') === 0) {
    throw new Error(`no request listener on the ${path} server`);
  }
}
if (signaling.server.listenerCount('upgrade') === 0) {
  throw new Error('no upgrade listener on the signaling server');
}

function surfaceFor(rawUrl) {
  const pathname = (rawUrl ?? '/').split('?', 1)[0];
  for (const surface of surfaces) {
    const [path] = surface;
    if (pathname === path || pathname.startsWith(`${path}/`)) return surface;
  }
  return null;
}

function notFound(res) {
  const payload = JSON.stringify({ ok: false, error: 'not_found' });
  res.writeHead(404, {
    'content-type': 'application/json',
    'content-length': Buffer.byteLength(payload),
    'cache-control': 'no-store',
  });
  res.end(payload);
}

const server = http.createServer((req, res) => {
  const surface = surfaceFor(req.url);
  if (surface === null) {
    notFound(res);
    return;
  }
  const inner = surface[1];
  if (inner === null) {
    health(req, res);
    return;
  }
  // The inner server's own request handler, on this connection's req/res.
  inner.emit('request', req, res);
});

server.on('upgrade', (req, socket, head) => {
  const surface = surfaceFor(req.url);
  if (surface !== null && surface[1] === signaling.server) {
    signaling.server.emit('upgrade', req, socket, head);
    return;
  }
  socket.end('HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
});

// The only client of this listener is the local reverse proxy, so Node's
// client-facing defaults are wrong in both directions:
//   requestTimeout — how long a half-arrived body may be held in memory
//     (30 s, down from 300 s);
//   keepAliveTimeout — longer than the proxy's idle connection pool (Caddy
//     keeps upstream connections 2 minutes), so the proxy always drops an
//     idle connection before the service does. The other way round, a
//     request can be sent on a socket the service is already closing, and
//     Caddy answers non-idempotent requests with 502.
server.requestTimeout = 30_000;
server.keepAliveTimeout = 125_000;
server.on('error', (err) => {
  process.stderr.write(`standalone-server: cannot listen on ${host}:${port}: ${err.message}\n`);
  process.exit(1);
});

server.listen(port, host, () => {
  process.stdout.write(`signaling standalone server on http://${host}:${port} (every /api/* surface, one port)\n`);
});

function shutdown() {
  server.close();
  // Idle keep-alives; the live WebSocket clients are terminated by
  // signaling.close().
  server.closeIdleConnections();
  const closers = [() => signaling.close(), () => account.close(), () => directory.close()];
  void Promise.allSettled(closers.map((close) => close())).then(() => process.exit(0));
  setTimeout(() => process.exit(0), 2000).unref();
}
process.on('SIGINT', shutdown);
process.on('SIGTERM', shutdown);
