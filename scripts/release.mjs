#!/usr/bin/env node
import { readFileSync, writeFileSync, readdirSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const run = (cmd, args, options = {}) => execFileSync(cmd, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], ...options })?.trim() ?? '';
export function nextVersion(current, kind) {
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(current)) throw Error('Invalid current version');
  let [major, minor, patch] = current.split('.').map(Number);
  if (kind === 'major') { major++; minor = patch = 0; }
  else if (kind === 'minor') { minor++; patch = 0; }
  else if (kind === 'patch') patch++;
  else throw Error('Expected patch, minor or major');
  return [major, minor, patch].join('.');
}
export function releaseChangelog(text, version, date) {
  const match = text.match(/^## \[Unreleased\][^\n]*\n([\s\S]*?)(?=^## \[|$(?![\s\S]))/m);
  if (!match || !match[1].trim()) throw Error('Unreleased changelog is missing or empty');
  if (text.includes(`## [${version}]`)) throw Error('Version already in changelog');
  return text.replace(match[0], `## [Unreleased]\n\n## [${version}] - ${date}\n${match[1]}`);
}
export function main(kind) {
  if (run('git', ['status', '--porcelain'])) throw Error('Working tree must be clean');
  const cargo = readFileSync('Cargo.toml', 'utf8');
  const current = cargo.match(/\[workspace\.package\]\s*\nversion = "([^"]+)"/)?.[1];
  const version = nextVersion(current ?? '', kind);
  if (run('git', ['tag', '--list', version])) throw Error('Tag already exists');
  const cli = readFileSync('crates/insum-cli/Cargo.toml', 'utf8');
  const dependency = `insum-core = { path = "../insum-core", version = "${current}" }`;
  if (!cli.includes(dependency)) throw Error('Core dependency version does not match workspace');
  const changelog = releaseChangelog(readFileSync('CHANGELOG.md', 'utf8'), version, new Date().toISOString().slice(0, 10));
  writeFileSync('Cargo.toml', cargo.replace(`version = "${current}"`, `version = "${version}"`));
  writeFileSync('crates/insum-cli/Cargo.toml', cli.replace(dependency, dependency.replace(current, version)));
  writeFileSync('CHANGELOG.md', changelog);
  run('cargo', ['update', '--workspace']);
  for (const args of [['fmt', '--all', '--', '--check'], ['clippy', '--all-targets', '--all-features', '--', '-D', 'warnings'], ['test', '--workspace', '--all-features'], ['build', '--all-targets']]) run('cargo', args, { stdio: 'inherit' });
  run('node', ['--test', ...readdirSync('scripts/tests').filter(name => name.endsWith('.test.mjs')).map(name => `scripts/tests/${name}`)], { stdio: 'inherit' });
  const releaseFiles = ['Cargo.toml', 'Cargo.lock', 'crates/insum-cli/Cargo.toml', 'CHANGELOG.md'];
  const changed = execFileSync('git', ['status', '--porcelain', '-z'], { encoding: 'utf8' }).split('\0').filter(Boolean);
  if (changed.some(entry => entry.slice(0, 2) !== ' M' || !releaseFiles.includes(entry.slice(3)))) throw Error('Unexpected working tree changes during release checks');
  run('git', ['add', ...releaseFiles]);
  run('git', ['commit', '-m', `Release ${version}`], { stdio: 'inherit' });
  run('git', ['tag', '-a', version, '-m', `Release ${version}`]);
  console.log(`Release ${version} prepared. Publish with: git push origin HEAD --follow-tags`);
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try { if (process.argv.length > 3) throw Error('Usage: release.mjs [patch|minor|major]'); main(process.argv[2] ?? 'patch'); }
  catch (error) { console.error(error.message); process.exitCode = 1; }
}
