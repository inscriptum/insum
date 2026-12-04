import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'secure-npm-package.py'


def add(archive, name, content):
    info = tarfile.TarInfo(name)
    info.size = len(content)
    archive.addfile(info, io.BytesIO(content))


class SecurePackageTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.dist = self.root / 'target' / 'distrib'
        self.dist.mkdir(parents=True)
        self.package = self.dist / 'insum-npm-package.tar.gz'
        with tarfile.open(self.package, 'w:gz') as archive:
            metadata = {'supportedPlatforms': {'example': {'artifactName': 'insum-example.tar.xz'}}}
            add(archive, 'package/package.json', json.dumps(metadata).encode())
            add(archive, 'package/binary-install.js', b'sink.on("close", () => {\n});\n')
        self.artifact = self.dist / 'insum-example.tar.xz'
        self.artifact.write_bytes(b'example artifact')

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self):
        return subprocess.run(['python3', str(SCRIPT)], cwd=self.root, capture_output=True)

    def test_binds_digest_and_injects_guard(self):
        self.assertEqual(self.run_script().returncode, 0)
        with tarfile.open(self.package) as archive:
            checksums = json.load(archive.extractfile('package/checksums.json'))
            installer = archive.extractfile('package/binary-install.js').read()
        self.assertEqual(checksums[self.artifact.name], hashlib.sha256(self.artifact.read_bytes()).hexdigest())
        self.assertIn(b'Release archive checksum mismatch', installer)

    def test_missing_artifact_preserves_original_package(self):
        before = self.package.read_bytes()
        self.artifact.unlink()
        self.assertNotEqual(self.run_script().returncode, 0)
        self.assertEqual(before, self.package.read_bytes())


if __name__ == '__main__':
    unittest.main()
