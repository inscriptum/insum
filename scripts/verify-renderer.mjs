import { pathToFileURL } from 'node:url';
import { resolve } from 'node:path';

const entry = pathToFileURL(resolve(process.argv[2], 'entry.mjs')).href;
const { renderNodeExport, NODE_RENDERER_INPUT_CONTRACT } = await import(entry);
const result = await renderNodeExport({
  contract: NODE_RENDERER_INPUT_CONTRACT,
  title: 'Smoke test',
  created: '2026-01-01T00:00:00.000Z',
  modified: '2026-01-01T00:00:00.000Z',
  options: { showContents: true },
  pages: [{ order: 0, title: 'Smoke', document: { type: 'noteDoc', content: [
    { type: 'noteTitle', content: [{ type: 'text', text: 'Smoke' }] },
    { type: 'paragraph', content: [{ type: 'text', text: 'Renderer kit works' }] },
  ] } }],
  images: [],
});
if (!result.html.includes('Renderer kit works') || result.stats.pages !== 1 || result.warnings.length !== 0) {
  throw new Error('Renderer kit smoke export failed');
}
console.log('Renderer kit smoke export passed');
