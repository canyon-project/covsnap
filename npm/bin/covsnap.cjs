#!/usr/bin/env node
'use strict';

const { spawn } = require('node:child_process');
const { constants } = require('node:os');

function main() {
  const { platform, arch } = process;
  if (!['darwin', 'linux'].includes(platform) || !['arm64', 'x64'].includes(arch)) {
    console.error(`covsnap: unsupported platform ${platform}/${arch} (supported: macOS and glibc Linux on arm64 or x64).`);
    process.exitCode = 1;
    return;
  }

  const pkg = `@canyonjs/covsnap-${platform}-${arch}`;
  let binary;
  try {
    binary = require.resolve(`${pkg}/bin/covsnap`);
  } catch (error) {
    if (error.code !== 'MODULE_NOT_FOUND') throw error;
    const requirement = platform === 'linux' ? ' Linux requires glibc 2.35 or newer (not Alpine/musl).' : '';
    console.error(`covsnap: missing ${pkg}; reinstall with optional dependencies enabled (npm install --include=optional).${requirement}`);
    process.exitCode = 1;
    return;
  }

  const child = spawn(binary, process.argv.slice(2), { stdio: 'inherit' });
  const handlers = new Map();
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGQUIT']) {
    const handler = () => child.kill(signal);
    process.on(signal, handler);
    handlers.set(signal, handler);
  }
  child.once('error', (error) => {
    console.error(`covsnap: ${error.message}`);
    process.exitCode = 1;
  });
  child.once('close', (code, signal) => {
    for (const [name, handler] of handlers) process.removeListener(name, handler);
    if (signal) {
      process.exitCode = 128 + constants.signals[signal];
      process.kill(process.pid, signal);
    } else {
      process.exitCode = code ?? 1;
    }
  });
}

main();
