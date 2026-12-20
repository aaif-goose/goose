import { execFile } from 'node:child_process';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  PATENT_EXTENSIONS_CATALOG,
} from '../../components/extensions/patentExtensionsCatalog';
import {
  DARKLINE_SCHEMAS,
  DarklineConfinementError,
  checkFilingPairPdf,
  detectDarkline,
  diffPdfsWithDarkline,
  ocrPdfPageWithDarkline,
} from './darkline';

interface StubInvocation {
  argv: string[];
  cwd: string;
}

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

/**
 * Writes a real executable Node script acting as a fake `darkline` CLI binary.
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

if (mode === 'invalid-json') {
  process.stdout.write('not valid json {');
  process.exit(0);
}

if (cmd === '--version') {
  process.stdout.write('darkline 1.1.1 (e25e23d)\\n');
  process.exit(0);
}

if (cmd === 'info') {
  if (mode === 'schema-v2') {
    process.stdout.write(JSON.stringify({ schema: 'reader.info/2', page_count: 2 }));
    process.exit(0);
  }
  if (mode === 'non-compliant') {
    process.stdout.write(JSON.stringify({
      schema: 'reader.info/1',
      page_count: 2,
      encrypted: true,
      pages: [
        { page: 1, width_pt: 595.28, height_pt: 841.89 },
        { page: 2, width_pt: 612, height_pt: 792 },
      ],
    }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.info/1',
    page_count: 2,
    encrypted: false,
    pages: [
      { page: 1, width_pt: 595.28, height_pt: 841.89 },
      { page: 2, width_pt: 595.0, height_pt: 842.0 },
    ],
  }));
  process.exit(0);
}

if (cmd === 'fonts') {
  if (mode === 'fonts-schema-v2') {
    process.stdout.write(JSON.stringify({ schema: 'reader.fonts/2', fonts: [] }));
    process.exit(0);
  }
  if (mode === 'non-compliant') {
    process.stdout.write(JSON.stringify({
      schema: 'reader.fonts/1',
      fonts: [
        { name: 'TimesNewRomanPSMT', embedded: true, subset: true, type: 'TrueType' },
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
  if (mode === 'schema-v2') {
    process.stdout.write(JSON.stringify({ schema: 'reader.diff/2', identical: false }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.diff/1',
    identical: false,
    pages_compared: 2,
    pages_changed: 1,
    added_words: 4,
    removed_words: 2,
    pages: [
      { page: 1, changed: false, added_words: 0, removed_words: 0, moved_blocks: 0 },
      { page: 2, changed: true, added_words: 4, removed_words: 2, moved_blocks: 1, summary: 'Claim 1 amended' },
    ],
  }));
  process.exit(0);
}

if (cmd === 'ocr') {
  if (mode === 'schema-v2') {
    process.stdout.write(JSON.stringify({ schema: 'reader.ocr/2', page: 3, words: [] }));
    process.exit(0);
  }
  process.stdout.write(JSON.stringify({
    schema: 'reader.ocr/1',
    page: 3,
    text: 'valve housing 14',
    words: [
      { text: 'valve', bbox: [72, 120, 118, 134], confidence: 0.98 },
      { text: 'housing', bbox: [122, 120, 185, 134], confidence: 0.96 },
      { text: '14', bbox: [190, 120, 208, 134], confidence: 0.99 },
    ],
  }));
  process.exit(0);
}

process.stderr.write('unexpected subcommand: ' + cmd + '\\n');
process.exit(1);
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
  await fs.writeFile(path.join(root, 'outside.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');

  const { stubPath, logPath } = await createDarklineStub(binDir);
  const realMatterDir = await fs.realpath(matterDir);
  return { root, matterDir, realMatterDir, stubPath, logPath };
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('darkline CLI bridge', () => {
  it('detects the binary and reads its version without passing disallowed flags', async () => {
    const { stubPath, logPath } = await setupWorkspace();
    const detected = await detectDarkline({
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath },
    });

    expect(detected).toEqual({
      available: true,
      binaryPath: stubPath,
      version: '1.1.1',
      rawVersionOutput: 'darkline 1.1.1 (e25e23d)',
    });

    const invocations = await readInvocations(logPath);
    expect(invocations).toHaveLength(1);
    expect(invocations[0].argv).toEqual(['--version']);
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

    const ocr = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 1, {
      binaryPath: missingBinary,
    });
    expect(ocr).toMatchObject({
      available: false,
      fallbackReason: 'not-installed',
    });
  });

  it('checks filing pair PDFs (info + fonts) with exact confined argv and never passes --allow-any-path', async () => {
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

    // Calibration: a bridge that passes --allow-any-path, omits --root, or uses another cwd fails here.
    const invocations = await readInvocations(logPath);
    expect(invocations).toHaveLength(2);
    expect(invocations[0]).toEqual({
      argv: ['info', '--json', '--root', realMatterDir, 'Claims_clean.pdf'],
      cwd: realMatterDir,
    });
    expect(invocations[1]).toEqual({
      argv: ['fonts', '--json', '--root', realMatterDir, 'Claims_clean.pdf'],
      cwd: realMatterDir,
    });
    for (const call of invocations) {
      expect(call.argv).not.toContain('--allow-any-path');
      expect(call.argv).not.toContain('highlight');
    }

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
      expect(nonCompliant.unembeddedFonts).toEqual(['Helvetica']);
      expect(nonCompliant.issues).toHaveLength(3);
    }
  });

  it('rejects path traversal (../outside.pdf), absolute paths, and escaping symlinks BEFORE spawning darkline', async () => {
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

    // 3. Symlink inside matterDir pointing outside matterDir
    const escapingSymlink = path.join(matterDir, 'escape-link.pdf');
    await fs.symlink(path.join(root, 'outside.pdf'), escapingSymlink);
    await expect(
      checkFilingPairPdf(matterDir, 'escape-link.pdf', { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 4. Traversal in diff and OCR jobs
    await expect(
      diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', '../outside.pdf', {
        binaryPath: stubPath,
        env,
      })
    ).rejects.toThrow(DarklineConfinementError);

    await expect(
      ocrPdfPageWithDarkline(matterDir, '../outside.pdf', 1, { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // 5. Invalid page number for OCR
    await expect(
      ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 0, { binaryPath: stubPath, env })
    ).rejects.toThrow(DarklineConfinementError);

    // Calibration: none of the rejected calls may ever spawn the darkline process.
    const invocations = await readInvocations(logPath);
    expect(invocations).toHaveLength(0);
  });

  it('parses reader.diff/1 and reader.ocr/1 with exact confined argv', async () => {
    const { matterDir, realMatterDir, stubPath, logPath } = await setupWorkspace();
    const env = { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'ok' };

    const diff = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v2.pdf', {
      binaryPath: stubPath,
      env,
    });
    expect(diff).toEqual({
      available: true,
      schema: DARKLINE_SCHEMAS.diff,
      identical: false,
      pagesCompared: 2,
      pagesChanged: 1,
      addedWords: 4,
      removedWords: 2,
      pages: [
        { page: 1, changed: false, addedWords: 0, removedWords: 0, movedBlocks: 0 },
        {
          page: 2,
          changed: true,
          addedWords: 4,
          removedWords: 2,
          movedBlocks: 1,
          summary: 'Claim 1 amended',
        },
      ],
    });

    const ocr = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 3, {
      binaryPath: stubPath,
      env,
    });
    expect(ocr).toEqual({
      available: true,
      schema: DARKLINE_SCHEMAS.ocr,
      page: 3,
      text: 'valve housing 14',
      words: [
        { text: 'valve', bbox: [72, 120, 118, 134], confidence: 0.98 },
        { text: 'housing', bbox: [122, 120, 185, 134], confidence: 0.96 },
        { text: '14', bbox: [190, 120, 208, 134], confidence: 0.99 },
      ],
    });

    const invocations = await readInvocations(logPath);
    expect(invocations).toEqual([
      {
        argv: ['diff', '--json', '--root', realMatterDir, 'Claims_v1.pdf', 'Claims_v2.pdf'],
        cwd: realMatterDir,
      },
      {
        argv: ['ocr', '--json', '--root', realMatterDir, '--page', '3', 'D1_scan.pdf'],
        cwd: realMatterDir,
      },
    ]);
  });

  it('falls back cleanly with schema-mismatch when Darkline returns reader.<name>/2', async () => {
    const { matterDir, stubPath, logPath } = await setupWorkspace();

    const infoMismatch = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'schema-v2' },
    });
    expect(infoMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.info/1',
      receivedSchema: 'reader.info/2',
    });

    const fontsMismatch = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'fonts-schema-v2' },
    });
    expect(fontsMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.fonts/1',
      receivedSchema: 'reader.fonts/2',
    });

    const diffMismatch = await diffPdfsWithDarkline(matterDir, 'Claims_v1.pdf', 'Claims_v2.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'schema-v2' },
    });
    expect(diffMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.diff/1',
      receivedSchema: 'reader.diff/2',
    });

    const ocrMismatch = await ocrPdfPageWithDarkline(matterDir, 'D1_scan.pdf', 3, {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'schema-v2' },
    });
    expect(ocrMismatch).toMatchObject({
      available: false,
      fallbackReason: 'schema-mismatch',
      expectedSchema: 'reader.ocr/1',
      receivedSchema: 'reader.ocr/2',
    });
  });

  it('falls back cleanly on invalid JSON, non-zero exit, and timeout', async () => {
    const { matterDir, stubPath, logPath } = await setupWorkspace();

    const badJson = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'invalid-json' },
    });
    expect(badJson).toMatchObject({
      available: false,
      fallbackReason: 'invalid-json',
    });

    const failed = await checkFilingPairPdf(matterDir, 'Claims_clean.pdf', {
      binaryPath: stubPath,
      env: { ...process.env, DARKLINE_STUB_LOG: logPath, DARKLINE_STUB_MODE: 'fail' },
    });
    expect(failed).toMatchObject({
      available: false,
      fallbackReason: 'command-failed',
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

  it('runs a real darkline confinement smoke check when darkline is installed on PATH (otherwise skips clearly)', async (ctx) => {
    const detected = await detectDarkline();
    if (!detected.available) {
      expect(detected.fallbackReason).toBe('not-installed');
      ctx.skip('Real darkline binary is not installed on PATH; skipping live confinement smoke check.');
      return;
    }

    const root = await makeTempDir('patbeam-darkline-live-');
    const matterA = path.join(root, 'matter-a');
    const matterB = path.join(root, 'matter-b');
    await fs.mkdir(matterA, { recursive: true });
    await fs.mkdir(matterB, { recursive: true });
    const fileInB = path.join(matterB, 'secret.pdf');
    await fs.writeFile(fileInB, '%PDF-1.4\n%%EOF\n', 'utf8');

    // Bridge refuses cross-matter path before spawning.
    await expect(checkFilingPairPdf(matterA, '../matter-b/secret.pdf')).rejects.toThrow(
      DarklineConfinementError
    );

    // Live binary itself with --root <matterA> must refuse reading matterB/secret.pdf.
    const liveExitCode = await new Promise<number | null>((resolve) => {
      execFile(
        detected.binaryPath,
        ['info', '--json', '--root', matterA, fileInB],
        { cwd: matterA, shell: false, timeout: 10_000 },
        (error) => {
          if (!error) {
            resolve(0);
            return;
          }
          resolve(typeof error.code === 'number' ? error.code : 1);
        }
      );
    });
    expect(liveExitCode).not.toBe(0);
  });
});
