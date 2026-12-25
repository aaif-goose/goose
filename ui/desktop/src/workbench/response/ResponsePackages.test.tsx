import { fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { EXAMPLE_FILING_OFFER } from '../../../../../packages/patbeam-craft/src/disclosure/fixture';
import { EXAMPLE_GRANT_OFFER } from '../../../../../packages/patbeam-craft/src/grant/fixture';
import { EXAMPLE_DEFENCE_OFFER } from '../../../../../packages/patbeam-craft/src/opposition/fixture';
import { EXAMPLE_OFFER } from '../../../../../packages/patbeam-craft/src/response/fixture';
import { PATBEAM_VIEW_OPEN_LINK_EVENT } from '../views/patbeamLinkRouter';
import { ToolCallResponsePackages } from './ResponsePackages';
import { ResponseChatContext, type ResponseChatContextValue } from './responseChatContext';

const ACCEPTED = { status: 'success', value: { isError: false, content: [] } };

function renderOffer(
  {
    chat = {},
    toolName = 'patbeam-mcp__offer_response_packages',
    toolArguments = EXAMPLE_OFFER as unknown,
    toolResult = ACCEPTED as unknown,
  } = {} as {
    chat?: Partial<ResponseChatContextValue>;
    toolName?: string;
    toolArguments?: unknown;
    toolResult?: unknown;
  }
) {
  const onChoose = vi.fn<(message: string) => void>();
  const view = render(
    <ResponseChatContext.Provider
      value={{ isAgentWorking: false, isReadOnly: false, sentTexts: [], ...chat }}
    >
      <ToolCallResponsePackages
        toolName={toolName}
        toolArguments={toolArguments}
        toolResult={toolResult}
        onChoose={onChoose}
      />
    </ResponseChatContext.Provider>
  );
  return { onChoose, ...view };
}

describe('ToolCallResponsePackages', () => {
  it('opens on the recommended package and compares how each package answers each objection', () => {
    renderOffer();
    expect(screen.getByRole('radio', { name: /^B\. Narrow claim 1/ })).toBeChecked();
    const row = screen.getByRole('row', { name: /Novelty of claims 1 to 3/ });
    expect(
      within(row)
        .getAllByRole('cell')
        .map((cell) => cell.textContent)
    ).toEqual(['Fair', 'Strong', 'Strong']);
  });

  it('sends the package, the alternative, the extras and the instructions of the attorney', () => {
    const { onChoose } = renderOffer();
    fireEvent.click(screen.getByRole('radio', { name: /coating thickness/ }));
    fireEvent.click(screen.getByRole('checkbox', { name: /oral proceedings/ }));
    fireEvent.change(screen.getByLabelText(/Your instructions/), {
      target: { value: 'Keep claim 7.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Draft package B' }));

    expect(onChoose).toHaveBeenCalledTimes(1);
    const message = onChoose.mock.calls[0][0];
    expect(message).toContain('Draft response package B');
    expect(message).toContain('a coating of 5 to 20 µm');
    expect(message).toContain('- Letter to the client');
    expect(message).toContain('- Precautionary request for oral proceedings');
    expect(message).toContain('My instructions: Keep claim 7.');
  });

  it('sends nothing about the alternatives of a package that is not chosen', () => {
    const { onChoose } = renderOffer();
    fireEvent.click(screen.getByRole('radio', { name: /^A\. Defend claim 1/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Draft package A' }));
    expect(onChoose.mock.calls[0][0]).not.toContain('coating');
  });

  it('marks an amendment with no basis, and opens the passage of a checked basis', () => {
    const { container } = renderOffer();
    expect(screen.getByText(/No basis found yet/)).toBeInTheDocument();
    const onOpen = vi.fn();
    container.addEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, (event) =>
      onOpen((event as CustomEvent<{ url: string }>).detail.url)
    );
    fireEvent.click(screen.getByRole('button', { name: 'claim 4 as filed' }));
    expect(onOpen).toHaveBeenCalledWith(
      expect.stringMatching(/^patbeam:\/\/open\?doc=Application/)
    );
  });

  it('waits while the agent works, because the chat drops a message then', () => {
    renderOffer({ chat: { isAgentWorking: true } });
    expect(screen.getByRole('button', { name: 'Draft package B' })).toBeDisabled();
  });

  it('shows the choice that was already sent, also after the chat is opened again', () => {
    renderOffer({
      chat: {
        sentTexts: [
          'Draft response package C, “Main request with two fallbacks”, for EP 20 712 345.6, Art. 94(3) communication of 12 March 2026.\n\nAlso prepare:',
        ],
      },
    });
    expect(screen.getByRole('radio', { name: /^C\. Main request/ })).toBeChecked();
    expect(screen.getByText(/You chose package C/)).toBeInTheDocument();
  });

  it('has no button in the chat of a subagent', () => {
    renderOffer({ chat: { isReadOnly: true } });
    expect(screen.queryByRole('button', { name: /Draft package/ })).not.toBeInTheDocument();
  });

  it('shows nothing for a refused offer, a running call or another tool', () => {
    for (const props of [
      { toolResult: { status: 'success', value: { isError: true, content: [] } } },
      { toolResult: null },
      { toolName: 'patbeam-mcp__find_passage' },
    ]) {
      const { container, unmount } = renderOffer({ toolResult: ACCEPTED, ...props });
      expect(container).toBeEmptyDOMElement();
      unmount();
    }
  });

  it('shows filing plans in their own words, with the publication first', () => {
    const { onChoose } = renderOffer({
      toolName: 'patbeam-mcp__offer_filing_plans',
      toolArguments: EXAMPLE_FILING_OFFER,
    });
    expect(screen.getByRole('heading', { name: 'Choose a filing plan' })).toBeInTheDocument();
    expect(screen.getByText(/^Already public: .* Confirm it with the inventors\.$/)).toBeVisible();
    expect(screen.getByRole('columnheader', { name: 'Question' })).toBeInTheDocument();
    expect(screen.getByText(/Not found in the disclosure yet/)).toBeInTheDocument();
    expect(screen.queryByText(/objection|response/i)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('radio', { name: /^Narrow/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Prepare plan A' }));
    expect(onChoose.mock.calls[0][0]).toMatch(
      /^Prepare filing plan A, .*\n[^]*a slotted spring ring/
    );
  });

  it('shows for a grant whether the office text was compared, and when a divisional ends', () => {
    renderOffer({
      toolName: 'patbeam-mcp__offer_grant_packages',
      toolArguments: EXAMPLE_GRANT_OFFER,
    });
    expect(screen.getByText(/^The office text differs from the last filed text/)).toBeVisible();
    expect(screen.getByText(/^Divisional or continuation: possible until/)).toBeVisible();
    expect(screen.getByText(/^Response period: 4 months/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Prepare package C' })).toBeEnabled();
  });

  it('shows for a defence the requests in order, and what is known about court cases', () => {
    renderOffer({
      toolName: 'patbeam-mcp__offer_defence_packages',
      toolArguments: EXAMPLE_DEFENCE_OFFER,
    });
    const requests = screen.getAllByText(/request( \d)?: .*granted\)$/).map((item) => item.textContent);
    expect(requests[0]).toBe('Main request: Claims 1 to 9 (as granted)');
    expect(requests).toHaveLength(3);
    expect(screen.getByText(/^Parallel court cases: none named/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Prepare package B' })).toBeEnabled();
  });
});
