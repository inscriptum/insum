#!/usr/bin/env python3
"""Generate release installers bound to the platform archives' SHA-256 hashes."""
import argparse
import hashlib
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent
ARCHIVES = {
    'MAC_ARM_SHA256': 'insum-aarch64-apple-darwin.tar.xz',
    'MAC_X64_SHA256': 'insum-x86_64-apple-darwin.tar.xz',
    'LINUX_ARM_SHA256': 'insum-aarch64-unknown-linux-gnu.tar.xz',
    'LINUX_X64_SHA256': 'insum-x86_64-unknown-linux-gnu.tar.xz',
    'WINDOWS_SHA256': 'insum-x86_64-pc-windows-msvc.zip',
}


def generate(directory, base_url):
    if not re.fullmatch(r'https://[A-Za-z0-9._~/-]+', base_url):
        raise ValueError('invalid release base URL')
    substitutions = {'BASE_URL': base_url}
    for key, name in ARCHIVES.items():
        substitutions[key] = hashlib.sha256((directory / name).read_bytes()).hexdigest()
    for suffix in ('sh', 'ps1'):
        content = (ROOT / f'installer.{suffix}.template').read_text(encoding='utf8')
        for key, value in substitutions.items():
            content = content.replace(f'@{key}@', value)
        if re.search(r'@[A-Z_]+@', content):
            raise ValueError('unexpanded installer placeholder')
        (directory / f'insum-installer.{suffix}').write_bytes(content.encode('utf8'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('directory', type=Path)
    parser.add_argument('tag')
    args = parser.parse_args()
    if not re.fullmatch(r'[A-Za-z0-9._-]+', args.tag):
        parser.error('invalid release tag')
    generate(args.directory, f'https://github.com/inscriptum/insum/releases/download/{args.tag}')
