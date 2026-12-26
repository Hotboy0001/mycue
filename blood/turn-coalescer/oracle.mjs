import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const raw = fs.readFileSync(0, 'utf8');
const req = JSON.parse(raw);
const modUrl = pathToFileURL(path.resolve('electron/audio/openaiTranscriptTurnCoalescer.ts')).href;

try {
  const { OpenAITranscriptTurnCoalescer } = await import(modUrl);
  if (req.fn !== 'replayTurnEvents') {
    process.stdout.write(JSON.stringify({ ok: false, error: { type: 'UnknownFunction', message: String(req.fn) }, stdout: '', stderr: '' }));
  } else {
    const events = Array.isArray(req.args?.[0]) ? req.args[0] : [];
    const c = new OpenAITranscriptTurnCoalescer();
    const out = [];
    for (const ev of events) {
      if (ev.op === 'start') out.push(c.onSpeechStarted());
      else if (ev.op === 'delta') out.push(c.onDelta(ev.text ?? ''));
      else if (ev.op === 'completed') out.push(c.onCompleted(ev.text ?? ''));
      else if (ev.op === 'stop') out.push(c.onSpeechStopped());
      else if (ev.op === 'take_awaited') out.push(c.takeAwaitedFinal());
      else if (ev.op === 'flush') out.push(c.flush());
      else if (ev.op === 'reset') { c.reset(); out.push(null); }
    }
    process.stdout.write(JSON.stringify({ ok: true, value: out, stdout: '', stderr: '' }));
  }
} catch (err) {
  process.stdout.write(JSON.stringify({
    ok: false,
    error: { type: err?.name || 'Error', message: String(err?.message || err) },
    stdout: '',
    stderr: '',
  }));
}
