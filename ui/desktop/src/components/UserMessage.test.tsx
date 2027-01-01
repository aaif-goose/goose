import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import type { Message } from '../types/message';
import UserMessage from './UserMessage';

const message: Message = {
  content: [{ type: 'text', text: 'Find all callers of load_session' }],
  created: Date.now(),
  id: 'msg-1',
  metadata: { agentVisible: true, userVisible: true },
  role: 'user',
};

describe('UserMessage', () => {
  it('offers editing when the message can be updated', () => {
    render(<UserMessage message={message} onMessageUpdate={vi.fn()} />, {
      wrapper: IntlTestWrapper,
    });

    expect(screen.getByRole('button', { name: /Edit message/ })).toBeInTheDocument();
  });

  it('hides editing when the message cannot be updated', () => {
    render(<UserMessage message={message} />, { wrapper: IntlTestWrapper });

    expect(screen.queryByRole('button', { name: /Edit message/ })).not.toBeInTheDocument();
  });

  it('shows the attached file name for an attachment-only message', () => {
    const attachmentMessage: Message = {
      ...message,
      content: [
        {
          type: 'resource_link',
          uri: 'file:///workspace/report.pdf',
          name: 'report.pdf',
          _meta: { goose: { attachment: true } },
        },
      ],
    };

    render(<UserMessage message={attachmentMessage} />, { wrapper: IntlTestWrapper });

    expect(screen.getByText('report.pdf')).toBeInTheDocument();
  });

  it('carries the attached file through an in-place edit', () => {
    const onMessageUpdate = vi.fn();
    const attachmentMessage: Message = {
      ...message,
      id: 'msg-2',
      content: [
        { type: 'text', text: 'read this' },
        {
          type: 'resource_link',
          uri: 'file:///workspace/report.pdf',
          name: 'report.pdf',
          _meta: { goose: { attachment: true } },
        },
      ],
    };
    render(<UserMessage message={attachmentMessage} onMessageUpdate={onMessageUpdate} />, {
      wrapper: IntlTestWrapper,
    });

    fireEvent.click(screen.getByRole('button', { name: /Edit message/ }));
    fireEvent.change(screen.getByLabelText('Edit message content'), {
      target: { value: 'read this now' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Edit message in place' }));

    expect(onMessageUpdate).toHaveBeenCalledWith(
      'msg-2',
      'read this now',
      'edit',
      [],
      [{ path: '/workspace/report.pdf', name: 'report.pdf' }]
    );
  });
});
