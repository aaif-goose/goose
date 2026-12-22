import { type ReactNode } from 'react';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { Job, Matter } from '@patbeam/craft';
import { AiProviderContext } from '../../components/onboarding/AiProviderContext';
import type { LiveVoiceController } from '../../liveVoice/useLiveVoice';
import type { MatterFileEntry } from '../../matter/types';
import { AgentPanel } from './AgentPanel';

vi.mock('./AgentChatSession', () => ({ AgentChatSession: () => null }));
vi.mock('../../components/ChatInput', () => ({
  default: () => <textarea aria-label="New chat text" />,
}));
vi.mock('../../components/ChatInputCard', () => ({
  ChatInputCard: ({ children }: { children: ReactNode }) => <div>{children}</div>,
}));
vi.mock('../../components/LoadingGoose', () => ({ default: () => null }));
vi.mock('../../components/ConfigContext', () => ({ useConfig: () => ({ extensionsList: [] }) }));
vi.mock('../../hooks/useNavigation', () => ({ useNavigation: () => () => undefined }));
vi.mock('../../sessions', () => ({ createSession: vi.fn() }));
vi.mock('../../acp/sessions', () => ({
  acpListRecentSessions: async () => [],
  acpGetSessionListItem: async () => ({}),
}));

const resolved = async () => undefined;

async function renderPanel(missing: boolean) {
  const connect = vi.fn();
  const onOpenDocument = vi.fn();
  render(
    <AiProviderContext.Provider value={{ missing, connect }}>
      <AgentPanel
        matter={{ id: 'm1', name: 'Sensor', createdAt: '' } as Matter}
        matterFolder="/matters/sensor"
        job={{ id: 'j1', title: 'Reply', documents: [] } as unknown as Job}
        jobState={{ chats: [] }}
        matterFiles={[
          { path: 'Claims.docx', name: 'Claims.docx', kind: 'docx', sizeBytes: 10 } as MatterFileEntry,
        ]}
        isSidePanel
        agentSide="left"
        activeSessions={[]}
        liveVoice={{} as LiveVoiceController}
        onRecordJobChat={resolved}
        onSelectJobChat={resolved}
        onRenameJob={async () => null}
        onSwapSide={() => undefined}
        onHidePanel={() => undefined}
        onOpenDocument={onOpenDocument}
      />
    </AiProviderContext.Provider>
  );
  await act(async () => {});
  return { connect, onOpenDocument };
}

describe('the Agent panel without an AI provider', () => {
  it('shows how to connect a provider in place of the chat box, and still opens files', async () => {
    const { connect, onOpenDocument } = await renderPanel(true);
    expect(screen.queryByLabelText('New chat text')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Connect a provider' }));
    expect(connect).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByTitle('Open Claims.docx beside the agent'));
    expect(onOpenDocument).toHaveBeenCalledTimes(1);
  });

  it('shows the chat box with a provider', async () => {
    await renderPanel(false);
    expect(screen.getByLabelText('New chat text')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Connect a provider' })).not.toBeInTheDocument();
  });
});
