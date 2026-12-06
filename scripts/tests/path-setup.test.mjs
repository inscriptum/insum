import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
for (const [shell, file] of [['bash', '.bashrc'], ['zsh', '.zshenv'], ['fish', '.config/fish/config.fish']]) test(`${shell} path configuration preserves content and is idempotent`, () => {
  const home = mkdtempSync(join(tmpdir(), 'insum-path-'));
  try {
    const config = join(home, file); mkdirSync(join(config, '..'), { recursive: true });
    writeFileSync(config, '# existing\n');
    const env = { ...process.env, HOME: home, ZDOTDIR: home, XDG_CONFIG_HOME: join(home, '.config'), SHELL: `/bin/${shell}`, INSTALL: join(home, 'my bin') };
    const script = `. '${resolve('scripts/path-setup.sh')}'; install_dir="$INSTALL"; setup_insum_path`;
    for (let i = 0; i < 2; i++) { const r = spawnSync('sh', ['-c', script], { env, encoding: 'utf8' }); assert.equal(r.status, 0, r.stderr); assert.match(r.stdout, /new terminal/); }
    const text = readFileSync(config, 'utf8'); assert.ok(text.startsWith('# existing\n')); assert.equal(text.split(env.INSTALL).length - 1, shell === 'fish' ? 1 : 2);
  } finally { rmSync(home, { recursive: true, force: true }); }
});
test('quoted paths are usable and do not duplicate PATH in bash', () => {
  const home = mkdtempSync(join(tmpdir(), 'insum-path-'));
  try {
    const dir = join(home, "it's a bin");
    const env = { ...process.env, HOME: home, SHELL: '/bin/bash', INSTALL: dir };
    const r = spawnSync('sh', ['-c', `. '${resolve('scripts/path-setup.sh')}'; install_dir="$INSTALL"; setup_insum_path; . "$HOME/.bashrc"; . "$HOME/.bash_profile"; printf '%s' "$PATH"`], { env, encoding: 'utf8' });
    assert.equal(r.status, 0, r.stderr);
    assert.equal(r.stdout.split('\n').at(-1).split(':').filter(x => x === dir).length, 1);
  } finally { rmSync(home, { recursive: true, force: true }); }
});
