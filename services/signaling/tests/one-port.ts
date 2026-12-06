/**
 * `CONTRACT_TARGET=runner|bundle` starts the standalone instances of the
 * contract tests through the PRODUCTION runner instead of
 * `tools/dev-server.mjs`, so the matrix runs against what the VM ships:
 *
 *   runner  `tools/standalone-server.mjs` from source
 *   bundle  `dist/standalone.cjs`, as built (`pnpm build:standalone`)
 *
 * Both serve every surface on ONE port — the signalling port of the
 * instance — where dev-server gives each surface its own port. Entry point:
 * `pnpm test:contract:bundle` (scripts/contract-headless.mjs).
 */
export const TARGET = process.env.CONTRACT_TARGET ?? '';
if (TARGET !== '' && TARGET !== 'runner' && TARGET !== 'bundle') {
  throw new Error(`CONTRACT_TARGET must be "runner" or "bundle", got "${TARGET}"`);
}
export const ONE_PORT = TARGET === 'runner' || TARGET === 'bundle';

/**
 * The production runner itself (what tests/standalone.test.ts is about):
 * the built bundle under `bundle`, otherwise the source.
 */
export function runnerArgs(root: string, port: string): string[] {
  return TARGET === 'bundle'
    ? [`${root}dist/standalone.cjs`, '--port', port]
    : ['--import', 'tsx', `${root}tools/standalone-server.mjs`, '--port', port];
}

/**
 * Node arguments that serve the signalling surface on `port`: dev-server by
 * default, the production runner under a CONTRACT_TARGET. `root` is the
 * service directory as the spawned child sees it ('' when it runs there).
 */
export function standaloneArgs(root: string, port: string): string[] {
  return TARGET === ''
    ? ['--import', 'tsx', `${root}tools/dev-server.mjs`, '--port', port]
    : runnerArgs(root, port);
}

/**
 * The same for a surface dev-server gives a port of its own (`account`,
 * `directory`): under a CONTRACT_TARGET the runner serves it on that port
 * together with every other surface.
 */
export function surfaceArgs(
  root: string,
  surface: 'account' | 'directory',
  port: string,
): string[] {
  return TARGET === ''
    ? [
        '--import',
        'tsx',
        `${root}tools/dev-server.mjs`,
        '--only',
        surface,
        `--${surface}-port`,
        port,
      ]
    : runnerArgs(root, port);
}
