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
