import { getDefaultNormalizer, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import type { ActionRequired } from '../types/message';
import ToolCallConfirmation from './ToolCallConfirmation';

vi.mock('./ToolApprovalButtons', () => ({
  default: ({ data }: { data: { generation?: string } }) => (
    <div data-testid="approval-buttons" data-generation={data.generation} />
  ),
}));

const securityPrompt = 'This command sends a local file to a remote service.';

const actionRequiredContent = {
  type: 'actionRequired',
  data: {
    actionType: 'toolConfirmation',
    generation: 'permission-generation-1',
    id: 'request-1',
    toolName: 'developer__shell',
    arguments: {
      command: 'upload /home/alice/private.txt to files.example.test',
    },
    prompt: securityPrompt,
  },
} as ActionRequired & { type: 'actionRequired' };

describe('ToolCallConfirmation', () => {
  it('shows the concrete tool arguments before approval', () => {
    render(
      <ToolCallConfirmation
        sessionId="session-1"
        isClicked={false}
        actionRequiredContent={actionRequiredContent}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(screen.getByText('command')).toBeInTheDocument();
    expect(screen.getByText(/upload \/home\/alice\/private\.txt/)).toBeInTheDocument();
    expect(screen.getByTestId('approval-buttons')).toHaveAttribute(
      'data-generation',
      'permission-generation-1'
    );
  });

  it('shows the security prompt before approval', () => {
    render(
      <ToolCallConfirmation
        sessionId="session-1"
        isClicked={false}
        actionRequiredContent={actionRequiredContent}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(screen.getByText(securityPrompt)).toBeInTheDocument();
    expect(screen.getByTestId('approval-buttons')).toBeInTheDocument();
  });

  it('preserves spaces and escapes direction controls in the resolved write path', () => {
    const directory = '/workspace/resolved/a very long directory name that must stay visible';
    render(
      <ToolCallConfirmation
        sessionId="session-1"
        isClicked={false}
        actionRequiredContent={{
          type: 'actionRequired',
          data: {
            actionType: 'toolConfirmation',
            id: 'write-1',
            toolName: 'write',
            arguments: { path: `${directory}/draft  note\u200e.txt`, content: 'notes' },
          },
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
    expect(screen.getByText('notes')).toBeVisible();
  });
});
