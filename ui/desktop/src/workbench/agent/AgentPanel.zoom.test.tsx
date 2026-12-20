import { type ReactNode, useEffect } from 'react';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Job, Matter, PersonJobState } from '@patbeam/craft';
import type { LiveVoiceController } from '../../liveVoice/useLiveVoice';
import { AgentPanel } from './AgentPanel';

const chat = vi.hoisted(() => ({ mounts: 0, unmounts: 0, isCentered: null as boolean | null }));

vi.mock('./AgentChatSession', () => ({
  AgentChatSession: function ChatProbe(props: { sessionId: string; isCentered: boolean }) {
    chat.isCentered = props.isCentered;
    useEffect(() => {
      chat.mounts += 1;
      return () => {
        chat.unmounts += 1;
      };
    }, []);
    return <div data-testid={`chat ${props.sessionId}`} />;
  },
}));
vi.mock('../../components/ChatInput', () => ({
  default: () => <textarea aria-label="New chat" />,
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

const MATTER = { id: 'm1', name: 'Sensor matter', createdAt: '2026-01-05T09:00:00.000Z' } as Matter;
const JOB = {
  id: 'j1',
  title: 'Reply to the office action',
  state: 'open',
  documents: [],
  createdAt: '2026-01-05T09:00:00.000Z',
} as unknown as Job;
const JOB_STATE: PersonJobState = { chats: ['chat-1'], activeChatId: 'chat-1' };
const ACTIVE_SESSIONS = [{ sessionId: 'chat-1' }];
const resolved = async () => undefined;

function panel(props: { zoomed?: boolean; hidden?: boolean; onToggleZoom?: () => void } = {}) {
  return (
    <AgentPanel
      matter={MATTER}
      matterFolder="/matters/sensor"
      job={JOB}
      jobState={JOB_STATE}
      isSidePanel
      agentSide="left"
      activeSessions={ACTIVE_SESSIONS}
      liveVoice={{} as LiveVoiceController}
      onRecordJobChat={resolved}
      onSelectJobChat={resolved}
      onRenameJob={async () => null}
      onSwapSide={() => undefined}
      onHidePanel={() => undefined}
      {...props}
    />
  );
}

async function renderPanel(props?: Parameters<typeof panel>[0]) {
  const view = render(panel(props));
  await act(async () => {});
  return view;
}

const section = () => screen.getByTestId('chat chat-1').closest('section')!;

beforeEach(() => {
  chat.mounts = 0;
  chat.unmounts = 0;
  chat.isCentered = null;
});

describe('the zoom of the Agent panel', () => {
  it('is a surface that the zoom key can find', async () => {
    await renderPanel();
    expect(section()).toHaveAttribute('data-zoom-surface', 'agent');
    expect(section()).toHaveAttribute('aria-label', 'Agent');
  });

  it('shows no zoom button without `onToggleZoom`', async () => {
    await renderPanel();
    expect(screen.queryByRole('button', { name: 'Zoom pane' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Restore layout' })).not.toBeInTheDocument();
  });

  it('shows the zoom button with its state, and a click calls the toggle', async () => {
    const onToggleZoom = vi.fn();
    await renderPanel({ onToggleZoom });
    const button = screen.getByRole('button', { name: 'Zoom pane' });
    expect(button).toHaveAttribute('aria-pressed', 'false');
    expect(button).toHaveAttribute('title', 'Zoom pane (⌘⇧↩)');
    // In a narrow window the panel has the full width already: no button there.
    expect(button).toHaveClass('hidden', 'md:inline-flex');

    fireEvent.click(button);
    expect(onToggleZoom).toHaveBeenCalledTimes(1);
  });

  it('fills the workspace when zoomed, and keeps the chat mounted', async () => {
    const onToggleZoom = vi.fn();
    const { rerender } = await renderPanel({ onToggleZoom });
    const node = section();
    const button = screen.getByRole('button', { name: 'Zoom pane' });
    expect(node.className).toContain('workbench-agent-width');
    expect(chat.isCentered).toBe(false);

    rerender(panel({ onToggleZoom, zoomed: true }));

    expect(section()).toBe(node);
    expect(node).toHaveClass('flex-1');
    expect(node.className).not.toContain('workbench-agent-width');
    expect(node.className).not.toContain('max-w');
    expect(chat.isCentered).toBe(true);
    // The same button, pressed, at each width: one click goes back.
    expect(screen.getByRole('button', { name: 'Restore layout' })).toBe(button);
    expect(button).toHaveAttribute('aria-pressed', 'true');
    expect(button).toHaveAttribute('title', 'Restore layout (⌘⇧↩)');
    expect(button).toHaveClass('bg-background-tertiary', 'text-text-primary');
    expect(button).not.toHaveClass('hidden');
    expect(screen.getByRole('button', { name: 'Move agent panel to right' })).toHaveClass(
      'md:hidden'
    );

    rerender(panel({ onToggleZoom }));

    expect(node.className).toContain('workbench-agent-width');
    expect(chat).toMatchObject({ mounts: 1, unmounts: 0, isCentered: false });
  });

  it('hides with CSS below a zoomed document pane, and keeps the chat mounted', async () => {
    const { rerender } = await renderPanel();
    const node = section();
    expect(node).not.toHaveClass('hidden');

    rerender(panel({ hidden: true }));

    expect(section()).toBe(node);
    expect(node).toHaveClass('hidden');
    expect(node).not.toHaveClass('flex');
    expect(screen.getByTestId('chat chat-1')).toBeInTheDocument();

    rerender(panel());

    expect(node).not.toHaveClass('hidden');
    expect(node).toHaveClass('flex');
    expect(chat).toMatchObject({ mounts: 1, unmounts: 0 });
  });
});
