#!/usr/bin/env node
/**
 * Fast electron build using esbuild (transpile-only, no type checking).
 * ~10-50x faster than `tsc` for dev builds.
 * Run `npm run typecheck:electron` separately for type safety.
 */

const { build, context } = require('esbuild');

// `--watch` replaces the old `tsc -p electron/tsconfig.json --watch` script. That
// script emitted via tsc, which is incompatible with module:"Preserve" (the
// TS7-legal setting) — and tsc has not been the emitter for dist-electron for a
// long time anyway. Type-checking in watch mode is `tsc --noEmit --watch`.
const WATCH = process.argv.includes('--watch');
const BUILD_ALL_ENTRIES = process.env.MYCUE_BUILD_ALL_ENTRIES === '1' || process.argv.includes('--all');
const path = require('path');
const fs = require('fs');

const rootDir = path.resolve(__dirname, '..');
const outDir = path.resolve(rootDir, 'dist-electron');

// Actual runtime entrypoints executed by Electron (main, preload, worker threads,
// extension host, audio capture fallback). Bundling only these cuts build time
// from ~150s down to ~1s while producing the exact same runtime application.
// Pass --all or MYCUE_BUILD_ALL_ENTRIES=1 when legacy scripts import individual
// files directly from dist-electron/.
const RUNTIME_ENTRYPOINTS = [
  'electron/main.ts',
  'electron/preload.ts',
  'electron/audio/whisper/whisperWorker.ts',
  'electron/audio/fallback/captureHost.ts',
  'electron/llm/routing/routerWorker.ts',
  'electron/rag/providers/localEmbeddingWorker.ts',
  'electron/rag/localRerankerWorker.ts',
  'electron/rag/ggufRerankerWorker.ts',
  'electron/services/extensions/host/bootstrap.ts',
];

const entryPoints = [];

// A test build transpiles each module once. Copy non-TypeScript modules
// without bundling them into every caller, so they retain their normal paths.
const copiedModules = [];
function collectModules(dir) {
  for (const file of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, file.name);
    if (file.isDirectory()) {
      if (!['__tests__', 'fixtures', 'test-fixtures', 'node_modules'].includes(file.name)) {
        collectModules(fullPath);
      }
    } else if (/\.tsx?$/.test(file.name) && !file.name.endsWith('.d.ts')) {
      entryPoints.push(path.relative(rootDir, fullPath));
    } else if (/\.(?:mjs|cjs|js|json|proto|html)$/.test(file.name)) {
      copiedModules.push(path.relative(rootDir, fullPath));
    }
  }
}

if (BUILD_ALL_ENTRIES) {
  for (const directory of ['electron', 'src/lib', 'src/types']) {
    collectModules(path.join(rootDir, directory));
  }
} else {
  for (const relativePath of RUNTIME_ENTRYPOINTS) {
    if (fs.existsSync(path.resolve(rootDir, relativePath))) entryPoints.push(relativePath);
  }
}

for (const argument of process.argv.filter(value => value.startsWith('--entry='))) {
  const relativePath = argument.slice('--entry='.length);
  if (!relativePath.startsWith('electron/') || !relativePath.endsWith('.ts') || !fs.existsSync(path.resolve(rootDir, relativePath))) {
    throw new Error(`Invalid Electron test entrypoint: ${relativePath}`);
  }
  if (!entryPoints.includes(relativePath)) entryPoints.push(relativePath);
}

const start = Date.now();

// Calendar sync's Google client secret is baked in here rather than committed:
// see scripts/lib/calendar-client-secret.cjs. Empty when unset, which leaves
// calendar sync unable to connect; scripts/package-app.js refuses to package an
// installer from such a build.
const {
  BAKED_EXPRESSION: CALENDAR_SECRET_EXPRESSION,
  ENV_NAME: CALENDAR_SECRET_ENV,
  resolveCalendarClientSecret,
} = require('./lib/calendar-client-secret.cjs');
const calendarClientSecret = resolveCalendarClientSecret(rootDir);
if (!calendarClientSecret) {
  console.warn(`[build-electron] ${CALENDAR_SECRET_ENV} is not set (env or .env): calendar sync will not connect in this build.`);
}

// Outlook calendar's Microsoft app registration (a public client: an ID, no
// secret), baked in the same way. Not a secret, so it may also live in .env.
// Empty leaves the Outlook row in Settings disabled with a one-line note; see
// docs/microsoft-calendar-setup.md.
const { resolveMicrosoftCalendarConfig, MICROSOFT_ID_EXPRESSION, MICROSOFT_TENANT_EXPRESSION } = require('./lib/microsoft-calendar-client.cjs');
const microsoftCalendar = resolveMicrosoftCalendarConfig(rootDir);
if (!microsoftCalendar.clientId) {
  console.warn('[build-electron] MICROSOFT_CALENDAR_CLIENT_ID is not set (env or .env): the Outlook calendar row will be disabled in this build.');
}

const buildOptions = {
  entryPoints,
  define: {
    [CALENDAR_SECRET_EXPRESSION]: JSON.stringify(calendarClientSecret),
    [MICROSOFT_ID_EXPRESSION]: JSON.stringify(microsoftCalendar.clientId),
    [MICROSOFT_TENANT_EXPRESSION]: JSON.stringify(microsoftCalendar.tenant),
  },
  bundle: !BUILD_ALL_ENTRIES, // Runtime: bundle the entrypoints. Tests: transpile the shared graph.
  outdir: outDir,
  outbase: rootDir,       // preserve directory structure (electron/main.ts → dist-electron/electron/main.js)
  platform: 'node',
  target: 'node20',
  format: 'cjs',          // Electron loads package.json main as CommonJS in this repo
                          // (package.json has no "type": "module").
  ...(!BUILD_ALL_ENTRIES ? { external: [
    'electron',
    'better-sqlite3',
    'keytar',
    'sqlite-vec',
    '@vectorize-io/hindsight-client',
    // onnxruntime-node ships a compiled `.node` binary. Every other ONNX
    // consumer in this codebase (Whisper, LocalReranker, LocalEmbeddingProvider,
    // LocalEmbeddingProvider) only reaches it indirectly through @huggingface/transformers'
    // own dynamic loading, which doesn't trip esbuild's bundler. The Nemotron
    // ONNX modules (electron/audio/whisper/nemotron/) are the first place
    // with a direct static `import ... from 'onnxruntime-node'`, and esbuild
    // can't bundle a native binary — it throws "No loader configured for
    // .node files". Externalizing keeps it loadable from node_modules at
    // runtime instead. (onnxruntime-common is a transitive dep of
    // onnxruntime-node but does NOT need to be listed here: once
    // onnxruntime-node itself is external, esbuild never traverses into its
    // internals to see the nested `require('onnxruntime-common')` call —
    // verified empirically by removing it and rebuilding clean, and by
    // confirming no first-party file imports onnxruntime-common directly.)
    'onnxruntime-node',
    // The Auto Answer decider's own runtime (onnxruntime-node 1.24.3 under an npm alias),
    // loaded only inside the decider's utility process. See deciderRuntime.ts.
    'onnxruntime-node-decider',
    // Heavy native ESM modules with `import.meta.url`-dependent init. Keeping
    // them external lets Node's loader give them a real `import.meta.url`,
    // which the bundled version can't (esbuild's CJS target sets
    // `import_meta = {}`). pdfjs-dist's legacy build runs a canvas/DOMMatrix
    // polyfill block at module-init that uses
    // `createRequire(import.meta.url)` to load `@napi-rs/canvas`; the
    // bundled version breaks this and `new DOMMatrix()` then throws
    // "DOMMatrix is not a constructor" at line 15620 (`const SCALE_MATRIX
    // = new DOMMatrix();`). The bundling also breaks pdf-parse@2.x's
    // fake-worker bootstrap (workerSrc resolves to a non-existent
    // dist-electron/electron/pdf.worker.mjs). Externalizing keeps them
    // loadable from node_modules at runtime, where the real polyfill chain
    // works and our pinPdfjsWorkerSrcOnce() helper can resolve the real
    // worker file.
    'pdfjs-dist',
    'pdf-parse',
    'mammoth',
    // sharp 0.35 requires its prebuilt binding through STATIC paths
    // (`require('./lib/sharp-darwin-arm64-<version>.node')` inside each
    // @img/sharp-<platform> package) so that bundlers can follow them. esbuild
    // does follow them and stops with "No loader is configured for .node
    // files". Up to 0.34 the binding was reached through a template-string
    // require esbuild could not resolve, so sharp's JavaScript was inlined and
    // the binding was still found in node_modules at runtime. Externalizing
    // keeps the same runtime lookup: sharp and @img/** are shipped in
    // node_modules and listed in build.asarUnpack.
    'sharp',
  ] } : {}),
  sourcemap: !BUILD_ALL_ENTRIES && process.env.MYCUE_SOURCEMAPS === '1',
  jsx: 'automatic',
  loader: {
    '.ts': 'ts',
    '.js': 'js',
  },
  // Compare before writing so an unchanged test build does not rewrite files.
  write: WATCH,
  logLevel: 'warning',
};

const onFailure = (err) => {
  console.error('[build-electron] Build failed:', err.message);
  process.exit(1);
};

// Non-JS assets esbuild does not know about. These must be copied on EVERY
// build path — a one-off copy in the non-watch branch left `npm run watch`
// (after a clean) with a dist-electron that has no .proto, so NVIDIA speech
// died at runtime with an ENOENT pointing at the missing file rather than at
// the build.
const ASSETS = [
  { from: 'electron/audio/riva_asr.proto', to: 'electron/audio/riva_asr.proto' },
  // Page of the Chromium audio capture fallback (electron/audio/fallback/captureHost.ts).
  { from: 'electron/audio/fallback/capture.html', to: 'electron/audio/fallback/capture.html' },
];

const copyAssets = () => {
  const files = [...ASSETS, ...copiedModules.map(relativePath => ({ from: relativePath, to: relativePath }))];
  for (const asset of files) {
    const src = path.resolve(rootDir, asset.from);
    const dest = path.resolve(outDir, asset.to);
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    if (!fs.existsSync(dest) || !fs.readFileSync(src).equals(fs.readFileSync(dest))) fs.copyFileSync(src, dest);
  }
};

// The output directory is generated and ignored by Git. A mode change discards
// bundles produced by the other mode, including obsolete giant source maps.
const mode = BUILD_ALL_ENTRIES ? 'modules-v1' : 'runtime-v1';
const marker = path.join(outDir, '.mycue-build-mode');
if (!fs.existsSync(marker) || fs.readFileSync(marker, 'utf8') !== mode) {
  fs.rmSync(outDir, { recursive: true, force: true });
  fs.mkdirSync(outDir, { recursive: true });
  fs.writeFileSync(marker, mode);
}
function writeChangedFiles(result) {
  for (const file of result.outputFiles ?? []) {
    const bytes = Buffer.from(file.contents);
    if (fs.existsSync(file.path) && fs.readFileSync(file.path).equals(bytes)) continue;
    fs.mkdirSync(path.dirname(file.path), { recursive: true });
    fs.writeFileSync(file.path, bytes);
  }
}

if (WATCH) {
  context(buildOptions).then(async (ctx) => {
    await ctx.watch();
    copyAssets();
    // Deliberately no timing here: ctx.watch() returns once the watcher is armed,
    // and esbuild runs the first build asynchronously after that — printing an
    // elapsed time would report context setup, not a completed build.
    console.log('[build-electron] watching for changes...');
  }).catch(onFailure);
} else {
  build(buildOptions).then((result) => {
    writeChangedFiles(result);
    copyAssets();
    console.log(`[build-electron] Done in ${Date.now() - start}ms`);
  }).catch(onFailure);
}
