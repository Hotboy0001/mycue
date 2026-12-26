import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const raw = fs.readFileSync(0, 'utf8');
const req = JSON.parse(raw);
const modUrl = pathToFileURL(path.resolve('electron/audio/whisper/hallucinationFilter.ts')).href;

try {
  const mod = await import(modUrl);
  const fn = mod[req.fn];
  if (typeof fn !== 'function') {
    process.stdout.write(JSON.stringify({ ok: false, error: { type: 'UnknownFunction', message: String(req.fn) }, stdout: '', stderr: '' }));
  } else {
    const value = fn(...(Array.isArray(req.args) ? req.args : []));
    process.stdout.write(JSON.stringify({ ok: true, value, stdout: '', stderr: '' }));
  }
} catch (err) {
  process.stdout.write(JSON.stringify({
    ok: false,
    error: { type: err?.name || 'Error', message: String(err?.message || err) },
    stdout: '',
    stderr: '',
  }));
}
