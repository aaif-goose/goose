import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import MessageQueue, { type QueuedMessage } from './MessageQueue';

function renderQueue(message: QueuedMessage) {
  return render(
    <MessageQueue queuedMessages={[message]} onRemoveMessage={vi.fn()} onClearQueue={vi.fn()} />,
    { wrapper: IntlTestWrapper }
  );
}

describe('MessageQueue', () => {
  it('shows the attached file name when a queued message has no text', () => {
    renderQueue({
      id: 'queued-1',
      content: '',
      timestamp: 0,
      images: [],
      attachments: [{ path: '/workspace/report.pdf', name: 'report.pdf' }],
    });

    expect(screen.getByText('report.pdf')).toBeInTheDocument();
  });

  it('shows text and attached file names together', () => {
    renderQueue({
      id: 'queued-2',
      content: 'summarise this',
      timestamp: 0,
      images: [],
      attachments: [{ path: '/workspace/report.pdf', name: 'report.pdf' }],
    });

    expect(screen.getByText('summarise this · report.pdf')).toBeInTheDocument();
  });
});
