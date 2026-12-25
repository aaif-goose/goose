import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  type BasisItem,
  acceptDocxChanges,
  buildRedlineModel,
  proposeDocxChanges,
  readDocxParagraphs,
} from '@patbeam/craft';
import { docxRedlineOf } from '../../matter/docxReview';
import type { HistoryVersion } from '../../history/historyTypes';
import type { MatterBasis, MatterBasisChoice, MatterElectronAPI } from '../../matter/types';
import { ReviewPane } from '../docx/ReviewPane';
import { FilesMenu } from '../files';
import { IntlTestWrapper } from '../../i18n/test-utils';
import { askAgentAboutBasis } from './askAgent';
import { BasisList, sheetRanges } from './BasisList';
import { BasisContext, type BasisContextValue } from './basisContext';
import { sha256Of } from './basisSource';
import { useMatterBasis } from './useMatterBasis';

const here = path.dirname(fileURLToPath(import.meta.url));
const ORIGINAL = new Uint8Array(
  fs.readFileSync(
    path.resolve(here, '../../../../../packages/patbeam-craft/fixtures/claims-with-comments.docx')
  )
);

function acceptAll(docx: Uint8Array): Uint8Array {
  const ids = buildRedlineModel(docx).changes.flatMap((change) => change.revisionIds);
  const accepted = acceptDocxChanges(docx, ids, { removeAttachedComments: true });
  if (!accepted.ok) throw new Error(JSON.stringify(accepted.refusals));
  return accepted.docx;
}

/** No claim has "wired". */
const FILED = acceptAll(ORIGINAL);

function stage(
  edits: { start: string; targetText: string; newText: string; kind: 'insert' | 'replace' }[]
): Uint8Array {
  const paragraphs = readDocxParagraphs(ORIGINAL);
  const staged = proposeDocxChanges(
    ORIGINAL,
    edits.map(({ start, ...operation }) => {
      const found = paragraphs.find((paragraph) => paragraph.baseText.startsWith(start));
      if (!found) throw new Error(`No paragraph starts with "${start}"`);
      return { paraId: found.paraId, baseTextHash: found.baseTextHash, operations: [operation] };
    }),
    'Claude',
    '2026-12-20T10:00:00Z'
  );
  if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
  return staged.docx;
}

const CLAIMS = stage([
  {
    kind: 'insert',
    start: 'a temperature sensor',
    targetText: 'a temperature sensor (18)',
    newText: ' arranged in the housing (12)',
  },
  {
    kind: 'replace',
    start: 'a wireless transmitter',
    targetText: 'wireless',
    newText: 'wired',
  },
]);

const SOURCE_PATH = 'filed/application.docx';
const CLAIMS_PATH = 'claims.docx';

async function makeBasis(changes: Partial<BasisContextValue> = {}): Promise<BasisContextValue> {
  return {
    source: {
      document: SOURCE_PATH,
      sha256: await sha256Of(FILED),
      markedAt: '2026-12-20T10:00:00Z',
    },
    sourceName: 'application.docx',
    sourceRevision: 1,
    choices: [],
    files: { loadBytes: async () => FILED } as unknown as BasisContextValue['files'],
    candidate: null,
    choosing: null,
    refresh: vi.fn(),
    markSource: vi.fn(),
    chooseFile: vi.fn(),
    showPlace: vi.fn(),
    startChoosing: vi.fn(),
    cancelChoosing: vi.fn(),
    chooseQuote: vi.fn(),
    removeChoice: vi.fn(),
    makeTable: vi.fn(async () => true),
    askAgent: vi.fn(),
    ...changes,
  };
}

const loadRedline = async () => docxRedlineOf(buildRedlineModel(CLAIMS));
const resolve = vi.fn();

function pane(basis: BasisContextValue | null, documentPath = CLAIMS_PATH, load = loadRedline) {
  return (
    <BasisContext.Provider value={basis}>
      <div data-pane-path={SOURCE_PATH}>
        <p>The strain gauge has a cable.</p>
      </div>
      <ReviewPane
        title="Claims.docx"
        documentPath={documentPath}
        loadRedline={load}
        onAccept={resolve}
        onReject={resolve}
      />
    </BasisContext.Provider>
  );
}

async function openList(): Promise<HTMLElement> {
  fireEvent.click(await screen.findByRole('button', { name: 'Basis' }));
  return screen.findByRole('complementary', { name: 'Basis' });
}

const rowsOf = (list: HTMLElement) => within(list).getAllByRole('listitem');

afterEach(() => {
  vi.clearAllMocks();
  document.getSelection()?.removeAllRanges();
});

describe('a Word file with no tracked changes', () => {
  const ACCEPTED = acceptAll(CLAIMS);
  const version = (id: string, kind: HistoryVersion['kind']): HistoryVersion => ({
    id,
    kind,
    label: `Version ${id}`,
    timestamp: Date.UTC(2026, 11, 20, 10),
    actor: 'person',
    sizeBytes: 1,
  });
  const FILES: Record<string, Uint8Array> = {
    now: ACCEPTED,
    open: CLAIMS,
    filed: CLAIMS,
    first: FILED,
  };
  const loadAccepted = async () => docxRedlineOf(buildRedlineModel(ACCEPTED));

  async function openAccepted(versions: HistoryVersion[], listFileHistory = async () => versions) {
    const basis = await makeBasis({
      files: {
        loadBytes: async (file: string) => (file === SOURCE_PATH ? FILED : ACCEPTED),
      } as unknown as BasisContextValue['files'],
      history: {
        listFileHistory,
        readFileVersion: async (id) => {
          if (!FILES[id]) throw new Error('gone');
          return FILES[id];
        },
      },
    });
    render(pane(basis, CLAIMS_PATH, loadAccepted), { wrapper: IntlTestWrapper });
    return openList();
  }
  const choose = async (list: HTMLElement, id: string) =>
    fireEvent.change(await within(list).findByLabelText('Compare with'), { target: { value: id } });

  it('checks the changes since the version that the person chooses', async () => {
    const list = await openAccepted([version('now', 'saved'), version('first', 'saved')]);
    expect(await within(list).findByText(/Choose the version from before/)).toBeInTheDocument();
    expect(within(list).queryByText('Checking…')).toBeNull();
    expect(within(list).queryAllByRole('listitem')).toEqual([]);

    await choose(list, 'first');
    await waitFor(() => expect(rowsOf(list).length).toBeGreaterThan(0));
    const marks = [...document.querySelectorAll('mark')].map((mark) => mark.textContent?.trim());
    expect(marks).toContain('arranged in the housing');
    expect(marks).toContain('wired');
    expect(screen.getByText(/changes since the version$/)).toBeInTheDocument();

    await choose(list, 'now');
    expect(await within(list).findByText('The text is the same as in this version.')).toBeVisible();
    expect(within(list).queryAllByRole('listitem')).toEqual([]);

    fireEvent.click(screen.getByRole('button', { name: 'Basis' }));
    expect(screen.getByText('No staged changes')).toBeInTheDocument();
    expect(document.querySelector('mark')).toBeNull();
  });

  it('counts the open tracked changes of a version as amendments, unless it was filed', async () => {
    const list = await openAccepted([version('open', 'saved'), version('filed', 'filing-pair')]);
    await choose(list, 'open');
    expect(await within(list).findByText(/They count as amendments here/)).toBeInTheDocument();
    await waitFor(() => expect(rowsOf(list).length).toBeGreaterThan(0));

    await choose(list, 'filed');
    expect(await within(list).findByText(/count as accepted/)).toBeInTheDocument();
    expect(within(list).getByText('The text is the same as in this version.')).toBeInTheDocument();
  });

  it('names the version in the notes of the basis table', async () => {
    const list = await openAccepted([version('first', 'saved')]);
    await choose(list, 'first');
    fireEvent.click(await within(list).findByRole('button', { name: 'Make basis table' }));
    expect(
      await screen.findByText(/changes since the version “Version first” of 20 December 2026/)
    ).toBeInTheDocument();
  });

  it('does not say that there is no version when the history cannot be read', async () => {
    const versions = [version('first', 'saved')];
    const listFileHistory = vi
      .fn(async () => versions)
      .mockRejectedValueOnce(new Error('history is locked'));
    const list = await openAccepted(versions, listFileHistory);
    expect(await within(list).findByRole('alert')).toHaveTextContent('could not read the history');
    expect(within(list).queryByText(/no earlier version/)).toBeNull();

    fireEvent.click(within(list).getByRole('button', { name: 'Try again' }));
    expect(await within(list).findByLabelText('Compare with')).toBeInTheDocument();
  });

  it('says when there is no version, and when a version cannot be read', async () => {
    const list = await openAccepted([version('lost', 'saved')]);
    await choose(list, 'lost');
    expect(await within(list).findByRole('alert')).toHaveTextContent('cannot be compared');
    cleanup();
    expect(
      await within(await openAccepted([])).findByText(/has no earlier version of it/)
    ).toBeInTheDocument();
  });
});

describe('the "Basis" list of the review pane', () => {
  it('gives each addition its result, in the list and in the text', async () => {
    const basis = await makeBasis();
    render(pane(basis));
    const list = await openList();
    await waitFor(() => expect(rowsOf(list)).toHaveLength(3));

    expect(basis.refresh).toHaveBeenCalledTimes(1);
    expect(within(list).getByText('3 additions, 2 deletions')).toBeInTheDocument();
    const [housing, wired, configured] = rowsOf(list);
    // The application has these words for the strain gauge, not for the temperature sensor.
    expect(housing).toHaveTextContent('Part of the phrase found: “arranged in the housing”');
    expect(configured).toHaveTextContent('Same words');
    expect(wired).toHaveTextContent('No exact words found');
    expect(wired).toHaveTextContent('Replaces: wireless');

    const marks = [...document.querySelectorAll('mark')];
    expect(marks.map((mark) => mark.textContent?.trim())).toEqual([
      'arranged in the housing',
      'wired',
      'configured',
    ]);
    expect(marks[0].className).toContain('decoration-dashed');
    expect(marks[1].className).toContain('decoration-dotted');
    expect(marks[2].className).toContain('decoration-solid');
  });

  it('hides the accept and reject buttons while it is open, and brings them back', async () => {
    render(pane(await makeBasis()));
    expect(await screen.findAllByRole('button', { name: /^Accept the change/ })).toHaveLength(3);
    await openList();
    expect(screen.queryAllByRole('button', { name: /^(Accept|Reject)/ })).toEqual([]);
    fireEvent.click(screen.getByRole('button', { name: 'Basis' }));
    expect(screen.getAllByRole('button', { name: /^Accept the change/ })).toHaveLength(3);
    expect(document.querySelector('mark')).toBeNull();
  });

  it('goes to the place from the list and from the text', async () => {
    const basis = await makeBasis();
    render(pane(basis));
    const list = await openList();
    await waitFor(() => expect(rowsOf(list)).toHaveLength(3));

    fireEvent.click(within(rowsOf(list)[0]).getAllByRole('button')[0]);
    expect(basis.showPlace).toHaveBeenCalledTimes(1);
    expect(vi.mocked(basis.showPlace).mock.calls[0][0].quote).toBe('arranged in the housing');

    fireEvent.click(document.querySelectorAll('mark')[2]);
    expect(basis.showPlace).toHaveBeenCalledTimes(2);
    expect(within(rowsOf(list)[2]).getAllByRole('button')[0]).toHaveAttribute(
      'aria-current',
      'true'
    );

    fireEvent.click(document.querySelectorAll('mark')[1]);
    expect(basis.showPlace).toHaveBeenCalledTimes(2);
  });

  it('keeps a row that the person selects at the moment the rows appear', async () => {
    render(pane(await makeBasis()));
    const list = await openList();
    let clicked = false;
    const clickWhenShown = () => {
      if (clicked || list.querySelectorAll('[data-basis-row]').length !== 3) return;
      clicked = true;
      fireEvent.click(within(rowsOf(list)[1]).getAllByRole('button')[0]);
    };
    const observer = new MutationObserver(clickWhenShown);
    observer.observe(document.body, { childList: true, subtree: true });
    clickWhenShown();
    await waitFor(() => expect(clicked).toBe(true));
    observer.disconnect();

    expect(within(rowsOf(list)[1]).getAllByRole('button')[0]).toHaveAttribute(
      'aria-current',
      'true'
    );
  });

  it('lets the person choose a passage, and shows the choice as theirs', async () => {
    const basis = await makeBasis();
    const { rerender } = render(pane(basis));
    const list = await openList();
    await waitFor(() => expect(rowsOf(list)).toHaveLength(3));

    fireEvent.click(within(rowsOf(list)[1]).getAllByRole('button')[0]);
    fireEvent.click(within(rowsOf(list)[1]).getByRole('button', { name: 'Choose a passage' }));
    const choosing = vi.mocked(basis.startChoosing).mock.calls[0][0];
    expect(choosing.document).toBe(CLAIMS_PATH);

    rerender(pane({ ...basis, choosing }));
    const use = within(rowsOf(list)[1]).getByRole('button', { name: 'Use as basis' });
    expect(use).toBeDisabled();
    const words = screen.getByText('The strain gauge has a cable.');
    act(() => {
      document.getSelection()?.selectAllChildren(words);
      document.dispatchEvent(new Event('selectionchange'));
    });
    expect(use).toBeEnabled();
    fireEvent.click(use);
    expect(basis.chooseQuote).toHaveBeenCalledWith('The strain gauge has a cable.');

    const choice: MatterBasisChoice = {
      ...choosing,
      sha256: basis.source?.sha256 ?? '',
      quote: 'coupled to the controller (16)',
      chosenAt: '2026-12-20T10:00:00Z',
    };
    rerender(pane({ ...basis, choices: [choice] }));
    await waitFor(() => expect(rowsOf(list)[1]).toHaveTextContent('Chosen by you'));
    fireEvent.click(within(rowsOf(list)[1]).getByRole('button', { name: 'Remove' }));
    expect(basis.removeChoice).toHaveBeenCalledWith(choosing);
  });

  it('shows each chosen passage in the row, in the table and in the message', async () => {
    const basis = await makeBasis({ makeTable: vi.fn(async () => false) });
    const { rerender } = render(<IntlTestWrapper>{pane(basis)}</IntlTestWrapper>);
    const list = await openList();
    await waitFor(() => expect(rowsOf(list)).toHaveLength(3));
    fireEvent.click(within(rowsOf(list)[1]).getAllByRole('button')[0]);
    fireEvent.click(within(rowsOf(list)[1]).getByRole('button', { name: 'Choose a passage' }));
    const choice: MatterBasisChoice = {
      ...vi.mocked(basis.startChoosing).mock.calls[0][0],
      sha256: basis.source?.sha256 ?? '',
      quote: 'arranged in the housing',
      more: [{ quote: 'coupled to the controller (16)' }],
      chosenAt: '2026-12-25T10:00:00Z',
    };
    rerender(<IntlTestWrapper>{pane({ ...basis, choices: [choice] })}</IntlTestWrapper>);
    await waitFor(() => expect(rowsOf(list)[1]).toHaveTextContent('Chosen by you'));
    expect(
      within(rowsOf(list)[1]).getAllByRole('button', { name: /of the Word file/ })
    ).toHaveLength(2);

    fireEvent.click(within(rowsOf(list)[1]).getByRole('button', { name: 'Ask the agent' }));
    const [document, item] = vi.mocked(basis.askAgent).mock.calls[0];
    expect(askAgentAboutBasis(document, SOURCE_PATH, item).quote).toMatch(
      /I chose these passages as basis\. Places: .+; .+\./
    );

    fireEvent.click(within(list).getByRole('button', { name: 'Make basis table' }));
    const row = within(await screen.findByRole('dialog', { name: 'Basis table' })).getAllByRole(
      'row'
    )[2];
    expect(row).toHaveTextContent(/“arranged in the housing”.*“coupled to the controller/);
  });

  it('shows the table first, and makes the Word file only on request', async () => {
    const basis = await makeBasis({ makeTable: vi.fn(async () => false) });
    render(<IntlTestWrapper>{pane(basis)}</IntlTestWrapper>);
    const list = await openList();
    fireEvent.click(await within(list).findByRole('button', { name: 'Make basis table' }));
    const dialog = await screen.findByRole('dialog', { name: 'Basis table' });
    expect(within(dialog).getAllByRole('row')).toHaveLength(4);
    expect(within(dialog).getAllByText('Basis to be added')).toHaveLength(2);
    expect(within(dialog).getByText('2 rows have no basis yet.')).toBeInTheDocument();
    expect(basis.makeTable).not.toHaveBeenCalled();

    const make = () =>
      act(async () => {
        fireEvent.click(within(dialog).getByRole('button', { name: 'Make Word file' }));
      });
    await make();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    vi.mocked(basis.makeTable).mockResolvedValue(true);
    await make();
    expect(vi.mocked(basis.makeTable).mock.calls[1][0]).toBe(CLAIMS_PATH);
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  });

  it('gives the row to the agent with the words and the finding', async () => {
    const basis = await makeBasis();
    render(pane(basis));
    const list = await openList();
    await waitFor(() => expect(rowsOf(list)).toHaveLength(3));
    expect(within(list).queryByRole('button', { name: 'Ask the agent' })).toBeNull();
    fireEvent.click(within(rowsOf(list)[1]).getAllByRole('button')[0]);
    fireEvent.click(within(list).getByRole('button', { name: 'Ask the agent' }));
    const [document, item] = vi.mocked(basis.askAgent).mock.calls[0];
    const { quote, text } = askAgentAboutBasis(document, SOURCE_PATH, item);
    expect(quote.split('\n').slice(-4)).toEqual([
      'Amendment: wired',
      'Replaces: wireless',
      'The application as filed does not have these exact words.',
      '— Basis check of claims.docx against filed/application.docx',
    ]);
    expect(text).toContain('added matter');
  });

  it('shows the parts of a long addition, and the number of a deleted claim', async () => {
    const row = { paraId: 'p', changeIds: ['1'], authors: ['Mara Keller'] };
    const place = (sheet: number, quote: string) => ({ parts: [{ sheet, quote }], fromOcr: false });
    const items: BasisItem[] = [
      {
        ...row,
        claim: 1,
        result: 'different-context',
        text: 'layer is formed on the body for facing an electrode',
        key: 'k',
        range: { start: 0, end: 51 },
        replaces: [],
        phrase: '',
        before: '',
        after: '',
        parts: [
          { text: 'layer is formed on the body', place: place(7, 'layer is formed on the body') },
          { text: 'for', place: place(2, 'for') },
        ],
      },
      {
        ...row,
        claim: 2,
        isClaimDeleted: true,
        result: 'deletion',
        text: '2. The layer of claim 1.',
      },
    ];
    const basis = await makeBasis();
    render(
      <BasisList
        basis={basis}
        documentPath={CLAIMS_PATH}
        state={{
          status: 'done',
          result: {
            ok: true,
            items,
            uncompared: ['(26)', '(10)', '(26)'].map((text) => ({
              paraId: 'p',
              changeIds: ['3'],
              text,
            })),
            renumbering: { claims: [{ from: 3, to: 2 }], references: 1, changeIds: ['4'] },
            unreadSheets: [],
            hasOcrText: false,
            language: 'en',
          },
        }}
        ocr="idle"
        currentIndex={null}
        onSelect={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );
    const list = screen.getByRole('complementary', { name: 'Basis' });
    expect(list).toHaveTextContent(
      'Claims renumbered: 3 to 2. 1 reference follows the new numbers.'
    );
    expect(list).toHaveTextContent('Not compared, no words: “(26)” “(10)”');
    const rows = rowsOf(list);
    expect(rows[0]).toHaveTextContent('Parts found, but not together');
    fireEvent.click(
      within(rows[0]).getByRole('button', {
        name: '“layer is formed on the body”: sheet 7 of the PDF',
      })
    );
    expect(basis.showPlace).toHaveBeenCalledWith({
      sheet: 7,
      quote: 'layer is formed on the body',
    });
    expect(rows[1]).toHaveTextContent('Claim 2 (deleted)');
    expect(rows[1]).not.toHaveTextContent('Check by hand');

    fireEvent.click(screen.getByRole('button', { name: 'Make basis table' }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('Claim deleted')).toBeInTheDocument();
    expect(within(dialog).getAllByText('Basis to be added')).toHaveLength(1);

    const quotes = items.map((item) => askAgentAboutBasis(CLAIMS_PATH, SOURCE_PATH, item).quote);
    expect(quotes[0]).toContain(
      'only in parts: “layer is formed on the body”, sheet 7 of the PDF; “for”, sheet 2 of the PDF.'
    );
    expect(quotes[1]).toContain('Claim 2 (deleted): 2. The layer of claim 1.');
  });

  it('asks for the application when no file is marked', async () => {
    const basis = await makeBasis({
      source: null,
      candidate: { path: 'filed/a.pdf', name: 'a.pdf' },
    });
    render(pane(basis));
    const list = await openList();
    fireEvent.click(await within(list).findByRole('button', { name: 'Mark a.pdf as filed' }));
    expect(basis.markSource).toHaveBeenCalledWith('filed/a.pdf');
  });

  it('stops when the marked file changed, and shows no result', async () => {
    const basis = await makeBasis();
    render(pane({ ...basis, source: { ...basis.source!, sha256: '0'.repeat(64) } }));
    const list = await openList();
    expect(await within(list).findByText(/changed after you marked it as filed/)).toBeVisible();
    expect(within(list).queryAllByRole('listitem')).toEqual([]);
    expect(document.querySelector('mark')).toBeNull();
  });

  it('has no "Basis" button on the application itself or outside a matter', async () => {
    const { unmount } = render(pane(await makeBasis(), SOURCE_PATH));
    await screen.findByText('3 changes · 2 staged');
    expect(screen.queryByRole('button', { name: 'Basis' })).toBeNull();
    unmount();
    render(pane(null));
    await screen.findByText('3 changes · 2 staged');
    expect(screen.queryByRole('button', { name: 'Basis' })).toBeNull();
  });
});

describe('useMatterBasis', () => {
  it('never shows the mark of the matter that was open before', async () => {
    const answers = new Map<string, (basis: MatterBasis) => void>();
    let folder = '/a';
    const api = {
      readBasis: () => new Promise<MatterBasis>((done) => answers.set(folder, done)),
    } as unknown as MatterElectronAPI;
    const { result, rerender } = renderHook(({ path }) => useMatterBasis(path, api, vi.fn()), {
      initialProps: { path: '/a' },
    });
    const marked = (document: string): MatterBasis => ({
      source: { document, sha256: '0'.repeat(64), markedAt: '2026-12-20T10:00:00Z' },
      choices: [],
    });
    folder = '/b';
    rerender({ path: '/b' });
    await act(async () => answers.get('/b')?.({ source: null, choices: [] }));
    await act(async () => answers.get('/a')?.(marked('a.pdf')));
    expect(result.current.source).toBeNull();
  });

  it('reports a mark that was not saved', async () => {
    const onError = vi.fn();
    const api = {
      readBasis: async () => ({ source: null, choices: [] }),
      markBasisSource: async () => {
        throw new Error('The disk is full.');
      },
    } as unknown as MatterElectronAPI;
    const { result } = renderHook(() => useMatterBasis('/a', api, onError));
    await act(() => result.current.markSource('a.pdf'));
    expect(onError).toHaveBeenCalledWith('The disk is full.');
    expect(result.current.source).toBeNull();
  });
});

describe('"Mark as filed" in the files menu', () => {
  it('marks a PDF or Word file, shows the mark, and takes it away', () => {
    const onMarkAsFiled = vi.fn();
    const file = (path: string, kind: 'pdf' | 'markdown') => ({
      path,
      name: path,
      folder: '',
      kind,
      inJob: true,
    });
    const menu = (filedPath?: string) => (
      <FilesMenu
        open
        onOpenChange={vi.fn()}
        files={[file('a.pdf', 'pdf'), file('notes.md', 'markdown')]}
        onOpen={vi.fn()}
        onOpenBeside={vi.fn()}
        onAddToJob={vi.fn()}
        onRemoveFromJob={vi.fn()}
        filedPath={filedPath}
        onMarkAsFiled={onMarkAsFiled}
      />
    );
    const { rerender } = render(menu());
    expect(screen.queryByRole('button', { name: 'Mark as filed: notes.md' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Mark as filed: a.pdf' }));
    expect(onMarkAsFiled).toHaveBeenLastCalledWith('a.pdf');

    rerender(menu('a.pdf'));
    expect(screen.getByText('As filed')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Remove the mark “as filed”: a.pdf' }));
    expect(onMarkAsFiled).toHaveBeenLastCalledWith(null);
  });
});

it('writes the sheets of a PDF as ranges', () => {
  expect(sheetRanges([12, 13, 14, 20])).toBe('12 to 14, 20');
});
