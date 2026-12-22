#!/usr/bin/env node
// Builds the self-contained patent server that ships inside the PatBeam desktop app: one bundled
// JavaScript file, the PDF assets it loads at run time, and a pinned Node.js. The app disables
// Electron's RunAsNode fuse, and an attorney's computer often has no Node.js or cannot download it.
//
// Usage: node scripts/bundle.mjs --out <folder> [--platform darwin|linux] [--arch arm64|x64]
import { build } from 'esbuild';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const NODE_VERSION = '24.22.3';
const NODE_SHA256 = {
  'darwin-arm64': 'ff6e17d4874b76d272212b908cc020d6e815fba5a6c7eaaa06add725840307fd',
  'darwin-x64': '977614af0504c81045e7fd85596dbca0e5f951b96681516dadafedcca8c447f7',
  'linux-arm64': '261af2af250dfd7e9f25cf151d1b2713a0adf8f10a9ad116c4947f68627affe8',
  'linux-x64': '061ec3e3062115705b56b51fa9cc330ab50d34b6969387d4e4b1a50c6809acc2',
};

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { values } = parseArgs({
  options: {
    out: { type: 'string' },
    platform: { type: 'string', default: process.platform },
    arch: { type: 'string', default: process.arch },
  },
});
const target = `${values.platform}-${values.arch}`;
if (!values.out) throw new Error('--out is required');
if (!NODE_SHA256[target]) throw new Error(`Unsupported target: ${target}`);

const outDir = path.resolve(values.out);
const stageDir = `${outDir}.tmp-${process.pid}`;
const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'patbeam-mcp-'));

async function downloadAndExtract(url, algorithm, expected, encoding) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  const bytes = Buffer.from(await response.arrayBuffer());
  const actual = createHash(algorithm).update(bytes).digest(encoding);
  if (actual !== expected) throw new Error(`${url}: expected ${algorithm} ${expected}, got ${actual}`);

  const dir = fs.mkdtempSync(path.join(tempDir, 'archive-'));
  const archive = path.join(dir, 'archive.tgz');
  fs.writeFileSync(archive, bytes);
  execFileSync('tar', ['-xzf', archive, '-C', dir, '--strip-components=1']);
  fs.rmSync(archive);
  return dir;
}

async function copyNode() {
  const name = `node-v${NODE_VERSION}-${target}`;
  const url = `https://nodejs.org/dist/v${NODE_VERSION}/${name}.tar.gz`;
  const dir = await downloadAndExtract(url, 'sha256', NODE_SHA256[target], 'hex');
  fs.copyFileSync(path.join(dir, 'bin', 'node'), path.join(stageDir, 'node'));
  return { name: `Node.js ${NODE_VERSION}`, dir };
}

// pdf.js needs this native package for `DOMMatrix`. It is taken from the lockfile, not from
// node_modules, because node_modules holds only the build of the computer that packages the app.
async function copyCanvas() {
  const lock = JSON.parse(fs.readFileSync(path.join(root, 'package-lock.json'), 'utf8'));
  const suffix = values.platform === 'linux' ? `${target}-gnu` : target;
  const notices = [];
  for (const name of ['@napi-rs/canvas', `@napi-rs/canvas-${suffix}`]) {
    const entry = lock.packages[`node_modules/${name}`];
    if (!entry) throw new Error(`${name} is not in package-lock.json`);
    const [algorithm, digest] = entry.integrity.split(/-(.*)/s);
    const dir = await downloadAndExtract(entry.resolved, algorithm, digest, 'base64');
    fs.cpSync(dir, path.join(stageDir, 'node_modules', name), { recursive: true });
    notices.push({ name: `${name} ${entry.version}`, dir });
  }
  return notices;
}

async function bundleServer() {
  const result = await build({
    absWorkingDir: root,
    entryPoints: ['src/bin.ts'],
    outfile: path.join(stageDir, 'bin.mjs'),
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: `node${NODE_VERSION}`,
    external: ['@napi-rs/canvas'],
    // CommonJS dependencies call `require` for Node.js built-ins, which an ES module does not have.
    banner: {
      js: "import { createRequire as __createRequire } from 'node:module';\nconst require = __createRequire(import.meta.url);",
    },
    legalComments: 'none',
    metafile: true,
    logLevel: 'warning',
  });

  const packages = new Map();
  for (const input of Object.keys(result.metafile.inputs)) {
    const match = input.match(/^(.*node_modules\/((?:@[^/]+\/)?[^/]+))\//);
    if (!match) continue;
    const dir = path.join(root, match[1]);
    const { version } = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
    packages.set(`${match[2]} ${version}`, dir);
  }
  return [...packages].map(([name, dir]) => ({ name, dir }));
}

function copyPdfAssets() {
  const require = createRequire(path.join(root, 'package.json'));
  // pdf.js and PDFium look for these files beside the module that loads them.
  fs.copyFileSync(
    require.resolve('pdfjs-dist/legacy/build/pdf.worker.mjs'),
    path.join(stageDir, 'pdf.worker.mjs')
  );
  const connectorsRequire = createRequire(
    path.join(root, 'node_modules/@flowleap/connectors/package.json')
  );
  const pdfium = path.dirname(connectorsRequire.resolve('@hyzyla/pdfium'));
  fs.copyFileSync(path.join(pdfium, 'pdfium.wasm'), path.join(stageDir, 'pdfium.wasm'));
}

function writeLicenses(packages) {
  const sections = packages
    .sort((a, b) => a.name.localeCompare(b.name))
    .map(({ name, dir }) => {
      const texts = fs
        .readdirSync(dir)
        .filter((file) => /^(licen[cs]e|notice|third_party_notices)/i.test(file))
        .map((file) => fs.readFileSync(path.join(dir, file), 'utf8').trim());
      if (texts.length === 0) {
        const manifest = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
        texts.push(`License: ${manifest.license ?? 'not stated'}`);
      }
      return `${name}\n${'='.repeat(name.length)}\n\n${texts.join('\n\n')}`;
    });
  fs.writeFileSync(path.join(stageDir, 'THIRD_PARTY_LICENSES.txt'), `${sections.join('\n\n\n')}\n`);
}

try {
  fs.mkdirSync(stageDir, { recursive: true });
  const notices = await Promise.all([bundleServer(), copyCanvas(), copyNode()]);
  copyPdfAssets();
  writeLicenses(notices.flat());
  fs.rmSync(outDir, { recursive: true, force: true });
  fs.renameSync(stageDir, outDir);
  console.log(`patbeam-mcp for ${target}: ${outDir}`);
} finally {
  fs.rmSync(stageDir, { recursive: true, force: true });
  fs.rmSync(tempDir, { recursive: true, force: true });
}
