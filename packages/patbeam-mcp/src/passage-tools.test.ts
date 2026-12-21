import { createHash } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { buildPatbeamOpenLink, parsePatbeamOpenLink } from './passage-links.js';
import { PdfTextLruCache, findPassageInPdf } from './pdf-passages.js';
import { createPatBeamMcpServer } from './server.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE_PDF = path.resolve(__dirname, '..', 'fixtures', 'ep-sample.pdf');

const tempDirs: string[] = [];

async function makeTempMatter(): Promise<{ root: string; pdfRelPath: string; pdfSha256: string }> {
  const root = await mkdtemp(path.join(os.tmpdir(), 'patbeam-matter-test-'));
  tempDirs.push(root);
  const docsDir = path.join(root, 'communications');
  await mkdir(docsDir, { recursive: true });
  const pdfRelPath = 'communications/art94_3.pdf';
  const pdfAbsPath = path.join(root, pdfRelPath);
  await copyFile(FIXTURE_PDF, pdfAbsPath);
  const bytes = await readFile(pdfAbsPath);
  const pdfSha256 = createHash('sha256').update(bytes).digest('hex');
  return { root, pdfRelPath, pdfSha256 };
}

function parseToolJson(res: { content: Array<{ type: string; text?: string }> }): Record<string, unknown> {
  const first = res.content[0];
  const text = first && first.type === 'text' && typeof first.text === 'string' ? first.text : '{}';
  return JSON.parse(text) as Record<string, unknown>;
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

describe('patbeam://open links & path confinement', () => {
  it('round-trips doc, sha, page, quote (with parentheses/umlauts), para, and anchor', () => {
    const original = {
      doc: 'communications/Art 94(3) EPÜ.pdf',
      sha: '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
      page: 2,
      quote: 'Mitteilung gemäß Artikel 94 (3) EPÜ',
      para: 'p_0042',
      anchor: 'a_01J9Z123456789ABCDEFGHJKMN',
    };

    const link = buildPatbeamOpenLink(original);
    expect(link.startsWith('patbeam://open?')).toBe(true);
    // Parentheses must be percent-encoded so Markdown `[label](link)` stays intact.
    expect(link).not.toContain('(');
    expect(link).not.toContain(')');

    const parsed = parsePatbeamOpenLink(link);
    expect(parsed).toEqual(original);
  });

  it('rejects path traversal, escaping absolute paths, .patbeam paths, and malformed links', () => {
    expect(() => buildPatbeamOpenLink({ doc: '../../etc/passwd' })).toThrow();
    expect(() => buildPatbeamOpenLink({ doc: '/etc/passwd' })).toThrow();
    expect(() => buildPatbeamOpenLink({ doc: 'C:\\Windows\\win.ini' })).toThrow();
    expect(() => buildPatbeamOpenLink({ doc: '.patbeam/matter.json' })).toThrow();
    expect(() => buildPatbeamOpenLink({ doc: 'D1.pdf', page: 0 })).toThrow();
    expect(() => buildPatbeamOpenLink({ doc: 'D1.pdf', anchor: '../matter' })).toThrow();

    expect(parsePatbeamOpenLink('https://example.com/open?doc=D1.pdf')).toBeNull();
    expect(parsePatbeamOpenLink('patbeam://open?doc=../../etc/passwd')).toBeNull();
    expect(parsePatbeamOpenLink('patbeam://open?doc=.patbeam/annotations/a1.json')).toBeNull();
    expect(parsePatbeamOpenLink('patbeam://open?doc=D1.pdf&page=0')).toBeNull();
    expect(parsePatbeamOpenLink('patbeam://open?doc=D1.pdf&page=two')).toBeNull();
    expect(parsePatbeamOpenLink('patbeam://open?doc=D1.pdf&anchor=../escape')).toBeNull();
  });
});

describe('find_passage MCP tool', () => {
  it('verifies a real passage on page 1, returns SHA-256 and round-tripping patbeam://open link', async () => {
    const { root, pdfRelPath, pdfSha256 } = await makeTempMatter();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const findTool = tools.find((t) => t.name === 'find_passage')!;

    expect(findTool.annotations?.readOnlyHint).toBe(true);
    expect(findTool.annotations?.destructiveHint).toBe(false);

    const res = await findTool.call({
      root,
      file: pdfRelPath,
      quote: 'Mitteilung gemäß Artikel 94 (3) EPÜ',
    });

    expect(res.isError).toBeUndefined();
    const data = parseToolJson(res);
    expect(data.found).toBe(true);
    expect(data.page).toBe(1);
    expect(data.total_pages).toBe(2);
    expect(data.sha256).toBe(pdfSha256);
    expect(data.quote).toBe('Mitteilung gemäß Artikel 94 (3) EPÜ');
    expect(typeof data.prefix).toBe('string');
    expect((data.prefix as string).length).toBeGreaterThan(0);
    expect(typeof data.suffix).toBe('string');
    expect((data.suffix as string).length).toBeGreaterThan(0);

    const parsedLink = parsePatbeamOpenLink(data.link as string);
    expect(parsedLink).toEqual({
      doc: pdfRelPath,
      sha: pdfSha256,
      page: 1,
      quote: 'Mitteilung gemäß Artikel 94 (3) EPÜ',
    });

    // Verify the attorney PDF was never modified.
    const afterBytes = await readFile(path.join(root, pdfRelPath));
    expect(createHash('sha256').update(afterBytes).digest('hex')).toBe(pdfSha256);
  });

  it('matches passages across PDF line breaks via whitespace normalization without guessing', async () => {
    const { root, pdfRelPath } = await makeTempMatter();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const findTool = tools.find((t) => t.name === 'find_passage')!;

    const res = await findTool.call({
      root,
      file: pdfRelPath,
      quote: 'innerhalb einer Frist von 4 Monaten gerechnet von der Zustellung',
    });

    expect(res.isError).toBeUndefined();
    const data = parseToolJson(res);
    expect(data.found).toBe(true);
    expect(data.page).toBe(1);
    expect(data.match_mode).toBe('whitespace-normalized');
  });

  it('searches requested page first for repeated phrases and scans other pages if not on requested page', async () => {
    const { root, pdfRelPath } = await makeTempMatter();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const findTool = tools.find((t) => t.name === 'find_passage')!;

    // Calibration: footer appears on BOTH page 1 and page 2. Requesting page 2 must return page 2.
    const repeatedRes = await findTool.call({
      root,
      file: pdfRelPath,
      quote: 'EPA Form 2001 11.16AUWF (06.09.2024)',
      page: 2,
    });
    expect(repeatedRes.isError).toBeUndefined();
    const repeatedData = parseToolJson(repeatedRes);
    expect(repeatedData.found).toBe(true);
    expect(repeatedData.page).toBe(2);
    expect(repeatedData.matched_on_requested_page).toBe(true);

    // Passage only exists on page 2; hinting page 1 must fall back and report verified page 2.
    const fallbackRes = await findTool.call({
      root,
      file: pdfRelPath,
      quote: 'Anlagen: 4 Seite/n Gründe (EPA Form 2906)',
      page: 1,
    });
    expect(fallbackRes.isError).toBeUndefined();
    const fallbackData = parseToolJson(fallbackRes);
    expect(fallbackData.found).toBe(true);
    expect(fallbackData.page).toBe(2);
    expect(fallbackData.matched_on_requested_page).toBe(false);
  });

  it('returns { found: false, reason } without guessing when quote is absent', async () => {
    const { root, pdfRelPath, pdfSha256 } = await makeTempMatter();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const findTool = tools.find((t) => t.name === 'find_passage')!;

    const res = await findTool.call({
      root,
      file: pdfRelPath,
      quote: 'solid-state lithium garnet electrolyte separator not in document',
    });

    expect(res.isError).toBeUndefined();
    const data = parseToolJson(res);
    expect(data.found).toBe(false);
    expect(data.sha256).toBe(pdfSha256);
    expect(typeof data.reason).toBe('string');
    expect((data.reason as string).length).toBeGreaterThan(10);
    expect(data.link).toBeUndefined();
  });

  it('rejects path traversal, escaping absolute paths, .patbeam paths, and escaping symlinks', async () => {
    const { root } = await makeTempMatter();
    const outsideDir = await mkdtemp(path.join(os.tmpdir(), 'patbeam-outside-'));
    tempDirs.push(outsideDir);
    const outsidePdf = path.join(outsideDir, 'secret.pdf');
    await copyFile(FIXTURE_PDF, outsidePdf);
    const escapingSymlink = path.join(root, 'escape-link.pdf');
    await symlink(outsidePdf, escapingSymlink);

    const { tools } = createPatBeamMcpServer({ env: {} });
    const findTool = tools.find((t) => t.name === 'find_passage')!;

    for (const badFile of ['../../etc/passwd', '/etc/passwd', outsidePdf, '.patbeam/matter.json', 'escape-link.pdf']) {
      const res = await findTool.call({
        root,
        file: badFile,
        quote: 'Mitteilung',
      });
      expect(res.isError).toBe(true);
      const data = parseToolJson(res);
      expect(typeof data.error).toBe('string');
    }
  });

  it('caches parsed page text per (filePath, sha256) in a bounded LRU map', async () => {
    const { root, pdfRelPath } = await makeTempMatter();
    const cache = new PdfTextLruCache(2);

    const first = await findPassageInPdf({
      root,
      file: pdfRelPath,
      quote: 'Mitteilung gemäß Artikel 94 (3) EPÜ',
      page: 1,
      cache,
    });
    expect(first.found).toBe(true);
    expect(cache.size).toBe(1);

    // Second call for the same (file, sha256) hits the same cache entry.
    const second = await findPassageInPdf({
      root,
      file: pdfRelPath,
      quote: 'R. 137 (4) EPÜ',
      page: 1,
      cache,
    });
    expect(second.found).toBe(true);
    expect(cache.size).toBe(1);
  });
});

describe('read_annotation MCP tool', () => {
  it('reads a persisted annotation, its thread, patbeam://open link, and surrounding PDF page context', async () => {
    const { root, pdfRelPath, pdfSha256 } = await makeTempMatter();
    const annotationsDir = path.join(root, '.patbeam', 'annotations');
    await mkdir(annotationsDir, { recursive: true });

    const annotationId = 'a_01J9Z123456789ABCDEFGHJKMN';
    const annotationPayload = {
      id: annotationId,
      document: pdfRelPath,
      sha256: pdfSha256,
      state: 'open',
      jobId: '01J9Z000000000000000000001',
      anchor: {
        kind: 'passage',
        page: 1,
        quads: [[72, 240, 420, 14]],
        quote: 'R. 137 (4) EPÜ',
        prefix: 'Beseitigung dieses Mangels aufgefordert werden (',
        suffix: ').',
      },
      thread: [
        {
          id: 'm_1',
          author: 'Dr. Mara Keller',
          role: 'attorney',
          body: 'Please verify our basis table satisfies Rule 137(4) EPC before filing.',
          createdAt: '2026-12-19T10:15:00Z',
        },
        {
          id: 'm_2',
          author: 'PatBeam Agent',
          role: 'agent',
          body: 'Checking basis mapping against application as filed.',
          createdAt: '2026-12-19T10:16:00Z',
        },
      ],
    };

    const annotationPath = path.join(annotationsDir, `${annotationId}.json`);
    const rawJson = JSON.stringify(annotationPayload, null, 2);
    await writeFile(annotationPath, rawJson, 'utf8');

    const { tools } = createPatBeamMcpServer({ env: {} });
    const readAnnTool = tools.find((t) => t.name === 'read_annotation')!;

    expect(readAnnTool.annotations?.readOnlyHint).toBe(true);
    expect(readAnnTool.annotations?.destructiveHint).toBe(false);

    const res = await readAnnTool.call({ root, id: annotationId });
    expect(res.isError).toBeUndefined();
    const data = parseToolJson(res);

    const ann = data.annotation as typeof annotationPayload;
    expect(ann.id).toBe(annotationId);
    expect(ann.state).toBe('open');
    expect(ann.thread).toHaveLength(2);
    expect(ann.thread[0].body).toContain('Rule 137(4) EPC');

    const parsedLink = parsePatbeamOpenLink(data.link as string);
    expect(parsedLink).toEqual({
      doc: pdfRelPath,
      sha: pdfSha256,
      page: 1,
      quote: 'R. 137 (4) EPÜ',
      anchor: annotationId,
    });

    const ctx = data.context as Record<string, unknown>;
    expect(ctx.available).toBe(true);
    expect(ctx.page).toBe(1);
    expect(ctx.sha_matches).toBe(true);
    expect(ctx.quote_found_on_page).toBe(true);
    expect(ctx.surrounding_text).toContain('R. 137 (4) EPÜ');
    expect(ctx.surrounding_text).toContain('Prüfungsabteilung');

    // Never mutates the annotation file.
    expect(await readFile(annotationPath, 'utf8')).toBe(rawJson);
  });

  it('flags SHA mismatch cleanly when the referenced PDF changed after annotation creation', async () => {
    const { root, pdfRelPath } = await makeTempMatter();
    const annotationsDir = path.join(root, '.patbeam', 'annotations');
    await mkdir(annotationsDir, { recursive: true });

    const annotationId = 'a_stale_sha_test';
    await writeFile(
      path.join(annotationsDir, `${annotationId}.json`),
      JSON.stringify({
        id: annotationId,
        document: pdfRelPath,
        sha256: 'deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef',
        state: 'resolved',
        anchor: {
          kind: 'region',
          page: 2,
          quads: [[50, 100, 200, 120]],
        },
        thread: [
          {
            author: 'Dr. Mara Keller',
            body: 'Check examiner signature block on page 2.',
            createdAt: '2026-12-19T10:20:00Z',
          },
        ],
      }),
      'utf8'
    );

    const { tools } = createPatBeamMcpServer({ env: {} });
    const readAnnTool = tools.find((t) => t.name === 'read_annotation')!;
    const res = await readAnnTool.call({ root, id: annotationId });

    expect(res.isError).toBeUndefined();
    const data = parseToolJson(res);
    const ctx = data.context as Record<string, unknown>;
    expect(ctx.available).toBe(true);
    expect(ctx.sha_matches).toBe(false);
    expect(typeof ctx.sha_warning).toBe('string');
    expect(ctx.surrounding_text).toContain('Schriefl, Josef');
  });

  it('returns clean errors for missing annotations, traversal IDs, and malicious annotation paths', async () => {
    const { root } = await makeTempMatter();
    const annotationsDir = path.join(root, '.patbeam', 'annotations');
    await mkdir(annotationsDir, { recursive: true });
    await writeFile(path.join(root, '.patbeam', 'matter.json'), '{"id":"secret"}', 'utf8');

    // Annotation file whose `document` attempts path traversal outside the matter folder
    await writeFile(
      path.join(annotationsDir, 'a_malicious.json'),
      JSON.stringify({
        id: 'a_malicious',
        document: '../../etc/passwd',
        state: 'open',
        anchor: { page: 1 },
        thread: [],
      }),
      'utf8'
    );

    const { tools } = createPatBeamMcpServer({ env: {} });
    const readAnnTool = tools.find((t) => t.name === 'read_annotation')!;

    const missing = await readAnnTool.call({ root, id: 'a_does_not_exist' });
    expect(missing.isError).toBe(true);
    expect(parseToolJson(missing).code).toBe('NOT_FOUND');

    for (const badId of ['../matter', '../../etc/passwd', 'sub/id', '.hidden']) {
      const traversal = await readAnnTool.call({ root, id: badId });
      expect(traversal.isError).toBe(true);
      expect(parseToolJson(traversal).code).toBe('INVALID_ID');
    }

    const malicious = await readAnnTool.call({ root, id: 'a_malicious' });
    expect(malicious.isError).toBe(true);
    expect(parseToolJson(malicious).code).toBe('INVALID_SCHEMA');
  });
});
