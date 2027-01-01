import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  snapshot: undefined as unknown,
  submitMessage: vi.fn(),
}));

vi.mock('../acp/chatSessionController', () => ({
  acpChatSessionController: {
    submitMessage: mocks.submitMessage,
    loadSession: vi.fn(),
    restoreSession: vi.fn(),
  },
}));

vi.mock('../acp/chatSessionStore', () => ({
  useAcpChatSessionSnapshot: () => mocks.snapshot,
  acpChatSessionStore: { getSnapshot: () => mocks.snapshot },
  acpChatSessionActions: { setMessages: vi.fn() },
}));

vi.mock('../acp/acpConnection', () => ({
  isAcpRecovering: () => false,
}));

import { useChatSession } from './useChatSession';
import { IntlTestWrapper } from '../i18n/test-utils';
import { ChatState } from '../types/chatState';
import { createUserMessage, type Message } from '../types/message';

function assistantMessage(text: string): Message {
  return {
    id: 'assistant-1',
    role: 'assistant',
    created: 0,
    content: [{ type: 'text', text }],
    metadata: { userVisible: true, agentVisible: true },
  };
}

function renderChatSession(messages: Message[]) {
  mocks.snapshot = {
    session: { id: 'sess-1' },
    messages,
    chatState: ChatState.Idle,
    pendingCancelPromptAttemptId: null,
    activeRunId: null,
  };
  return renderHook(() => useChatSession({ sessionId: 'sess-1', onStreamFinish: vi.fn() }), {
    wrapper: IntlTestWrapper,
  });
}

describe('useChatSession handleSubmit', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('does not send the last assistant message as a new prompt on an empty submit', async () => {
    const { result } = renderChatSession([
      createUserMessage('Question'),
      assistantMessage('Answer'),
    ]);

    await act(() => result.current.handleSubmit({ msg: '', images: [] }));

    expect(mocks.submitMessage).not.toHaveBeenCalled();
  });

  it('sends the last user message again on an empty submit', async () => {
    const question = createUserMessage('Question');
    const { result } = renderChatSession([question]);

    await act(() => result.current.handleSubmit({ msg: '', images: [] }));

    expect(mocks.submitMessage).toHaveBeenCalledTimes(1);
    expect(mocks.submitMessage).toHaveBeenCalledWith('sess-1', question, expect.anything());
  });
});

describe('useChatSession power save blocker', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('starts power save blocker while task is running and stops when idle', () => {
    const startSpy = vi.mocked(window.electron.startPowerSaveBlocker);
    const stopSpy = vi.mocked(window.electron.stopPowerSaveBlocker);

    const baseSnapshot = {
      session: { id: 'sess-1' },
      messages: [],
      chatState: ChatState.Idle,
      pendingCancelPromptAttemptId: null,
      activeRunId: null,
    };
    mocks.snapshot = baseSnapshot;

    const { rerender } = renderHook(
      () => useChatSession({ sessionId: 'sess-1', onStreamFinish: vi.fn() }),
      { wrapper: IntlTestWrapper }
    );

    expect(startSpy).not.toHaveBeenCalled();

    mocks.snapshot = { ...baseSnapshot, chatState: ChatState.Thinking };
    rerender();
    expect(startSpy).toHaveBeenCalledTimes(1);
    expect(startSpy).toHaveBeenCalledWith('sess-1');
    expect(stopSpy).not.toHaveBeenCalled();

    // Transitioning Thinking -> Streaming keeps the blocker active without flapping
    mocks.snapshot = { ...baseSnapshot, chatState: ChatState.Streaming };
    rerender();
    expect(startSpy).toHaveBeenCalledTimes(1);
    expect(stopSpy).not.toHaveBeenCalled();

    mocks.snapshot = { ...baseSnapshot, chatState: ChatState.Idle };
    rerender();
    expect(stopSpy).toHaveBeenCalledTimes(1);
    expect(stopSpy).toHaveBeenCalledWith('sess-1');
  });

  it('releases power save blocker after the 15-minute safety timeout', () => {
    const startSpy = vi.mocked(window.electron.startPowerSaveBlocker);
    const stopSpy = vi.mocked(window.electron.stopPowerSaveBlocker);

    mocks.snapshot = {
      session: { id: 'sess-1' },
      messages: [],
      chatState: ChatState.Streaming,
      pendingCancelPromptAttemptId: null,
      activeRunId: 'run-1',
    };

    const { unmount } = renderHook(
      () => useChatSession({ sessionId: 'sess-1', onStreamFinish: vi.fn() }),
      { wrapper: IntlTestWrapper }
    );

    expect(startSpy).toHaveBeenCalledTimes(1);
    expect(stopSpy).not.toHaveBeenCalled();

    vi.advanceTimersByTime(15 * 60 * 1000);
    expect(stopSpy).toHaveBeenCalledTimes(1);

    unmount();
  });
});
