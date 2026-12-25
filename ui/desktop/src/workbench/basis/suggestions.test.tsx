import { useState } from 'react';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { buildRedlineModel } from '@patbeam/craft';
import { docxRedlineOf } from '../../matter/docxReview';
import type { MatterBasisAnswer, MatterBasisChoice } from '../../matter/types';
import { IntlTestWrapper } from '../../i18n/test-utils';
import { ReviewPane } from '../docx/ReviewPane';
import { BasisContext, type BasisContextValue } from './basisContext';
import { sha256Of } from './basisSource';
import { passagesOfPlaces } from './passagesOfPlaces';
import { CLAIMS, FILED, stage } from './testClaims';
import { useBasisAi } from './useBasisAi';

const server = vi.hoisted(() => ({
  ask: vi.fn(),
  service: { providerId: 'one', providerName: 'Service One', acp: false },
}));
vi.mock('../../acp/acpConnection', () => ({
  getAcpClient: async () => ({
    goose: {
      defaultsRead_unstable: async () => ({
        providerId: server.service.providerId,
        modelId: 'model-1',
      }),
      providersList_unstable: async () => ({
        entries: [{ ...server.service, configKeys: [], models: [] }],
      }),
      providersQuestionAsk_unstable: server.ask,
    },
  }),
}));

const CLAIMS_PATH = 'claims.docx';
const SOURCE_PATH = 'filed/application.docx';

/** The rows of the fixture: 1 "arranged in the housing", 2 "wired", 3 "configured" (same words). */
const COUPLED = {
  sheet: null,
  quote: 'coupled to the controller (16)',
  meaning: 'The part is coupled to the controller.',
  weak_point: 'It does not say how.',
};
const HOUSING = {
  sheet: null,
  quote: 'arranged in the housing',
  meaning: 'The part is in the housing.',
  weak_point: 'none seen',
};
const answerWith = (options: unknown[]) =>
  JSON.stringify([
    { id: 1, options: [], none_reason: 'These words are only grammar.' },
    { id: 2, options, none_reason: null },
    { id: 3, note: null },
  ]);
const reply = (answer: string) => ({ answer, modelId: 'model-1' });

interface MatterProps {
  folder?: string;
  claims?: Uint8Array;
  sourceSha256: string;
  answers?: MatterBasisAnswer[];
  /** False: the matter could not save it. */
  onAnswer?: (answer: MatterBasisAnswer) => unknown;
}

/** The parts of the shell that the suggestions need, with a store in memory. */
function Matter({
  folder = '/matter',
  claims = CLAIMS,
  sourceSha256,
  answers: kept = [],
  onAnswer,
}: MatterProps) {
  const [answers, setAnswers] = useState(kept);
  const [choices, setChoices] = useState<MatterBasisChoice[]>([]);
  const [saveAnswer] = useState(() => async (given: Omit<MatterBasisAnswer, 'answeredAt'>) => {
    const answer = { ...given, answeredAt: '2026-12-25T10:00:00Z' };
    if (onAnswer?.(answer) === false) return false;
    setAnswers([answer]);
    return true;
  });
  const [files] = useState(
    () => ({ loadBytes: async () => FILED }) as unknown as BasisContextValue['files']
  );
  const ai = useBasisAi(folder, saveAnswer);
  const loadRedline = async () => docxRedlineOf(buildRedlineModel(claims));
  const nothing = () => {};
  const basis: BasisContextValue = {
    source: { document: SOURCE_PATH, sha256: sourceSha256, markedAt: '2026-12-20T10:00:00Z' },
    sourceName: 'application.docx',
    sourceRevision: 1,
    choices,
    answers,
    ai,
    files,
    candidate: null,
    choosing: null,
    refresh: nothing,
    markSource: nothing,
    chooseFile: nothing,
    showPlace: nothing,
    startChoosing: nothing,
    cancelChoosing: nothing,
    chooseQuote: nothing,
    choosePlaces: (choosing, places) =>
      setChoices([
        {
          ...choosing,
          sha256: sourceSha256,
          ...passagesOfPlaces(places),
          chosenAt: '2026-12-25T10:00:00Z',
        },
      ]),
    removeChoice: () => setChoices([]),
    makeTable: async () => false,
    askAgent: nothing,
  };
  return (
    <IntlTestWrapper>
      <BasisContext.Provider value={basis}>
        <ReviewPane
          title="Claims.docx"
          documentPath={CLAIMS_PATH}
          loadRedline={loadRedline}
          revisionKey={claims.length}
        />
      </BasisContext.Provider>
    </IntlTestWrapper>
  );
}

const rows = () =>
  within(screen.getByRole('complementary', { name: 'Basis' })).getAllByRole('listitem');
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole('button', { name }));
/** The rows are on screen before the button of the suggestions. */
const pressAsk = async (name: string | RegExp = 'Suggest passages') =>
  fireEvent.click(await screen.findByRole('button', { name }));
const select = (row: number) => fireEvent.click(within(rows()[row]).getAllByRole('button')[0]);

async function openMatter(props: Partial<MatterProps> = {}) {
  const all = { sourceSha256: await sha256Of(FILED), ...props };
  const view = render(<Matter {...all} />);
  fireEvent.click(await screen.findByRole('button', { name: 'Basis' }));
  await waitFor(() => expect(rows()).toHaveLength(3));
  return {
    ...view,
    change: (next: Partial<MatterProps>) => view.rerender(<Matter {...all} {...next} />),
  };
}
async function suggest() {
  await pressAsk();
  fireEvent.click(await screen.findByRole('button', { name: 'Turn on for this matter' }));
}

beforeEach(() => {
  window.localStorage.clear();
  server.service = { providerId: 'one', providerName: 'Service One', acp: false };
  server.ask.mockReset().mockResolvedValue(reply(answerWith([COUPLED, HOUSING])));
});

describe('AI for a matter', () => {
  it('sends nothing before the person says yes to the named service', async () => {
    await openMatter();
    await pressAsk();
    const dialog = await screen.findByRole('dialog', { name: 'Turn on AI for this matter?' });
    expect(dialog).toHaveTextContent('Service One');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Not now' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(server.ask).not.toHaveBeenCalled();
    expect(window.localStorage).toHaveLength(0);

    await suggest();
    await screen.findByText('2 passages suggested by AI');
    expect(server.ask).toHaveBeenCalledTimes(1);
    expect(server.ask.mock.calls[0][0]).toMatchObject({ providerId: 'one', modelId: 'model-1' });
  });

  it('sends no file name and no matter name', async () => {
    await openMatter({ folder: '/clients/ACME K-1234' });
    await suggest();
    await screen.findByText('2 passages suggested by AI');
    expect(JSON.stringify(server.ask.mock.calls)).not.toMatch(
      /claims\.docx|application\.docx|ACME/
    );
  });

  it('asks again for another service, for another matter and after "Turn off"', async () => {
    const allowed = async () => {
      await pressAsk(/^(Suggest passages|Ask again)$/);
      const asked = await Promise.race([
        screen.findByRole('dialog').then(() => false),
        waitFor(() => expect(server.ask).toHaveBeenCalled()).then(() => true),
      ]);
      server.ask.mockClear();
      return asked;
    };
    // The answer is not readable, so the button stays.
    server.ask.mockResolvedValue(reply('sorry'));
    const first = await openMatter();
    await suggest();
    await screen.findByRole('alert');
    server.ask.mockClear();
    press('Close');
    expect(await allowed()).toBe(true);
    await screen.findByRole('alert');
    press('Close');

    server.service = { ...server.service, providerId: 'two', providerName: 'Service Two' };
    expect(await allowed()).toBe(false);
    expect(screen.getByRole('dialog')).toHaveTextContent('Service Two');
    press('Not now');
    server.service = { ...server.service, providerId: 'one' };
    first.unmount();

    const other = await openMatter({ folder: '/other' });
    expect(screen.queryByText(/AI is on for this matter/)).toBeNull();
    expect(await allowed()).toBe(false);
    other.unmount();

    await openMatter();
    press('Turn off');
    expect(await allowed()).toBe(false);
  });

  it('sends nothing to a service that runs its own agent, and names the kind that works', async () => {
    server.service = { providerId: 'claude-acp', providerName: 'Claude Code', acp: true };
    await openMatter();
    await pressAsk();
    expect(await screen.findByRole('alert')).toHaveTextContent(
      /Claude Code runs its own agent.*sent nothing.*API key/
    );
    server.service = { providerId: 'codex', providerName: 'Codex CLI', acp: false };
    press('Try again');
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('Codex CLI'));
    expect(server.ask).not.toHaveBeenCalled();
  });

  it('keeps the word check on screen when the answer cannot be read or does not come', async () => {
    server.ask.mockResolvedValueOnce(reply('{"rows": ['));
    await openMatter();
    await suggest();
    expect(await screen.findByRole('alert')).toHaveTextContent('could not read the answer');
    expect(rows()[1]).toHaveTextContent('No exact words found');

    server.ask.mockRejectedValueOnce(new Error('No credit left'));
    press('Try again');
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('No credit left'));
    expect(rows()).toHaveLength(3);
  });

  it('saves an answer again with no new question when the matter could not save it', async () => {
    const onAnswer = vi.fn().mockReturnValueOnce(false);
    await openMatter({ onAnswer });
    await suggest();
    expect(await screen.findByRole('alert')).toHaveTextContent('could not save it');
    press('Save again');
    await screen.findByText('2 passages suggested by AI');
    expect(server.ask).toHaveBeenCalledTimes(1);
  });

  it('does not keep an answer that comes after "Stop waiting" or for another matter', async () => {
    let finish = (_answer: unknown) => {};
    server.ask.mockImplementation(() => new Promise((resolve) => (finish = resolve)));
    const onAnswer = vi.fn();
    const { change } = await openMatter({ onAnswer });
    await suggest();
    await waitFor(() => expect(server.ask).toHaveBeenCalledTimes(1));
    press('Stop waiting');
    finish(reply(answerWith([COUPLED])));

    await pressAsk();
    await waitFor(() => expect(server.ask).toHaveBeenCalledTimes(2));
    change({ folder: '/other', onAnswer });
    finish(reply(answerWith([COUPLED])));
    await new Promise((resolve) => window.setTimeout(resolve, 50));
    expect(onAnswer).not.toHaveBeenCalled();
  });
});

describe('the suggestions of a row', () => {
  it('shows a quote only when the application has it', async () => {
    const changed = { ...HOUSING, quote: 'arranged in the basement', meaning: 'A false quote.' };
    server.ask.mockResolvedValue(reply(answerWith([changed, COUPLED])));
    await openMatter();
    await suggest();
    await screen.findByText('1 passage suggested by AI');
    select(1);
    expect(rows()[1]).toHaveTextContent('Weak point: It does not say how.');
    expect(document.body).not.toHaveTextContent(/basement|A false quote/);
  });

  it('gives the reason for "no passage", and changes no result', async () => {
    await openMatter();
    const before = rows().map((row) => row.getAttribute('data-basis-row'));
    await suggest();
    await screen.findByText('AI found no passage');
    select(0);
    expect(rows()[0]).toHaveTextContent('These words are only grammar.');
    expect(rows().map((row) => row.getAttribute('data-basis-row'))).toEqual(before);
  });

  it('puts two passages in the table, in the order of the choice', async () => {
    await openMatter();
    await suggest();
    await screen.findByText('2 passages suggested by AI');
    select(1);
    expect(screen.getByRole('button', { name: 'Use as basis' })).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox', { name: /The part is in the housing/ }));
    fireEvent.click(screen.getByRole('checkbox', { name: /coupled to the controller/ }));
    press('Use B and A as basis');
    await waitFor(() => expect(rows()[1]).toHaveTextContent('Chosen by you'));
    expect(screen.queryByRole('checkbox')).toBeNull();

    press('Make basis table');
    const table = await screen.findByRole('dialog', { name: 'Basis table' });
    expect(within(table).getAllByRole('row')[2]).toHaveTextContent(
      /arranged in the housing.*coupled to the controller/
    );
    fireEvent.click(within(table).getAllByRole('button', { name: 'Close' })[0]);

    fireEvent.click(within(rows()[1]).getByRole('button', { name: 'Remove' }));
    await waitFor(() => expect(screen.getAllByRole('checkbox')).toHaveLength(2));
    expect(server.ask).toHaveBeenCalledTimes(1);
  });

  it('puts the suggestions away with "None of these", and brings them back', async () => {
    await openMatter();
    await suggest();
    await screen.findByText('2 passages suggested by AI');
    select(1);
    press('None of these');
    expect(rows()[1]).toHaveTextContent('No suggestion fits');
    expect(within(rows()[1]).getByRole('button', { name: 'Choose a passage' })).toBeEnabled();
    press('Show the suggestions again');
    expect(screen.getAllByRole('checkbox')).toHaveLength(2);
  });

  it('keeps "None of these" when the person chooses a passage in another row', async () => {
    const both = [1, 2].map((id) => ({ id, options: [COUPLED, HOUSING] }));
    server.ask.mockResolvedValue(reply(JSON.stringify([...both, { id: 3, note: null }])));
    await openMatter();
    await suggest();
    await waitFor(() => expect(screen.getAllByText('2 passages suggested by AI')).toHaveLength(2));
    select(0);
    press('None of these');
    select(1);
    fireEvent.click(screen.getByRole('checkbox', { name: /^A\./ }));
    press('Use A as basis');
    await waitFor(() => expect(rows()[1]).toHaveTextContent('Chosen by you'));
    await waitFor(() => expect(rows()[0]).toHaveTextContent('No suggestion fits'));
  });

  it('does not give an answer to the wrong row when the claims change before it comes', async () => {
    let finish = (_answer: unknown) => {};
    server.ask.mockImplementation(() => new Promise((resolve) => (finish = resolve)));
    const { change } = await openMatter();
    await suggest();
    await waitFor(() => expect(server.ask).toHaveBeenCalled());
    const wireless = { start: 'a wireless transmitter', targetText: 'wireless', newText: 'radio' };
    change({ claims: stage([{ ...wireless, kind: 'replace' }]) });
    await waitFor(() => expect(rows()).toHaveLength(2));
    finish(reply(answerWith([COUPLED, HOUSING])));
    await screen.findByText(/1 row has no answer from AI/);
    expect(document.body).not.toHaveTextContent(/suggested by AI/);
  });
});

it('reads the kept answer of the matter again, and only for the same application', async () => {
  const kept: MatterBasisAnswer[] = [];
  const first = await openMatter({ onAnswer: (answer) => kept.push(answer) });
  await suggest();
  await screen.findByText('2 passages suggested by AI');
  first.unmount();

  const again = await openMatter({ answers: kept });
  expect(await screen.findByText('2 passages suggested by AI')).toBeInTheDocument();
  expect(server.ask).toHaveBeenCalledTimes(1);
  again.unmount();

  const withOcr = await openMatter({ answers: [{ ...kept[0], unreadSheets: [3, 4] }] });
  await screen.findByText(/AI did not see the text of these pages: 3 to 4 of the PDF/);
  expect(screen.getByRole('button', { name: 'Ask again' })).toBeEnabled();
  withOcr.unmount();

  await openMatter({ answers: [{ ...kept[0], sha256: '0'.repeat(64) }] });
  expect(await screen.findByRole('button', { name: 'Suggest passages' })).toBeEnabled();
  expect(screen.queryByText(/suggested by AI/)).toBeNull();
});
