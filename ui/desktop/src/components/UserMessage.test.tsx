import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import { withAttachmentLabel, type Message } from '../types/message';
import UserMessage from './UserMessage';

const message: Message = {
  content: [{ type: 'text', text: 'Find all callers of load_session' }],
  created: Date.now(),
  id: 'msg-1',
  metadata: { agentVisible: true, userVisible: true },
  role: 'user',
};

describe('UserMessage', () => {
  it.each(['edit', 'fork'] as const)('allows %s with only a retained document', (mode) => {
    const onMessageUpdate = vi.fn();
    const sent = withAttachmentLabel(message, {
      id: 'file',
      name: 'report.pdf',
      mimeType: 'application/pdf',
    });
    render(<UserMessage message={sent} onMessageUpdate={onMessageUpdate} />, {
      wrapper: IntlTestWrapper,
    });
    fireEvent.click(screen.getByRole('button', { name: /Edit message/ }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '' } });
    fireEvent.click(
      screen.getByRole('button', {
        name: mode === 'edit' ? /Edit message in place/ : /Fork session with edited message/,
      })
    );
    expect(onMessageUpdate).toHaveBeenCalledWith(message.id, '', mode, []);
  });

  it('still rejects an empty message without a document', () => {
    const onMessageUpdate = vi.fn();
    render(<UserMessage message={message} onMessageUpdate={onMessageUpdate} />, {
      wrapper: IntlTestWrapper,
    });
    fireEvent.click(screen.getByRole('button', { name: /Edit message/ }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '' } });
    fireEvent.click(screen.getByRole('button', { name: /Edit message in place/ }));
    expect(onMessageUpdate).not.toHaveBeenCalled();
    expect(screen.getByText('Message cannot be empty')).toBeInTheDocument();
  });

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
});
