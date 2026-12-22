import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { AiProviderContext } from '../../components/onboarding/AiProviderContext';
import { IntlTestWrapper } from '../../i18n/test-utils';
import type { LiveVoiceController } from '../../liveVoice/useLiveVoice';
import { AgentChatSession } from './AgentChatSession';

const LOAD_ERROR = vi.hoisted(
  () => 'Failed to resolve provider: Configuration value not found: GOOSE_PROVIDER'
);

vi.mock('../../hooks/useChatSession', () => {
  const chat = { messages: [], chatState: 'idle', sessionLoadError: LOAD_ERROR };
  return { useChatSession: () => chat };
});
vi.mock('../../hooks/useAutoSubmit', () => ({ useAutoSubmit: () => undefined }));
vi.mock('../../hooks/useNavigation', () => ({ useNavigation: () => () => undefined }));
vi.mock('../../components/MessageList', () => ({ default: () => null }));
vi.mock('../../components/ChatInput', () => ({ default: () => null }));

function renderChat(missing: boolean) {
  const connect = vi.fn();
  render(
    <AiProviderContext.Provider value={{ missing, connect }}>
      <AgentChatSession
        sessionId="old-chat"
        matterFolder="/matters/sensor"
        isActive
        isCentered
        liveVoice={{} as LiveVoiceController}
      />
    </AiProviderContext.Provider>,
    { wrapper: IntlTestWrapper }
  );
  return connect;
}

describe('an old chat that cannot load', () => {
  it('says how to connect a provider when there is none', () => {
    const connect = renderChat(true);
    expect(screen.queryByText(LOAD_ERROR)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Connect a provider' }));
    expect(connect).toHaveBeenCalledTimes(1);
  });

  it('shows the error and Retry when there is a provider', () => {
    renderChat(false);
    expect(screen.getByText(LOAD_ERROR)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument();
  });
});
