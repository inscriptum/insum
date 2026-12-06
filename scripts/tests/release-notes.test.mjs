import { test } from 'node:test';
import assert from 'node:assert/strict';
import { addInstallers } from '../release-notes.mjs';

const body = '## Release Notes\n\n### Added\n\n- A feature.\n\n## Install insum 0.2.0\n\n### Install prebuilt binaries into your npm project\n\n```sh\nnpm install insum@0.2.0\n```\n\n## Download insum 0.2.0\n\n| File | Platform |\n|---|---|\n';
test('preserves cargo-dist notes and adds both versioned installer commands', () => {
  const notes = addInstallers(body, '0.2.0');
  assert.ok(notes.startsWith('## Release Notes\n\n### Added\n\n- A feature.'));
  assert.ok(notes.includes('https://github.com/inscriptum/insum/releases/download/0.2.0/insum-installer.sh'));
  assert.ok(notes.includes('https://github.com/inscriptum/insum/releases/download/0.2.0/insum-installer.ps1'));
  assert.ok(notes.includes('npm install insum@0.2.0'));
  assert.ok(notes.includes('## Download insum 0.2.0'));
  assert.equal(addInstallers(notes, '0.2.0'), notes);
});
test('encodes release tag and rejects malformed inputs', () => {
  assert.ok(addInstallers(body, 'releases/v0.2.0').includes('/releases%2Fv0.2.0/'));
  assert.throws(() => addInstallers(body, '$(bad)'), /invalid release tag/);
  assert.throws(() => addInstallers('', '0.2.0'), /empty/);
  assert.throws(() => addInstallers('## Notes\n', '0.2.0'), /Missing cargo-dist/);
});

test('updates an existing release only once, after both installers are present', { skip: process.platform === 'win32' }, async () => {
  const { mkdtempSync, mkdirSync, writeFileSync, readFileSync, chmodSync, rmSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const { join, resolve } = await import('node:path');
  const { spawnSync } = await import('node:child_process');
  const dir = mkdtempSync(join(tmpdir(), 'insum-notes-'));
  try {
    const bin = join(dir, 'bin'), artifacts = join(dir, 'artifacts');
    mkdirSync(bin); mkdirSync(artifacts);
    const notes = join(dir, 'notes'), edits = join(dir, 'edits');
    writeFileSync(notes, body); writeFileSync(edits, '');
    const gh = join(bin, 'gh');
    writeFileSync(gh, '#!/bin/sh\nif [ "$2" = view ]; then cat "$TEST_NOTES"; elif [ "$2" = edit ]; then cp "$5" "$TEST_NOTES"; printf x >> "$TEST_EDITS"; else exit 1; fi\n');
    chmodSync(gh, 0o755);
    const env = { ...process.env, PATH: `${bin}:${process.env.PATH}`, TEST_NOTES: notes, TEST_EDITS: edits };
    const run = () => spawnSync('bash', [resolve('scripts/update-release-notes.sh'), '0.2.0', artifacts], { env, encoding: 'utf8' });
    writeFileSync(join(artifacts, 'insum-installer.sh'), 'shell');
    assert.notEqual(run().status, 0); assert.equal(readFileSync(edits, 'utf8'), '');
    writeFileSync(join(artifacts, 'insum-installer.ps1'), 'powershell');
    const first = run(); assert.equal(first.status, 0, first.stderr);
    assert.ok(readFileSync(notes, 'utf8').includes('insum-installer.ps1'));
    const retry = run(); assert.equal(retry.status, 0, retry.stderr);
    assert.equal(readFileSync(edits, 'utf8'), 'x');
  } finally { rmSync(dir, { recursive: true, force: true }); }
});
