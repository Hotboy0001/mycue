import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const esbuild = require('esbuild');

const raw = fs.readFileSync(0, 'utf8');
const req = JSON.parse(raw);
const srcPath = path.resolve('electron/context-intelligence/retrieval/bm25.ts');

try {
  const src = fs.readFileSync(srcPath, 'utf8');
  const { code } = esbuild.transformSync(src, { loader: 'ts', format: 'cjs', target: 'node22' });
  const mod = { exports: {} };
  const fnLoad = new Function('module', 'exports', code);
  fnLoad(mod, mod.exports);
  const { tokenize, Bm25Index, DEFAULT_BM25 } = mod.exports;

  const args = Array.isArray(req.args) ? req.args : [];
  if (req.fn === 'tokenize') {
    process.stdout.write(JSON.stringify({ ok: true, value: tokenize(args[0]), stdout: '', stderr: '' }));
  } else if (req.fn === 'score' || req.fn === 'scoreNormalized') {
    const docs = Array.isArray(args[0]) ? args[0] : [];
    const query = typeof args[1] === 'string' ? args[1] : String(args[1] ?? '');
    const k1 = typeof args[2] === 'number' ? args[2] : DEFAULT_BM25.k1;
    const b = typeof args[3] === 'number' ? args[3] : DEFAULT_BM25.b;
    const idx = new Bm25Index(docs, { k1, b });
    const value = req.fn === 'scoreNormalized' ? idx.scoreNormalized(query) : idx.score(query);
    process.stdout.write(JSON.stringify({ ok: true, value, stdout: '', stderr: '' }));
  } else {
    process.stdout.write(JSON.stringify({ ok: false, error: { type: 'UnknownFunction', message: String(req.fn) }, stdout: '', stderr: '' }));
  }
} catch (err) {
  process.stdout.write(JSON.stringify({
    ok: false,
    error: { type: err?.name || 'Error', message: String(err?.message || err) },
    stdout: '',
    stderr: '',
  }));
}
