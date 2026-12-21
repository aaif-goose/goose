import {
  copyFile,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  stat,
  symlink,
  unlink,
  writeFile,
} from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  acceptDocxChanges,
  pendingChangesByAuthor,
  proposeDocxChanges,
  readDocxParagraphs,
  readZip,
  rejectDocxChanges,
  zipEntryData,
} from '@patbeam/craft';
import { afterEach, describe, expect, it } from 'vitest';
import { WORD_LOCK_ERROR_MESSAGE } from './docx-staged.js';
import { createPatBeamMcpServer } from './server.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE_CLAIMS_DOCX = path.resolve(
  __dirname,
  '..',
  '..',
  'patbeam-craft',
  'fixtures',
  'claims.docx'
);

const tempDirs: string[] = [];

async function makeTempMatter(docxName = 'Claims.docx'): Promise<{
  root: string;
  docxRelPath: string;
  docxAbsPath: string;
}> {
  const root = await mkdtemp(path.join(os.tmpdir(), 'patbeam-mcp-docx-'));
  tempDirs.push(root);
  const docxRelPath = path.join('drafts', docxName).replace(/\\/g, '/');
  const docxAbsPath = path.join(root, docxRelPath);
  await mkdir(path.dirname(docxAbsPath), { recursive: true });
  await copyFile(FIXTURE_CLAIMS_DOCX, docxAbsPath);
  return { root, docxRelPath, docxAbsPath };
}

function parseToolJson(res: { content: Array<{ type: string; text?: string }> }): Record<string, unknown> {
  const first = res.content[0];
  const text = first && first.type === 'text' && typeof first.text === 'string' ? first.text : '{}';
  return JSON.parse(text) as Record<string, unknown>;
}

function decodeDocumentXml(docxBytes: Uint8Array): string {
  const zip = readZip(docxBytes);
  const entry = zip.entries.find((e) => e.name === 'word/document.xml');
  if (!entry) throw new Error('word/document.xml missing from docx zip');
  return new TextDecoder().decode(zipEntryData(entry));
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

describe('read_docx → propose_docx_changes end-to-end', () => {
  it('reads paraId + baseTextHash, stages tracked changes + comment, and preserves untouched parts and paragraphs byte-identically', async () => {
    const { root, docxRelPath, docxAbsPath } = await makeTempMatter();
    const beforeBytes = new Uint8Array(await readFile(docxAbsPath));
    const beforeZip = readZip(beforeBytes);
    const beforeDocXml = decodeDocumentXml(beforeBytes);
    const beforeParagraphs = readDocxParagraphs(beforeBytes);

    const { tools } = createPatBeamMcpServer({ env: {} });
    const readTool = tools.find((t) => t.name === 'read_docx')!;
    const proposeTool = tools.find((t) => t.name === 'propose_docx_changes')!;

    expect(proposeTool.annotations?.readOnlyHint).toBe(false);
    expect(proposeTool.annotations?.destructiveHint).toBe(false);

    // 1. Read document via read_docx (backward-compatible fields + structured paragraphs)
    const readRes = await readTool.call({ file_path: docxAbsPath });
    expect(readRes.isError).toBeUndefined();
    const readData = parseToolJson(readRes);
    expect(readData.file_path).toBe(path.resolve(docxAbsPath));
    expect(typeof readData.char_count).toBe('number');
    expect(readData.truncated).toBe(false);
    expect(Array.isArray(readData.warnings)).toBe(true);
    expect(typeof readData.text).toBe('string');
    expect(readData.text).toContain('wind turbine');

    const paragraphs = readData.paragraphs as Array<{
      index: number;
      paraId: string;
      baseTextHash: string;
      text: string;
      unsupportedReason?: string;
    }>;
    expect(Array.isArray(paragraphs)).toBe(true);
    expect(paragraphs.length).toBe(beforeParagraphs.length);

    const claim1 = paragraphs.find((p) => p.paraId === '0A000002');
    expect(claim1).toBeDefined();
    expect(claim1!.text).toContain('wind turbine');
    expect(claim1!.baseTextHash).toMatch(/^[0-9a-f]{64}$/);

    // Backward-compatible opt-out mode still works
    const rawOnlyRes = await readTool.call({
      file_path: docxAbsPath,
      include_paragraphs: false,
    });
    expect(rawOnlyRes.isError).toBeUndefined();
    const rawOnlyData = parseToolJson(rawOnlyRes);
    expect(rawOnlyData.paragraphs).toBeUndefined();
    expect(rawOnlyData.text).toContain('wind turbine');

    // 2. Stage a replacement + comment via propose_docx_changes (model-agnostic author = 'PatBeam')
    const proposeRes = await proposeTool.call({
      root,
      file: docxRelPath,
      changes: [
        {
          paraId: claim1!.paraId,
          baseTextHash: claim1!.baseTextHash,
          operations: [
            {
              kind: 'replace',
              targetText: 'wind turbine',
              newText: 'offshore wind turbine',
              comment: 'Clarify offshore environment per paragraph [0012] to distinguish over D1.',
            },
          ],
        },
      ],
    });
    expect(proposeRes.isError).toBeUndefined();
    const proposeData = parseToolJson(proposeRes);
    expect(proposeData.file).toBe(docxRelPath);
    expect(proposeData.author).toBe('PatBeam');
    expect(proposeData.staged_count).toBe(1);

    const staged = proposeData.staged as Array<{
      paraId: string;
      operationIndex: number;
      revisionIds: string[];
      commentId?: string;
    }>;
    expect(staged).toHaveLength(1);
    expect(staged[0].paraId).toBe('0A000002');
    expect(staged[0].revisionIds.length).toBeGreaterThan(0);
    expect(staged[0].commentId).toBeDefined();

    // 3. Verify resulting .docx bytes on disk
    const afterBytes = new Uint8Array(await readFile(docxAbsPath));
    const agentPending = pendingChangesByAuthor(afterBytes, 'PatBeam');
    expect(agentPending.length).toBe(staged[0].revisionIds.length);
    expect(agentPending.every((c) => c.author === 'PatBeam')).toBe(true);
    expect(agentPending.some((c) => c.text.includes('offshore'))).toBe(true);

    // Existing tracked changes by another author remain untouched
    const maraPending = pendingChangesByAuthor(afterBytes, 'Mara Keller');
    expect(maraPending.length).toBeGreaterThan(0);

    // Calibration / Byte-identity law: every zip entry outside document.xml and new comment parts is byte-identical
    const afterZip = readZip(afterBytes);
    const allowedChangedParts = new Set([
      'word/document.xml',
      'word/comments.xml',
      'word/_rels/document.xml.rels',
      '[Content_Types].xml',
    ]);
    for (const beforeEntry of beforeZip.entries) {
      if (allowedChangedParts.has(beforeEntry.name)) continue;
      const afterEntry = afterZip.entries.find((e) => e.name === beforeEntry.name);
      expect(afterEntry, `missing zip entry ${beforeEntry.name}`).toBeDefined();
      expect(Buffer.from(afterEntry!.payload)).toEqual(Buffer.from(beforeEntry.payload));
      expect(Buffer.from(zipEntryData(afterEntry!))).toEqual(
        Buffer.from(zipEntryData(beforeEntry))
      );
    }

    // Calibration / Byte-identity law: every untouched <w:p> in word/document.xml is byte-identical
    const afterDocXml = decodeDocumentXml(afterBytes);
    const afterParagraphs = readDocxParagraphs(afterBytes);
    expect(afterParagraphs.length).toBe(beforeParagraphs.length);
    for (let i = 0; i < beforeParagraphs.length; i++) {
      if (beforeParagraphs[i].paraId === '0A000002') continue;
      const beforeSlice = beforeDocXml.slice(
        beforeParagraphs[i].span.start,
        beforeParagraphs[i].span.end
      );
      const afterSlice = afterDocXml.slice(
        afterParagraphs[i].span.start,
        afterParagraphs[i].span.end
      );
      expect(afterSlice).toBe(beforeSlice);
    }

    // Accept & reject round-trip laws on the staged file
    const accepted = acceptDocxChanges(afterBytes, staged[0].revisionIds);
    expect(accepted.ok).toBe(true);
    if (accepted.ok) {
      const acceptedClaim1 = readDocxParagraphs(accepted.docx).find((p) => p.paraId === '0A000002');
      expect(acceptedClaim1!.baseText).toContain('offshore wind turbine');
      expect(pendingChangesByAuthor(accepted.docx, 'PatBeam')).toHaveLength(0);
    }

    const rejected = rejectDocxChanges(afterBytes, staged[0].revisionIds);
    expect(rejected.ok).toBe(true);
    if (rejected.ok) {
      const rejectedClaim1 = readDocxParagraphs(rejected.docx).find((p) => p.paraId === '0A000002');
      expect(rejectedClaim1!.baseText).toBe(claim1!.text);
      expect(pendingChangesByAuthor(rejected.docx, 'PatBeam')).toHaveLength(0);
    }

    // No temp files leaked in the drafts directory
    const dirEntries = await readdir(path.dirname(docxAbsPath));
    expect(dirEntries).toEqual(['Claims.docx']);
  });
});

describe('stale baseTextHash & refusal safety', () => {
  it('refuses with stale-base when the .docx changed on disk between read and propose, leaving disk bytes 100% untouched', async () => {
    const { root, docxRelPath, docxAbsPath } = await makeTempMatter();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const readTool = tools.find((t) => t.name === 'read_docx')!;
    const proposeTool = tools.find((t) => t.name === 'propose_docx_changes')!;

    // 1. Agent reads the document and captures paraId + baseTextHash
    const readData = parseToolJson(await readTool.call({ file_path: docxAbsPath }));
    const paragraphs = readData.paragraphs as Array<{ paraId: string; baseTextHash: string; text: string }>;
    const claim1 = paragraphs.find((p) => p.paraId === '0A000002')!;

    // 2. Simulate the attorney editing claim 1 in Word before the agent calls propose_docx_changes
    const originalBytes = new Uint8Array(await readFile(docxAbsPath));
    const attorneyEdit = proposeDocxChanges(
      originalBytes,
      [
        {
          paraId: claim1.paraId,
          baseTextHash: claim1.baseTextHash,
          operations: [{ kind: 'replace', targetText: 'remote station', newText: 'central server' }],
        },
      ],
      'Attorney'
    );
    expect(attorneyEdit.ok).toBe(true);
    if (!attorneyEdit.ok) throw new Error('unexpected refusal in test setup');
    const attorneyAccepted = acceptDocxChanges(attorneyEdit.docx, 'all');
    expect(attorneyAccepted.ok).toBe(true);
    if (!attorneyAccepted.ok) throw new Error('unexpected accept failure in test setup');
    await writeFile(docxAbsPath, attorneyAccepted.docx);

    const editedBytesBeforePropose = await readFile(docxAbsPath);
    const statBefore = await stat(docxAbsPath);

    // 3. Agent tries to stage a change using the stale baseTextHash
    const res = await proposeTool.call({
      root,
      file: docxRelPath,
      changes: [
        {
          paraId: claim1.paraId,
          baseTextHash: claim1.baseTextHash,
          operations: [{ kind: 'replace', targetText: 'wind turbine', newText: 'solar tracker' }],
        },
      ],
    });

    expect(res.isError).toBe(true);
    const data = parseToolJson(res);
    expect(data.error).toBe('Changes refused');
    const refusals = data.refusals as Array<{ paraId: string; code: string; message: string }>;
    expect(refusals).toHaveLength(1);
    expect(refusals[0].paraId).toBe('0A000002');
    expect(refusals[0].code).toBe('stale-base');

    // File bytes and mtime on disk must be 100% unchanged
    const bytesAfter = await readFile(docxAbsPath);
    const statAfter = await stat(docxAbsPath);
    expect(bytesAfter.equals(editedBytesBeforePropose)).toBe(true);
    expect(statAfter.mtimeMs).toBe(statBefore.mtimeMs);
  });

  it('exposes unsupportedReason in read_docx and refuses unsupported paragraphs without touching disk', async () => {
    const { root, docxRelPath, docxAbsPath } = await makeTempMatter();
    const beforeBytes = await readFile(docxAbsPath);
    const { tools } = createPatBeamMcpServer({ env: { PATBEAM_MATTER_ROOT: root } });
    const readTool = tools.find((t) => t.name === 'read_docx')!;
    const proposeTool = tools.find((t) => t.name === 'propose_docx_changes')!;

    const readData = parseToolJson(await readTool.call({ file_path: docxAbsPath }));
    const paragraphs = readData.paragraphs as Array<{
      paraId: string;
      baseTextHash: string;
      text: string;
      unsupportedReason?: string;
    }>;

    const fieldPara = paragraphs.find((p) => p.unsupportedReason === 'field');
    expect(fieldPara).toBeDefined();

    // Omit `root` to also exercise PATBEAM_MATTER_ROOT env fallback
    const res = await proposeTool.call({
      file: docxRelPath,
      changes: [
        {
          paraId: fieldPara!.paraId,
          baseTextHash: fieldPara!.baseTextHash,
          operations: [{ kind: 'replace', targetText: fieldPara!.text, newText: 'Edited field text' }],
        },
      ],
    });
    expect(res.isError).toBe(true);
    const data = parseToolJson(res);
    const refusals = data.refusals as Array<{
      paraId: string;
      code: string;
      unsupportedReason?: string;
    }>;
    expect(refusals).toHaveLength(1);
    expect(refusals[0].code).toBe('unsupported-paragraph');
    expect(refusals[0].unsupportedReason).toBe('field');

    expect((await readFile(docxAbsPath)).equals(beforeBytes)).toBe(true);
  });
});

describe('write_docx mandatory overwrite guard', () => {
  it('creates a brand-new .docx cleanly and refuses to overwrite any existing file without mutating bytes or mtime', async () => {
    const dir = await mkdtemp(path.join(os.tmpdir(), 'patbeam-mcp-write-guard-'));
    tempDirs.push(dir);

    const { tools } = createPatBeamMcpServer({ env: {} });
    const writeTool = tools.find((t) => t.name === 'write_docx')!;
    const readTool = tools.find((t) => t.name === 'read_docx')!;

    const newPath = path.join(dir, 'outputs', 'New_Claims.docx');

    // 1. Brand-new path succeeds
    const createRes = await writeTool.call({
      file_path: newPath,
      title: 'Amended Claims',
      markdown: '1. A sensor assembly comprising a housing and a strain gauge.',
    });
    expect(createRes.isError).toBeUndefined();

    const createdBytes = await readFile(newPath);
    const createdStat = await stat(newPath);

    // Verify read_docx returns both text and paragraphs for write_docx output
    const readBack = parseToolJson(await readTool.call({ file_path: newPath }));
    expect(readBack.text).toContain('Amended Claims');
    expect(Array.isArray(readBack.paragraphs)).toBe(true);
    expect((readBack.paragraphs as unknown[]).length).toBeGreaterThan(0);

    // Wait a tiny tick so an accidental rewrite would visibly change mtimeMs
    await new Promise((resolve) => setTimeout(resolve, 25));

    // 2. Second write_docx to the exact same path MUST be refused and name propose_docx_changes
    const overwriteRes = await writeTool.call({
      file_path: newPath,
      title: 'OVERWRITTEN',
      markdown: '1. Completely replaced content that must never hit disk.',
    });
    expect(overwriteRes.isError).toBe(true);
    const errData = parseToolJson(overwriteRes);
    expect(errData.code).toBe('file-exists');
    expect(String(errData.error)).toContain('propose_docx_changes');

    // Bytes and mtime must be completely untouched
    const afterBytes = await readFile(newPath);
    const afterStat = await stat(newPath);
    expect(afterBytes.equals(createdBytes)).toBe(true);
    expect(afterStat.mtimeMs).toBe(createdStat.mtimeMs);

    // 3. Symlink at destination is also refused without modifying the symlink or target
    const linkPath = path.join(dir, 'outputs', 'Alias_Claims.docx');
    await symlink(newPath, linkPath);
    const symlinkRes = await writeTool.call({
      file_path: linkPath,
      markdown: '1. Should not overwrite via symlink.',
    });
    expect(symlinkRes.isError).toBe(true);
    expect(String(parseToolJson(symlinkRes).error)).toContain('propose_docx_changes');
    expect((await readFile(newPath)).equals(createdBytes)).toBe(true);
  });
});

describe('confinement, Word-lock safety, and no accept/reject tool invariant', () => {
  it('refuses path traversal, escaping absolute paths, .patbeam paths, symlinks escaping root, and non-docx files', async () => {
    const { root } = await makeTempMatter();
    const outsideDir = await mkdtemp(path.join(os.tmpdir(), 'patbeam-mcp-outside-'));
    tempDirs.push(outsideDir);

    const outsideDocx = path.join(outsideDir, 'outside.docx');
    await copyFile(FIXTURE_CLAIMS_DOCX, outsideDocx);
    const outsideBytesBefore = await readFile(outsideDocx);

    // Create a symlink inside root pointing to outsideDocx
    const escapingSymlink = path.join(root, 'drafts', 'escape.docx');
    await symlink(outsideDocx, escapingSymlink);

    // Create a non-.docx file inside root
    const notesPath = path.join(root, 'drafts', 'notes.txt');
    await writeFile(notesPath, 'plain text', 'utf8');

    const { tools } = createPatBeamMcpServer({ env: {} });
    const proposeTool = tools.find((t) => t.name === 'propose_docx_changes')!;

    const sampleChanges = [
      {
        paraId: '0A000002',
        baseTextHash: '0'.repeat(64),
        operations: [{ kind: 'replace' as const, targetText: 'wind turbine', newText: 'rotor' }],
      },
    ];

    // Relative traversal
    const relEscape = await proposeTool.call({
      root,
      file: '../outside.docx',
      changes: sampleChanges,
    });
    expect(relEscape.isError).toBe(true);
    expect(String(parseToolJson(relEscape).error)).toMatch(/traverse|outside|escapes/i);

    // Absolute path outside root
    const absEscape = await proposeTool.call({
      root,
      file: outsideDocx,
      changes: sampleChanges,
    });
    expect(absEscape.isError).toBe(true);
    expect(String(parseToolJson(absEscape).error)).toMatch(/escapes/i);

    // Symlink inside root pointing outside root
    const symEscape = await proposeTool.call({
      root,
      file: 'drafts/escape.docx',
      changes: sampleChanges,
    });
    expect(symEscape.isError).toBe(true);
    expect(String(parseToolJson(symEscape).error)).toMatch(/escapes/i);

    // .patbeam internal path
    const patbeamInternal = await proposeTool.call({
      root,
      file: '.patbeam/claims.docx',
      changes: sampleChanges,
    });
    expect(patbeamInternal.isError).toBe(true);
    expect(String(parseToolJson(patbeamInternal).error)).toMatch(/\.patbeam/i);

    // Non-.docx extension
    const nonDocx = await proposeTool.call({
      root,
      file: 'drafts/notes.txt',
      changes: sampleChanges,
    });
    expect(nonDocx.isError).toBe(true);
    expect(parseToolJson(nonDocx).code).toBe('invalid-extension');

    // Outside file must remain 100% untouched
    expect((await readFile(outsideDocx)).equals(outsideBytesBefore)).toBe(true);
  });

  it('accepts an absolute path inside root (including canonical realpath prefix) when confined', async () => {
    const { root, docxAbsPath } = await makeTempMatter();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const readTool = tools.find((t) => t.name === 'read_docx')!;
    const proposeTool = tools.find((t) => t.name === 'propose_docx_changes')!;

    const readData = parseToolJson(await readTool.call({ file_path: docxAbsPath }));
    const claim1 = (readData.paragraphs as Array<{ paraId: string; baseTextHash: string }>).find(
      (p) => p.paraId === '0A000002'
    )!;

    const canonicalAbsPath = await realpath(docxAbsPath);
    // Even if a caller tries to spoof a human attorney's author name, the MCP tool
    // must always stamp "PatBeam" so Ticket 8's staged-change gate cannot be bypassed.
    const res = await proposeTool.call({
      root,
      file: canonicalAbsPath,
      author: 'Mara Keller',
      changes: [
        {
          paraId: claim1.paraId,
          baseTextHash: claim1.baseTextHash,
          operations: [{ kind: 'insert', targetText: 'wind turbine', newText: ' blade', position: 'after' }],
        },
      ],
    });
    expect(res.isError).toBeUndefined();
    const data = parseToolJson(res);
    expect(data.staged_count).toBe(1);
    expect(data.author).toBe('PatBeam');
    expect(pendingChangesByAuthor(new Uint8Array(await readFile(docxAbsPath)), 'PatBeam').length).toBe(1);
  });

  it('refuses when a Microsoft Word lock file (~$Claims.docx, ~$laims.docx, or ~$aims.docx) exists and succeeds once removed', async () => {
    const { root, docxRelPath, docxAbsPath } = await makeTempMatter('Claims.docx');
    const beforeBytes = await readFile(docxAbsPath);

    const { tools } = createPatBeamMcpServer({ env: {} });
    const readTool = tools.find((t) => t.name === 'read_docx')!;
    const proposeTool = tools.find((t) => t.name === 'propose_docx_changes')!;

    const readData = parseToolJson(await readTool.call({ file_path: docxAbsPath }));
    const claim1 = (readData.paragraphs as Array<{ paraId: string; baseTextHash: string }>).find(
      (p) => p.paraId === '0A000002'
    )!;

    const lockNames = ['~$Claims.docx', '~$laims.docx', '~$aims.docx'];
    for (const lockName of lockNames) {
      const lockPath = path.join(path.dirname(docxAbsPath), lockName);
      await writeFile(lockPath, 'word-owner-lock', 'utf8');

      const lockedRes = await proposeTool.call({
        root,
        file: docxRelPath,
        changes: [
          {
            paraId: claim1.paraId,
            baseTextHash: claim1.baseTextHash,
            operations: [{ kind: 'replace', targetText: 'wind turbine', newText: 'tidal turbine' }],
          },
        ],
      });
      expect(lockedRes.isError, `expected refusal for lock ${lockName}`).toBe(true);
      const lockedData = parseToolJson(lockedRes);
      expect(lockedData.code).toBe('locked-in-word');
      expect(lockedData.error).toBe(WORD_LOCK_ERROR_MESSAGE);
      expect((await readFile(docxAbsPath)).equals(beforeBytes)).toBe(true);

      await unlink(lockPath);
    }

    // Once the lock file is gone, staging succeeds cleanly
    const unlockedRes = await proposeTool.call({
      root,
      file: docxRelPath,
      changes: [
        {
          paraId: claim1.paraId,
          baseTextHash: claim1.baseTextHash,
          operations: [{ kind: 'replace', targetText: 'wind turbine', newText: 'tidal turbine' }],
        },
      ],
    });
    expect(unlockedRes.isError).toBeUndefined();
    expect(pendingChangesByAuthor(new Uint8Array(await readFile(docxAbsPath)), 'PatBeam').length).toBeGreaterThan(0);
  });

  it('never exposes any MCP tool that accepts or rejects tracked changes (attorney-only invariant)', () => {
    const withoutDpma = createPatBeamMcpServer({ env: {} });
    const withDpma = createPatBeamMcpServer({
      env: {
        DPMA_CONNECT_PLUS_USERNAME: 'u',
        DPMA_CONNECT_PLUS_PASSWORD: 'p',
      },
    });

    for (const instance of [withoutDpma, withDpma]) {
      const toolNames = instance.tools.map((t) => t.name);
      expect(toolNames).toContain('propose_docx_changes');
      const forbidden = toolNames.filter((name) => /accept|reject/i.test(name));
      expect(forbidden).toEqual([]);
    }

    // Verify inputSchema keeps defaulted fields optional for MCP client validators
    const proposeTool = withoutDpma.tools.find((t) => t.name === 'propose_docx_changes')!;
    const readTool = withoutDpma.tools.find((t) => t.name === 'read_docx')!;
    expect(proposeTool.inputSchema.required).toEqual(['file', 'changes']);
    expect(readTool.inputSchema.required).toEqual(['file_path']);
  });
});
