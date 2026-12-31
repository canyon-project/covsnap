import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const [main, platform, ...extra] = process.argv.slice(2);
if (!main || !platform || extra.length) {
  throw new Error('Usage: node npm/smoke.mjs <main-tarball> <native-platform-tarball>');
}

const { version } = JSON.parse(readFileSync(new URL('./package.json', import.meta.url), 'utf8'));
const cwd = mkdtempSync(join(tmpdir(), 'covsnap-smoke-'));
try {
  execFileSync('npm', [
    'install', '--offline', '--ignore-scripts', '--no-audit', '--no-fund', '--no-package-lock',
    '--include=optional', resolve(platform), resolve(main),
  ], { cwd, stdio: 'inherit' });

  const cli = join(cwd, 'node_modules', '.bin', 'covsnap');
  const call = (...args) => execFileSync(cli, args, { cwd, encoding: 'utf8', timeout: 5000 });
  assert.equal(call('--version').trim(), `covsnap ${version}`);
  assert.match(call('serve', '--help'), /Usage: covsnap serve/);
  assert.match(call('take', '--help'), /Usage: covsnap take/);

  const invalid = spawnSync(cli, ['--not-a-covsnap-option'], { cwd, encoding: 'utf8', timeout: 5000 });
  assert.equal(invalid.status, 2, invalid.error?.message ?? invalid.stderr);
  assert.match(invalid.stderr, /--not-a-covsnap-option/);

  const child = spawn(cli, ['serve', '--listen', '127.0.0.1:0', '--control-listen', '127.0.0.1:0'], {
    cwd,
    stdio: ['ignore', 'ignore', 'pipe'],
    detached: true,
  });
  let stderr = '';
  const exited = once(child, 'close');
  const ready = new Promise((resolveReady) => {
    child.stderr.setEncoding('utf8').on('data', (chunk) => {
      stderr += chunk;
      const origin = stderr.match(/control=(http:\/\/127\.0\.0\.1:\d+)\r?\n/)?.[1];
      if (origin) resolveReady(origin);
    });
  });
  const timeout = setTimeout(() => {
    if (child.pid) {
      try { process.kill(-child.pid, 'SIGKILL'); } catch (error) { if (error.code !== 'ESRCH') throw error; }
    }
  }, 10_000);
  try {
    const origin = await Promise.race([ready, exited.then(() => undefined)]);
    assert.ok(origin, `covsnap serve did not start: ${stderr}`);
    const response = await fetch(`${origin}/healthz`, { signal: AbortSignal.timeout(3000) });
    assert.equal(response.status, 204);
    // Target the launcher PID rather than the process group to check signal forwarding.
    assert.ok(child.kill('SIGTERM'));
    assert.deepEqual(await exited, [0, null], stderr);
  } finally {
    clearTimeout(timeout);
    if (child.exitCode === null && child.signalCode === null && child.pid) {
      try { process.kill(-child.pid, 'SIGKILL'); } catch (error) { if (error.code !== 'ESRCH') throw error; }
    }
    await exited;
  }
  console.log(`Installed covsnap ${version}: version, help, exit status, and graceful SIGTERM verified`);
} finally {
  rmSync(cwd, { recursive: true, force: true });
}
