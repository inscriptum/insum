import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const scripts = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const node = process.execPath;

function fixture(t, includeInstaller = true) {
  const root = mkdtempSync(join(tmpdir(), 'insum-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const dist = join(root, 'target/distrib');
  const pkg = join(root, 'source/package');
  mkdirSync(dist, { recursive: true });
  mkdirSync(pkg, { recursive: true });
  const packageFile = join(dist, 'insum-npm-package.tar.gz');
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({ supportedPlatforms: { example: { artifactName: 'insum-example.tar.xz' } } }));
  if (includeInstaller) writeFileSync(join(pkg, 'binary-install.js'), 'sink.on("close", () => {\n});\n');
  execFileSync('tar', ['-czf', packageFile, '-C', join(root, 'source'), 'package']);
  const artifact = join(dist, 'insum-example.tar.xz');
  writeFileSync(artifact, 'example artifact');
  return { root, dist, packageFile, artifact };
}

function secure(root) {
  return spawnSync(node, [join(scripts, 'secure-npm-package.mjs')], { cwd: root, encoding: 'utf8' });
}

test('binds archive digest and injects installer guard', { skip: process.platform === 'win32' }, (t) => {
  const { root, packageFile, artifact } = fixture(t);
  const result = secure(root);
  assert.equal(result.status, 0, result.stderr);
  const checksums = JSON.parse(execFileSync('tar', ['-xOzf', packageFile, 'package/checksums.json'], { encoding: 'utf8' }));
  assert.equal(checksums['insum-example.tar.xz'], createHash('sha256').update(readFileSync(artifact)).digest('hex'));
  assert.match(execFileSync('tar', ['-xOzf', packageFile, 'package/binary-install.js'], { encoding: 'utf8' }), /Release archive checksum mismatch/);
});

test('preserves original npm archive on missing artifact', { skip: process.platform === 'win32' }, (t) => {
  const { root, packageFile, artifact } = fixture(t);
  const before = readFileSync(packageFile);
  rmSync(artifact);
  assert.notEqual(secure(root).status, 0);
  assert.deepEqual(readFileSync(packageFile), before);
});

test('rejects malformed npm installer without replacing archive', { skip: process.platform === 'win32' }, (t) => {
  const { root, packageFile } = fixture(t, false);
  const before = readFileSync(packageFile);
  assert.notEqual(secure(root).status, 0);
  assert.deepEqual(readFileSync(packageFile), before);
});

test('npm retry requires matching registry integrity', { skip: process.platform === 'win32' }, (t) => {
  const root = mkdtempSync(join(tmpdir(), 'insum-publish-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const pkg = join(root, 'package');
  mkdirSync(pkg);
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({ version: '0.1.0' }));
  const archive = join(root, 'package.tar.gz');
  execFileSync('tar', ['-czf', archive, '-C', root, 'package']);
  const digest = createHash('sha512').update(readFileSync(archive)).digest('base64');
  const response = join(root, 'response.json');
  writeFileSync(join(root, 'curl'), '#!/bin/sh\nwhile [ "$1" != "--output" ]; do shift; done\ncp "$MOCK_RESPONSE" "$2"\nprintf 200\n', { mode: 0o755 });
  const env = { ...process.env, PATH: `${root}:${process.env.PATH}`, MOCK_RESPONSE: response };
  for (const [integrity, expected] of [[`sha512-${digest}`, 0], ['sha512-wrong', 1]]) {
    writeFileSync(response, JSON.stringify({ dist: { integrity } }));
    const result = spawnSync('bash', [join(scripts, 'publish-npm.sh'), archive], { env, encoding: 'utf8' });
    assert.equal(result.status, expected, result.stderr);
  }
});

test('npm publish receives a local path for a relative archive', { skip: process.platform === 'win32' }, (t) => {
  const root = mkdtempSync(join(tmpdir(), 'insum-publish-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const pkg = join(root, 'package');
  mkdirSync(pkg);
  mkdirSync(join(root, 'artifacts'));
  writeFileSync(join(pkg, 'package.json'), JSON.stringify({ version: '0.1.0' }));
  execFileSync('tar', ['-czf', join(root, 'artifacts/package.tar.gz'), '-C', root, 'package']);
  writeFileSync(join(root, 'curl'), '#!/bin/sh\nprintf 404\n', { mode: 0o755 });
  writeFileSync(join(root, 'npm'), '#!/bin/sh\nprintf "%s\\n" "$@" > "$MOCK_ARGS"\n', { mode: 0o755 });
  const args = join(root, 'npm-args');
  const env = { ...process.env, PATH: `${root}:${process.env.PATH}`, MOCK_ARGS: args };
  const result = spawnSync('bash', [join(scripts, 'publish-npm.sh'), 'artifacts/package.tar.gz'], { cwd: root, env, encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(readFileSync(args, 'utf8').trim().split('\n'), ['publish', '--access', 'public', './artifacts/package.tar.gz']);
});
