import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../i18n/test-utils';
import type { ToolRequestMessageContent, ToolResponseMessageContent } from '../../types/message';
import WorkGroup, { type WorkGroupItem } from './WorkGroup';

function makeToolItem(
  id: string,
  name: string,
  args: Record<string, unknown>,
  options: {
    responseText?: string;
    isError?: boolean;
    pending?: boolean;
    metadata?: Record<string, unknown>;
  } = {}
): Extract<WorkGroupItem, { kind: 'tool' }> {
  const toolRequest: ToolRequestMessageContent = {
    type: 'toolRequest',
    id,
    toolCall: { status: 'success', value: { name, arguments: args } },
    ...(options.metadata ? { metadata: options.metadata } : {}),
  };

  const toolResponse: ToolResponseMessageContent | undefined = options.pending
    ? undefined
    : {
        type: 'toolResponse',
        id,
        toolResult: {
          status: 'success',
          value: {
            content: [{ type: 'text', text: options.responseText ?? 'ok' }],
            isError: options.isError === true,
          },
        },
      };

  return {
    kind: 'tool',
    id,
    toolRequest,
    toolResponse,
    isPendingApproval: false,
    isApprovalClicked: false,
    isStreaming: Boolean(options.pending),
    timestamp: '21:57',
  };
}

describe('WorkGroup', () => {
  beforeEach(() => {
    vi.mocked(window.electron.getSetting).mockImplementation(async (key) => {
      if (key === 'responseStyle') return 'concise';
      if (key === 'showThinking') return 'collapsed';
      return null;
    });
  });

  it('collapses consecutive thinking and tool calls into one summary row and expands on click', async () => {
    const user = userEvent.setup();
    const items: WorkGroupItem[] = [
      { kind: 'thinking', id: 't-1', content: 'Inspecting patent skills', isStreaming: false },
      makeToolItem(
        'call-1',
        'read',
        { path: '/Users/alice/.gemini/mcp/patbeam.json' },
        { responseText: '{"skills":[]}', metadata: { kind: 'read' } }
      ),
      makeToolItem(
        'call-2',
        'list_resources',
        { ServerName: 'patbeam-patent-data' },
        { responseText: '[]', metadata: { title: 'Run list Resources' } }
      ),
    ];

    render(<WorkGroup sessionId="s-1" items={items} isStreaming={false} />, {
      wrapper: IntlTestWrapper,
    });

    const toggle = screen.getByTestId('work-group-toggle');
    expect(toggle).toHaveTextContent('Read 1 file and used patbeam-patent-data');
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByTestId('work-group-list')).not.toBeInTheDocument();

    await user.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByTestId('work-group-list')).toBeInTheDocument();
    expect(screen.getByText('List resources')).toBeInTheDocument();
  });

  it('shows a live shimmer row while streaming and collapses to summary when done', async () => {
    const runningItems: WorkGroupItem[] = [
      { kind: 'thinking', id: 't-1', content: 'Checking workspace', isStreaming: false },
      makeToolItem(
        'call-1',
        'developer__shell',
        { command: 'cargo test' },
        { pending: true }
      ),
    ];

    const { rerender } = render(
      <WorkGroup sessionId="s-1" items={runningItems} isStreaming />,
      { wrapper: IntlTestWrapper }
    );

    expect(screen.getByTestId('work-group-live-row')).toHaveTextContent('Running cargo test');

    const completedItems: WorkGroupItem[] = [
      runningItems[0],
      makeToolItem('call-1', 'developer__shell', { command: 'cargo test' }, { responseText: 'ok' }),
    ];

    rerender(<WorkGroup sessionId="s-1" items={completedItems} isStreaming={false} />);

    expect(screen.queryByTestId('work-group-live-row')).not.toBeInTheDocument();
    expect(screen.getByTestId('work-group-toggle')).toHaveTextContent('Ran 1 command');
  });

  it('surfaces inline approval cards outside a collapsed work group', () => {
    const items: WorkGroupItem[] = [
      { kind: 'thinking', id: 't-1', content: 'Preparing edit', isStreaming: false },
      {
        ...makeToolItem('call-1', 'write', { path: 'notes.txt', content: 'hi' }, { pending: true }),
        isPendingApproval: true,
        confirmationContent: {
          id: 'call-1',
          generation: 'gen-1',
          toolName: 'write',
          arguments: { path: '/workspace/notes.txt', content: 'hi' },
        },
      },
    ];

    render(<WorkGroup sessionId="s-1" items={items} isStreaming={false} />, {
      wrapper: IntlTestWrapper,
    });

    expect(screen.queryByTestId('work-group-list')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Allow Once' })).toBeVisible();
  });

  it('flags failure on the collapsed summary row without auto-expanding', () => {
    const items: WorkGroupItem[] = [
      makeToolItem('call-1', 'read', { path: 'a.txt' }, { metadata: { kind: 'read' } }),
      makeToolItem('call-2', 'developer__shell', { command: 'false' }, { isError: true }),
    ];

    render(<WorkGroup sessionId="s-1" items={items} isStreaming={false} />, {
      wrapper: IntlTestWrapper,
    });

    const toggle = screen.getByTestId('work-group-toggle');
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(toggle).toHaveAttribute('aria-label', 'Read 1 file and ran 1 command, tool call failed');
  });
});
