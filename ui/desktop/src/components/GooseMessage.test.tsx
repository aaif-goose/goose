import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import type { Message } from '../types/message';
import GooseMessage from './GooseMessage';
import type { ToolRenderState } from './messageRowContext';

describe('GooseMessage', () => {
  it('renders operation details for a thinking-only message', async () => {
    const message: Message = {
      content: [{ type: 'thinking', thinking: 'Working it out', signature: '' }],
      created: 1,
      metadata: {
        agentVisible: true,
        operationLogs: ['ops_auto_effort: thinking high'],
        userVisible: true,
      },
      role: 'assistant',
    };

    render(
      <GooseMessage
        sessionId="session"
        message={message}
        hideTimestamp={false}
        toolStates={[]}
        toolNotifications={[]}
        toolConfirmationShownInline={false}
        append={vi.fn()}
        isStreaming={false}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(await screen.findByText('Thinking')).toBeInTheDocument();
    expect(screen.getByLabelText('ops_auto_effort: thinking high')).toBeInTheDocument();
  });

  const successfulFinalOutput: ToolRenderState['response'] = {
    type: 'toolResponse',
    id: 'final-1',
    toolResult: {
      status: 'success',
      value: {
        content: [{ type: 'text', text: 'Final output successfully collected.' }],
        isError: false,
      },
    },
  };

  function renderFinalOutputTurn(response: ToolRenderState['response'], name = 'final_output') {
    const message: Message = {
      id: 'assistant-1',
      content: [
        {
          type: 'toolRequest',
          id: 'final-1',
          toolCall: {
            status: 'success',
            value: { name, arguments: { answer: 'done' } },
          },
        },
      ],
      created: 1,
      metadata: {
        agentVisible: true,
        userVisible: true,
        usage: { inputTokens: 1200, outputTokens: 340, totalTokens: 1540 },
      },
      role: 'assistant',
    };

    render(
      <GooseMessage
        sessionId="session"
        message={message}
        hideTimestamp={false}
        toolStates={[{ requestId: 'final-1', response, confirmation: undefined, isPending: false }]}
        toolNotifications={[undefined]}
        toolConfirmationShownInline={false}
        append={vi.fn()}
        isStreaming={false}
      />,
      { wrapper: IntlTestWrapper }
    );
  }

  it('renders a recipe final output call as a plain line with its usage', () => {
    renderFinalOutputTurn(successfulFinalOutput);

    expect(screen.getByText('Returned structured result')).toBeInTheDocument();
    expect(screen.queryByText(/final output/i)).not.toBeInTheDocument();
    expect(screen.getByText('1.5k tok')).toBeInTheDocument();
  });

  it('renders a final output call saved under the old tool name', () => {
    renderFinalOutputTurn(successfulFinalOutput, 'recipe__final_output');

    expect(screen.getByText('Returned structured result')).toBeInTheDocument();
  });

  it('reports a rejected final output result', () => {
    renderFinalOutputTurn({
      type: 'toolResponse',
      id: 'final-1',
      toolResult: { status: 'error', error: 'Output does not match the schema' },
    });

    expect(screen.getByText('Structured result was rejected')).toBeInTheDocument();
  });

  it('does not report success for a stopped final output call without a result', () => {
    renderFinalOutputTurn(undefined);

    expect(screen.getByText("Structured result wasn't collected")).toBeInTheDocument();
    expect(screen.queryByText('Returned structured result')).not.toBeInTheDocument();
  });

  it('renders clickable patbeam://open source chips and routes normal & Alt clicks', () => {
    const onOpenSourceChip = vi.fn();
    const message: Message = {
      id: 'assistant-chips',
      content: [
        {
          type: 'text',
          text: 'D1 teaches pressure sensing ([D1, [0042]](patbeam://open?doc=D1.pdf&page=4&quote=pressure%20sensor%208)).',
        },
      ],
      created: 1,
      metadata: { agentVisible: true, userVisible: true },
      role: 'assistant',
    };

    render(
      <GooseMessage
        sessionId="session"
        message={message}
        hideTimestamp={false}
        toolStates={[]}
        toolNotifications={[]}
        toolConfirmationShownInline={false}
        append={vi.fn()}
        isStreaming={false}
        onOpenSourceChip={onOpenSourceChip}
      />,
      { wrapper: IntlTestWrapper }
    );

    const chipsContainer = screen.getByTestId('source-chips');
    const chipButton = chipsContainer.querySelector('button');
    expect(chipButton).not.toBeNull();
    expect(chipButton).toHaveTextContent('D1, [0042]');

    fireEvent.click(chipButton!);
    expect(onOpenSourceChip).toHaveBeenNthCalledWith(
      1,
      expect.objectContaining({
        label: 'D1, [0042]',
        doc: 'D1.pdf',
        page: 4,
        quote: 'pressure sensor 8',
      }),
      { beside: false }
    );

    fireEvent.click(chipButton!, { altKey: true });
    expect(onOpenSourceChip).toHaveBeenNthCalledWith(
      2,
      expect.objectContaining({ doc: 'D1.pdf', page: 4 }),
      { beside: true }
    );
  });

  it('intercepts patbeam://open links inside prose Markdown without opening an external browser', () => {
    const onOpenSourceChip = vi.fn();
    const openExternal = vi.fn();
    const originalElectron = window.electron;
    window.electron = { ...originalElectron, openExternal } as typeof window.electron;

    try {
      const message: Message = {
        id: 'assistant-inline-link',
        content: [
          {
            type: 'text',
            text: 'See [D1, p. 4](patbeam://open?doc=D1.pdf&page=4&quote=elastomeric) and [bad](patbeam://open?doc=../secret.pdf&page=1).',
          },
        ],
        created: 1,
        metadata: { agentVisible: true, userVisible: true },
        role: 'assistant',
      };

      render(
        <GooseMessage
          sessionId="session"
          message={message}
          hideTimestamp={false}
          toolStates={[]}
          toolNotifications={[]}
          toolConfirmationShownInline={false}
          append={vi.fn()}
          isStreaming={false}
          onOpenSourceChip={onOpenSourceChip}
        />,
        { wrapper: IntlTestWrapper }
      );

      const inlineLink = screen.getByRole('link', { name: 'D1, p. 4' });
      fireEvent.click(inlineLink, { altKey: true });

      expect(onOpenSourceChip).toHaveBeenCalledTimes(1);
      expect(onOpenSourceChip).toHaveBeenCalledWith(
        expect.objectContaining({
          label: 'D1, p. 4',
          doc: 'D1.pdf',
          page: 4,
          quote: 'elastomeric',
        }),
        { beside: true }
      );
      expect(openExternal).not.toHaveBeenCalled();

      const badLink = screen.getByRole('link', { name: 'bad' });
      fireEvent.click(badLink);
      expect(onOpenSourceChip).toHaveBeenCalledTimes(1);
      expect(openExternal).not.toHaveBeenCalled();
    } finally {
      window.electron = originalElectron;
    }
  });
});
