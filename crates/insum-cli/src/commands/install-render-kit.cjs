'use strict';
// Kept dependency-free: this program runs with Node.js, never npm or package scripts.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const https = require('node:https');
const zlib = require('node:zlib');
const { pathToFileURL } = require('node:url');
// Rust embeds the same pin and passes it to the bundled -e installer.
const PIN = process.argv[1] === '--insum-install-render-kit' ? JSON.parse(process.argv[4]) : require('./render-kit-pin.json');
const MAX_ARCHIVE = 64 * 1024 * 1024, MAX_UNPACKED = 128 * 1024 * 1024;
function exactVersion(version) {
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version)) throw Error('Expected an exact release version in MAJOR.MINOR.PATCH format');
  return version;
}
function get(url, max) {
  const u = new URL(url);
  if (u.protocol !== 'https:' || u.hostname !== 'registry.npmjs.org' || u.username || u.password || u.port) throw Error('Untrusted registry URL');
  return new Promise((resolve, reject) => {
    const req = https.get(u, { timeout: 30000 }, res => {
      if (res.statusCode !== 200) { res.resume(); reject(Error(`Registry returned HTTP ${res.statusCode}`)); return; }
      const parts = []; let size = 0;
      res.on('data', b => { size += b.length; if (size > max) { req.destroy(Error('Registry response exceeds limit')); return; } parts.push(b); });
      res.on('end', () => resolve(Buffer.concat(parts))); res.on('error', reject);
    });
    req.on('timeout', () => req.destroy(Error('Registry request timed out'))); req.on('error', reject);
  });
}
function safeName(name) {
  if (!name || name.includes('\\') || name.includes('\0') || name.startsWith('/') || name.split('/').some(p => !p || p === '.' || p === '..' || p.includes(':') || /[. ]$/.test(p) || /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i.test(p))) throw Error(`Unsafe archive path: ${name}`);
  return name;
}
function unpack(bytes, dir) {
  const data = zlib.gunzipSync(bytes, { maxOutputLength: MAX_UNPACKED });
  const used = new Set(); let pos = 0, ended = false, count = 0;
  const string = b => b.toString('utf8').replace(/\0.*$/s, '');
  while (pos + 512 <= data.length) {
    const h = data.subarray(pos, pos + 512); pos += 512;
    if (h.every(v => v === 0)) { ended = true; break; }
    const rawSum = string(h.subarray(148, 156)).trim();
    if (!/^[0-7]+$/.test(rawSum)) throw Error('Invalid tar header checksum');
    let sum = 0; for (let i = 0; i < 512; i++) sum += i >= 148 && i < 156 ? 32 : h[i];
    if (sum !== parseInt(rawSum, 8)) throw Error('Tar header checksum mismatch');
    const rawSize = string(h.subarray(124, 136)).trim();
    if (!/^[0-7]+$/.test(rawSize)) throw Error('Invalid tar member size');
    const size = parseInt(rawSize, 8), type = h[156], prefix = string(h.subarray(345, 500));
    const name = (prefix ? prefix + '/' : '') + string(h.subarray(0, 100));
    if (!name.startsWith('package/')) throw Error('Unexpected tar layout');
    const rel = safeName(name.slice(8).replace(/\/$/, ''));
    const key = rel.toLowerCase(); if (used.has(key)) throw Error(`Duplicate archive path: ${rel}`); used.add(key);
    if (++count > 10000 || !Number.isSafeInteger(size) || size > MAX_UNPACKED || pos + size > data.length) throw Error('Invalid tar member bounds');
    const target = path.join(dir, ...rel.split('/'));
    if (type === 53) { if (size !== 0) throw Error('Invalid tar directory'); fs.mkdirSync(target, { recursive: true }); }
    else if (type === 48 || type === 0) { fs.mkdirSync(path.dirname(target), { recursive: true }); fs.writeFileSync(target, data.subarray(pos, pos + size), { flag: 'wx', mode: 0o600 }); }
    else throw Error('Archive links and special files are forbidden');
    pos += Math.ceil(size / 512) * 512;
  }
  if (!ended) throw Error('Truncated tar archive');
}
function nodeSupported(range, version) {
  const current = version.split('.').map(Number);
  if (current.length !== 3 || current.some(n => !Number.isSafeInteger(n) || n < 0)) return false;
  const terms = range.split('||').map(s => s.trim());
  if (!terms.length) return false;
  let matched = false;
  for (const term of terms) {
    const m = /^(\^|>=)(0|[1-9]\d*)\.(0|[1-9]\d*)(?:\.(0|[1-9]\d*))?$/.exec(term);
    if (!m) throw Error('Unsupported Node.js version range');
    const minimum = [+m[2], +m[3], +(m[4] || 0)];
    if (minimum.some(n => !Number.isSafeInteger(n))) throw Error('Invalid Node.js version range');
    const atLeast = current[0] > minimum[0] || (current[0] === minimum[0] && (current[1] > minimum[1] || (current[1] === minimum[1] && current[2] >= minimum[2])));
    if (atLeast && (m[1] === '>=' || (minimum[0] > 0 && current[0] === minimum[0]))) matched = true;
  }
  return matched;
}
function validateFiles(dir, version) {
  const readJson = n => JSON.parse(fs.readFileSync(path.join(dir, n), 'utf8'));
  const manifest = readJson('MANIFEST.json'), pkg = readJson('package.json');
  if (pkg.name !== '@insum/render-kit' || pkg.version !== version || manifest.kit !== 'inscriptum-export-node' || manifest.kitVersion !== version || manifest.schema?.plugin_version !== version) throw Error('Kit version or identity mismatch');
  if (manifest.inputContract !== 'inscriptum.node-renderer/input@1' || manifest.outputContract !== 'inscriptum.node-renderer/output@1' || manifest.pageMigrations?.inputContract !== 'inscriptum.page-migrations/input@1' || manifest.pageMigrations?.outputContract !== 'inscriptum.page-migrations/output@1') throw Error('Unsupported kit contracts');
  if (typeof manifest.nodeEngines?.range !== 'string' || pkg.engines?.node !== manifest.nodeEngines.range || !nodeSupported(manifest.nodeEngines.range, process.versions.node)) throw Error(`Unsupported Node.js ${process.versions.node}; kit requires ${manifest.nodeEngines?.range || 'a valid version range'}`);
  const versions = manifest.supportedPageSchemaVersions;
  if (!versions || !Number.isInteger(versions.title) || !Number.isInteger(versions.plain) || versions.title < 1 || versions.plain < 1) throw Error('Missing supported page schema versions');
  if (!manifest.checksums || typeof manifest.checksums !== 'object') throw Error('Missing kit checksums');
  for (const [name, hash] of Object.entries(manifest.checksums)) {
    safeName(name);
    if (typeof hash !== 'string' || !/^sha256:[a-f0-9]{64}$/.test(hash)) throw Error('Invalid checksum');
    const actual = 'sha256:' + crypto.createHash('sha256').update(fs.readFileSync(path.join(dir, ...name.split('/')))).digest('hex');
    if (actual !== hash) throw Error(`Kit checksum mismatch: ${name}`);
  }
  for (const required of ['entry.mjs', 'schema.json', 'page-migrations.mjs']) if (!manifest.checksums[required]) throw Error(`Missing checksum for ${required}`);
  const schema = readJson('schema.json');
  const validIdentity = value => value && typeof value.schema_id === 'string' && value.schema_id.length > 0 && Number.isInteger(value.schema_version) && value.schema_version > 0 && typeof value.schema_hash === 'string' && /^sha256:[a-f0-9]{64}$/.test(value.schema_hash);
  if (!validIdentity(schema) || !validIdentity(manifest.schema) || schema.schema_id !== manifest.schema.schema_id || schema.schema_version !== manifest.schema.schema_version || schema.schema_hash !== manifest.schema.schema_hash) throw Error('Kit schema mismatch');
  const css = fs.readFileSync(path.join(dir, 'assets', 'main.css'));
  const sri = 'sha384-' + crypto.createHash('sha384').update(css).digest('base64');
  if (manifest.stylesheet?.integrity !== sri || manifest.stylesheet?.url !== `https://cdn.jsdelivr.net/npm/@insum/render-kit@${version}/assets/main.css`) throw Error('Kit stylesheet mismatch');
  return manifest;
}
async function smoke(dir, manifest) {
  const kit = await import(pathToFileURL(path.join(dir, 'entry.mjs')).href);
  if (kit.NODE_RENDERER_INPUT_CONTRACT !== manifest.inputContract || kit.NODE_RENDERER_OUTPUT_CONTRACT !== manifest.outputContract || kit.PAGE_MIGRATIONS_INPUT_CONTRACT !== manifest.pageMigrations.inputContract || kit.PAGE_MIGRATIONS_OUTPUT_CONTRACT !== manifest.pageMigrations.outputContract) throw Error('Kit exports do not match contracts');
  const doc = {type:'plainDoc', content:[{type:'noteTitle', content:[{type:'text',text:'Smoke'}]},{type:'paragraph',content:[{type:'text',text:'Renderer works'}]}]};
  const migration = await kit.migratePageDocument({contract:kit.PAGE_MIGRATIONS_INPUT_CONTRACT,order:1,schema:'plain',schemaVersion:manifest.supportedPageSchemaVersions.plain,document:doc});
  if (!migration.ok || !migration.document) throw Error('Kit migration smoke test failed');
  const output = await kit.renderNodeExport({contract:kit.NODE_RENDERER_INPUT_CONTRACT,title:'Smoke',created:'2026-01-01T00:00:00.000Z',modified:'2026-01-01T00:00:00.000Z',pages:[{order:1,title:'Smoke',document:migration.document}],images:[]});
  const index = Array.isArray(output?.files) && output.files.find(f => f?.name === 'index.html');
  const data = index?.data;
  if (output?.contract !== manifest.outputContract || !output.html?.includes('Renderer works') || typeof data !== 'string' || !data || !/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(data) || Buffer.from(data, 'base64').toString('base64') !== data || !Buffer.from(data, 'base64').includes(Buffer.from('Renderer works'))) throw Error('Kit render smoke test failed');
}
async function install(version, root, fetchBytes = get, beforeActivate = () => {}) {
  exactVersion(version);
  const meta = JSON.parse((await fetchBytes(`https://registry.npmjs.org/@insum%2frender-kit/${version}`, 2 * 1024 * 1024)).toString('utf8'));
  const url = `https://registry.npmjs.org/@insum/render-kit/-/render-kit-${version}.tgz`;
  if (meta.name !== '@insum/render-kit' || meta.version !== version || meta.dist?.tarball !== url || !/^sha512-[A-Za-z0-9+/]{86}==$/.test(meta.dist?.integrity || '')) throw Error('Invalid registry metadata');
  if (version === PIN.version && meta.dist.integrity !== PIN.integrity) throw Error('Pinned registry integrity mismatch');
  const bytes = await fetchBytes(url, MAX_ARCHIVE);
  if ('sha512-' + crypto.createHash('sha512').update(bytes).digest('base64') !== meta.dist.integrity) throw Error('Tarball integrity mismatch');
  fs.mkdirSync(root, { recursive: true, mode: 0o700 });
  const stage = fs.mkdtempSync(path.join(root, '.staging-')); let published = false;
  try {
    unpack(bytes, stage); const manifest = validateFiles(stage, version); await smoke(stage, manifest);
    const id = `kit-${version}-${crypto.randomBytes(12).toString('hex')}`;
    const final = path.join(root, id); fs.renameSync(stage, final); published = true;
    await beforeActivate();
    const pointer = path.join(root, `.current-${crypto.randomBytes(12).toString('hex')}`);
    try { fs.writeFileSync(pointer, id + '\n', { flag:'wx', mode:0o600 }); fs.renameSync(pointer, path.join(root, 'current')); }
    finally { fs.rmSync(pointer, { force:true }); }
    return { api_version:1, installed:true, version, path:final, integrity:meta.dist.integrity };
  } finally { if (!published) fs.rmSync(stage, { recursive:true, force:true }); }
}
module.exports = { install, unpack, validateFiles, exactVersion, nodeSupported, PIN };
if (process.argv[1] === '--insum-install-render-kit') {
  install(process.argv[2] || PIN.version, process.argv[3]).then(v => console.log(JSON.stringify(v))).catch(e => { console.error(String(e.message || e)); process.exitCode = 1; });
}
