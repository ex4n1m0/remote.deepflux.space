#!/usr/bin/env node
/**
 * Headless contract-matrix launcher (QA F41): the contract suite without
 * any Vercel dependency — emulator + standalone instances only. Used by
 * `scripts/test.sh` so the merge gate covers the signaling contract without
 * CLI auth or the dev pipeline.
 *
 * Run: node --import tsx scripts/contract-headless.mjs [--target runner|bundle]
 *
 * `--target` starts the standalone instances through the PRODUCTION runner
 * (tests/one-port.ts) and runs the account, directory and standalone suites
 * as well, so the whole matrix is proved against what the VM ships:
 * `runner` = tools/standalone-server.mjs from source, `bundle` =
 * dist/standalone.cjs, built here first.
 */
import { spawnSync } from 'node:child_process';

const args = process.argv.slice(2);
const target = args.length === 2 && args[0] === '--target' ? args[1] : '';
if (args.length > 0 && !target) {
  console.error('usage: contract-headless.mjs [--target runner|bundle]');
  process.exit(2);
}

process.env.CONTRACT_NO_VERCEL = '1';
process.env.CONTRACT_TARGET = target;

if (target === 'bundle') {
  const build = spawnSync(process.execPath, ['scripts/bundle-standalone.mjs'], { stdio: 'inherit' });
  if (build.status !== 0) process.exit(build.status ?? 1);
}

// Without a target: the merge-gate matrix (signaling contract), as before.
// With one, the artifact serves every surface, so every suite runs.
const suites = target ? ['contract', 'account', 'directory', 'standalone'] : ['contract'];
for (const suite of suites) {
  const run = spawnSync(process.execPath, ['--import', 'tsx', '--test', `tests/${suite}.test.ts`], {
    stdio: 'inherit',
  });
  if (run.status !== 0) {
    console.error(`contract-headless: the ${suite} suite failed`);
    process.exit(run.status ?? 1);
  }
}
