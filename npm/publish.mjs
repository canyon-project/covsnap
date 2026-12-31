import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const manifest = JSON.parse(readFileSync(new URL('./package.json', import.meta.url), 'utf8'));
const [out, ...extra] = process.argv.slice(2);
if (!out || extra.length) throw new Error('Usage: node npm/publish.mjs <npm-tarball-dir>');

const registry = manifest.publishConfig.registry;
const names = [...Object.keys(manifest.optionalDependencies).sort(), manifest.name];
const artifacts = names.map((name) => {
  const path = join(resolve(out), `${name.replace(/^@/, '').replace('/', '-')}-${manifest.version}.tgz`);
  const bytes = readFileSync(path);
  const packed = JSON.parse(execFileSync('tar', ['-xOzf', path, 'package/package.json'], { encoding: 'utf8' }));
  if (packed.name !== name || packed.version !== manifest.version) {
    throw new Error(`Unexpected package name/version inside ${path}`);
  }
  return {
    path,
    spec: `${name}@${manifest.version}`,
    integrity: `sha512-${createHash('sha512').update(bytes).digest('base64')}`,
  };
});

function isPublished({ spec, integrity }) {
  // Query version as well so an existing version with missing integrity can't be mistaken for a 404.
  const view = spawnSync('npm', [
    'view', spec, 'version', 'dist.integrity', '--json', '--prefer-online', `--registry=${registry}`,
    '--fetch-timeout=15000', '--fetch-retry-mintimeout=1000', '--fetch-retry-maxtimeout=5000',
  ], { encoding: 'utf8', timeout: 60_000 });
  let info;
  try { info = JSON.parse(view.stdout); } catch { /* handle invalid or absent output below */ }
  if (!view.error && view.status === 0) {
    if (info?.version !== manifest.version || info?.['dist.integrity'] !== integrity) {
      throw new Error(`${spec} already exists but its registry sha512 integrity does not match the local tarball; refusing to publish`);
    }
    console.log(`${spec} already published with matching integrity; skipping`);
    return true;
  }
  if (!view.error && view.status === 1 && info?.error?.code === 'E404') return false;
  throw new Error(`Could not check ${spec}: ${view.error?.message || view.stderr.trim() || `npm view exited with ${view.status ?? view.signal}`}`);
}

for (const artifact of artifacts) {
  if (!isPublished(artifact)) {
    execFileSync('npm', ['publish', artifact.path, '--ignore-scripts', '--access=public', `--registry=${registry}`], { stdio: 'inherit' });
  }
}
