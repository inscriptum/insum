import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';

test('local install restores both old components when a marker cannot be created', { skip: process.platform === 'win32' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-local-'));
  try {
    for (const dir of ['scripts', 'target/release', 'bin', 'install/renderer']) mkdirSync(join(root, dir), { recursive: true });
    copyFileSync(resolve('scripts/install-local.sh'), join(root, 'scripts/install-local.sh'));
    writeFileSync(join(root, 'target/release/insum'), 'new binary');
    writeFileSync(join(root, 'install/insum'), 'old binary');
    writeFileSync(join(root, 'install/renderer/old'), 'old renderer');
    writeFileSync(join(root, 'scripts/build-renderer-kit.sh'), '#!/bin/sh\nmkdir -p "$1/renderer"\nprintf new > "$1/renderer/new"\n');
    writeFileSync(join(root, 'bin/cargo'), '#!/bin/sh\nexit 0\n');
    writeFileSync(join(root, 'bin/touch'), '#!/bin/sh\ncase "$1" in */installed-renderer) exit 1;; esac\nexec /usr/bin/touch "$@"\n');
    for (const file of ['scripts/build-renderer-kit.sh', 'bin/cargo', 'bin/touch']) chmodSync(join(root, file), 0o755);
    const result = spawnSync('bash', [join(root, 'scripts/install-local.sh')], { env: { ...process.env, INSUM_INSTALL_DIR: join(root, 'install'), PATH: `${join(root, 'bin')}:${process.env.PATH}` }, encoding: 'utf8' });
    assert.notEqual(result.status, 0);
    assert.equal(readFileSync(join(root, 'install/insum'), 'utf8'), 'old binary');
    assert.equal(readFileSync(join(root, 'install/renderer/old'), 'utf8'), 'old renderer');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('local install rejects a trailing newline before creating a directory', { skip: process.platform === 'win32' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-local-path-'));
  try {
    const dir = `${join(root, 'install')}\n`;
    const result = spawnSync('bash', [resolve('scripts/install-local.sh')], { env: { ...process.env, INSUM_INSTALL_DIR: dir }, encoding: 'utf8' });
    assert.notEqual(result.status, 0); assert.match(result.stderr, /unsupported/);
    assert.equal(existsSync(dir), false); assert.equal(existsSync(dir.trimEnd()), false);
  } finally { rmSync(root, { recursive: true, force: true }); }
});
