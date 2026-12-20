import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  acceptDocxChanges,
  buildRedlineModel,
  generateUlid,
  proposeDocxChanges,
  readDocxParagraphs,
  selfCheckMarkedUpPair,
} from '@patbeam/craft';
import { HistoryEngine } from '../history/historyEngine';
import { resolveDocxChanges } from './docxReview';
import {
  FilingPairError,
  checkMatterFilingGate,
  makeMatterFilingPair,
  verifyMatterFilingPdfs,
} from './filingPair';

const here = path.dirname(fileURLToPath(import.meta.url));
/** Real claims fixture containing Mara Keller's pending tracked change ("programmed" -> "configured"). */
const CLAIMS_FIXTURE = path.resolve(
  here,
  '../../../../packages/patbeam-craft/fixtures/claims.docx'
);
const DOCUMENT = 'Claims.docx';
const AGENT = 'Claude';
const ATTORNEY = 'Mara Keller';
const MISSING_DARKLINE = { binaryPath: '/nonexistent/patbeam-darkline-not-installed' } as const;

const tempDirs: string[] = [];

afterEach(async () => {
  for (const dir of tempDirs.splice(0)) {
    await fsp.rm(dir, { recursive: true, force: true });
  }
});

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fsp.realpath(await fsp.mkdtemp(path.join(os.tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}

async function readBytes(filePath: string): Promise<Uint8Array> {
  const buf = await fsp.readFile(filePath);
  return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
}

/**
 * Builds a minimal standards-compliant PDF 1.4 with a Type0 Identity-H font and ToUnicode CMap
 * so `pdfjs-dist` extracts arbitrary Unicode lines (including German umlauts, `µ`, `–`, and `𝛼`).
 */
function buildUnicodePdf(lines: readonly string[]): Uint8Array {
  const cidByChar = new Map<string, number>();
  const cidEntries: Array<{ cidHex: string; utf16Hex: string }> = [];

  const toHex4 = (n: number) => n.toString(16).toUpperCase().padStart(4, '0');
  const encodeLineHex = (line: string): string => {
    let hex = '';
    for (const ch of line) {
      let cid = cidByChar.get(ch);
      if (cid === undefined) {
        cid = cidByChar.size + 1;
        cidByChar.set(ch, cid);
        let utf16Hex = '';
        for (let i = 0; i < ch.length; i += 1) {
          utf16Hex += toHex4(ch.charCodeAt(i));
        }
        cidEntries.push({ cidHex: toHex4(cid), utf16Hex });
      }
      hex += toHex4(cid);
    }
    return hex;
  };

  const wrapLine = (text: string, maxChars = 75): string[] => {
    const words = text.split(/\s+/).filter(Boolean);
    const out: string[] = [];
    let current = '';
    for (const word of words) {
      if (current && current.length + 1 + word.length > maxChars) {
        out.push(current);
        current = word;
      } else {
        current = current ? `${current} ${word}` : word;
      }
    }
    if (current) out.push(current);
    return out;
  };

  const renderedLines = lines
    .flatMap((line) => line.split(/\r?\n/))
    .map((line) => line.replace(/\t/g, ' ').trim())
    .filter((line) => line.length > 0)
    .flatMap((line) => wrapLine(line));

  const streamCommands = ['BT', '/F1 10 Tf', '50 780 Td', '12 TL'];
  for (const line of renderedLines) {
    const encoded = encodeLineHex(line);
    streamCommands.push(`<${encoded}> Tj`, 'T*');
  }
  streamCommands.push('ET');
  const contentStream = streamCommands.join('\n');

  const bfCharBlocks: string[] = [];
  for (let i = 0; i < cidEntries.length; i += 100) {
    const chunk = cidEntries.slice(i, i + 100);
    const body = chunk.map((entry) => `<${entry.cidHex}> <${entry.utf16Hex}>`).join('\n');
    bfCharBlocks.push(`${chunk.length} beginbfchar\n${body}\nendbfchar`);
  }

  const cmapStream = [
    '/CIDInit /ProcSet findresource begin',
    '12 dict begin',
    'begincmap',
    '/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def',
    '/CMapName /PatBeam-UTF16 def',
    '/CMapType 2 def',
    '1 begincodespacerange',
    '<0000> <FFFF>',
    'endcodespacerange',
    ...bfCharBlocks,
    'endcmap',
    'CMapName currentdict /CMap defineresource pop',
    'end',
    'end',
  ].join('\n');

  const objects: string[] = [
    '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
    '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
    '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>\nendobj\n',
    '4 0 obj\n<< /Type /Font /Subtype /Type0 /BaseFont /PatBeamTestFont /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 6 0 R >>\nendobj\n',
    '5 0 obj\n<< /Type /Font /Subtype /CIDFontType2 /BaseFont /PatBeamTestFont /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 500 >>\nendobj\n',
    `6 0 obj\n<< /Length ${Buffer.byteLength(cmapStream, 'latin1')} >>\nstream\n${cmapStream}\nendstream\nendobj\n`,
    `7 0 obj\n<< /Length ${Buffer.byteLength(contentStream, 'latin1')} >>\nstream\n${contentStream}\nendstream\nendobj\n`,
  ];

  const header = '%PDF-1.4\n';
  const offsets: number[] = [];
  let body = header;
  for (const obj of objects) {
    offsets.push(Buffer.byteLength(body, 'latin1'));
    body += obj;
  }
  const xrefOffset = Buffer.byteLength(body, 'latin1');
  const xrefLines = [
    'xref',
    `0 ${objects.length + 1}`,
    '0000000000 65535 f ',
    ...offsets.map((offset) => `${String(offset).padStart(10, '0')} 00000 n `),
    'trailer',
    `<< /Size ${objects.length + 1} /Root 1 0 R >>`,
    'startxref',
    String(xrefOffset),
    '%%EOF\n',
  ];
  return new Uint8Array(Buffer.from(body + xrefLines.join('\n'), 'latin1'));
}

function stageClaudeChange(docx: Uint8Array): Uint8Array {
  const paragraphs = readDocxParagraphs(docx);
  const transmitter = paragraphs.find((p) => p.baseText.startsWith('a wireless transmitter'));
  if (!transmitter) {
    throw new Error('Fixture is missing transmitter paragraph');
  }
  const staged = proposeDocxChanges(
    docx,
    [
      {
        paraId: transmitter.paraId,
        baseTextHash: transmitter.baseTextHash,
        operations: [
          {
            kind: 'replace',
            targetText: 'wireless',
            newText: 'wired',
            comment: 'D1 discloses a wireless transmitter.',
          },
        ],
      },
    ],
    AGENT,
    '2026-12-20T10:00:00Z'
  );
  if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
  return staged.docx;
}

async function setupMatterWithClaims() {
  const matterFolder = await makeTempDir('patbeam-filing-matter-');
  const userDataDir = await makeTempDir('patbeam-filing-data-');
  const docPath = path.join(matterFolder, DOCUMENT);
  const original = await readBytes(CLAIMS_FIXTURE);
  await fsp.writeFile(docPath, original);

  let clock = Date.UTC(2026, 11, 20, 9, 0, 0);
  const engine = new HistoryEngine({
    matterId: generateUlid(),
    matterFolder,
    userDataDir,
    now: () => new Date((clock += 60_000)),
  });
  await engine.ensureInitialized();
  const [firstVersion] = await engine.listFileHistory(DOCUMENT);
  if (!firstVersion) {
    throw new Error('Expected initial History version for Claims.docx');
  }

  return { matterFolder, userDataDir, docPath, original, engine, baselineVersionId: firstVersion.id };
}

describe('Main-process filing pair service (ADR 0002 Ticket 8)', () => {
  it('blocks on staged Claude change, allows once accepted (with Mara Keller pending), writes non-overwriting pairs, and records History', async () => {
    const { matterFolder, docPath, original, engine, baselineVersionId } =
      await setupMatterWithClaims();

    // Stage a Claude change on disk while Mara Keller's human change is already pending.
    const staged = stageClaudeChange(original);
    await fsp.writeFile(docPath, staged);

    // 1. Gate reads bytes directly from disk and flags only Claude's staged change (never Mara Keller).
    const blockedGate = await checkMatterFilingGate(matterFolder, [DOCUMENT]);
    expect(blockedGate.allowed).toBe(false);
    expect(blockedGate.blockers.length).toBeGreaterThan(0);
    expect(blockedGate.blockers.every((b) => b.author === AGENT)).toBe(true);
    expect(blockedGate.blockers.every((b) => b.path === DOCUMENT)).toBe(true);
    expect(blockedGate.blockers.some((b) => b.text.includes('wired'))).toBe(true);

    // 2. makeMatterFilingPair refuses while Claude's change is pending and writes ZERO files.
    const refused = await makeMatterFilingPair({
      matterFolder,
      relativePath: DOCUMENT,
      baselineVersionId,
      history: engine,
    });
    expect(refused.ok).toBe(false);
    if (!refused.ok) {
      expect(refused.blockers?.length).toBeGreaterThan(0);
      expect(refused.blockers?.every((b) => b.author === AGENT)).toBe(true);
    }
    expect(await fsp.readdir(matterFolder)).toEqual([DOCUMENT]);

    // 3. Accept ONLY Claude's change, leaving human attorney Mara Keller's change pending on disk.
    const model = buildRedlineModel(staged);
    const claudeRevisionIds = model.changes
      .filter((change) => change.author === AGENT)
      .flatMap((change) => change.revisionIds);
    expect(claudeRevisionIds.length).toBeGreaterThan(0);

    const accepted = await resolveDocxChanges({
      matterFolder,
      relativePath: DOCUMENT,
      mode: 'accept',
      revisionIds: claudeRevisionIds,
      history: engine,
    });
    expect(accepted.ok).toBe(true);

    // Confirm Mara Keller's human tracked change is STILL pending on disk.
    const afterAcceptBytes = await readBytes(docPath);
    const afterAcceptModel = buildRedlineModel(afterAcceptBytes);
    expect(afterAcceptModel.changes.map((c) => c.author)).toEqual([ATTORNEY]);

    // 4. Gate now passes because only human tracked changes remain.
    const allowedGate = await checkMatterFilingGate(matterFolder, [DOCUMENT]);
    expect(allowedGate).toEqual({ allowed: true, blockers: [] });

    // 5. Make the first filing pair.
    const pair1 = await makeMatterFilingPair({
      matterFolder,
      relativePath: DOCUMENT,
      baselineVersionId,
      history: engine,
    });
    expect(pair1.ok).toBe(true);
    if (!pair1.ok) throw new Error(pair1.message);

    expect(pair1.cleanPath).toBe('Claims - Clean.docx');
    expect(pair1.markedUpPath).toBe('Claims - Marked-up.docx');
    expect(pair1.stats.changedParagraphs).toBeGreaterThan(0);
    expect(pair1.stats.insertedRuns).toBeGreaterThan(0);
    expect(pair1.stats.deletedRuns).toBeGreaterThan(0);

    const clean1Bytes = await readBytes(path.join(matterFolder, pair1.cleanPath));
    const markedUp1Bytes = await readBytes(path.join(matterFolder, pair1.markedUpPath));

    // Clean copy has zero pending tracked changes and passes independent self-check against clean baseline.
    expect(buildRedlineModel(clean1Bytes).changes).toEqual([]);
    const cleanBaseline = acceptDocxChanges(original, 'all', { removeAttachedComments: false });
    if (!cleanBaseline.ok) throw new Error('Expected baseline fixture to accept cleanly');
    expect(selfCheckMarkedUpPair(cleanBaseline.docx, clean1Bytes, markedUp1Bytes).ok).toBe(true);

    // History records "Filing pair made" on Claims.docx.
    const historyAfterPair1 = await engine.listFileHistory(DOCUMENT);
    expect(historyAfterPair1[0].label).toBe('Filing pair made');
    expect(historyAfterPair1[0].kind).toBe('filing-pair');

    // 6. Making a second pair creates "(2)" siblings and NEVER overwrites the first pair.
    const pair2 = await makeMatterFilingPair({
      matterFolder,
      relativePath: DOCUMENT,
      baselineVersionId,
      history: engine,
    });
    expect(pair2.ok).toBe(true);
    if (!pair2.ok) throw new Error(pair2.message);

    expect(pair2.cleanPath).toBe('Claims - Clean (2).docx');
    expect(pair2.markedUpPath).toBe('Claims - Marked-up (2).docx');
    expect((await fsp.readdir(matterFolder)).sort()).toEqual([
      'Claims - Clean (2).docx',
      'Claims - Clean.docx',
      'Claims - Marked-up (2).docx',
      'Claims - Marked-up.docx',
      'Claims.docx',
    ]);
    // First pair bytes remain untouched.
    expect(Buffer.from(await readBytes(path.join(matterFolder, pair1.cleanPath)))).toEqual(
      Buffer.from(clean1Bytes)
    );
    expect(Buffer.from(await readBytes(path.join(matterFolder, pair1.markedUpPath)))).toEqual(
      Buffer.from(markedUp1Bytes)
    );
  });

  it('refuses while Word holds a lock file, writes zero files, and succeeds once closed', async () => {
    const { matterFolder, engine, baselineVersionId } = await setupMatterWithClaims();
    const lockFile = path.join(matterFolder, '~$Claims.docx');
    await fsp.writeFile(lockFile, 'word-lock');

    const refused = await makeMatterFilingPair({
      matterFolder,
      relativePath: DOCUMENT,
      baselineVersionId,
      history: engine,
    });
    expect(refused).toEqual({
      ok: false,
      message: 'Close the document in Word before making the filing pair.',
    });
    expect((await fsp.readdir(matterFolder)).sort()).toEqual(['Claims.docx', '~$Claims.docx']);

    // Calibration: removing the Word lock allows the exact same call to succeed.
    await fsp.unlink(lockFile);
    const allowed = await makeMatterFilingPair({
      matterFolder,
      relativePath: DOCUMENT,
      baselineVersionId,
      history: engine,
    });
    expect(allowed.ok).toBe(true);
  });

  it('rejects paths escaping the matter folder (traversal, absolute, .patbeam, symlinks)', async () => {
    const { matterFolder, original, engine, baselineVersionId } = await setupMatterWithClaims();
    const outsideDir = await makeTempDir('patbeam-filing-outside-');
    const outsideDoc = path.join(outsideDir, 'Outside.docx');
    await fsp.writeFile(outsideDoc, original);
    await fsp.symlink(outsideDoc, path.join(matterFolder, 'Escaped.docx'));

    for (const badPath of [
      path.relative(matterFolder, outsideDoc),
      outsideDoc,
      'Escaped.docx',
      '.patbeam/secret.docx',
    ]) {
      await expect(checkMatterFilingGate(matterFolder, [badPath])).rejects.toThrow();
      await expect(
        makeMatterFilingPair({
          matterFolder,
          relativePath: badPath,
          baselineVersionId,
          history: engine,
        })
      ).rejects.toThrow();
    }
  });

  it('verifies real PDFs cleanly when Darkline is absent, catches a 1-word mismatch, and appends formal checks when Darkline is available', async () => {
    const { matterFolder, docPath, original, engine, baselineVersionId } =
      await setupMatterWithClaims();

    // Stage and accept a Claude edit so Clean and Marked-up differ cleanly from baseline.
    const staged = stageClaudeChange(original);
    await fsp.writeFile(docPath, staged);
    const claudeIds = buildRedlineModel(staged)
      .changes.filter((c) => c.author === AGENT)
      .flatMap((c) => c.revisionIds);
    await resolveDocxChanges({
      matterFolder,
      relativePath: DOCUMENT,
      mode: 'accept',
      revisionIds: claudeIds,
      history: engine,
    });

    const pair = await makeMatterFilingPair({
      matterFolder,
      relativePath: DOCUMENT,
      baselineVersionId,
      history: engine,
    });
    if (!pair.ok) throw new Error(pair.message);

    const cleanDocxBytes = await readBytes(path.join(matterFolder, pair.cleanPath));
    const markedUpDocxBytes = await readBytes(path.join(matterFolder, pair.markedUpPath));

    const cleanParagraphs = readDocxParagraphs(cleanDocxBytes).map((p) => p.baseText);
    const markedUpParagraphs = readDocxParagraphs(markedUpDocxBytes).map((p) => p.baseText);

    const cleanPdfBytes = buildUnicodePdf(cleanParagraphs);
    const markedUpPdfBytes = buildUnicodePdf(markedUpParagraphs);

    // 1. Works via raw bytes (e.g. PDFs dropped from outside the matter) even with Darkline absent.
    const verifiedByBytes = await verifyMatterFilingPdfs({
      matterFolder,
      cleanDocxPath: pair.cleanPath,
      markedUpDocxPath: pair.markedUpPath,
      cleanPdfBytes,
      markedUpPdfBytes,
      darklineOptions: MISSING_DARKLINE,
    });
    expect(verifiedByBytes.ok).toBe(true);
    if (verifiedByBytes.ok) {
      expect(verifiedByBytes.checks).toHaveLength(2);
      expect(verifiedByBytes.checks.every((check) => check.passed)).toBe(true);
    }

    // 2. Works via PDF paths inside the matter folder even when Darkline is NOT installed (silent fallback).
    const cleanPdfRel = 'Claims - Clean.pdf';
    const markedUpPdfRel = 'Claims - Marked-up.pdf';
    await fsp.writeFile(path.join(matterFolder, cleanPdfRel), cleanPdfBytes);
    await fsp.writeFile(path.join(matterFolder, markedUpPdfRel), markedUpPdfBytes);

    const verifiedWithoutDarkline = await verifyMatterFilingPdfs({
      matterFolder,
      cleanDocxPath: pair.cleanPath,
      markedUpDocxPath: pair.markedUpPath,
      cleanPdfPath: cleanPdfRel,
      markedUpPdfPath: markedUpPdfRel,
      darklineOptions: MISSING_DARKLINE,
    });
    expect(verifiedWithoutDarkline.ok).toBe(true);

    // 3. Calibration: a 1-word change in the clean PDF MUST fail and pinpoint the exact paragraph.
    const alteredCleanParagraphs = cleanParagraphs.map((text) =>
      text.includes('wired transmitter') ? text.replace('wired', 'optical') : text
    );
    const alteredCleanPdfBytes = buildUnicodePdf(alteredCleanParagraphs);

    const mismatched = await verifyMatterFilingPdfs({
      matterFolder,
      cleanDocxPath: pair.cleanPath,
      markedUpDocxPath: pair.markedUpPath,
      cleanPdfBytes: alteredCleanPdfBytes,
      markedUpPdfBytes,
      darklineOptions: MISSING_DARKLINE,
    });
    expect(mismatched.ok).toBe(false);
    if (!mismatched.ok) {
      expect(mismatched.mismatches.length).toBeGreaterThan(0);
      expect(mismatched.mismatches[0].document).toBe('clean');
      expect(mismatched.mismatches[0].expectedSnippet).toContain('wired');
      expect(mismatched.mismatches[0].actualSnippet).toContain('optical');
    }

    // 4. Optional Darkline formal checks: when Darkline is installed, formal checks are appended.
    const fakeBinDir = await makeTempDir('patbeam-fake-darkline-');
    const fakeDarkline = path.join(fakeBinDir, 'darkline');
    await fsp.writeFile(
      fakeDarkline,
      [
        '#!/bin/sh',
        'if [ "$1" = "info" ]; then',
        '  printf \'{"schema":"reader.info/1","page_count":1,"encrypted":false,"pages":[{"page":1,"width_pt":595.28,"height_pt":841.89}]}\\n\'',
        '  exit 0',
        'fi',
        'if [ "$1" = "fonts" ]; then',
        '  printf \'{"schema":"reader.fonts/1","fonts":[{"name":"ArialMT","embedded":true}]}\\n\'',
        '  exit 0',
        'fi',
        'exit 1',
      ].join('\n'),
      { mode: 0o755 }
    );

    const verifiedWithDarkline = await verifyMatterFilingPdfs({
      matterFolder,
      cleanDocxPath: pair.cleanPath,
      markedUpDocxPath: pair.markedUpPath,
      cleanPdfPath: cleanPdfRel,
      markedUpPdfPath: markedUpPdfRel,
      darklineOptions: { binaryPath: fakeDarkline },
    });
    expect(verifiedWithDarkline.ok).toBe(true);
    if (verifiedWithDarkline.ok) {
      expect(verifiedWithDarkline.checks.some((c) => c.label.includes('Embedded fonts'))).toBe(
        true
      );
      expect(verifiedWithDarkline.checks.some((c) => c.label.includes('A4 page size'))).toBe(true);
      expect(verifiedWithDarkline.checks.some((c) => c.label.includes('No encryption'))).toBe(true);
    }

    // 5. Corrupted PDF bytes yield a clean FilingPairError.
    await expect(
      verifyMatterFilingPdfs({
        matterFolder,
        cleanDocxPath: pair.cleanPath,
        markedUpDocxPath: pair.markedUpPath,
        cleanPdfBytes: new Uint8Array(Buffer.from('not a pdf at all')),
        darklineOptions: MISSING_DARKLINE,
      })
    ).rejects.toBeInstanceOf(FilingPairError);
  });
});
