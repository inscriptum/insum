import { test } from 'node:test';
import assert from 'node:assert/strict';
import { nextVersion, releaseChangelog } from '../release.mjs';
test('semver bumps and validation', () => {
  assert.equal(nextVersion('0.1.2', 'patch'), '0.1.3');
  assert.equal(nextVersion('0.1.2', 'minor'), '0.2.0');
  assert.equal(nextVersion('0.1.2', 'major'), '1.0.0');
  assert.throws(() => nextVersion('01.1.2', 'patch'));
  assert.throws(() => nextVersion('0.1.2', 'other'));
});
test('moves unreleased notes and retains older versions', () => {
  const source = '# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Something\n\n## [0.1.0] - 2020-01-01\n\n- Old\n';
  const result = releaseChangelog(source, '0.1.1', '2026-12-06');
  assert.match(result, /## \[Unreleased\]\n\n## \[0.1.1\] - 2026-12-06\n\n### Added/);
  assert.ok(result.endsWith('## [0.1.0] - 2020-01-01\n\n- Old\n'));
  assert.throws(() => releaseChangelog('# C\n## [Unreleased]\n', '0.1.1', '2026-12-06'));
  assert.throws(() => releaseChangelog(source, '0.1.0', '2026-12-06'));
});

test('rejects dirty trees, existing tags and invalid release types without publishing', async () => {
  const { mkdtempSync, writeFileSync, rmSync, copyFileSync, mkdirSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const { join, resolve } = await import('node:path');
  const { execFileSync, spawnSync } = await import('node:child_process');
  const dir = mkdtempSync(join(tmpdir(), 'insum-release-'));
  try {
    const git = (...args) => execFileSync('git', args, { cwd: dir, stdio: 'ignore' });
    git('init', '-q'); git('config', 'user.email', 'test@example.invalid'); git('config', 'user.name', 'Test');
    mkdirSync(join(dir, 'scripts')); copyFileSync(resolve('scripts/release.mjs'), join(dir, 'scripts/release.mjs'));
    writeFileSync(join(dir, 'Cargo.toml'), '[workspace.package]\nversion = "0.1.0"\n');
    writeFileSync(join(dir, 'CHANGELOG.md'), '## [Unreleased]\n\n- Change\n');
    git('add', '.'); git('commit', '-qm', 'fixture');
    const run = type => spawnSync(process.execPath, ['scripts/release.mjs', type], { cwd: dir, encoding: 'utf8' });
    assert.notEqual(run('bad').status, 0); assert.match(run('bad').stderr, /Expected patch/);
    git('tag', '0.1.1'); assert.match(run('patch').stderr, /Tag already exists/);
    writeFileSync(join(dir, 'dirty'), 'x'); assert.match(run('minor').stderr, /Working tree must be clean/);
    assert.equal(execFileSync('git', ['tag', '--list'], { cwd: dir, encoding: 'utf8' }).trim(), '0.1.1');
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test('creates an annotated tag that follow-tags publishes', { skip: process.platform === 'win32' }, async () => {
  const { mkdtempSync, writeFileSync, rmSync, copyFileSync, mkdirSync, chmodSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const { join, resolve } = await import('node:path');
  const { execFileSync } = await import('node:child_process');
  const root = mkdtempSync(join(tmpdir(), 'insum-release-tag-'));
  const dir = join(root, 'repo'); mkdirSync(dir);
  const git = (...args) => execFileSync('git', args, { cwd: dir, encoding: 'utf8' }).trim();
  try {
    git('init', '-q'); git('config', 'user.email', 'test@example.invalid'); git('config', 'user.name', 'Test');
    for (const p of ['scripts/tests', 'crates/insum-cli', 'bin']) mkdirSync(join(dir, p), { recursive: true });
    copyFileSync(resolve('scripts/release.mjs'), join(dir, 'scripts/release.mjs'));
    writeFileSync(join(dir, 'Cargo.toml'), '[workspace.package]\nversion = "0.1.0"\n');
    writeFileSync(join(dir, 'Cargo.lock'), 'fixture\n');
    writeFileSync(join(dir, 'crates/insum-cli/Cargo.toml'), 'insum-core = { path = "../insum-core", version = "0.1.0" }\n');
    writeFileSync(join(dir, 'CHANGELOG.md'), '## [Unreleased]\n\n- Change\n');
    writeFileSync(join(dir, 'scripts/tests/fixture.test.mjs'), '');
    writeFileSync(join(dir, 'bin/cargo'), '#!/bin/sh\nexit 0\n'); chmodSync(join(dir, 'bin/cargo'), 0o755);
    git('add', '.'); git('commit', '-qm', 'fixture');
    execFileSync('git', ['init', '--bare', '-q', join(root, 'remote.git')]);
    git('remote', 'add', 'origin', join(root, 'remote.git'));
    execFileSync(process.execPath, ['scripts/release.mjs', 'patch'], { cwd: dir, env: { ...process.env, PATH: `${join(dir, 'bin')}:${process.env.PATH}` }, stdio: 'pipe' });
    assert.equal(git('cat-file', '-t', '0.1.1'), 'tag');
    git('push', 'origin', 'HEAD', '--follow-tags');
    assert.equal(execFileSync('git', ['--git-dir', join(root, 'remote.git'), 'cat-file', '-t', 'refs/tags/0.1.1'], { encoding: 'utf8' }).trim(), 'tag');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('make release selects versions and rejects invalid goals without side effects', { skip: process.platform === 'win32' }, async () => {
  const { mkdtempSync, writeFileSync, rmSync, copyFileSync, mkdirSync, chmodSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const { join, resolve } = await import('node:path');
  const { execFileSync, spawnSync } = await import('node:child_process');
  for (const [args, expected] of [
    [['release'], '0.1.1'], [['release', 'patch'], '0.1.1'],
    [['release', 'minor'], '0.2.0'], [['release', 'major'], '1.0.0'],
    [['release', 'VERSION=minor'], '0.2.0'], [['release', 'VERSION=major'], '1.0.0'],
    [['release', 'VERSION=minor', 'VERSION=major'], '1.0.0'],
    [['release', 'bad'], null], [['release', 'minor', 'major'], null],
    [['release', 'minor', 'VERSION=minor'], null], [['release', 'VERSION=bad'], null],
    [['release', 'VERSION='], null], [['release', 'install'], null],
    [['release', 'VERSION=$(shell touch injected)'], null],
    [['release', 'VERSION=bad', 'release_type=minor'], null],
  ]) {
    const dir = mkdtempSync(join(tmpdir(), 'insum-make-release-'));
    try {
      const git = (...a) => execFileSync('git', a, { cwd: dir, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
      git('init', '-q'); git('config', 'user.email', 'test@example.invalid'); git('config', 'user.name', 'Test');
      for (const p of ['scripts/tests', 'crates/insum-cli', 'bin']) mkdirSync(join(dir, p), { recursive: true });
      copyFileSync(resolve('Makefile'), join(dir, 'Makefile'));
      copyFileSync(resolve('scripts/release.mjs'), join(dir, 'scripts/release.mjs'));
      writeFileSync(join(dir, 'Cargo.toml'), '[workspace.package]\nversion = "0.1.0"\n');
      writeFileSync(join(dir, 'Cargo.lock'), 'fixture\n');
      writeFileSync(join(dir, 'crates/insum-cli/Cargo.toml'), 'insum-core = { path = "../insum-core", version = "0.1.0" }\n');
      writeFileSync(join(dir, 'CHANGELOG.md'), '## [Unreleased]\n\n- Change\n');
      writeFileSync(join(dir, 'scripts/tests/fixture.test.mjs'), '');
      writeFileSync(join(dir, 'bin/cargo'), '#!/bin/sh\nexit 0\n'); chmodSync(join(dir, 'bin/cargo'), 0o755);
      git('add', '.'); git('commit', '-qm', 'fixture');
      const before = git('rev-parse', 'HEAD');
      const result = spawnSync('make', args, { cwd: dir, encoding: 'utf8', env: { ...process.env, PATH: `${join(dir, 'bin')}:${process.env.PATH}` } });
      if (expected) {
        assert.equal(result.status, 0, result.stderr);
        assert.equal(git('tag', '--list'), expected);
        assert.equal(git('log', '-1', '--format=%s'), `Release ${expected}`);
      } else {
        assert.notEqual(result.status, 0, args.join(' '));
        assert.match(result.stderr, /release|Expected|Specify/i);
        assert.equal(git('rev-parse', 'HEAD'), before);
        assert.equal(git('tag', '--list'), '');
        assert.equal(git('status', '--porcelain'), '');
      }
    } finally { rmSync(dir, { recursive: true, force: true }); }
  }
});
