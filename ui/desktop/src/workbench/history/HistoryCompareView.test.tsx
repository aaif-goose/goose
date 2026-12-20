import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  acceptDocxChanges,
  proposeDocxChanges,
  readDocxParagraphs,
  readZip,
  writeZip,
  zipEntryData,
} from '@patbeam/craft';
import type { HistoryVersion } from '../../history/historyTypes';
import type { DarklineDiffResult } from '../tools/darkline';
import { HistoryCompareView } from './HistoryCompareView';

const pdfMocks = vi.hoisted(() => ({
  openPdf: vi.fn(),
}));

vi.mock('../pdf/pdfDocument', () => ({
  openPdf: pdfMocks.openPdf,
}));

const here = path.dirname(fileURLToPath(import.meta.url));
/** Real claims: numbered paragraphs with Word ids, a table, and a tracked change that waits. */
const CLAIMS = new Uint8Array(
  fs.readFileSync(path.resolve(here, '../../../../../packages/patbeam-craft/fixtures/claims.docx'))
);
const DOCUMENT_PART = 'word/document.xml';

function documentXml(docx: Uint8Array): string {
  const entry = readZip(docx).entries.find((candidate) => candidate.name === DOCUMENT_PART);
  if (!entry) throw new Error('The fixture has no main document part');
  return new TextDecoder().decode(zipEntryData(entry));
}

function withDocumentXml(docx: Uint8Array, xml: string): Uint8Array {
  return writeZip(readZip(docx), new Map([[DOCUMENT_PART, new TextEncoder().encode(xml)]]));
}

function paragraphStarting(docx: Uint8Array, start: string) {
  const found = readDocxParagraphs(docx).find((paragraph) => paragraph.baseText.startsWith(start));
  if (!found) throw new Error(`The fixture has no paragraph "${start}"`);
  return found;
}

const REMOVED_CLAIM = 'Sensoranordnung (10) nach Anspruch 1';
const ADDED_CLAIM =
  'The sensor assembly (10) according to claim 1, wherein the housing (12) is sealed.';

/**
 * The claims as Word saves them after three edits: "wireless" became "wired" in one claim, the
 * German claim went, and a new claim came after the last one. Every other paragraph keeps its id.
 */
function editedClaims(): Uint8Array {
  const transmitter = paragraphStarting(CLAIMS, 'a wireless transmitter');
  const staged = proposeDocxChanges(
    CLAIMS,
    [
      {
        paraId: transmitter.paraId,
        baseTextHash: transmitter.baseTextHash,
        operations: [{ kind: 'replace', targetText: 'wireless', newText: 'wired' }],
      },
    ],
    'Mara Keller'
  );
  if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
  const accepted = acceptDocxChanges(staged.docx, 'all');
  if (!accepted.ok) throw new Error(JSON.stringify(accepted.refusals));

  const xml = documentXml(accepted.docx);
  const removed = paragraphStarting(accepted.docx, REMOVED_CLAIM);
  const last = paragraphStarting(
    accepted.docx,
    'The sensor assembly (10) according to claim 1, wherein the controller'
  );
  const added = `<w:p w14:paraId="0B0000AA"><w:r><w:t>${ADDED_CLAIM}</w:t></w:r></w:p>`;
  expect(removed.span.end).toBeLessThan(last.span.end);
  return withDocumentXml(
    accepted.docx,
    xml.slice(0, removed.span.start) +
      xml.slice(removed.span.end, last.span.end) +
      added +
      xml.slice(last.span.end)
  );
}

/** A file from a tool that writes no paragraph ids. */
function withoutParagraphIds(docx: Uint8Array): Uint8Array {
  const stripped = documentXml(docx).replace(/ w14:paraId="[^"]*"/g, '');
  const result = withDocumentXml(docx, stripped);
  expect(
    readDocxParagraphs(result).every((paragraph) => paragraph.paraIdSource === 'positional')
  ).toBe(true);
  return result;
}

const wordCount = (text: string) => text.split(/\s+/).filter(Boolean).length;

/** The head of each part of the compare, in reading order. */
const outline = () =>
  screen
    .getAllByText(/no change$|^Added paragraph$|^Removed paragraph$/)
    .map((node) => node.textContent);

const VERSION: HistoryVersion = {
  id: 'a'.repeat(40),
  timestamp: Date.UTC(2026, 11, 16, 9, 2),
  label: 'Saved',
  kind: 'saved',
  actor: 'person',
  sizeBytes: 120,
};

const encode = (text: string) => new TextEncoder().encode(text);

describe('HistoryCompareView', () => {
  beforeEach(() => {
    pdfMocks.openPdf.mockReset();
  });
  it('marks the words added and removed since the earlier version of a Markdown file', async () => {
    const before = '# Claims\n\n1. A sensor assembly comprising a housing and a detector.\n';
    const now =
      '# Claims\n\n1. A sensor assembly comprising a sealed housing and an optical detector.\n';
    render(
      <HistoryCompareView
        documentLabel="claims.md"
        kind="text"
        version={VERSION}
        loadVersion={async () => encode(before)}
        loadCurrent={async () => encode(now)}
        onClose={() => undefined}
      />
    );

    expect(await screen.findByText('3 words added since then')).toBeInTheDocument();
    expect(screen.getByText('1 word removed')).toBeInTheDocument();
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([
      'sealed ',
      'an optical',
    ]);
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual(['a']);
  });

  it('says so when the text did not change', async () => {
    const text = '# Notes\n\nThe light source (14) is a laser diode.\n';
    render(
      <HistoryCompareView
        documentLabel="notes.md"
        kind="text"
        version={VERSION}
        loadVersion={async () => encode(text)}
        loadCurrent={async () => encode(text)}
        onClose={() => undefined}
      />
    );
    expect(await screen.findByText('The text is the same as now.')).toBeInTheDocument();
    expect(screen.queryAllByRole('insertion')).toHaveLength(0);
  });

  it('compares a Word file paragraph by paragraph, matched by the ids that Word keeps', async () => {
    const removedText = paragraphStarting(CLAIMS, REMOVED_CLAIM).baseText;
    render(
      <HistoryCompareView
        documentLabel="Claims.docx"
        kind="docx"
        version={VERSION}
        loadVersion={async () => CLAIMS}
        loadCurrent={async () => editedClaims()}
        onClose={() => undefined}
      />
    );

    expect(
      await screen.findByText(`${1 + wordCount(ADDED_CLAIM)} words added since then`)
    ).toBeInTheDocument();
    expect(screen.getByText(`${1 + wordCount(removedText)} words removed`)).toBeInTheDocument();

    // The edited claim shows its one changed word. The claim that went and the claim that came
    // show whole. The paragraphs around them fold into one line each, though the removed claim
    // moved every later paragraph up by one place.
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual([
      removedText,
      'wireless',
    ]);
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([
      'wired',
      ADDED_CLAIM,
    ]);
    expect(outline()).toEqual([
      '3 paragraphs · no change',
      'Removed paragraph',
      '2 paragraphs · no change',
      '2 paragraphs · no change',
      'Added paragraph',
      '12 paragraphs · no change',
    ]);
    expect(screen.getByText('wired').closest('p')).toHaveTextContent(
      'a wirelesswired transmitter (20) coupled to the controller (16).'
    );
    // The earlier version holds a tracked change that waits. Its claim reads the same in both.
    expect(
      screen.getByText('Tracked changes count as accepted, as in the compare of Word.')
    ).toBeInTheDocument();
  });

  it('compares a Word file that has no paragraph ids by its text', async () => {
    const before = withoutParagraphIds(CLAIMS);
    const removedText = paragraphStarting(CLAIMS, REMOVED_CLAIM).baseText;
    render(
      <HistoryCompareView
        documentLabel="Claims.docx"
        kind="docx"
        version={VERSION}
        loadVersion={async () => before}
        loadCurrent={async () => withoutParagraphIds(editedClaims())}
        onClose={() => undefined}
      />
    );

    await screen.findByText(`${1 + wordCount(removedText)} words removed`);
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual([
      removedText,
      'wireless',
    ]);
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([
      'wired',
      ADDED_CLAIM,
    ]);
    expect(outline()).toEqual([
      '3 paragraphs · no change',
      'Removed paragraph',
      '2 paragraphs · no change',
      '2 paragraphs · no change',
      'Added paragraph',
      '12 paragraphs · no change',
    ]);
  });

  it('shows a claim that a new claim replaced as removed and added, not as an edit', async () => {
    const clean = acceptDocxChanges(CLAIMS, 'all');
    if (!clean.ok) throw new Error(JSON.stringify(clean.refusals));
    const gone = paragraphStarting(clean.docx, REMOVED_CLAIM);
    const xml = documentXml(clean.docx);
    const replaced = withDocumentXml(
      clean.docx,
      xml.slice(0, gone.span.start) +
        `<w:p w14:paraId="0B0000AA"><w:r><w:t>${ADDED_CLAIM}</w:t></w:r></w:p>` +
        xml.slice(gone.span.end)
    );
    render(
      <HistoryCompareView
        documentLabel="Claims.docx"
        kind="docx"
        version={VERSION}
        loadVersion={async () => clean.docx}
        loadCurrent={async () => replaced}
        onClose={() => undefined}
      />
    );

    await screen.findByText(`${wordCount(ADDED_CLAIM)} words added since then`);
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual([
      gone.baseText,
    ]);
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([ADDED_CLAIM]);
    expect(outline()).toEqual([
      '3 paragraphs · no change',
      'Removed paragraph',
      'Added paragraph',
      '17 paragraphs · no change',
    ]);
    // Neither version holds a tracked change: the compare needs no word about them.
    expect(screen.queryByText(/Tracked changes count as accepted/)).not.toBeInTheDocument();
  });

  it('says that the text is the same when only the tracked changes were accepted', async () => {
    const accepted = acceptDocxChanges(CLAIMS, 'all');
    if (!accepted.ok) throw new Error(JSON.stringify(accepted.refusals));
    render(
      <HistoryCompareView
        documentLabel="Claims.docx"
        kind="docx"
        version={VERSION}
        loadVersion={async () => CLAIMS}
        loadCurrent={async () => accepted.docx}
        onClose={() => undefined}
      />
    );
    expect(await screen.findByText('The text is the same as now.')).toBeInTheDocument();
    expect(outline()).toEqual(['21 paragraphs · no change']);
    expect(
      screen.getByText('Tracked changes count as accepted, as in the compare of Word.')
    ).toBeInTheDocument();
  });

  it('says so in plain words when a version is not a Word file', async () => {
    render(
      <HistoryCompareView
        documentLabel="Claims.docx"
        kind="docx"
        version={VERSION}
        loadVersion={async () => encode('not a zip')}
        loadCurrent={async () => CLAIMS}
        onClose={() => undefined}
      />
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'One of the two versions cannot be read as a Word document.'
    );
  });

  it('renders the enhanced Darkline semantic PDF diff (text edits, moved block, graphics change) without calling the pdf.js fallback', async () => {
    const loadVersion = vi.fn(async () => new Uint8Array([1, 2, 3]));
    const loadCurrent = vi.fn(async () => new Uint8Array([4, 5, 6]));
    const diffResult: DarklineDiffResult = {
      available: true,
      schema: 'reader.diff/2',
      identical: false,
      pageCountBefore: 3,
      pageCountAfter: 3,
      pagesCompared: 3,
      pagesChanged: 2,
      addedWords: 7,
      removedWords: 3,
      movedBlocks: 1,
      graphicsChangedPages: [3],
      summary: {
        inserts: 1,
        deletes: 1,
        changes: 1,
        moves: 1,
        text: 4,
        pages: 0,
        graphics: 1,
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
          afterText: 'cured by UV radiation',
        },
        {
          kind: 'delete',
          on: 'text',
          page: 2,
          beforePage: 2,
          beforeText: 'optional catalyst',
        },
        {
          kind: 'move',
          on: 'text',
          page: 2,
          beforePage: 1,
          afterPage: 2,
          beforeText: 'Reference numeral 14 denotes the valve.',
          afterText: 'Reference numeral 14 denotes the valve.',
        },
        {
          kind: 'change',
          on: 'graphics',
          page: 3,
          beforePage: 3,
          afterPage: 3,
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
          addedWords: 7,
          removedWords: 3,
          movedBlocks: 1,
          graphicsChanged: false,
          summary: '+7w, -3w, 1 moved',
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
              afterText: 'cured by UV radiation',
            },
            {
              kind: 'delete',
              on: 'text',
              page: 2,
              beforePage: 2,
              beforeText: 'optional catalyst',
            },
            {
              kind: 'move',
              on: 'text',
              page: 2,
              beforePage: 1,
              afterPage: 2,
              beforeText: 'Reference numeral 14 denotes the valve.',
              afterText: 'Reference numeral 14 denotes the valve.',
            },
          ],
        },
        {
          page: 3,
          changed: true,
          addedWords: 0,
          removedWords: 0,
          movedBlocks: 0,
          graphicsChanged: true,
          summary: 'graphics changed',
          changes: [
            {
              kind: 'change',
              on: 'graphics',
              page: 3,
              beforePage: 3,
              afterPage: 3,
            },
          ],
        },
      ],
    };
    const diffPdfVersion = vi.fn(async () => diffResult);

    render(
      <HistoryCompareView
        documentLabel="Claims.pdf"
        documentPath="documents/Claims.pdf"
        kind="pdf"
        version={VERSION}
        loadVersion={loadVersion}
        loadCurrent={loadCurrent}
        diffPdfVersion={diffPdfVersion}
        onClose={() => undefined}
      />
    );

    expect(await screen.findByText('Darkline')).toBeInTheDocument();
    expect(diffPdfVersion).toHaveBeenCalledWith(VERSION.id, 'documents/Claims.pdf');
    expect(screen.getByText('2 of 3 pages changed')).toBeInTheDocument();
    expect(screen.getByText('+7 added')).toBeInTheDocument();
    expect(screen.getByText('-3 removed')).toBeInTheDocument();
    expect(screen.getByText('1 moved block')).toBeInTheDocument();
    expect(screen.getByText('1 graphics changed')).toBeInTheDocument();

    // Text insertions, deletions, and replacements.
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual([
      'photopolymer resin',
      'optional catalyst',
    ]);
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([
      'photocurable polymer resin',
      'cured by UV radiation',
    ]);

    // Moved block and cross-page move indicator.
    expect(screen.getByText('Moved')).toBeInTheDocument();
    expect(screen.getByText('Page 1 → Page 2')).toBeInTheDocument();
    expect(screen.getByText('Reference numeral 14 denotes the valve.')).toBeInTheDocument();

    // Graphics change badge on page 3.
    expect(screen.getByText('Drawing / visual change detected')).toBeInTheDocument();

    // Unchanged page 1 is collapsed by default and can be toggled on.
    expect(screen.queryByText('Page 1 · no change')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Show all pages (3)' }));
    expect(screen.getByText('Page 1 · no change')).toBeInTheDocument();

    // Neither raw byte loaders nor pdf.js fallback extractor should be called.
    expect(loadVersion).not.toHaveBeenCalled();
    expect(loadCurrent).not.toHaveBeenCalled();
    expect(pdfMocks.openPdf).not.toHaveBeenCalled();
  });

  it('silently falls back to the in-app pdf.js word diff when Darkline is not installed', async () => {
    const beforeToken = new Uint8Array([10, 20]);
    const currentToken = new Uint8Array([30, 40]);

    const fakePdfDoc = (pages: string[]) => ({
      numPages: pages.length,
      getPage: async (pageNumber: number) => ({
        getTextContent: async () => ({
          items: [
            {
              str: pages[pageNumber - 1],
              transform: [12, 0, 0, 12, 50, 750],
              width: 100,
              height: 12,
              hasEOL: true,
            },
          ],
        }),
      }),
    });

    pdfMocks.openPdf.mockImplementation(({ loadBytes }: { loadBytes: () => Promise<Uint8Array> }) => ({
      promise: loadBytes().then((bytes) =>
        bytes[0] === 10
          ? fakePdfDoc(['Cover sheet unchanged', 'A photopolymer resin layer'])
          : fakePdfDoc(['Cover sheet unchanged', 'A photocurable polymer resin layer'])
      ),
      cancel: vi.fn(),
    }));

    const diffPdfVersion = vi.fn(
      async (): Promise<DarklineDiffResult> => ({
        available: false,
        fallbackReason: 'not-installed',
      })
    );

    render(
      <HistoryCompareView
        documentLabel="Claims.pdf"
        documentPath="Claims.pdf"
        kind="pdf"
        version={VERSION}
        loadVersion={async () => beforeToken}
        loadCurrent={async () => currentToken}
        diffPdfVersion={diffPdfVersion}
        onClose={() => undefined}
      />
    );

    expect(await screen.findByText('2 words added since then')).toBeInTheDocument();
    expect(screen.getByText('1 word removed')).toBeInTheDocument();
    expect(screen.getByText('Page 1 · no change')).toBeInTheDocument();
    expect(screen.getByText('Page 2')).toBeInTheDocument();
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual([
      'photopolymer',
    ]);
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([
      'photocurable polymer',
    ]);

    // Zero error UI and no Darkline badge shown on fallback.
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.queryByText('Darkline')).not.toBeInTheDocument();
    expect(pdfMocks.openPdf).toHaveBeenCalledTimes(2);
  });

  it('shows a clean identical state when Darkline reports identical PDFs', async () => {
    const loadVersion = vi.fn(async () => new Uint8Array([1]));
    const loadCurrent = vi.fn(async () => new Uint8Array([1]));
    const diffPdfVersion = vi.fn(
      async (): Promise<DarklineDiffResult> => ({
        available: true,
        schema: 'reader.diff/2',
        identical: true,
        pageCountBefore: 2,
        pageCountAfter: 2,
        pagesCompared: 2,
        pagesChanged: 0,
        addedWords: 0,
        removedWords: 0,
        movedBlocks: 0,
        graphicsChangedPages: [],
        summary: {
          inserts: 0,
          deletes: 0,
          changes: 0,
          moves: 0,
          text: 0,
          pages: 0,
          graphics: 0,
          forms: 0,
          annotations: 0,
        },
        changes: [],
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
            changed: false,
            addedWords: 0,
            removedWords: 0,
            movedBlocks: 0,
            graphicsChanged: false,
            changes: [],
          },
        ],
      })
    );

    render(
      <HistoryCompareView
        documentLabel="Claims.pdf"
        documentPath="Claims.pdf"
        kind="pdf"
        version={VERSION}
        loadVersion={loadVersion}
        loadCurrent={loadCurrent}
        diffPdfVersion={diffPdfVersion}
        onClose={() => undefined}
      />
    );

    expect(await screen.findByText('Identical')).toBeInTheDocument();
    expect(screen.getByText('Darkline')).toBeInTheDocument();
    expect(screen.getByText('2 pages compared')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(loadVersion).not.toHaveBeenCalled();
    expect(loadCurrent).not.toHaveBeenCalled();
    expect(pdfMocks.openPdf).not.toHaveBeenCalled();
  });
});
