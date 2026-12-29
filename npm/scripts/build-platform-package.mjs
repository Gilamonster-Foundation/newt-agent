#!/usr/bin/env node
// Wrap a built binary into a publishable `@gilamonster/<bin>-<platform>` package.
//
//   node scripts/build-platform-package.mjs \
//     --name @gilamonster/newt \
//     --binary target/x86_64-unknown-linux-gnu/release/newt \
//     --key linux-x64 --version 0.6.0 --out dist-npm/newt-linux-x64 [--tools <dir>]
//
// `--tools` names a directory shipped beside the binary as `tools/` (the carried command
// pack, #3151). Its files are copied, never linked: `npm install` silently drops hardlinks
// and symlinks, so a pack that is hardlinked in the release archive would arrive with one
// name instead of all of them.
//
// Generic over the binary — `--name` is the shim package, the binary file name is
// its last path segment. Reads npm/platforms.json (single source of truth).

import { readFileSync, writeFileSync, mkdirSync, copyFileSync, chmodSync, cpSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkReleaseVersion } from './release-version.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const PLATFORMS = JSON.parse(readFileSync(join(here, '..', 'platforms.json'), 'utf8'));

// The value after `--name`; undefined when the flag is absent. A flag with no value is an
// error, never "absent": a mistyped `--tools` must not build a package without the pack.
function optionalArg(name) {
  const i = process.argv.indexOf(`--${name}`);
  if (i === -1) return undefined;
  if (i === process.argv.length - 1) {
    console.error(`build-platform-package: --${name} needs a value`);
    process.exit(2);
  }
  return process.argv[i + 1];
}

function arg(name) {
  const value = optionalArg(name);
  if (value === undefined) {
    console.error(`build-platform-package: missing --${name}`);
    process.exit(2);
  }
  return value;
}

const shim = arg('name'); // @gilamonster/newt
const binary = arg('binary');
const key = arg('key');
const version = arg('version');
const out = resolve(arg('out'));
const tools = optionalArg('tools');
checkReleaseVersion(version);

const entry = PLATFORMS.find((p) => p.key === key);
if (!entry) {
  console.error(`build-platform-package: unknown platform key "${key}"`);
  process.exit(2);
}

const binName = shim.split('/').pop();
const fileName = entry.os === 'win32' ? `${binName}.exe` : binName;

const source = statSync(binary);
if (!source.isFile() || source.size === 0) {
  console.error('build-platform-package: --binary must name a nonempty regular file');
  process.exit(2);
}
if (tools !== undefined && !statSync(tools, { throwIfNoEntry: false })?.isDirectory()) {
  console.error('build-platform-package: --tools must name a directory');
  process.exit(2);
}
const license = readFileSync(join(here, '..', '..', 'LICENSE'));

mkdirSync(out, { recursive: true });

const pkg = {
  name: `${shim}-${entry.key}`,
  version,
  description: `Prebuilt ${binName} binary for ${entry.os}-${entry.cpu}.`,
  homepage: 'https://github.com/Gilamonster-Foundation/newt-agent#readme',
  repository: { type: 'git', url: 'git+https://github.com/Gilamonster-Foundation/newt-agent.git' },
  license: 'Apache-2.0',
  os: [entry.os],
  cpu: [entry.cpu],
  ...(entry.libc ? { libc: [entry.libc] } : {}),
  files: [fileName, ...(tools !== undefined ? ['tools'] : []), 'README.md', 'LICENSE'],
  publishConfig: { access: 'public' },
};

writeFileSync(join(out, 'package.json'), JSON.stringify(pkg, null, 2) + '\n');
copyFileSync(binary, join(out, fileName));
writeFileSync(join(out, 'LICENSE'), license);
if (entry.os !== 'win32') chmodSync(join(out, fileName), 0o755);
if (tools !== undefined) {
  const destination = join(out, 'tools');
  cpSync(tools, destination, { recursive: true, dereference: true });
  // A private build umask must not strand a shared install with owner-only
  // commands. Normalize the Unix pack's executable names, leaving notices alone.
  if (entry.os !== 'win32') {
    const commands = [
      'brush', 'rg', 'newt-carried-tools', 'cat', 'head', 'tail', 'wc', 'ls', 'mkdir', 'rm',
      'cp', 'mv', 'sort', 'uniq', 'tr', 'cut', 'echo', 'date', 'grep', 'which',
    ];
    for (const name of commands) {
      const tool = join(destination, name);
      if (statSync(tool, { throwIfNoEntry: false })?.isFile()) chmodSync(tool, 0o755);
    }
  }
}
writeFileSync(
  join(out, 'README.md'),
  `# ${pkg.name}\n\nPrebuilt \`${binName}\` binary for ${entry.os}-${entry.cpu}. Installed automatically ` +
    `as an optional dependency of [\`${shim}\`](https://www.npmjs.com/package/${shim}); do not depend on it directly.\n`
);

console.log(`built ${pkg.name}@${version} -> ${out}`);

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
