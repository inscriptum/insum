import base64
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'publish-npm.sh'


class PublishNpmTest(unittest.TestCase):
    def test_retry_requires_matching_registry_integrity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = root / 'package.tar.gz'
            data = json.dumps({'version': '0.1.0'}).encode()
            with tarfile.open(package, 'w:gz') as archive:
                entry = tarfile.TarInfo('package/package.json')
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))
            digest = base64.b64encode(hashlib.sha512(package.read_bytes()).digest()).decode()
            response = root / 'response.json'
            curl = root / 'curl'
            curl.write_text('#!/bin/sh\nwhile [ "$1" != "--output" ]; do shift; done\ncp "$MOCK_RESPONSE" "$2"\nprintf 200\n')
            curl.chmod(0o755)
            env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}', MOCK_RESPONSE=str(response))
            for integrity, expected in [('sha512-' + digest, 0), ('sha512-wrong', 1)]:
                response.write_text(json.dumps({'dist': {'integrity': integrity}}))
                result = subprocess.run([str(SCRIPT), str(package)], env=env, capture_output=True)
                self.assertEqual(result.returncode, expected, result.stderr)


if __name__ == '__main__':
    unittest.main()
