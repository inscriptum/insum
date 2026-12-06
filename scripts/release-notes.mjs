#!/usr/bin/env node
// Append the custom installers to the release notes cargo-dist generated.
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { releaseUrl } from './generate-installers.mjs';

const marker = '<!-- insum-custom-installers -->';
export function addInstallers(body, tag) {
  const url = releaseUrl(tag);
  if (body.includes(marker)) return body;
  if (!body.trim()) throw new Error('Release notes are empty');
  const section = `${marker}\n\n### Install via shell (macOS and Linux)\n\n\`\`\`sh\ncurl --proto '=https' --tlsv1.2 -LsSf ${url}/insum-installer.sh | sh\n\`\`\`\n\n### Install via PowerShell (Windows)\n\n\`\`\`powershell\npowershell -ExecutionPolicy Bypass -c "irm ${url}/insum-installer.ps1 | iex"\n\`\`\`\n`;
  const install = body.search(/^## Install /m);
  if (install < 0) throw new Error('Missing cargo-dist install section');
  const next = body.indexOf('\n', install);
  if (next < 0) throw new Error('Malformed cargo-dist install section');
  return `${body.slice(0, next + 1)}\n${section}\n${body.slice(next + 1).replace(/^\n/, '')}`;
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    if (process.argv.length !== 3) throw new Error('Usage: release-notes.mjs TAG');
    process.stdout.write(addInstallers(readFileSync(0, 'utf8'), process.argv[2]));
  } catch (error) { console.error(error.message); process.exitCode = 1; }
}
