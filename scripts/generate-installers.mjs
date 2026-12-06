#!/usr/bin/env node
// Generate release installers bound to the platform archive hashes.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = dirname(fileURLToPath(import.meta.url));
export const ARCHIVES = {
  MAC_ARM_SHA256: 'insum-aarch64-apple-darwin.tar.xz',
  MAC_X64_SHA256: 'insum-x86_64-apple-darwin.tar.xz',
  LINUX_ARM_SHA256: 'insum-aarch64-unknown-linux-gnu.tar.xz',
  LINUX_X64_SHA256: 'insum-x86_64-unknown-linux-gnu.tar.xz',
  WINDOWS_SHA256: 'insum-x86_64-pc-windows-msvc.zip',
};

export function releaseUrl(tag) {
  if (!/^[A-Za-z0-9._+/-]+$/.test(tag)) throw new Error('invalid release tag');
  return `https://github.com/inscriptum/insum/releases/download/${encodeURIComponent(tag)}`;
}

export function generate(directory, baseUrl) {
  if (!/^https:\/\/[A-Za-z0-9._~%/-]+$/.test(baseUrl)) throw new Error('invalid release base URL');
  const substitutions = { BASE_URL: baseUrl };
  for (const [key, name] of Object.entries(ARCHIVES)) {
    substitutions[key] = createHash('sha256').update(readFileSync(join(directory, name))).digest('hex');
  }
  for (const suffix of ['sh', 'ps1']) {
    let content = readFileSync(join(root, `installer.${suffix}.template`), 'utf8');
    if (suffix === 'sh') content = content.replace('@PATH_SETUP@', readFileSync(join(root, 'path-setup.sh'), 'utf8'));
    for (const [key, value] of Object.entries(substitutions)) content = content.replaceAll(`@${key}@`, value);
    if (/@[A-Z_]+@/.test(content)) throw new Error('unexpanded installer placeholder');
    writeFileSync(join(directory, `insum-installer.${suffix}`), content);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    if (process.argv.length !== 4) throw new Error('Usage: generate-installers.mjs DIRECTORY TAG');
    generate(process.argv[2], releaseUrl(process.argv[3]));
  } catch (error) { console.error(error.message); process.exitCode = 1; }
}
