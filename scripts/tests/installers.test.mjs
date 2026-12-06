import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { after, before, beforeEach, describe, it } from 'node:test';
import { ARCHIVES, generate, releaseUrl } from '../generate-installers.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const isWindows = process.platform === 'win32';
const smoke = Boolean(process.env.INSUM_INSTALLER_SMOKE);

function tempDir(prefix) {
  return mkdtempSync(path.join(os.tmpdir(), prefix));
}

function makeUnixArchive(archivePath, rootName, files) {
  const source = `${archivePath}.source`;
  const root = path.join(source, rootName);
  for (const [name, content] of Object.entries(files)) {
    const target = path.join(root, name);
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, content);
  }
  execFileSync('tar', ['-cJf', archivePath, '-C', source, rootName]);
  rmSync(source, { recursive: true, force: true });
}

function makeWindowsArchive(archivePath, rootName, files) {
  const source = `${archivePath}.source`;
  const root = path.join(source, rootName);
  mkdirSync(root, { recursive: true });
  for (const [name, content] of Object.entries(files)) {
    const target = path.join(root, ...name.split('/'));
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, content);
  }
  const escapedSource = source.replaceAll("'", "''");
  const escapedArchive = archivePath.replaceAll("'", "''");
  rmSync(archivePath, { force: true });
  const command = `Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::CreateFromDirectory('${escapedSource}', '${escapedArchive}')`;
  execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', command], { stdio: 'ignore' });
  rmSync(source, { recursive: true, force: true });
}

function writeArchive(archivePath, rootName, files) {
  if (archivePath.endsWith('.zip')) makeWindowsArchive(archivePath, rootName, files);
  else makeUnixArchive(archivePath, rootName, files);
}

function makeCurlShim(binDir) {
  const curl = path.join(binDir, isWindows ? 'curl.cmd' : 'curl');
  if (isWindows) {
    writeFileSync(curl, '@echo off\r\n:loop\r\nif "%~1"=="" exit /b 1\r\nif "%~1"=="-o" copy /y "%TEST_ARCHIVE%" "%~2" >nul & exit /b 0\r\nshift\r\ngoto loop\r\n');
  } else {
    writeFileSync(curl, '#!/bin/sh\nwhile [ "$#" -gt 0 ]; do if [ "$1" = -o ]; then cp "$TEST_ARCHIVE" "$2"; exit; fi; shift; done\nexit 1\n');
    chmodSync(curl, 0o755);
  }
  return curl;
}

describe('release installer generator', () => {
  it('encodes slash tags', () => {
    assert.ok(releaseUrl('releases/v0.1.0').endsWith('/releases%2Fv0.1.0'));
  });

  it('refuses missing artifacts and invalid URLs', () => {
    const directory = tempDir('insum-generator-');
    try {
      assert.throws(() => generate(directory, 'https://example.org/release'), /ENOENT|no such file/i);
      for (const artifact of Object.values(ARCHIVES)) writeFileSync(path.join(directory, artifact), 'artifact');
      assert.throws(() => generate(directory, 'https://example.org/$(oops)'), /invalid release base URL/i);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });
});

if (!isWindows) {
  describe('shell installer', () => {
    let temp;
    let dist;
    let archive;
    let install;
    let env;

    before(() => {
      temp = tempDir('insum-installer-');
      dist = path.join(temp, 'dist');
      mkdirSync(dist);
      const name = os.platform() === 'darwin' && os.arch() === 'arm64' ? ARCHIVES.MAC_ARM_SHA256
        : os.platform() === 'darwin' ? ARCHIVES.MAC_X64_SHA256
          : ['arm64', 'aarch64'].includes(os.arch()) ? ARCHIVES.LINUX_ARM_SHA256 : ARCHIVES.LINUX_X64_SHA256;
      archive = path.join(dist, name);
      const rootName = name.replace(/\.tar\.xz$/, '');
      writeArchive(archive, rootName, {
        'renderer/entry.mjs': 'export const ready = true;\n',
        'renderer/MANIFEST.json': '{}',
        insum: '#!/bin/sh\necho insum\n',
      });
      for (const artifact of Object.values(ARCHIVES)) {
        if (artifact !== name) writeFileSync(path.join(dist, artifact), 'other platform');
      }
      generate(dist, 'https://example.org/releases/v0.1.0');
      install = path.join(temp, 'install dir');
      const bin = path.join(temp, 'bin');
      mkdirSync(bin);
      makeCurlShim(bin);
      env = { ...process.env, HOME: temp, ZDOTDIR: temp, XDG_CONFIG_HOME: path.join(temp, '.config'), SHELL: '/bin/bash', INSUM_INSTALL_DIR: install, TEST_ARCHIVE: archive, PATH: `${bin}${path.delimiter}${process.env.PATH}` };
    });

    after(() => temp && rmSync(temp, { recursive: true, force: true }));

    beforeEach(() => {
      rmSync(install, { recursive: true, force: true });
      rmSync(path.join(env.PATH.split(path.delimiter)[0], 'mv'), { force: true });
      const name = path.basename(archive);
      writeArchive(archive, name.replace(/\.tar\.xz$/, ''), {
        'renderer/entry.mjs': 'export const ready = true;\n',
        'renderer/MANIFEST.json': '{}',
        insum: '#!/bin/sh\necho insum\n',
      });
      generate(dist, 'https://example.org/releases/v0.1.0');
    });

    function runInstaller() {
      return spawnSync('sh', [path.join(dist, 'insum-installer.sh')], { env, encoding: 'utf8' });
    }

    it('installs binary and renderer and updates', () => {
      assert.equal(runInstaller().status, 0);
      assert.equal(execFileSync(path.join(install, 'insum'), [], { encoding: 'utf8' }).trim(), 'insum');
      assert.ok(existsSync(path.join(install, 'renderer/entry.mjs')));
      writeFileSync(path.join(install, 'renderer/old'), 'old');
      assert.equal(runInstaller().status, 0);
      assert.equal(existsSync(path.join(install, 'renderer/old')), false);
    });

    it('rejects a colon in the install directory before replacing files', () => {
      const invalid = path.join(temp, 'invalid:install');
      mkdirSync(invalid, { recursive: true });
      writeFileSync(path.join(invalid, 'insum'), 'previous');
      const result = spawnSync('sh', [path.join(dist, 'insum-installer.sh')], { env: { ...env, INSUM_INSTALL_DIR: invalid }, encoding: 'utf8' });
      assert.notEqual(result.status, 0); assert.match(result.stderr, /unsupported/);
      assert.equal(readFileSync(path.join(invalid, 'insum'), 'utf8'), 'previous');
    });

    it('rejects a trailing newline without installing into a sibling directory', () => {
      const invalid = `${path.join(temp, 'newline')}\n`;
      const sibling = invalid.trimEnd();
      mkdirSync(sibling); writeFileSync(path.join(sibling, 'insum'), 'previous');
      const result = spawnSync('sh', [path.join(dist, 'insum-installer.sh')], { env: { ...env, INSUM_INSTALL_DIR: invalid }, encoding: 'utf8' });
      assert.notEqual(result.status, 0); assert.match(result.stderr, /unsupported/);
      assert.equal(existsSync(invalid), false);
      assert.equal(readFileSync(path.join(sibling, 'insum'), 'utf8'), 'previous');
    });

    it('leaves an existing installation untouched on checksum mismatch', () => {
      mkdirSync(install, { recursive: true });
      writeFileSync(path.join(install, 'insum'), 'previous');
      writeFileSync(archive, 'tampered');
      const result = runInstaller();
      assert.notEqual(result.status, 0);
      assert.match(result.stderr, /SHA-256 mismatch/);
      assert.equal(readFileSync(path.join(install, 'insum'), 'utf8'), 'previous');
    });

    it('keeps the old binary and removes temporary files when backup fails', () => {
      mkdirSync(install, { recursive: true });
      writeFileSync(path.join(install, 'insum'), 'previous');
      const mv = path.join(env.PATH.split(path.delimiter)[0], 'mv');
      writeFileSync(mv, '#!/bin/sh\nexit 1\n');
      chmodSync(mv, 0o755);
      const result = runInstaller();
      assert.notEqual(result.status, 0);
      assert.equal(readFileSync(path.join(install, 'insum'), 'utf8'), 'previous');
      assert.deepEqual(readdirSync(install).filter((name) => name.startsWith('.insum-install.')), []);
    });

    it('installs the real binary and renderer when smoke testing is enabled', { skip: !smoke }, () => {
      const staged = path.join(temp, archive.split(path.sep).at(-1).replace(/\.tar\.xz$/, ''));
      const renderer = path.join(ROOT, 'target/distribution/renderer');
      mkdirSync(staged, { recursive: true });
      copyFileSync(path.join(ROOT, 'target/debug/insum'), path.join(staged, 'insum'));
      rmSync(path.join(staged, 'renderer'), { recursive: true, force: true });
      execFileSync('cp', ['-R', renderer, path.join(staged, 'renderer')]);
      execFileSync('tar', ['-cJf', archive, '-C', temp, path.basename(staged)]);
      generate(dist, 'https://example.org/releases/v0.1.0');
      const result = runInstaller();
      assert.equal(result.status, 0, result.stderr);
      const version = spawnSync(path.join(install, 'insum'), ['--version'], { stdio: 'pipe' });
      assert.equal(version.status, 0);
      execFileSync('node', [path.join(ROOT, 'scripts/verify-renderer.mjs'), path.join(install, 'renderer')], { stdio: 'pipe' });
    });
  });
} else {
  describe('PowerShell installer', () => {
    let temp;
    let dist;
    let archive;
    let install;
    let env;
    let wrapper;

    before(() => {
      temp = tempDir('insum-installer-');
      dist = path.join(temp, 'dist');
      mkdirSync(dist);
      archive = path.join(dist, ARCHIVES.WINDOWS_SHA256);
      writeArchive(archive, 'insum-x86_64-pc-windows-msvc', {
        'insum.exe': 'binary',
        'renderer/entry.mjs': 'export const ready = true;',
        'renderer/MANIFEST.json': '{}',
      });
      for (const artifact of Object.values(ARCHIVES)) {
        if (artifact !== path.basename(archive)) writeFileSync(path.join(dist, artifact), 'other platform');
      }
      generate(dist, 'https://example.org/releases/v0.1.0');
      install = path.join(temp, 'install dir');
      env = { ...process.env, INSUM_INSTALL_DIR: install, TEST_ARCHIVE: archive, TEST_INSTALLER: path.join(dist, 'insum-installer.ps1') };
      wrapper = path.join(temp, 'wrapper.ps1');
      const mockInstaller = path.join(temp, 'mock-installer.ps1');
      const isolatedInstaller = () => {
        const source = readFileSync(path.join(dist, 'insum-installer.ps1'), 'utf8')
          .replace("[Environment]::GetEnvironmentVariable('Path', 'User')", 'Get-TestPath')
          .replace("[Environment]::SetEnvironmentVariable('Path', (($entries + $installDir) -join ';'), 'User')", "Set-TestPath (($entries + $installDir) -join ';')");
        assert.ok(!source.includes("[Environment]::GetEnvironmentVariable('Path', 'User')"));
        assert.ok(!source.includes("[Environment]::SetEnvironmentVariable('Path',"));
        writeFileSync(mockInstaller, source);
      };
      env.TEST_PATH = path.join(temp, 'user-path');
      env.TEST_INSTALLER = mockInstaller;
      writeFileSync(wrapper, 'function Invoke-WebRequest { param($Uri, $OutFile, [switch]$UseBasicParsing) Copy-Item -LiteralPath $env:TEST_ARCHIVE -Destination $OutFile }\nfunction Get-TestPath { [IO.File]::ReadAllText($env:TEST_PATH) }\nfunction Set-TestPath($value) { [IO.File]::WriteAllText($env:TEST_PATH, $value, (New-Object System.Text.UTF8Encoding $false)) }\n& $env:TEST_INSTALLER\n');
      env._prepare = isolatedInstaller;

    });

    after(() => temp && rmSync(temp, { recursive: true, force: true }));

    beforeEach(() => {
      rmSync(install, { recursive: true, force: true });
      writeFileSync(env.TEST_PATH, 'C:\\existing');
      writeArchive(archive, 'insum-x86_64-pc-windows-msvc', {
        'insum.exe': 'binary',
        'renderer/entry.mjs': 'export const ready = true;',
        'renderer/MANIFEST.json': '{}',
      });
      generate(dist, 'https://example.org/releases/v0.1.0');
    });

    function runInstaller(extraEnv = {}) {
      env._prepare();
      const windowsPowerShellEnv = { ...env, ...extraEnv };
      delete windowsPowerShellEnv._prepare;
      // CI invokes Node from PowerShell 7. Its module path can hide the
      // built-in Windows PowerShell modules from the child process.
      delete windowsPowerShellEnv.PSModulePath;
      return spawnSync('powershell', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', wrapper], { env: windowsPowerShellEnv, encoding: 'utf8' });
    }

    it('installs and updates while preserving other files', () => {
      mkdirSync(install, { recursive: true });
      writeFileSync(path.join(install, 'unrelated'), 'keep');
      let result = runInstaller();
      assert.equal(result.status, 0, result.stderr);
      assert.ok(existsSync(path.join(install, 'insum.exe')));
      assert.ok(existsSync(path.join(install, 'renderer/entry.mjs')));
      writeFileSync(path.join(install, 'renderer/old'), 'old');
      result = runInstaller();
      assert.equal(result.status, 0, result.stderr);
      assert.equal(readFileSync(path.join(install, 'unrelated'), 'utf8'), 'keep');
      assert.equal(existsSync(path.join(install, 'renderer/old')), false);
      const entries = readFileSync(env.TEST_PATH, 'utf8').split(';').map(entry => entry.trim());
      assert.equal(entries[0], 'C:\\existing');
      const expectedDir = realpathSync.native(install).toLowerCase();
      const matchingEntries = entries.filter(entry => {
        try { return realpathSync.native(entry).toLowerCase() === expectedDir; } catch { return false; }
      });
      assert.equal(matchingEntries.length, 1, `PATH entries ${JSON.stringify(entries)}, expected ${JSON.stringify(install)}`);
    });

    it('rejects a bad checksum and preserves the existing binary', () => {
      mkdirSync(install, { recursive: true });
      writeFileSync(path.join(install, 'insum.exe'), 'previous');
      writeFileSync(archive, 'tampered');
      const result = runInstaller();
      assert.notEqual(result.status, 0);
      assert.match(`${result.stderr}\n${result.stdout}`, /SHA-256 mismatch/);
      assert.equal(readFileSync(path.join(install, 'insum.exe'), 'utf8'), 'previous');
    });

    it('prints a usable PowerShell command for a path with an apostrophe', () => {
      const quoted = path.join(temp, "user's install");
      const result = runInstaller({ INSUM_INSTALL_DIR: quoted });
      assert.equal(result.status, 0, result.stderr);
      const command = result.stdout.split(/\r?\n/).find(line => line.includes('For this session run:')).split('For this session run: ')[1];
      const verify = spawnSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', `$env:Path = ''; ${command}; [Console]::Write($env:Path)`], { encoding: 'utf8' });
      assert.equal(verify.status, 0, verify.stderr);
      assert.ok(verify.stdout.startsWith(';'));
      assert.equal(realpathSync.native(verify.stdout.slice(1)).toLowerCase(), realpathSync.native(quoted).toLowerCase());
    });

    it('accepts x86 PowerShell on x64 Windows', () => {
      const result = runInstaller({ PROCESSOR_ARCHITECTURE: 'x86', PROCESSOR_ARCHITEW6432: 'AMD64' });
      assert.equal(result.status, 0, result.stderr);
    });

    it('installs the real binary and renderer when smoke testing is enabled', { skip: !smoke }, () => {
      const zip = path.join(temp, 'smoke.zip');
      const staging = path.join(temp, 'smoke', 'insum-x86_64-pc-windows-msvc');
      mkdirSync(staging, { recursive: true });
      copyFileSync(path.join(ROOT, 'target/debug/insum.exe'), path.join(staging, 'insum.exe'));
      execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command', `Copy-Item -LiteralPath '${path.join(ROOT, 'target/distribution/renderer').replaceAll("'", "''")}' -Destination '${path.join(staging, 'renderer').replaceAll("'", "''")}' -Recurse; Get-ChildItem -LiteralPath '${staging.replaceAll("'", "''")}' -Recurse -File | Where-Object { $_.LastWriteTime.Year -lt 1980 } | ForEach-Object { $_.LastWriteTime = [datetime]'1980-01-01' }; Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::CreateFromDirectory('${path.dirname(staging).replaceAll("'", "''")}', '${zip.replaceAll("'", "''")}')`]);
      copyFileSync(zip, archive);
      generate(dist, 'https://example.org/releases/v0.1.0');
      const result = runInstaller();
      assert.equal(result.status, 0, result.stderr);
      const version = spawnSync(path.join(install, 'insum.exe'), ['--version'], { stdio: 'pipe' });
      assert.equal(version.status, 0);
      execFileSync('node', [path.join(ROOT, 'scripts/verify-renderer.mjs'), path.join(install, 'renderer')], { stdio: 'pipe' });
    });
  });
}
