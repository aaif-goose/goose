import { spawn } from 'node:child_process';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { PATENT_EXTENSIONS_CATALOG } from '../../components/extensions/patentExtensionsCatalog';
import {
  DARKLINE_SCHEMAS,
  DarklineConfinementError,
  checkFilingPairPdf,
  detectDarkline,
  diffPdfBytesWithCurrentDarkline,
  diffPdfsWithDarkline,
  ocrPdfPageWithDarkline,
  resolveDarklineBinary,
} from './darkline';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const EP_SAMPLE_PDF = path.resolve(HERE, '../../../../../packages/patbeam-mcp/fixtures/ep-sample.pdf');
const SCANNED_SEED_PDF =
  '/Users/abdullahatrash/flowleap/firm-os/flowleap-seed-firm/matters/EP23771920/documents/19.pdf';

interface StubInvocation {
  argv: string[];
  cwd: string;
}

interface JsonRpcResponse {
  id?: number;
  result?: Record<string, unknown>;
  error?: { code?: number; message?: string };
}

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function fileExists(targetPath: string): Promise<boolean> {
  try {
    const stat = await fs.stat(targetPath);
    return stat.isFile();
  } catch {
    return false;
  }
}

/**
 * Builds a minimal standards-compliant single-page A4 PDF containing the given ASCII text lines.
 * Used for real `darkline diff` integration tests.
 */
function buildSimpleTextPdf(lines: readonly string[]): Buffer {
  const escapePdfText = (value: string) =>
    value.replace(/\\/g, '\\\\').replace(/\(/g, '\\(').replace(/\)/g, '\\)');

  const commands = ['BT', '/F1 12 Tf', '50 780 Td', '16 TL'];
  for (const line of lines) {
    commands.push(`(${escapePdfText(line)}) Tj`, 'T*');
  }
  commands.push('ET');
  const stream = commands.join('\n');

  const objects = [
    '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
    '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
    '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n',
    '4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
    `5 0 obj\n<< /Length ${Buffer.byteLength(stream, 'latin1')} >>\nstream\n${stream}\nendstream\nendobj\n`,
  ];

  let body = '%PDF-1.4\n';
  const offsets: number[] = [];
  for (const obj of objects) {
    offsets.push(Buffer.byteLength(body, 'latin1'));
    body += obj;
  }
  const xrefOffset = Buffer.byteLength(body, 'latin1');
  const trailer = [
    'xref',
    `0 ${objects.length + 1}`,
    '0000000000 65535 f ',
    ...offsets.map((offset) => `${String(offset).padStart(10, '0')} 00000 n `),
    'trailer',
    `<< /Size ${objects.length + 1} /Root 1 0 R >>`,
    'startxref',
    String(xrefOffset),
    '%%EOF\n',
  ].join('\n');

  return Buffer.from(body + trailer, 'latin1');
}

/**
 * Writes a real executable Node script acting as a fake `darkline 1.2.0` CLI binary.
 * Records every invocation (exact argv + cwd) to `DARKLINE_STUB_LOG`.
 */
async function createDarklineStub(dir: string): Promise<{ stubPath: string; logPath: string }> {
  const stubPath = path.join(dir, 'darkline-stub.cjs');
  const logPath = path.join(dir, 'invocations.jsonl');

  const script = `#!/usr/bin/env node
const fs = require('node:fs');

const argv = process.argv.slice(2);
const logPath = process.env.DARKLINE_STUB_LOG;
if (logPath) {
  fs.appendFileSync(logPath, JSON.stringify({ argv, cwd: process.cwd() }) + '\\n', 'utf8');
}

const mode = process.env.DARKLINE_STUB_MODE || 'ok';
const cmd = argv[0];

if (mode === 'slow') {
  setTimeout(() => {
    process.stdout.write(JSON.stringify({ schema: 'reader.info/1' }));
  }, 5000);
  return;
}

if (mode === 'fail') {
  process.stderr.write('simulated darkline failure\\n');
  process.exit(2);
}

if (mode === 'reader-error') {
  process.stdout.write(JSON.stringify({
    schema: 'reader.error/1',
    error: { code: 'page_out_of_range', message: 'page 99 is out of range 1-2' },
  }));
  process.exit(2);
}

if (mode === 'invalid-json') {
  process.stdout.write('not valid json {');
  process.exit(0);
}

if (cmd === '--version') {
  process.stdout.write('darkline 1.2.0\\n');
  process.exit(0);
}

if (cmd === 'info') {
  if (mode === 'schema-mismatch') {
    process.stdout.write(JSON.stringify({ schema: 'reader.info/2', page_count: 2 }));
    process.exit(0);
  }
  if (mode === 'non-compliant') {
    process.stdout.write(JSON.stringify({
      schema: 'reader.info/1',
      page_count: 2,
      encrypted: true,
      pages: [
        { page: 1, width: 595.28, height: 841.89 },
        { page: 2, width: 612, height: 792 },
      ],
    }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.info/1',
    page_count: 2,
    encrypted: false,
    pages: [
      { page: 1, width: 595.28, height: 841.89 },
      { page: 2, width: 595.0, height: 842.0 },
    ],
  }));
  process.exit(0);
}

if (cmd === 'fonts') {
  if (mode === 'fonts-schema-mismatch') {
    process.stdout.write(JSON.stringify({ schema: 'reader.fonts/2', fonts: [] }));
    process.exit(0);
  }
  if (mode === 'non-compliant') {
    process.stdout.write(JSON.stringify({
      schema: 'reader.fonts/1',
      fonts: [
        { name: 'TimesNewRomanPSMT', embedded: true, subset: true, type: 'TrueType' },
        { name: 'Helvetica', embedded: false, subset: false, type: 'Type1' },
        { name: 'Helvetica', embedded: false, subset: false, type: 'Type1' },
      ],
    }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.fonts/1',
    fonts: [
      { name: 'TimesNewRomanPSMT', embedded: true, subset: true, type: 'TrueType' },
      { name: 'ArialMT', embedded: true, subset: true, type: 'TrueType' },
    ],
  }));
  process.exit(0);
}

if (cmd === 'diff') {
  if (mode === 'schema-mismatch') {
    process.stdout.write(JSON.stringify({ schema: 'reader.diff/3', identical: false }));
    process.exit(1);
  }
  if (mode === 'identical') {
    process.stdout.write(JSON.stringify({
      schema: 'reader.diff/2',
      page_count_a: 2,
      page_count_b: 2,
      identical: true,
      summary: { inserts: 0, deletes: 0, changes: 0, moves: 0, text: 0, pages: 0, graphics: 0, forms: 0, annotations: 0 },
      pages: [{ a: 1, b: 1 }, { a: 2, b: 2 }],
      changes: [],
    }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.diff/2',
    page_count_a: 2,
    page_count_b: 2,
    identical: false,
    summary: { inserts: 1, deletes: 0, changes: 1, moves: 0, text: 2, pages: 0, graphics: 0, forms: 0, annotations: 0 },
    pages: [{ a: 1, b: 1 }, { a: 2, b: 2 }],
    changes: [
      {
        kind: 'change',
        on: 'text',
        page: 2,
        a: { page: 2, text: 'photopolymer resin' },
        b: { page: 2, text: 'photocurable polymer resin' },
      },
      {
        kind: 'insert',
        on: 'text',
        page: 2,
        b: { page: 2, text: 'cured by UV' },
      },
    ],
  }));
  // Real darkline diff exits 1 when differences are found.
  process.exit(1);
}

if (cmd === 'ocr') {
  if (mode === 'schema-mismatch') {
    process.stdout.write(JSON.stringify({ schema: 'reader.ocr/2', page: 3, lines: [] }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.ocr/1',
    page: 3,
    width: 595,
    height: 842,
    engine: 'vision:VNRecognizeTextRequest-r3',
    text: 'valve housing 14',
    lines: [
      {
        text: 'valve housing 14',
        words: [
          { text: 'valve', quad: [[72, 120], [118, 120], [118, 134], [72, 134]], confidence: 0.98 },
          { text: 'housing', quad: [[122, 120], [185, 120], [185, 134], [122, 134]], confidence: 0.96 },
          { text: '14', quad: [[190, 120], [208, 120], [208, 134], [190, 134]], confidence: 0.99 },
        ],
      },
    ],
  }));
  process.exit(0);
}

process.stderr.write('unexpected subcommand: ' + cmd + '\\n');
process.exit(2);
`;

  await fs.writeFile(stubPath, script, { encoding: 'utf8', mode: 0o755 });
  await fs.chmod(stubPath, 0o755);
  return { stubPath, logPath };
}

async function readInvocations(logPath: string): Promise<StubInvocation[]> {
  try {
    const content = await fs.readFile(logPath, 'utf8');
    return content
      .trim()
      .split('\n')
      .filter(Boolean)
      .map((line) => JSON.parse(line) as StubInvocation);
  } catch (error) {
    if ((error as { code?: string } | null)?.code === 'ENOENT') {
      return [];
    }
    throw error;
  }
}

async function setupWorkspace() {
  const root = await makeTempDir('patbeam-darkline-test-');
  const matterDir = path.join(root, 'matter-a');
  const binDir = path.join(root, 'bin');
  await fs.mkdir(matterDir, { recursive: true });
  await fs.mkdir(binDir, { recursive: true });

  await fs.writeFile(path.join(matterDir, 'Claims_clean.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');
  await fs.writeFile(path.join(matterDir, 'Claims_v1.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');
  await fs.writeFile(path.join(matterDir, 'Claims_v2.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');
  await fs.writeFile(path.join(matterDir, 'D1_scan.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');
  await fs.writeFile(path.join(matterDir, '-leading-dash.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');
  await fs.writeFile(path.join(root, 'outside.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');

  const { stubPath, logPath } = await createDarklineStub(binDir);
  const realMatterDir = await fs.realpath(matterDir);
  return { root, matterDir, realMatterDir, stubPath, logPath };
}

/**
 * Runs a sequential JSON-RPC session against a spawned `darkline mcp` server over stdio.
 */
async function runMcpSession(
  binaryPath: string,
  rootDir: string,
  requests: ReadonlyArray<Record<string, unknown>>
): Promise<Map<number, JsonRpcResponse>> {
  const expectedIds = new Set<number>();
  for (const req of requests) {
    if (typeof req.id === 'number') {
      expectedIds.add(req.id);
    }
  }

  return new Promise((resolve, reject) => {
    const proc = spawn(binaryPath, ['mcp', '--root', rootDir], {
      cwd: rootDir,
      stdio: ['pipe', 'pipe', 'pipe'],
      shell: false,
    });

    const responses = new Map<number, JsonRpcResponse>();
    let stdoutBuffer = '';
    let stderrText = '';
    let settled = false;

    const finish = (err?: Error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      proc.kill('SIGTERM');
      if (err) {
        reject(err);
      } else {
        resolve(responses);
      }
    };

    const timer = setTimeout(() => {
      finish(
        new Error(
          `Timed out waiting for darkline mcp JSON-RPC responses (received ${responses.size}/${expectedIds.size}; stderr: ${stderrText.trim()})`
        )
      );
    }, 10_000);

    proc.stderr.on('data', (chunk: Buffer) => {
      stderrText += chunk.toString('utf8');
    });

    proc.on('error', (error) => {
      finish(error);
    });

    proc.on('exit', (code) => {
      if (!settled && responses.size < expectedIds.size) {
        finish(
          new Error(
            `darkline mcp exited early with code ${String(code)} (stderr: ${stderrText.trim()})`
          )
        );
      }
    });

    proc.stdout.on('data', (chunk: Buffer) => {
      stdoutBuffer += chunk.toString('utf8');
      const lines = stdoutBuffer.split(/\r?\n/);
      stdoutBuffer = lines.pop() ?? '';

      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        try {
          const parsed = JSON.parse(trimmed) as JsonRpcResponse;
          if (typeof parsed.id === 'number') {
            responses.set(parsed.id, parsed);
          }
        } catch {
          // Ignore non-JSON noise if any.
        }
      }

      if (responses.size >= expectedIds.size) {
        finish();
      }
    });

    for (const req of requests) {
      proc.stdin.write(`${JSON.stringify(req)}\n`);
    }
  });
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('darkline CLI bridge', () => {
  it('detects the binary and reads its version', async () => {
    const { stubPath, logPath } = await setupWorkspace();
    const detected = await detectDarkline({
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath },
    });

    expect(detected).toEqual({
      available: true,
      binaryPath: stubPath,
      version: '1.2.0',
      rawVersionOutput: 'darkline 1.2.0',
    });

    const invocations = await readInvocations(logPath);
    expect(invocations).toHaveLength(1);
    expect(invocations[0].argv).toEqual(['--version']);
  });

  it('discovers darkline in $HOME/.local/bin even when PATH omits it', async () => {
    const fakeHome = await makeTempDir('patbeam-darkline-home-');
    const emptyPathDir = await makeTempDir('patbeam-darkline-empty-path-');
    const localBinDir = path.join(fakeHome, '.local', 'bin');
    await fs.mkdir(localBinDir, { recursive: true });

    const binName = process.platform === 'win32' ? 'darkline.exe' : 'darkline';
    const localDarkline = path.join(localBinDir, binName);
    await fs.writeFile(localDarkline, '#!/bin/sh\nprintf "darkline 1.2.0\\n"\n', {
      encoding: 'utf8',
      mode: 0o755,
    });
    await fs.chmod(localDarkline, 0o755);

    const env = { PATH: emptyPathDir, HOME: fakeHome };
    const resolved = await resolveDarklineBinary({ env });
    expect(resolved).toBe(localDarkline);

    if (process.platform !== 'win32') {
      const detected = await detectDarkline({
        env: { PATH: `/usr/bin:/bin`, HOME: fakeHome },
      });
      expect(detected).toEqual({
        available: true,
        binaryPath: localDarkline,
        version: '1.2.0',
        rawVersionOutput: 'darkline 1.2.0',
      });
    }
  });

  it('falls back cleanly with not-installed when the binary is absent', async () => {
    const { matterDir } = await setupWorkspace();
    const missingBinary = path.join(matterDir, 'does-not-exist-darkline');

    const detected = await detectDarkline({ binaryPath: missingBinary });
    expect(detected).toMatchObject({
      available: false,
      fallbackReason: 'not-installed',
    });

    const check = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: missingBinary,
    });
    expect(check).toMatchObject({
      available: false,
      fallbackReason: 'not-installed',
    });

    const diff = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v2.pdf', {
      binaryPath: missingBinary,
    });
    expect(diff).toMatchObject({
      available: false,
      fallbackReason: 'not-installed',
    });

    const diffBytes = await diffPdfBytesWithCurrentDarkline(
      matterDir,
      'Claims_v2.pdf',
      new TextEncoder().encode('%PDF-1.4\n%%EOF\n'),
      { binaryPath: missingBinary }
    );
    expect(diffBytes).toMatchObject({
      available: false,
      fallbackReason: 'not-installed',
    });

    const ocr = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 1, {
      binaryPath: missingBinary,
    });
    expect(ocr).toMatchObject({
      available: false,
      fallbackReason: 'not-installed',
    });
  });

  it('checks filing pair PDFs (info + fonts) with darkline 1.2.0 argv and reports non-compliance cleanly', async () => {
    const { matterDir, realMatterDir, stubPath, logPath } = await setupWorkspace();

    const compliant = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' },
    });

    expect(compliant).toEqual({
      available: true,
      schemas: {
        info: DARKLINE_SCHEMAS.info,
        fonts: DARKLINE_SCHEMAS.fonts,
      },
      pageCount: 2,
      encrypted: false,
      isA4: true,
      nonA4Pages: [],
      pageSizes: [
        { page: 1, widthPt: 595.28, heightPt: 841.89, isA4: true },
        { page: 2, widthPt: 595, heightPt: 842, isA4: true },
      ],
      allFontsEmbedded: true,
      fonts: [
        { name: 'TimesNewRomanPSMT', embedded: true, subset: true, type: 'TrueType' },
        { name: 'ArialMT', embedded: true, subset: true, type: 'TrueType' },
      ],
      unembeddedFonts: [],
      passed: true,
      issues: [],
    });

    const invocations = await readInvocations(logPath);
    expect(invocations).toEqual([
      { argv: ['info', '--json', 'Claims_clean.pdf'], cwd: realMatterDir },
      { argv: ['fonts', '--json', 'Claims_clean.pdf'], cwd: realMatterDir },
    ]);
    for (const call of invocations) {
      expect(call.argv).not.toContain('--root');
      expect(call.argv).not.toContain('--allow-any-path');
      expect(call.argv).not.toContain('highlight');
    }

    // Filenames starting with '-' are safely prefixed with './' so CLI flags can never be injected.
    const leadingDash = await checkFilingPairPdf(matterDir, '-leading-dash.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' },
    });
    expect(leadingDash.available).toBe(true);
    const afterDash = await readInvocations(logPath);
    expect(afterDash[2].argv).toEqual(['info', '--json', `.${path.sep}-leading-dash.pdf`]);

    const nonCompliant = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'non-compliant' },
    });

    expect(nonCompliant.available).toBe(true);
    if (nonCompliant.available) {
      expect(nonCompliant.passed).toBe(false);
      expect(nonCompliant.encrypted).toBe(true);
      expect(nonCompliant.isA4).toBe(false);
      expect(nonCompliant.nonA4Pages).toEqual([2]);
      expect(nonCompliant.allFontsEmbedded).toBe(false);
      // Duplicate unembedded font entries are deduplicated.
      expect(nonCompliant.unembeddedFonts).toEqual(['Helvetica']);
      expect(nonCompliant.issues).toHaveLength(3);
    }
  });

  it('rejects path traversal, absolute paths, escaping symlinks, and invalid OCR page numbers BEFORE spawning darkline', async () => {
    const { root, matterDir, stubPath, logPath } = await setupWorkspace();
    const env = { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' };

    // 1. Relative traversal to a real file outside matterDir
    await expect(
      checkFilingPairPdf(matterDir, '../outside.pdf', { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 2. Absolute path outside matterDir
    await expect(
      checkFilingPairPdf(matterDir, path.join(root, 'outside.pdf'), { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 3. File symlink inside matterDir pointing outside matterDir
    await fs.symlink(path.join(root, 'outside.pdf'), path.join(matterDir, 'escape-link.pdf'));
    await expect(
      checkFilingPairPdf(matterDir, 'escape-link.pdf', { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 4. Directory symlink inside matterDir pointing outside matterDir
    await fs.symlink(root, path.join(matterDir, 'escape-dir'));
    await expect(
      checkFilingPairPdf(matterDir, 'escape-dir/outside.pdf', { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 5. Traversal in diff and OCR jobs
    await expect(
      diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', '../outside.pdf', {
        binaryPath: stubPath,
        env,
      })
    ).rejects.toThrow(DarklineConfinementError);

    const beforeBytes = new TextEncoder().encode('%PDF-1.4\n%%EOF\n');
    const tmpBeforeReject = (await fs.readdir(os.tmpdir())).filter((name) =>
      name.startsWith('patbeam-darkline-diff-')
    );
    await expect(
      diffPdfBytesWithCurrentDarkline(matterDir, '../outside.pdf', beforeBytes, {
        binaryPath: stubPath,
        env,
      })
    ).rejects.toThrow(DarklineConfinementError);
    await expect(
      diffPdfBytesWithCurrentDarkline(matterDir, 'escape-link.pdf', beforeBytes, {
        binaryPath: stubPath,
        env,
      })
    ).rejects.toThrow(DarklineConfinementError);
    await expect(
      diffPdfBytesWithCurrentDarkline(matterDir, path.join(root, 'outside.pdf'), beforeBytes, {
        binaryPath: stubPath,
        env,
      })
    ).rejects.toThrow(DarklineConfinementError);
    const tmpAfterReject = (await fs.readdir(os.tmpdir())).filter((name) =>
      name.startsWith('patbeam-darkline-diff-')
    );
    expect(tmpAfterReject).toEqual(tmpBeforeReject);

    await expect(
      ocrPdfPageWithDarkline(matterDir, '../outside.pdf', 1, { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 6. Invalid OCR page numbers (0, negative, non-integer, NaN)
    for (const invalidPage of [0, -2, 1.5, Number.NaN]) {
      await expect(
        ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', invalidPage, {
          binaryPath: stubPath,
          env,
        })
      ).rejects.toThrow(DarklineConfinementError);
    }

    // None of the rejected calls may ever spawn darkline.
    const invocations = await readInvocations(logPath);
    expect(invocations).toHaveLength(0);
  });

  it('parses reader.diff/2 (including exit code 1 on differences) and reader.ocr/1 (lines[].words[].quad) with real 1.2.0 argv', async () => {
    const { matterDir, realMatterDir, stubPath, logPath } = await setupWorkspace();

    const diff = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v2.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' },
    });
    expect(diff).toEqual({
      available: true,
      schema: DARKLINE_SCHEMAS.diff,
      identical: false,
      pageCountBefore: 2,
      pageCountAfter: 2,
      pagesCompared: 2,
      pagesChanged: 1,
      addedWords: 6,
      removedWords: 2,
      movedBlocks: 0,
      graphicsChangedPages: [],
      summary: {
        inserts: 1,
        deletes: 0,
        changes: 1,
        moves: 0,
        text: 2,
        pages: 0,
        graphics: 0,
        forms: 0,
        annotations: 0,
      },
      changes: [
        {
          kind: 'change',
          on: 'text',
          page: 2,
          beforePage: 2,
          afterPage: 2,
          beforeText: 'photopolymer resin',
          afterText: 'photocurable polymer resin',
        },
        {
          kind: 'insert',
          on: 'text',
          page: 2,
          afterPage: 2,
          afterText: 'cured by UV',
        },
      ],
      pages: [
        {
          page: 1,
          changed: false,
          addedWords: 0,
          removedWords: 0,
          movedBlocks: 0,
          graphicsChanged: false,
          changes: [],
        },
        {
          page: 2,
          changed: true,
          addedWords: 6,
          removedWords: 2,
          movedBlocks: 0,
          graphicsChanged: false,
          changes: [
            {
              kind: 'change',
              on: 'text',
              page: 2,
              beforePage: 2,
              afterPage: 2,
              beforeText: 'photopolymer resin',
              afterText: 'photocurable polymer resin',
            },
            {
              kind: 'insert',
              on: 'text',
              page: 2,
              afterPage: 2,
              afterText: 'cured by UV',
            },
          ],
          summary: '+6w, -2w',
        },
      ],
    });

    const identicalDiff = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v1.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'identical' },
    });
    expect(identicalDiff.available).toBe(true);
    if (identicalDiff.available) {
      expect(identicalDiff.identical).toBe(true);
      expect(identicalDiff.pagesChanged).toBe(0);
      expect(identicalDiff.changes).toEqual([]);
    }

    const ocr = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 3, {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' },
    });
    expect(ocr).toEqual({
      available: true,
      schema: DARKLINE_SCHEMAS.ocr,
      page: 3,
      width: 595,
      height: 842,
      engine: 'vision:VNRecognizeTextRequest-r3',
      text: 'valve housing 14',
      words: [
        { text: 'valve', bbox: [72, 120, 118, 134], confidence: 0.98 },
        { text: 'housing', bbox: [122, 120, 185, 134], confidence: 0.96 },
        { text: '14', bbox: [190, 120, 208, 134], confidence: 0.99 },
      ],
    });

    const invocations = await readInvocations(logPath);
    expect(invocations).toEqual([
      { argv: ['diff', '--json', 'Claims_v1.pdf', 'Claims_v2.pdf'], cwd: realMatterDir },
      { argv: ['diff', '--json', 'Claims_v1.pdf', 'Claims_v1.pdf'], cwd: realMatterDir },
      { argv: ['ocr', '--json', '--pages', '3', 'D1_scan.pdf'], cwd: realMatterDir },
    ]);
  });

  it('diffs in-memory historical PDF bytes against the live PDF without touching the matter folder and cleans up its isolated temp dir', async () => {
    const { matterDir, realMatterDir, stubPath, logPath } = await setupWorkspace();
    const matterListingBefore = (await fs.readdir(matterDir)).sort();
    const beforeBytes = new TextEncoder().encode('%PDF-1.4\n%%EOF\n');

    const result = await diffPdfBytesWithCurrentDarkline(matterDir, 'Claims_v2.pdf', beforeBytes, {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' },
    });

    expect(result.available).toBe(true);
    if (result.available) {
      expect(result.schema).toBe(DARKLINE_SCHEMAS.diff);
      expect(result.identical).toBe(false);
      expect(result.addedWords).toBe(6);
      expect(result.removedWords).toBe(2);
    }

    const invocations = await readInvocations(logPath);
    expect(invocations).toHaveLength(1);
    const call = invocations[0];
    expect(call.cwd).toBe(realMatterDir);
    expect(call.argv.slice(0, 2)).toEqual(['diff', '--json']);
    expect(call.argv).not.toContain('--allow-any-path');
    expect(call.argv).not.toContain('highlight');

    const [beforeArg, afterArg] = call.argv.slice(2);
    expect(path.isAbsolute(beforeArg)).toBe(true);
    expect(beforeArg.startsWith(realMatterDir)).toBe(false);
    expect(path.basename(beforeArg)).toBe('before.pdf');
    expect(afterArg).toBe(path.join(realMatterDir, 'Claims_v2.pdf'));

    // The isolated temp directory and before.pdf MUST be removed after returning.
    await expect(fs.stat(path.dirname(beforeArg))).rejects.toMatchObject({ code: 'ENOENT' });

    // Matter folder directory listing is 100% identical before & after (zero temp files inside matterFolder).
    const matterListingAfter = (await fs.readdir(matterDir)).sort();
    expect(matterListingAfter).toEqual(matterListingBefore);
  });

  it('falls back cleanly with schema-mismatch on unknown schema versions (info/2, fonts/2, diff/3, ocr/2)', async () => {
    const { matterDir, stubPath, logPath } = await setupWorkspace();

    const infoMismatch = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'schema-mismatch' },
    });
    expect(infoMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.info/1',
      receivedSchema: 'reader.info/2',
    });

    const fontsMismatch = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: {
        ...process.env,
        DARKLINE_STUB_LOG: logPath,
        DARKLINE_STUB_MODE: 'fonts-schema-mismatch',
      },
    });
    expect(fontsMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.fonts/1',
      receivedSchema: 'reader.fonts/2',
    });

    const diffMismatch = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v2.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'schema-mismatch' },
    });
    expect(diffMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.diff/2',
      receivedSchema: 'reader.diff/3',
    });

    const ocrMismatch = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 3, {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'schema-mismatch' },
    });
    expect(ocrMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.ocr/1',
      receivedSchema: 'reader.ocr/2',
    });
  });

  it('falls back cleanly on invalid JSON, exit >= 2 (including reader.error/1), and timeout', async () => {
    const { matterDir, stubPath, logPath } = await setupWorkspace();

    const badJson = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'invalid-json' },
    });
    expect(badJson).toMatchObject({
      available: false,
      fallbackReason: 'invalid-json',
    });

    const failed = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v2.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'fail' },
    });
    expect(failed).toMatchObject({
      available: false,
      fallbackReason: 'command-failed',
      message: 'simulated darkline failure',
    });

    const structuredError = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 99, {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'reader-error' },
    });
    expect(structuredError).toMatchObject({
      available: false,
      fallbackReason: 'command-failed',
      message: 'page 99 is out of range 1-2',
    });

    const timedOut = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      timeoutMs: 120,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'slow' },
    });
    expect(timedOut).toMatchObject({
      available: false,
      fallbackReason: 'timeout',
    });
  });

  it('exposes the optional Darkline catalog entry in documents without --allow-any-path', () => {
    const entry = PATENT_EXTENSIONS_CATALOG.find((item) => item.extensionName === 'darkline');
    expect(entry).toBeDefined();
    expect(entry?.category).toBe('documents');
    expect(entry?.actionKind).toBe('install-template');
    expect(entry?.docsUrl).toMatch(/^https:\/\//);
    expect(entry?.template?.type).toBe('stdio');
    expect(entry?.template?.cmd).toBe('darkline mcp');
    expect(entry?.template?.cmd).not.toContain('--allow-any-path');
    expect(entry?.template?.installation_notes).toMatch(/never downloads/i);
  });
});

describe('darkline live integration (real darkline binary)', () => {
  it('detects the real installed darkline binary with version and resolved path', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed; skipping live detect test.');
      return;
    }

    expect(detected.version).toMatch(/^\d+\.\d+\.\d+/);
    expect(path.isAbsolute(detected.binaryPath)).toBe(true);
    expect(detected.rawVersionOutput).toContain('darkline');
  });

  it('runs checkFilingPairPdf against real ep-sample.pdf (reader.info/1 + reader.fonts/1)', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed; skipping live filing-pair check.');
      return;
    }

    const matterDir = await makeTempDir('patbeam-darkline-live-check-');
    await fs.copyFile(EP_SAMPLE_PDF, path.join(matterDir, 'ep-sample.pdf'));

    const result = await checkFilingPairPdf(matterDir, 'ep-sample.pdf');
    expect(result.available).toBe(true);
    if (!result.available) return;

    expect(result.schemas).toEqual({
      info: 'reader.info/1',
      fonts: 'reader.fonts/1',
    });
    expect(result.pageCount).toBe(2);
    expect(result.encrypted).toBe(false);
    expect(result.isA4).toBe(true);
    expect(result.nonA4Pages).toEqual([]);
    expect(result.pageSizes).toHaveLength(2);
    expect(result.fonts.some((font) => font.name === 'Helvetica')).toBe(true);
    // ep-sample.pdf uses unembedded standard Type1 Helvetica.
    expect(result.allFontsEmbedded).toBe(false);
    expect(result.unembeddedFonts).toContain('Helvetica');
    expect(result.passed).toBe(false);
    expect(result.issues.some((issue) => issue.includes('Helvetica'))).toBe(true);
  });

  it('runs diffPdfsWithDarkline on real identical and differing PDFs (handling exit code 1 cleanly)', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed; skipping live diff test.');
      return;
    }

    const matterDir = await makeTempDir('patbeam-darkline-live-diff-');
    const v1 = buildSimpleTextPdf([
      'Claim 1: A photopolymer resin layer.',
      'The layer has a thickness of 10 um.',
    ]);
    const v2 = buildSimpleTextPdf([
      'Claim 1: A photocurable resin layer.',
      'The layer has a thickness of 10 um.',
      'Claim 2: The resin layer of claim 1 cured by UV radiation.',
    ]);

    await fs.writeFile(path.join(matterDir, 'v1.pdf'), v1);
    await fs.writeFile(path.join(matterDir, 'v1-copy.pdf'), v1);
    await fs.writeFile(path.join(matterDir, 'v2.pdf'), v2);

    const identical = await diffPdfsWithDarkline(matterDir, 'v1.pdf', 'v1-copy.pdf');
    expect(identical.available).toBe(true);
    if (identical.available) {
      expect(identical.schema).toBe('reader.diff/2');
      expect(identical.identical).toBe(true);
      expect(identical.pagesCompared).toBe(1);
      expect(identical.pagesChanged).toBe(0);
      expect(identical.changes).toEqual([]);
    }

    const differed = await diffPdfsWithDarkline(matterDir, 'v1.pdf', 'v2.pdf');
    expect(differed.available).toBe(true);
    if (differed.available) {
      expect(differed.schema).toBe('reader.diff/2');
      expect(differed.identical).toBe(false);
      expect(differed.pagesCompared).toBe(1);
      expect(differed.pagesChanged).toBe(1);
      expect(differed.changes.length).toBeGreaterThanOrEqual(2);
      expect(
        differed.changes.some(
          (change) =>
            change.kind === 'change' &&
            change.beforeText?.includes('photopolymer') &&
            change.afterText?.includes('photocurable')
        )
      ).toBe(true);
      expect(
        differed.changes.some(
          (change) => change.kind === 'insert' && change.afterText?.includes('UV radiation')
        )
      ).toBe(true);
      expect(differed.addedWords).toBeGreaterThan(0);
      expect(differed.removedWords).toBeGreaterThan(0);
    }
  });

  it('runs diffPdfBytesWithCurrentDarkline against the real darkline binary with zero temp files inside the matter folder', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed; skipping live bytes-diff test.');
      return;
    }

    const matterDir = await makeTempDir('patbeam-darkline-live-bytes-diff-');
    const beforeBytes = new Uint8Array(
      buildSimpleTextPdf([
        'Claim 1: A photopolymer resin layer.',
        'The layer has a thickness of 10 um.',
      ])
    );
    const currentBytes = new Uint8Array(
      buildSimpleTextPdf([
        'Claim 1: A photocurable resin layer.',
        'The layer has a thickness of 10 um.',
        'Claim 2: The resin layer of claim 1 cured by UV radiation.',
      ])
    );

    await fs.writeFile(path.join(matterDir, 'Claims.pdf'), currentBytes);
    const listingBefore = (await fs.readdir(matterDir)).sort();

    const differed = await diffPdfBytesWithCurrentDarkline(matterDir, 'Claims.pdf', beforeBytes);
    expect(differed.available).toBe(true);
    if (differed.available) {
      expect(differed.schema).toBe('reader.diff/2');
      expect(differed.identical).toBe(false);
      expect(differed.pagesCompared).toBe(1);
      expect(differed.pagesChanged).toBe(1);
      expect(
        differed.changes.some(
          (change) =>
            change.kind === 'change' &&
            change.beforeText?.includes('photopolymer') &&
            change.afterText?.includes('photocurable')
        )
      ).toBe(true);
      expect(
        differed.changes.some(
          (change) => change.kind === 'insert' && change.afterText?.includes('UV radiation')
        )
      ).toBe(true);
      expect(differed.addedWords).toBeGreaterThan(0);
      expect(differed.removedWords).toBeGreaterThan(0);
    }

    const identical = await diffPdfBytesWithCurrentDarkline(matterDir, 'Claims.pdf', currentBytes);
    expect(identical.available).toBe(true);
    if (identical.available) {
      expect(identical.schema).toBe('reader.diff/2');
      expect(identical.identical).toBe(true);
      expect(identical.pagesChanged).toBe(0);
      expect(identical.changes).toEqual([]);
    }

    // Matter folder must remain completely untouched (zero temp files created inside matterFolder).
    const listingAfter = (await fs.readdir(matterDir)).sort();
    expect(listingAfter).toEqual(listingBefore);
  });

  it('runs ocrPdfPageWithDarkline on a native-text PDF (0 words) and on a real scanned PDF (>100 bounded words)', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed; skipping live OCR test.');
      return;
    }

    const matterDir = await makeTempDir('patbeam-darkline-live-ocr-');
    await fs.copyFile(EP_SAMPLE_PDF, path.join(matterDir, 'native.pdf'));

    const nativeOcr = await ocrPdfPageWithDarkline(matterDir, 'native.pdf', 1);
    expect(nativeOcr.available).toBe(true);
    if (nativeOcr.available) {
      expect(nativeOcr.schema).toBe('reader.ocr/1');
      expect(nativeOcr.page).toBe(1);
      expect(nativeOcr.width).toBeGreaterThan(0);
      expect(nativeOcr.height).toBeGreaterThan(0);
      expect(nativeOcr.words).toEqual([]);
    }

    if (await fileExists(SCANNED_SEED_PDF)) {
      await fs.copyFile(SCANNED_SEED_PDF, path.join(matterDir, 'scanned-19.pdf'));
      const scannedOcr = await ocrPdfPageWithDarkline(matterDir, 'scanned-19.pdf', 1);
      expect(scannedOcr.available).toBe(true);
      if (scannedOcr.available) {
        expect(scannedOcr.schema).toBe('reader.ocr/1');
        expect(scannedOcr.page).toBe(1);
        expect(scannedOcr.width).toBeDefined();
        expect(scannedOcr.height).toBeDefined();
        const width = scannedOcr.width!;
        const height = scannedOcr.height!;
        expect(width).toBeGreaterThan(0);
        expect(height).toBeGreaterThan(0);
        expect(scannedOcr.words.length).toBeGreaterThan(100);
        for (const word of scannedOcr.words) {
          const [x0, y0, x1, y1] = word.bbox;
          expect(x0).toBeGreaterThanOrEqual(0);
          expect(y0).toBeGreaterThanOrEqual(0);
          expect(x1).toBeGreaterThanOrEqual(x0);
          expect(y1).toBeGreaterThanOrEqual(y0);
          expect(x1).toBeLessThanOrEqual(width);
          expect(y1).toBeLessThanOrEqual(height);
        }
      }
    }
  });

  it('enforces real darkline mcp --root <matterA> confinement over stdio JSON-RPC', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed; skipping live MCP confinement test.');
      return;
    }

    const root = await makeTempDir('patbeam-darkline-live-mcp-');
    const matterA = path.join(root, 'matter-a');
    const matterB = path.join(root, 'matter-b');
    await fs.mkdir(matterA, { recursive: true });
    await fs.mkdir(matterB, { recursive: true });

    const insidePdf = path.join(matterA, 'inside.pdf');
    const outsidePdf = path.join(matterB, 'secret.pdf');
    await fs.copyFile(EP_SAMPLE_PDF, insidePdf);
    await fs.copyFile(EP_SAMPLE_PDF, outsidePdf);

    // Bridge itself refuses cross-matter path before spawning.
    await expect(checkFilingPairPdf(matterA, '../matter-b/secret.pdf')).rejects.toThrow(
      DarklineConfinementError
    );

    const responses = await runMcpSession(detected.binaryPath, matterA, [
      {
        jsonrpc: '2.0',
        id: 1,
        method: 'initialize',
        params: {
          protocolVersion: '2024-11-05',
          capabilities: {},
          clientInfo: { name: 'patbeam-confinement-test', version: '1.0.0' },
        },
      },
      { jsonrpc: '2.0', method: 'notifications/initialized' },
      { jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} },
      {
        jsonrpc: '2.0',
        id: 3,
        method: 'tools/call',
        params: { name: 'fonts', arguments: { file: outsidePdf } },
      },
      {
        jsonrpc: '2.0',
        id: 4,
        method: 'tools/call',
        params: { name: 'fonts', arguments: { file: insidePdf } },
      },
    ]);

    const initResp = responses.get(1);
    expect(initResp?.result).toMatchObject({
      serverInfo: { name: 'darkline' },
    });

    const listResp = responses.get(2);
    const tools = (listResp?.result?.tools as Array<{ name: string }> | undefined) ?? [];
    expect(tools.some((tool) => tool.name === 'fonts')).toBe(true);

    // Outside-root call to <matterB>/secret.pdf MUST be refused by darkline mcp.
    const outsideResp = responses.get(3);
    expect(outsideResp?.result?.isError).toBe(true);
    const outsideText = JSON.stringify(outsideResp?.result?.content ?? []);
    expect(outsideText).toContain('outside_root');

    // Calibration: same tool on <matterA>/inside.pdf succeeds cleanly.
    const insideResp = responses.get(4);
    expect(insideResp?.result?.isError).not.toBe(true);
    const insideText = JSON.stringify(insideResp?.result?.content ?? []);
    expect(insideText).toContain('reader.fonts/1');
  });
});
