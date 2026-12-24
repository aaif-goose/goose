import { getDefaultNormalizer, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import type {
  Message,
  NotificationEvent,
  ToolRequestMessageContent,
  ToolResponseMessageContent,
} from '../types/message';
import { getAnyToolConfirmationData } from '../types/message';
import { resolveAcpPermissionRequest } from '../acp/permissionRequests';
import ToolCallWithResponse from './ToolCallWithResponse';

vi.mock('../acp/permissionRequests', () => ({
  resolveAcpPermissionRequest: vi.fn(),
}));

const toolRequest: ToolRequestMessageContent = {
  type: 'toolRequest',
  id: 'tool-1',
  toolCall: {
    status: 'success',
    value: {
      name: 'developer__shell',
      arguments: {
        command: 'build',
      },
    },
  },
};

const liveOutputNotification: NotificationEvent = {
  type: 'Notification',
  request_id: 'tool-1',
  message: {
    method: 'goose/live_output',
    params: {
      sequence: 1,
      chunks: [
        {
          stream: 'stdout',
          output: 'starting\n',
        },
        {
          stream: 'stderr',
          output: 'checking\n',
        },
      ],
      truncated: false,
    },
  },
};

const toolResponse: ToolResponseMessageContent = {
  type: 'toolResponse',
  id: 'tool-1',
  toolResult: {
    status: 'success',
    value: {
      content: [
        {
          type: 'text',
          text: 'final result',
        },
      ],
      isError: false,
    },
  },
};

const failedToolResponse: ToolResponseMessageContent = {
  type: 'toolResponse',
  id: 'tool-1',
  toolResult: {
    status: 'success',
    value: {
      content: [
        {
          type: 'text',
          text: 'this output is important',
        },
      ],
      isError: true,
    },
  },
};

function renderToolCall(response?: ToolResponseMessageContent) {
  return render(
    <ToolCallWithResponse
      isCancelledMessage={false}
      toolRequest={toolRequest}
      toolResponse={response}
      notifications={[liveOutputNotification]}
      isStreamingMessage={!response}
      isPendingApproval={false}
    />,
    { wrapper: IntlTestWrapper }
  );
}

describe('ToolCallWithResponse live output', () => {
  beforeEach(() => {
    vi.mocked(window.electron.getSetting).mockResolvedValue('detailed');
  });

  it('renders raw live output while running and replaces it with the final result', async () => {
    const { rerender } = renderToolCall();

    expect(screen.getByText(/starting/)).toHaveTextContent('starting checking');
    expect(screen.queryByText(/stdout|stderr/)).not.toBeInTheDocument();

    rerender(
      <ToolCallWithResponse
        isCancelledMessage={false}
        toolRequest={toolRequest}
        toolResponse={toolResponse}
        notifications={[liveOutputNotification]}
        isStreamingMessage={false}
        isPendingApproval={false}
      />
    );

    expect(screen.queryByText(/starting/)).not.toBeInTheDocument();
    expect(await screen.findByText('final result')).toBeInTheDocument();
  });

  it('renders output from a failed tool call', async () => {
    renderToolCall(failedToolResponse);

    expect(await screen.findByText('this output is important')).toBeInTheDocument();
  });

  it('passes the current ACP permission generation through inline approval', async () => {
    const permissionMessage: Message = {
      content: [
        {
          type: 'actionRequired',
          data: {
            actionType: 'toolConfirmation',
            arguments: { command: 'build' },
            generation: 'permission-generation-1',
            id: 'tool-1',
            toolName: 'developer__shell',
          },
        },
      ],
      created: 0,
      metadata: { agentVisible: true, userVisible: true },
      role: 'assistant',
    };

    render(
      <ToolCallWithResponse
        sessionId="session-1"
        isCancelledMessage={false}
        toolRequest={toolRequest}
        isPendingApproval
        confirmationContent={getAnyToolConfirmationData(permissionMessage)}
      />,
      { wrapper: IntlTestWrapper }
    );

    await userEvent.click(screen.getByRole('button', { name: 'Allow Once' }));

    expect(resolveAcpPermissionRequest).toHaveBeenCalledWith(
      'session-1',
      'tool-1',
      'permission-generation-1',
      'allow_once'
    );
  });

  it.each([undefined, 'Security warning'])(
    'shows the resolved write path and keeps the ordinary approval choices when the notice is %s',
    (prompt) => {
      const directory = '/workspace/resolved/a very long directory name that must stay visible';
      const path = `${directory}/draft  note\u200e.txt`;
      render(
        <ToolCallWithResponse
          sessionId="session-1"
          isCancelledMessage={false}
          toolRequest={{
            ...toolRequest,
            toolCall: {
              status: 'success',
              value: { name: 'write', arguments: { path: 'alias/note.txt', content: 'notes' } },
            },
          }}
          isPendingApproval
          confirmationContent={{
            id: 'tool-1',
            generation: 'write-generation',
            toolName: 'write',
            arguments: { path, content: 'notes' },
            prompt,
          }}
        />,
        { wrapper: IntlTestWrapper }
      );

      const displayedPath = screen.getByText(`"${directory}/draft  note\\u200e.txt"`, {
        selector: 'code',
        normalizer: getDefaultNormalizer({ collapseWhitespace: false }),
      });
      expect(displayedPath).toBeVisible();
      expect(displayedPath).toHaveClass('whitespace-pre-wrap');
      const alwaysAllow = screen.queryByRole('button', { name: 'Always Allow' });
      if (prompt) {
        expect(screen.getByText(prompt)).toBeVisible();
        expect(alwaysAllow).not.toBeInTheDocument();
      } else {
        expect(alwaysAllow).toBeVisible();
      }
    }
  );
});

describe('Code Mode execution history', () => {
  beforeEach(() => {
    vi.mocked(window.electron.getSetting).mockResolvedValue('concise');
  });
  it.each([
    'execute_javascript',
    'code_execution__execute_javascript',
    'execute_typescript',
    'code_execution__execute_typescript',
  ])('renders code and graph for %s', async (name) => {
    const user = userEvent.setup({ skipHover: true });
    render(
      <ToolCallWithResponse
        isCancelledMessage={false}
        toolRequest={{
          type: 'toolRequest',
          id: 'code-call',
          toolCall: {
            status: 'success',
            value: {
              name,
              arguments: {
                code: 'async function run() { return 42; }',
                tool_graph: [
                  { tool: 'example__inspect', description: 'Inspect example', depends_on: [] },
                ],
              },
            },
          },
        }}
        notifications={[]}
        isStreamingMessage={false}
        isPendingApproval={false}
      />,
      { wrapper: IntlTestWrapper }
    );
    await user.click(screen.getByText(/ code: async function run/));
    expect(screen.getByText('1. example__inspect: Inspect example')).toBeInTheDocument();
    await user.click(screen.getByText('Code'));
    expect(
      screen.getByText(
        (_, element) =>
          element?.tagName === 'CODE' &&
          element.textContent?.includes('async function run') === true
      )
    ).toBeInTheDocument();
  });
});

describe('Subagent tool call notifications', () => {
  beforeEach(() => {
    vi.mocked(window.electron.getSetting).mockResolvedValue('concise');
  });

  it('expands delegate activity in concise mode when subagent tool requests arrive after delegate responds', () => {
    const delegateRequest: ToolRequestMessageContent = {
      type: 'toolRequest',
      id: 'delegate-1',
      toolCall: {
        status: 'success',
        value: {
          name: 'delegate',
          arguments: { instructions: 'inspect repo' },
        },
      },
    };
    const delegateResponse: ToolResponseMessageContent = {
      type: 'toolResponse',
      id: 'delegate-1',
      toolResult: {
        status: 'success',
        value: {
          content: [{ type: 'text', text: 'Delegated to subagent 20261223_42' }],
          isError: false,
        },
      },
    };
    const subagentNotification: NotificationEvent = {
      type: 'Notification',
      request_id: 'delegate-1',
      message: {
        method: 'notifications/message',
        params: {
          level: 'info',
          logger: 'subagent:20261223_42',
          data: {
            type: 'subagent_tool_request',
            subagent_id: '20261223_42',
            tool_call: {
              name: 'developer__shell',
              arguments: { command: 'ls' },
            },
          },
        },
      },
    };

    const { rerender } = render(
      <ToolCallWithResponse
        isCancelledMessage={false}
        toolRequest={delegateRequest}
        toolResponse={delegateResponse}
        notifications={[]}
        isStreamingMessage={false}
        isPendingApproval={false}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(screen.queryByText('shell')).not.toBeInTheDocument();

    rerender(
      <ToolCallWithResponse
        isCancelledMessage={false}
        toolRequest={delegateRequest}
        toolResponse={delegateResponse}
        notifications={[subagentNotification]}
        isStreamingMessage={false}
        isPendingApproval={false}
      />
    );

    expect(screen.getByText('Activity (1)')).toBeInTheDocument();
    expect(screen.getByText('shell')).toBeInTheDocument();
    expect(screen.getByText('· developer')).toBeInTheDocument();
  });
});
