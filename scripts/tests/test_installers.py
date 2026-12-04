import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('installers', ROOT / 'scripts/generate-installers.py')
installers = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installers)


@unittest.skipIf(os.name == 'nt', 'shell installer runs on Unix')
class ShellInstallerTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        name = 'insum-aarch64-apple-darwin.tar.xz' if os.uname().sysname == 'Darwin' and os.uname().machine == 'arm64' else 'insum-x86_64-apple-darwin.tar.xz' if os.uname().sysname == 'Darwin' else 'insum-aarch64-unknown-linux-gnu.tar.xz' if os.uname().machine in ('aarch64', 'arm64') else 'insum-x86_64-unknown-linux-gnu.tar.xz'
        self.archive = self.dist / name
        staged = self.root / name.removesuffix('.tar.xz')
        (staged / 'renderer').mkdir(parents=True)
        (staged / 'renderer/entry.mjs').write_text('export const ready = true;\n')
        (staged / 'renderer/MANIFEST.json').write_text('{}')
        (staged / 'insum').write_text('#!/bin/sh\necho insum\n')
        with tarfile.open(self.archive, 'w:xz') as tar:
            tar.add(staged, arcname=staged.name)
        for artifact in installers.ARCHIVES.values():
            if artifact != name:
                (self.dist / artifact).write_bytes(b'other platform')
        installers.generate(self.dist, 'https://example.org/releases/v0.1.0')
        self.install = self.root / 'install dir'
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        curl = self.bin / 'curl'
        curl.write_text('#!/bin/sh\nwhile [ "$#" -gt 0 ]; do if [ "$1" = -o ]; then cp "$TEST_ARCHIVE" "$2"; exit; fi; shift; done\nexit 1\n')
        curl.chmod(0o755)
        self.env = dict(os.environ, INSUM_INSTALL_DIR=str(self.install), TEST_ARCHIVE=str(self.archive), PATH=str(self.bin) + os.pathsep + os.environ['PATH'])

    def tearDown(self):
        self.temp.cleanup()

    def run_installer(self):
        return subprocess.run(['sh', str(self.dist / 'insum-installer.sh')], env=self.env, capture_output=True, text=True)

    def test_installs_binary_and_renderer_and_updates(self):
        self.assertEqual(self.run_installer().returncode, 0)
        self.assertEqual(subprocess.check_output([str(self.install / 'insum')], text=True).strip(), 'insum')
        self.assertTrue((self.install / 'renderer/entry.mjs').is_file())
        (self.install / 'renderer/old').write_text('old')
        self.assertEqual(self.run_installer().returncode, 0)
        self.assertFalse((self.install / 'renderer/old').exists())

    def test_wrong_checksum_leaves_existing_installation_untouched(self):
        self.install.mkdir()
        (self.install / 'insum').write_text('previous')
        self.archive.write_bytes(b'tampered')
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('SHA-256 mismatch', result.stderr)
        self.assertEqual((self.install / 'insum').read_text(), 'previous')

    def test_failed_backup_keeps_old_binary_and_removes_temporary_files(self):
        self.install.mkdir()
        (self.install / 'insum').write_text('previous')
        mv = self.bin / 'mv'
        mv.write_text('#!/bin/sh\nexit 1\n')
        mv.chmod(0o755)
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual((self.install / 'insum').read_text(), 'previous')
        self.assertEqual(list(self.install.glob('.insum-install.*')), [])

    @unittest.skipUnless(os.environ.get('INSUM_INSTALLER_SMOKE'), 'requires built CLI and renderer')
    def test_installs_real_binary_and_renderer(self):
        staged = self.root / self.archive.name.removesuffix('.tar.xz')
        shutil.copy2(ROOT / 'target/debug/insum', staged / 'insum')
        shutil.rmtree(staged / 'renderer')
        shutil.copytree(ROOT / 'target/distribution/renderer', staged / 'renderer')
        with tarfile.open(self.archive, 'w:xz') as tar:
            tar.add(staged, arcname=staged.name)
        installers.generate(self.dist, 'https://example.org/releases/v0.1.0')
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        subprocess.run([str(self.install / 'insum'), '--version'], check=True, capture_output=True)
        subprocess.run(['node', str(ROOT / 'scripts/verify-renderer.mjs'), str(self.install / 'renderer')], check=True, capture_output=True)


class InstallerGeneratorTest(unittest.TestCase):
    def test_encodes_slash_tags(self):
        self.assertTrue(installers.release_url('releases/v0.1.0').endswith('/releases%2Fv0.1.0'))

    def test_refuses_missing_artifact_and_invalid_url(self):
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaises(FileNotFoundError):
                installers.generate(Path(temp), 'https://example.org/release')
            with self.assertRaises(ValueError):
                installers.generate(Path(temp), 'https://example.org/$(oops)')


@unittest.skipUnless(os.name == 'nt', 'PowerShell installer runs on Windows')
class WindowsInstallerTest(unittest.TestCase):
    def setUp(self):
        import zipfile
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        self.archive = self.dist / installers.ARCHIVES['WINDOWS_SHA256']
        with zipfile.ZipFile(self.archive, 'w') as archive:
            archive.writestr('insum-x86_64-pc-windows-msvc/insum.exe', b'binary')
            archive.writestr('insum-x86_64-pc-windows-msvc/renderer/entry.mjs', 'export const ready = true;')
            archive.writestr('insum-x86_64-pc-windows-msvc/renderer/MANIFEST.json', '{}')
        for name in installers.ARCHIVES.values():
            if name != self.archive.name:
                (self.dist / name).write_bytes(b'other platform')
        installers.generate(self.dist, 'https://example.org/releases/v0.1.0')
        self.install = self.root / 'install dir'
        self.env = dict(os.environ, INSUM_INSTALL_DIR=str(self.install), TEST_ARCHIVE=str(self.archive), TEST_INSTALLER=str(self.dist / 'insum-installer.ps1'))
        self.wrapper = self.root / 'wrapper.ps1'
        self.wrapper.write_text('function Invoke-WebRequest { param($Uri, $OutFile, [switch]$UseBasicParsing) Copy-Item -LiteralPath $env:TEST_ARCHIVE -Destination $OutFile }\n& $env:TEST_INSTALLER\n', encoding='utf8')

    def tearDown(self):
        self.temp.cleanup()

    def run_installer(self):
        return subprocess.run(['powershell', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', str(self.wrapper)], env=self.env, capture_output=True, text=True)

    def test_install_and_update_preserve_other_files(self):
        self.install.mkdir()
        (self.install / 'unrelated').write_text('keep')
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.install / 'insum.exe').is_file())
        self.assertTrue((self.install / 'renderer/entry.mjs').is_file())
        (self.install / 'renderer/old').write_text('old')
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.install / 'unrelated').read_text(), 'keep')
        self.assertFalse((self.install / 'renderer/old').exists())

    def test_rejects_bad_checksum(self):
        self.install.mkdir()
        (self.install / 'insum.exe').write_text('previous')
        self.archive.write_bytes(b'tampered')
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('SHA-256 mismatch', result.stderr)
        self.assertEqual((self.install / 'insum.exe').read_text(), 'previous')

    def test_accepts_x86_powershell_on_x64_windows(self):
        self.env.update(PROCESSOR_ARCHITECTURE='x86', PROCESSOR_ARCHITEW6432='AMD64')
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)

    @unittest.skipUnless(os.environ.get('INSUM_INSTALLER_SMOKE'), 'requires built CLI and renderer')
    def test_installs_real_binary_and_renderer(self):
        import zipfile
        prefix = 'insum-x86_64-pc-windows-msvc/'
        with zipfile.ZipFile(self.archive, 'w', compression=zipfile.ZIP_DEFLATED, strict_timestamps=False) as archive:
            archive.write(ROOT / 'target/debug/insum.exe', prefix + 'insum.exe')
            renderer = ROOT / 'target/distribution/renderer'
            for item in renderer.rglob('*'):
                if item.is_file():
                    archive.write(item, prefix + 'renderer/' + item.relative_to(renderer).as_posix())
        installers.generate(self.dist, 'https://example.org/releases/v0.1.0')
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        subprocess.run([str(self.install / 'insum.exe'), '--version'], check=True, capture_output=True)
        subprocess.run(['node', str(ROOT / 'scripts/verify-renderer.mjs'), str(self.install / 'renderer')], check=True, capture_output=True)


if __name__ == '__main__':
    unittest.main()
