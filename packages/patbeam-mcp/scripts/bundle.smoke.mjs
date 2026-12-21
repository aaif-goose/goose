// Starts the bundled server through the launcher of the app, as on a computer with no Node.js.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'patbeam-bundle-'));
const binDir = process.env.PATBEAM_BIN_DIR ?? path.join(temp, 'bin');
const matter = path.join(temp, 'matter');
let server;
let stderr = '';
let nextId = 1;
const pending = new Map();

function request(method, params) {
  const id = nextId++;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    server.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
  });
}

async function callTool(name, args) {
  const result = await request('tools/call', { name, arguments: args });
  const text = result.content.map((part) => part.text ?? '').join('\n');
  assert.ok(!result.isError, `${name}: ${text}`);
  return text;
}

before(async () => {
  if (!process.env.PATBEAM_BIN_DIR) {
    fs.mkdirSync(binDir);
    fs.copyFileSync(
      path.join(root, '../../ui/desktop/src/bin/patbeam-mcp'),
      path.join(binDir, 'patbeam-mcp')
    );
    execFileSync(
      process.execPath,
      [path.join(root, 'scripts/bundle.mjs'), '--out', path.join(binDir, 'patbeam-mcp-dist')],
      { stdio: 'inherit' }
    );
  }
  fs.mkdirSync(matter);
  fs.copyFileSync(path.join(root, 'fixtures/ep-sample.pdf'), path.join(matter, 'D1.pdf'));

  server = spawn(path.join(binDir, 'patbeam-mcp'), [], {
    cwd: matter,
    env: { PATH: '/usr/bin:/bin', HOME: temp },
  });
  server.stderr.on('data', (chunk) => (stderr += chunk));
  server.on('exit', (code) => {
    for (const { reject } of pending.values()) {
      reject(new Error(`the server stopped with code ${code}: ${stderr}`));
    }
  });
  createInterface({ input: server.stdout }).on('line', (line) => {
    const message = JSON.parse(line);
    const waiting = pending.get(message.id);
    pending.delete(message.id);
    if (message.error) waiting?.reject(new Error(JSON.stringify(message.error)));
    else waiting?.resolve(message.result);
  });
  await request('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'smoke', version: '1' },
  });
  server.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
});

after(() => {
  server?.kill();
  fs.rmSync(temp, { recursive: true, force: true });
});

test('offers the office tools and the document tools', async () => {
  const { tools } = await request('tools/list', {});
  const names = tools.map((tool) => tool.name);
  for (const name of ['search_patents', 'get_claims', 'read_pdf', 'find_passage', 'write_docx']) {
    assert.ok(names.includes(name), `missing ${name}`);
  }
});

test('reads the text of a PDF', async () => {
  assert.match(await callTool('read_pdf', { file_path: 'D1.pdf' }), /--- Page 1 ---\\n\w/);
});

test('finds the exact passage that the app links to', async () => {
  const text = await callTool('find_passage', {
    file: 'D1.pdf',
    quote: 'Mitteilung gemäß Artikel 94 (3) EPÜ',
  });
  assert.match(text, /patbeam:\/\/open\?/);
});

test('writes a Word document and reads it back', async () => {
  await callTool('write_docx', { file_path: 'memo.docx', title: 'Memo', markdown: 'Claim 1 is novel.' });
  assert.match(await callTool('read_docx', { file_path: 'memo.docx' }), /Claim 1 is novel\./);
});
