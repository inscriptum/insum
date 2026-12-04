#!/usr/bin/env python3
"""Bind cargo-dist's npm installer to the checksums of this release's archives."""
import hashlib
import io
import json
import pathlib
import tarfile

out = pathlib.Path('target/distrib')
package = out / 'insum-npm-package.tar.gz'
with tarfile.open(package, 'r:gz') as archive:
    entries = [(m, archive.extractfile(m).read() if m.isfile() else None) for m in archive.getmembers()]
checksums = {}
for member, data in entries:
    if member.name == 'package/package.json':
        metadata = json.loads(data)
        for platform in metadata['supportedPlatforms'].values():
            name = platform['artifactName']
            binary = out / name
            if not binary.is_file():
                raise SystemExit(f'missing release artifact: {binary}')
            checksums[name] = hashlib.sha256(binary.read_bytes()).hexdigest()
        break
else:
    raise SystemExit('missing npm package.json')
needle = 'sink.on("close", () => {\n'
injection = '''sink.on("close", () => {
              const expected = require("./checksums.json")[this.filename];
              const actual = require("node:crypto").createHash("sha256").update(require("node:fs").readFileSync(tempFile)).digest("hex");
              if (!expected || actual !== expected) {
                return reject(new Error("Release archive checksum mismatch"));
              }
'''
with tarfile.open(package.with_suffix('.new'), 'w:gz') as archive:
    patched = False
    for member, data in entries:
        if member.name == 'package/binary-install.js':
            source = data.decode()
            if source.count(needle) != 1:
                raise SystemExit('unsupported cargo-dist installer')
            data = source.replace(needle, injection).encode()
            member.size = len(data)
            patched = True
        archive.addfile(member, io.BytesIO(data) if data is not None else None)
    if not patched:
        raise SystemExit('missing cargo-dist installer')
    data = json.dumps(checksums, sort_keys=True).encode() + b'\n'
    member = tarfile.TarInfo('package/checksums.json')
    member.size = len(data)
    member.mode = 0o644
    archive.addfile(member, io.BytesIO(data))
package.with_suffix('.new').replace(package)
