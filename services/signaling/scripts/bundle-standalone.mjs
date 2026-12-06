#!/usr/bin/env node
/**
 * Builds the VM bundle: `tools/standalone-server.mjs` plus everything it
 * pulls in (`lib/*.ts`, `api/health.ts`, ws, zod) into ONE CommonJS file,
 * `dist/standalone.cjs`.
 *
 * Unlike `bundle-api.mjs` (one ESM file per Vercel function, packages
 * external because the deployed image resolves node_modules), the VM gets a
 * single self-contained file: nothing to install on the box, and CommonJS
 * keeps `ws`'s optional native requires native. Run it with
 * `node dist/standalone.cjs`.
 *
 * Output is gitignored like the api/*.js bundles: the sources are the truth.
 *
 * The bundle embeds node_modules, so what ships is whatever is installed
 * here (the Vercel path resolved packages on the deploy image instead). The
 * build therefore refuses a tree whose runtime packages differ from
 * pnpm-lock.yaml: `pnpm install --frozen-lockfile` first.
 */
import { build } from 'esbuild';
import { mkdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';

const require = createRequire(import.meta.url);

function installedVersion(name) {
  try {
    return require(`${name}/package.json`).version;
  } catch {
    // A package may hide its package.json behind "exports": walk up from
    // its entry point instead.
    let dir = dirname(require.resolve(name));
    for (;;) {
      try {
        const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
        if (pkg.name === name) return pkg.version;
      } catch {
        /* no package.json here: keep walking */
      }
      const parent = dirname(dir);
      if (parent === dir) throw new Error(`cannot find the installed version of ${name}`);
      dir = parent;
    }
  }
}

const pkg = JSON.parse(readFileSync('package.json', 'utf8'));
const lock = readFileSync('pnpm-lock.yaml', 'utf8');
// The first importer (`.`) is this package; its `dependencies:` block pins
// what the bundle embeds.
const importers = lock.slice(lock.indexOf('importers:'), lock.indexOf('\npackages:'));
for (const name of Object.keys(pkg.dependencies)) {
  const pinned = new RegExp(
    `^\\s{6}'?${name}'?:\\r?\\n\\s+specifier:[^\\n]*\\r?\\n\\s+version:\\s*(\\S+)`,
    'm',
  ).exec(importers)?.[1];
  const installed = installedVersion(name);
  if (!pinned || pinned !== installed) {
    throw new Error(
      `${name}: installed ${installed}, pnpm-lock.yaml pins ${pinned ?? '(not found)'}. `
        + 'The VM bundle embeds node_modules, so it must match the lockfile — '
        + 'run `pnpm install --frozen-lockfile`.',
    );
  }
}

mkdirSync('dist', { recursive: true });

await build({
  entryPoints: ['tools/standalone-server.mjs'],
  outfile: 'dist/standalone.cjs',
  bundle: true,
  platform: 'node',
  format: 'cjs',
  target: 'node22',
  sourcemap: false,
  minify: false,
  logLevel: 'info',
});

console.log('bundled tools/standalone-server.mjs -> dist/standalone.cjs');
