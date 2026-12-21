import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  acceptDocxChanges,
  buildRedlineModel,
  proposeDocxChanges,
  readDocxParagraphs,
  rejectDocxChanges,
  type RedlineChange,
} from '@patbeam/craft';
import { docxRedlineOf } from '../../matter/docxReview';
import type { DocxRedline, DocxReviewOutcome } from '../../matter/types';
import { ReviewPane } from './ReviewPane';

const here = path.dirname(fileURLToPath(import.meta.url));
/** Real claims with numbering, a table, a tracked change of the attorney and her comment. */
const CLAIMS = new Uint8Array(
  fs.readFileSync(
    path.resolve(here, '../../../../../packages/patbeam-craft/fixtures/claims-with-comments.docx')
  )
);

function stage(
  docx: Uint8Array,
  author: string,
  changes: Array<{
    paragraph: string;
    operation: Parameters<typeof proposeDocxChanges>[1][number]['operations'][number];
  }>
): Uint8Array {
  const paragraphs = readDocxParagraphs(docx);
  const staged = proposeDocxChanges(
    docx,
    changes.map(({ paragraph, operation }) => {
      const found = paragraphs.find((candidate) => candidate.baseText.startsWith(paragraph));
      if (!found) throw new Error(`The fixture has no paragraph "${paragraph}"`);
      return { paraId: found.paraId, baseTextHash: found.baseTextHash, operations: [operation] };
    }),
    author,
    '2026-12-20T10:00:00Z'
  );
  if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
  return staged.docx;
}

/** The claims after the agent staged a deletion, an insertion and a replacement. */
const STAGED = stage(CLAIMS, 'Claude', [
  {
    paragraph: 'The sensor assembly (10) according to claim 1, wherein the housing',
    operation: {
      kind: 'delete',
      targetText: 'The alloy resists corrosion.',
      comment: 'No basis as filed.',
    },
  },
  {
    paragraph: 'a temperature sensor',
    operation: {
      kind: 'insert',
      targetText: 'a temperature sensor (18)',
      newText: ' arranged in the housing (12)',
    },
  },
  {
    paragraph: 'a wireless transmitter',
    operation: {
      kind: 'replace',
      targetText: 'wireless',
      newText: 'wired',
      comment: 'D1 shows a wireless link.',
    },
  },
]);

/**
 * The Word file behind the pane, as the main process serves it: the real engine reads, accepts
 * and rejects, in memory.
 */
function makeDocument(initial: Uint8Array) {
  let bytes = initial;
  const redline = (): DocxRedline => docxRedlineOf(buildRedlineModel(bytes));
  const resolve =
    (engine: typeof acceptDocxChanges) =>
    async (revisionIds: string[]): Promise<DocxReviewOutcome> => {
      const result = engine(bytes, revisionIds, { removeAttachedComments: true });
      if (!result.ok) return { ok: false, message: result.refusals[0].message };
      bytes = result.docx;
      return { ok: true, resolvedCount: result.resolved.length, redline: redline() };
    };
  return {
    loadRedline: vi.fn(async () => redline()),
    onAccept: vi.fn(resolve(acceptDocxChanges)),
    onReject: vi.fn(resolve(rejectDocxChanges)),
    changes: () => redline().model.changes,
    /** Another program wrote the file. */
    overwrite: (next: Uint8Array) => {
      bytes = next;
    },
    bytes: () => bytes,
  };
}

function changeWith(changes: readonly RedlineChange[], text: string): RedlineChange {
  const found = changes.find(
    (change) => change.insertedText.includes(text) || change.deletedText.includes(text)
  );
  if (!found) throw new Error(`No change holds "${text}"`);
  return found;
}

const texts = (role: 'insertion' | 'deletion') =>
  screen.queryAllByRole(role).map((node) => node.textContent);

afterEach(() => {
  vi.restoreAllMocks();
});

describe('ReviewPane', () => {
  it('shows each tracked change at its place, with its author and its reason', async () => {
    const document = makeDocument(STAGED);
    render(
      <ReviewPane
        title="Claims.docx"
        loadRedline={document.loadRedline}
        onAccept={document.onAccept}
        onReject={document.onReject}
      />
    );

    expect(await screen.findByText('4 changes · 3 staged')).toBeInTheDocument();
    expect(texts('deletion')).toEqual(['The alloy resists corrosion.', 'wireless', 'programmed']);
    expect(texts('insertion')).toEqual([' arranged in the housing (12)', 'wired', 'configured']);

    expect(screen.getAllByTitle('Change of Claude')).toHaveLength(3);
    expect(screen.getAllByTitle('Change of Mara Keller')).toHaveLength(1);
    expect(screen.getAllByRole('note').map((note) => note.textContent)).toEqual([
      'Mara Keller Is "wind power plant" the better term here?',
      'Claude No basis as filed.',
      'Claude D1 shows a wireless link.',
    ]);

    // One pair of buttons for each change: the replacement is one change, not two.
    expect(screen.getAllByRole('button', { name: /^Accept the change of/ })).toHaveLength(4);
    expect(screen.getAllByRole('button', { name: /^Reject the change of/ })).toHaveLength(4);

    // The text around the changes: a numbered claim, a table with a merged cell, and the
    // paragraphs that only Word can change.
    const sheet = screen.getByRole('article');
    expect(sheet).toHaveTextContent('1.A sensor assembly (10) for a wind turbine');
    expect(within(sheet).getByRole('cell', { name: 'Reference signs' })).toHaveAttribute(
      'colspan',
      '2'
    );
    expect(
      within(sheet).getByRole('cell', { name: 'housing of the sensor assembly' })
    ).toBeVisible();
    expect(
      screen
        .getAllByTitle('This paragraph holds a Word field. Change it in Word.')
        .map((node) => node.tagName)
    ).toEqual(['P', 'P']);
    expect(document.onAccept).not.toHaveBeenCalled();
    expect(document.onReject).not.toHaveBeenCalled();
  });

  it('accepts and rejects one change with its exact ids, and shows the new text at once', async () => {
    const document = makeDocument(STAGED);
    const replacement = changeWith(document.changes(), 'wired');
    const insertion = changeWith(document.changes(), 'arranged in the housing');
    expect(replacement.revisionIds).toHaveLength(2);
    render(
      <ReviewPane
        title="Claims.docx"
        loadRedline={document.loadRedline}
        onAccept={document.onAccept}
        onReject={document.onReject}
      />
    );

    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Accept the change of Claude: “wireless” becomes “wired”',
      })
    );
    expect(await screen.findByText('3 changes · 2 staged')).toBeInTheDocument();
    expect(document.onAccept).toHaveBeenCalledTimes(1);
    expect(document.onAccept).toHaveBeenCalledWith(replacement.revisionIds);
    expect(texts('deletion')).toEqual(['The alloy resists corrosion.', 'programmed']);
    expect(texts('insertion')).toEqual([' arranged in the housing (12)', 'configured']);
    expect(screen.getByRole('article')).toHaveTextContent('a wired transmitter (20)');
    expect(screen.queryByText(/D1 shows a wireless link/)).not.toBeInTheDocument();

    fireEvent.click(
      screen.getByRole('button', {
        name: 'Reject the change of Claude: adds “arranged in the housing (12)”',
      })
    );
    expect(await screen.findByText('2 changes · 1 staged')).toBeInTheDocument();
    expect(document.onReject).toHaveBeenCalledTimes(1);
    expect(document.onReject).toHaveBeenCalledWith(insertion.revisionIds);
    expect(texts('insertion')).toEqual(['configured']);
    expect(screen.getByRole('article')).toHaveTextContent('a temperature sensor (18); and');
    expect(document.onAccept).toHaveBeenCalledTimes(1);

    // The result of each act came back with the act: the file was read once.
    expect(document.loadRedline).toHaveBeenCalledTimes(1);
  });

  it('asks once before it resolves all changes, then passes every id', async () => {
    const document = makeDocument(STAGED);
    const allIds = document.changes().flatMap((change) => change.revisionIds);
    render(
      <ReviewPane
        title="Claims.docx"
        loadRedline={document.loadRedline}
        onAccept={document.onAccept}
        onReject={document.onReject}
      />
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Accept all' }));
    expect(screen.getByText('Accept all 4 changes?')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(document.onAccept).not.toHaveBeenCalled();
    expect(texts('insertion')).toHaveLength(3);

    fireEvent.click(screen.getByRole('button', { name: 'Reject all' }));
    expect(screen.getByText('Reject all 4 changes?')).toBeInTheDocument();
    expect(document.onReject).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Yes, reject all' }));

    expect(await screen.findByText('No staged changes')).toBeInTheDocument();
    expect(document.onReject).toHaveBeenCalledTimes(1);
    expect([...document.onReject.mock.calls[0][0]].sort()).toEqual([...allIds].sort());
    expect(document.onAccept).not.toHaveBeenCalled();
    expect(texts('insertion')).toEqual([]);
    expect(texts('deletion')).toEqual([]);
    expect(screen.queryByRole('button', { name: /^(Accept|Reject)/ })).not.toBeInTheDocument();
    // Reject all gives the text from before every change.
    expect(readDocxParagraphs(document.bytes()).map((paragraph) => paragraph.baseText)).toContain(
      'a wireless transmitter (20) coupled to the controller (16).'
    );
  });

  it('says why an act was refused, and keeps the change for a new try', async () => {
    const document = makeDocument(STAGED);
    const refused = vi
      .fn<(ids: string[]) => Promise<DocxReviewOutcome>>()
      .mockResolvedValueOnce({
        ok: false,
        message: 'Close the document in Word, then accept or reject again.',
      })
      .mockRejectedValueOnce(new Error('EIO: the disk is gone'));
    render(
      <ReviewPane
        title="Claims.docx"
        loadRedline={document.loadRedline}
        onAccept={refused}
        onReject={document.onReject}
      />
    );
    const name = 'Accept the change of Claude: “wireless” becomes “wired”';

    fireEvent.click(await screen.findByRole('button', { name }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Close the document in Word, then accept or reject again.'
    );
    expect(texts('deletion')).toContain('wireless');
    await waitFor(() => expect(screen.getByRole('button', { name })).toBeEnabled());

    fireEvent.click(screen.getByRole('button', { name }));
    await waitFor(() =>
      expect(screen.getByRole('alert')).toHaveTextContent(
        'That did not work. The document shows as it is on disk now.'
      )
    );
    expect(screen.getByRole('alert')).not.toHaveTextContent('EIO');
    expect(screen.getByText('4 changes · 3 staged')).toBeInTheDocument();
  });

  it('follows the file on disk, and names an update only when the text changed', async () => {
    const document = makeDocument(STAGED);
    const props = {
      title: 'Claims.docx',
      loadRedline: document.loadRedline,
      onAccept: document.onAccept,
      onReject: document.onReject,
    };
    const { rerender } = render(<ReviewPane {...props} revisionKey={1} />);
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Accept the change of Claude: “wireless” becomes “wired”',
      })
    );
    await screen.findByText('3 changes · 2 staged');

    // The pane's own accept changed the file: the reload that follows brings the same text.
    rerender(<ReviewPane {...props} revisionKey={2} />);
    await waitFor(() => expect(document.loadRedline).toHaveBeenCalledTimes(2));
    await act(async () => {});
    expect(screen.getByRole('status')).toBeEmptyDOMElement();

    // The agent staged one more change.
    document.overwrite(
      stage(document.bytes(), 'PatBeam', [
        { paragraph: 'Claims', operation: { kind: 'insert', newText: ' as amended' } },
      ])
    );
    rerender(<ReviewPane {...props} revisionKey={3} />);
    expect(await screen.findByText('PatBeam staged 1 change')).toBeInTheDocument();
    expect(screen.getByText('4 changes · 3 staged')).toBeInTheDocument();
    expect(texts('insertion')).toContain(' as amended');

    // The attorney resolved her own change in Word and saved.
    const own = changeWith(document.changes(), 'configured');
    const inWord = acceptDocxChanges(document.bytes(), own.revisionIds);
    if (!inWord.ok) throw new Error('The fixture change could not be accepted');
    document.overwrite(inWord.docx);
    rerender(<ReviewPane {...props} revisionKey={4} />);
    expect(await screen.findByText('Updated from Word')).toBeInTheDocument();
    expect(screen.getByText('3 staged changes')).toBeInTheDocument();
  });

  it('goes from change to change, and keeps the place after an accept', async () => {
    const scrolled: string[] = [];
    Element.prototype.scrollIntoView = function (this: Element) {
      scrolled.push(this.textContent ?? '');
    };
    const document = makeDocument(STAGED);
    render(
      <ReviewPane
        title="Claims.docx"
        loadRedline={document.loadRedline}
        onAccept={document.onAccept}
        onReject={document.onReject}
      />
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Next change' }));
    expect(screen.getByText('1 of 4')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Next change' }));
    fireEvent.click(screen.getByRole('button', { name: 'Next change' }));
    expect(screen.getByText('3 of 4')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Previous change' }));
    expect(screen.getByText('2 of 4')).toBeInTheDocument();
    expect(scrolled).toEqual([
      'The alloy resists corrosion.',
      ' arranged in the housing (12)',
      'wirelesswired',
      ' arranged in the housing (12)',
    ]);

    fireEvent.click(
      screen.getByRole('button', {
        name: 'Accept the change of Claude: adds “arranged in the housing (12)”',
      })
    );
    expect(await screen.findByText('2 of 3')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Previous change' }));
    fireEvent.click(screen.getByRole('button', { name: 'Previous change' }));
    expect(screen.getByText('3 of 3')).toBeInTheDocument();
  });

  it('only shows the changes when it has no way to accept or reject', async () => {
    const document = makeDocument(STAGED);
    const openInWord = vi.fn();
    render(
      <ReviewPane
        title="Claims.docx"
        loadRedline={document.loadRedline}
        onOpenInWord={openInWord}
      />
    );

    expect(await screen.findByText('4 changes · 3 staged')).toBeInTheDocument();
    expect(texts('insertion')).toHaveLength(3);
    expect(screen.getAllByTitle('Change of Claude')).toHaveLength(3);
    expect(screen.queryByRole('button', { name: /Accept|Reject/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Open in Word' }));
    expect(openInWord).toHaveBeenCalledTimes(1);
  });

  it('says so when the document has no change, no text, or cannot be read', async () => {
    const clean = acceptDocxChanges(CLAIMS, 'all');
    if (!clean.ok) throw new Error('The fixture could not be cleaned');
    const first = render(
      <ReviewPane title="Claims.docx" loadRedline={makeDocument(clean.docx).loadRedline} />
    );
    expect(await screen.findByText('No staged changes')).toBeInTheDocument();
    expect(screen.getByRole('article')).toHaveTextContent(
      'A sensor assembly (10) for a wind turbine'
    );
    expect(screen.queryByRole('button', { name: /change/ })).not.toBeInTheDocument();
    first.unmount();

    const empty: DocxRedline = {
      model: { blocks: [], changes: [], comments: [] },
      pendingCount: 0,
      authorCounts: {},
    };
    const second = render(<ReviewPane title="Empty.docx" loadRedline={async () => empty} />);
    expect(await screen.findByText('This document has no text yet.')).toBeInTheDocument();
    second.unmount();

    const damaged = vi.fn(async (): Promise<DocxRedline> => {
      throw new Error('Not a zip file: it is too short.');
    });
    render(
      <ReviewPane title="Damaged.docx" loadRedline={damaged} onOpenInWord={() => undefined} />
    );
    expect(
      await screen.findByText('This document cannot show here', undefined, { timeout: 3000 })
    ).toBeInTheDocument();
    expect(
      screen.getByText(/Word can have it open and locked, or the file is damaged/)
    ).toHaveTextContent('Open it in Word to check it.');
    expect(screen.queryByText(/zip/)).not.toBeInTheDocument();
    // A file that an editor is saving gets one more try before the pane gives up.
    expect(damaged).toHaveBeenCalledTimes(2);
  });
});
