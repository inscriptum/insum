import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { gzipSync } from 'node:zlib';
const { install, unpack, validateFiles, nodeSupported, exactVersion, PIN } = createRequire(import.meta.url)('../../crates/insum-cli/src/commands/install-render-kit.cjs');
function tar(files) {
  const chunks = [];
  for (const [name, content] of Object.entries(files)) {
    const isLink = typeof content === 'object';
    const data = Buffer.from(isLink ? '' : content), h = Buffer.alloc(512);
    h.write(`package/${name}`, 0, 100); h.write('0000644\0', 100); h.write('0000000\0', 108); h.write('0000000\0', 116);
    h.write(data.length.toString(8).padStart(11, '0') + '\0', 124); h.write('00000000000\0', 136); h.fill(32, 148, 156); h[156] = isLink ? content.type.charCodeAt(0) : 48;
    if (isLink) h.write(content.target, 157, 100);
    h.write('ustar\0', 257); h.write('00', 263); let sum = 0; for (const b of h) sum += b;
    h.write(sum.toString(8).padStart(6, '0') + '\0 ', 148); chunks.push(h, data, Buffer.alloc((512 - data.length % 512) % 512));
  }
  return gzipSync(Buffer.concat([...chunks, Buffer.alloc(1024)]));
}
function fixture(mutate = () => {}) {
  const version = '1.2.3', css = 'body {}';
  const schema = JSON.stringify({schema_id:'inscriptum',schema_version:2,schema_hash:'sha256:' + 'a'.repeat(64)});
  const entry = `export const NODE_RENDERER_INPUT_CONTRACT='inscriptum.node-renderer/input@1', NODE_RENDERER_OUTPUT_CONTRACT='inscriptum.node-renderer/output@1', PAGE_MIGRATIONS_INPUT_CONTRACT='inscriptum.page-migrations/input@1', PAGE_MIGRATIONS_OUTPUT_CONTRACT='inscriptum.page-migrations/output@1'; export async function migratePageDocument({document}) { return {ok:true,document}; } export async function renderNodeExport() { return {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html',data:Buffer.from('Renderer works').toString('base64')}]}; }`;
  const files = {'entry.mjs':entry,'page-migrations.mjs':'', 'schema.json':schema, 'assets/main.css':css, 'package.json':JSON.stringify({name:'@insum/render-kit',version,engines:{node:'>=22.0.0'}})};
  const checksums = Object.fromEntries(['entry.mjs','page-migrations.mjs','schema.json'].map(n => [n, 'sha256:' + createHash('sha256').update(files[n]).digest('hex')]));
  files['MANIFEST.json'] = JSON.stringify({kit:'inscriptum-export-node',kitVersion:version,schema:{schema_id:'inscriptum',schema_version:2,schema_hash:'sha256:' + 'a'.repeat(64),plugin_version:version},inputContract:'inscriptum.node-renderer/input@1',outputContract:'inscriptum.node-renderer/output@1',pageMigrations:{inputContract:'inscriptum.page-migrations/input@1',outputContract:'inscriptum.page-migrations/output@1'},nodeEngines:{range:'>=22.0.0'},supportedPageSchemaVersions:{plain:4,title:5},checksums,stylesheet:{url:`https://cdn.jsdelivr.net/npm/@insum/render-kit@${version}/assets/main.css`,integrity:'sha384-'+createHash('sha384').update(css).digest('base64')}});
  mutate(files);
  const finalManifest = JSON.parse(files['MANIFEST.json']);
  for (const name of ['entry.mjs','page-migrations.mjs','schema.json']) finalManifest.checksums[name] = 'sha256:' + createHash('sha256').update(files[name]).digest('hex');
  files['MANIFEST.json'] = JSON.stringify(finalManifest);
  const archive = tar(files), integrity = 'sha512-' + createHash('sha512').update(archive).digest('base64');
  const meta = Buffer.from(JSON.stringify({name:'@insum/render-kit',version,dist:{tarball:`https://registry.npmjs.org/@insum/render-kit/-/render-kit-${version}.tgz`,integrity}}));
  return {version,archive,meta};
}
test('requires exact version and compatible Node', () => {
  assert.throws(() => exactVersion('latest')); assert.throws(() => exactVersion('../1.2.3')); assert.equal(exactVersion('1.2.3'), '1.2.3');
  const range = '^22.22.2 || ^24.15.0 || >=26.0.0';
  assert.equal(nodeSupported(range, '22.22.1'), false); assert.equal(nodeSupported(range, '22.22.2'), true);
  assert.equal(nodeSupported(range, '23.0.0'), false); assert.equal(nodeSupported(range, '24.15.0'), true);
  assert.equal(nodeSupported(range, '26.0.0'), true); assert.throws(() => nodeSupported('*', '24.0.0'));
});
test('verified installation and failed update retain previous pointer', async () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-kit-test-')), f = fixture();
  const fetch = async url => url.endsWith('.tgz') ? f.archive : f.meta;
  try {
    const a = await install(f.version, root, fetch), first = readFileSync(join(root, 'current'), 'utf8');
    assert.equal(a.installed, true); assert.ok(first.startsWith('kit-1.2.3-'));
    const b = await install(f.version, root, fetch); assert.notEqual(a.path, b.path);
    const second = readFileSync(join(root, 'current'), 'utf8'); assert.notEqual(first, second);
    await assert.rejects(install(f.version, root, fetch, () => { throw Error('interrupted'); }), /interrupted/);
    assert.equal(readFileSync(join(root, 'current'), 'utf8'), second);
    await assert.rejects(install(f.version, root, async url => url.endsWith('.tgz') ? Buffer.from('bad') : f.meta), /integrity/);
    assert.equal(readFileSync(join(root, 'current'), 'utf8'), second);
    const badMeta = Buffer.from(JSON.stringify({name:'@insum/render-kit', version:f.version,dist:{tarball:'https://evil.example/kit.tgz',integrity:'sha512-'+ 'A'.repeat(86)+'=='}}));
    await assert.rejects(install(f.version, root, async () => badMeta), /metadata/);
    assert.equal(readFileSync(join(root, 'current'), 'utf8'), second);
  } finally { rmSync(root, {recursive:true,force:true}); }
});
test('archive extraction rejects traversal, links and duplicate names', () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-kit-path-'));
  try {
    assert.throws(() => unpack(tar({'../escape':'x'}), root), /Unsafe/);
    for (const type of ['1', '2']) {
      assert.throws(() => unpack(tar({[`link-${type}`]:{type,target:'../outside'}}), root), /links and special files/);
      assert.equal(existsSync(join(root, `link-${type}`)), false);
    }
    assert.throws(() => unpack(tar({'a':'x','A':'y'}), root), /Duplicate/);
    const broken = Buffer.from(tar({'a':'x'})); broken[broken.length - 1] ^= 1;
    assert.throws(() => unpack(broken, root));
  } finally { rmSync(root, {recursive:true,force:true}); }
});

test('rejects missing or invalid schema identity before activation', () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-kit-schema-'));
  try {
    const f = fixture(); unpack(f.archive, root);
    const manifestPath = join(root, 'MANIFEST.json'), schemaPath = join(root, 'schema.json');
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
    const schema = JSON.parse(readFileSync(schemaPath, 'utf8'));
    for (const [field, invalid] of [['schema_id', ''], ['schema_version', 0], ['schema_hash', 'sha256:abc']]) {
      for (const value of [undefined, invalid]) {
        const badSchema = {...schema}, badManifest = structuredClone(manifest);
        if (value === undefined) { delete badSchema[field]; delete badManifest.schema[field]; }
        else { badSchema[field] = value; badManifest.schema[field] = value; }
        const bytes = JSON.stringify(badSchema);
        badManifest.checksums['schema.json'] = 'sha256:' + createHash('sha256').update(bytes).digest('hex');
        writeFileSync(schemaPath, bytes); writeFileSync(manifestPath, JSON.stringify(badManifest));
        assert.throws(() => validateFiles(root, f.version), /schema mismatch/);
      }
    }
  } finally { rmSync(root, {recursive:true,force:true}); }
});

test('schema identity mismatch on either side cannot replace the installed kit', async () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-kit-mismatch-'));
  try {
    const good = fixture();
    await install(good.version, root, async url => url.endsWith('.tgz') ? good.archive : good.meta);
    const previous = readFileSync(join(root, 'current'), 'utf8');
    for (const field of ['schema_id', 'schema_version', 'schema_hash']) {
      for (const side of ['schema.json', 'MANIFEST.json']) {
        const bad = fixture(files => {
          const object = JSON.parse(files[side]);
          const identity = side === 'schema.json' ? object : object.schema;
          identity[field] = field === 'schema_version' ? 3 : field === 'schema_hash' ? 'sha256:' + 'b'.repeat(64) : 'different';
          files[side] = JSON.stringify(object);
        });
        await assert.rejects(install(bad.version, root, async url => url.endsWith('.tgz') ? bad.archive : bad.meta), /schema mismatch/);
        assert.equal(readFileSync(join(root, 'current'), 'utf8'), previous);
      }
    }
  } finally { rmSync(root, {recursive:true,force:true}); }
});

test('malformed renderer smoke output cannot replace the installed kit', async () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-kit-output-'));
  try {
    const good = fixture();
    await install(good.version, root, async url => url.endsWith('.tgz') ? good.archive : good.meta);
    const previous = readFileSync(join(root, 'current'), 'utf8');
    for (const output of [
      {html:'Renderer works',files:[{name:'index.html',data:'YQ=='}]},
      {contract:'wrong',html:'Renderer works',files:[{name:'index.html',data:'YQ=='}]},
      {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html'}]},
      {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html',data:''}]},
      {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html',data:'YQ=='}]},
      {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html',data:'not-base64'}]},
      {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html',data:'YR=='}]},
    ]) {
      const bad = fixture(files => {
        files['entry.mjs'] = files['entry.mjs'].replace("return {contract:'inscriptum.node-renderer/output@1',html:'Renderer works',files:[{name:'index.html',data:Buffer.from('Renderer works').toString('base64')}]};", `return ${JSON.stringify(output)};`);
      });
      await assert.rejects(install(bad.version, root, async url => url.endsWith('.tgz') ? bad.archive : bad.meta), /render smoke test failed/);
      assert.equal(readFileSync(join(root, 'current'), 'utf8'), previous);
    }
  } finally { rmSync(root, {recursive:true,force:true}); }
});


test('pinned version rejects registry integrity that differs from the embedded pin', async () => {
  const root = mkdtempSync(join(tmpdir(), 'insum-kit-pin-'));
  try {
    const {version, integrity} = PIN;
    assert.match(version, /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/);
    assert.match(integrity, /^sha512-[A-Za-z0-9+/]{86}==$/);
    let calls = 0;
    const meta = Buffer.from(JSON.stringify({name:'@insum/render-kit',version,dist:{tarball:`https://registry.npmjs.org/@insum/render-kit/-/render-kit-${version}.tgz`,integrity:'sha512-'+ 'A'.repeat(86)+'=='}}));
    await assert.rejects(install(version, root, async () => { calls++; return meta; }), /Pinned registry integrity mismatch/);
    assert.equal(calls, 1);
    assert.equal(existsSync(join(root, 'current')), false);
  } finally { rmSync(root, {recursive:true,force:true}); }
});
