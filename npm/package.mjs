import { execFileSync } from 'node:child_process';
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const npmDir = fileURLToPath(new URL('.', import.meta.url));
const root = resolve(npmDir, '..');
const manifest = JSON.parse(readFileSync(join(npmDir, 'package.json'), 'utf8'));
const platforms = [
  { target: 'aarch64-apple-darwin', runner: 'macos-15', os: 'darwin', cpu: 'arm64' },
  { target: 'x86_64-apple-darwin', runner: 'macos-15-intel', os: 'darwin', cpu: 'x64' },
  { target: 'aarch64-unknown-linux-gnu', runner: 'ubuntu-22.04-arm', os: 'linux', cpu: 'arm64', libc: 'glibc' },
  { target: 'x86_64-unknown-linux-gnu', runner: 'ubuntu-22.04', os: 'linux', cpu: 'x64', libc: 'glibc' },
];

const platformName = ({ os, cpu }) => `${manifest.name}-${os}-${cpu}`;

function validateNpm() {
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(manifest.version)) {
    throw new Error(`Expected a stable npm version (X.Y.Z), got ${manifest.version}`);
  }
  const actual = Object.entries(manifest.optionalDependencies ?? {}).sort();
  const expected = platforms.map((platform) => [platformName(platform), manifest.version]).sort();
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error('npm optionalDependencies must list exactly the supported platform packages at the main version');
  }
}

function validateRelease(tag) {
  const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--no-deps', '--format-version', '1'], {
    cwd: root,
    encoding: 'utf8',
  }));
  const crate = metadata.packages.find((pkg) => pkg.name === 'covsnap');
  if (crate?.version !== manifest.version) {
    throw new Error(`Cargo version ${crate?.version ?? '(missing)'} does not match npm version ${manifest.version}`);
  }
  const expected = `v${manifest.version}`;
  if (tag !== undefined && tag !== expected) {
    throw new Error(`Expected release tag ${expected}, got ${tag}`);
  }
  console.log(JSON.stringify(platforms.map(({ target, runner }) => ({ target, runner }))));
}

function pack(out, platform, binary) {
  const destination = resolve(out);
  mkdirSync(destination, { recursive: true });
  const staging = mkdtempSync(join(tmpdir(), 'covsnap-pack-'));
  try {
    const binDir = join(staging, 'bin');
    mkdirSync(binDir);
    copyFileSync(join(root, 'LICENSE'), join(staging, 'LICENSE'));

    let stagedManifest = manifest;
    if (platform) {
      const native = join(binDir, 'covsnap');
      copyFileSync(resolve(binary), native);
      chmodSync(native, 0o755);
      stagedManifest = {
        name: platformName(platform),
        version: manifest.version,
        description: `Native covsnap executable for ${platform.os} ${platform.cpu}`,
        license: manifest.license,
        repository: manifest.repository,
        os: [platform.os],
        cpu: [platform.cpu],
        ...(platform.libc && { libc: [platform.libc] }),
        files: ['bin/covsnap'],
        publishConfig: manifest.publishConfig,
      };
    } else {
      const readme = join(root, 'README.md');
      if (existsSync(readme)) copyFileSync(readme, join(staging, 'README.md'));
      const launcher = join(binDir, 'covsnap.cjs');
      copyFileSync(join(npmDir, 'bin', 'covsnap.cjs'), launcher);
      chmodSync(launcher, 0o755);
    }
    writeFileSync(join(staging, 'package.json'), `${JSON.stringify(stagedManifest, null, 2)}\n`);
    const [packed] = JSON.parse(execFileSync('npm', ['pack', '--ignore-scripts', '--json', '--pack-destination', destination], {
      cwd: staging,
      encoding: 'utf8',
    }));
    console.log(join(destination, packed.filename));
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

try {
  validateNpm();
  const [command, ...args] = process.argv.slice(2);
  if (command === 'validate' && args.length <= 1) {
    validateRelease(...args);
  } else if (command === 'main' && args.length === 1) {
    pack(...args);
  } else if (command === 'platform' && args.length === 3) {
    const [target, binary, out] = args;
    const platform = platforms.find((candidate) => candidate.target === target);
    if (!platform) throw new Error(`Unsupported Rust target: ${target}`);
    pack(out, platform, binary);
  } else {
    throw new Error('Usage: node npm/package.mjs validate [vX.Y.Z] | main <out-dir> | platform <rust-target> <native-binary> <out-dir>');
  }
} catch (error) {
  console.error(`covsnap: ${error.message}`);
  process.exitCode = 1;
}
