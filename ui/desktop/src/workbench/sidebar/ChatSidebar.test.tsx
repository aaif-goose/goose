import { useRef } from 'react';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Job, PersonJobState } from '@patbeam/craft';
import { AppEvents } from '../../constants/events';
import { PanelResizeHandle } from '../panes/PanelResizeHandle';
import {
  CHAT_SIDEBAR_BOUNDS,
  CHAT_SIDEBAR_STORAGE_KEY,
  CHAT_SIDEBAR_WIDTH_VARIABLE,
  ChatSidebar,
  formatCompactRelativeTime,
  readChatSidebarState,
  useChatSidebarState,
  type ChatSessionMeta,
} from './index';

const JOBS: Job[] = [
  {
    id: 'j1',
    title: 'Reply to Art. 94(3)',
    state: 'in_progress',
    documents: ['D1.pdf'],
    createdAt: '2026-01-05T09:00:00.000Z',
  },
  {
    id: 'j2',
    title: 'Filing pair & EPO checks',
    state: 'to_do',
    documents: [],
    createdAt: '2026-01-06T09:00:00.000Z',
  },
];

const JOB_STATES: Record<string, PersonJobState> = {
  j1: { chats: ['c1', 'c2'], activeChatId: 'c1' },
  j2: { chats: ['c3'], activeChatId: 'c3' },
};

const SESSION_META: Record<string, ChatSessionMeta> = {
  c1: { title: 'Claim 1 novelty vs D1', updatedAt: new Date(Date.now() - 30_000).toISOString() },
  c2: { title: 'Basis check: Shore A', updatedAt: new Date(Date.now() - 15 * 60_000).toISOString() },
  c3: {
    title: 'Pre-filing formal check',
    updatedAt: new Date(Date.now() - 3 * 3600_000).toISOString(),
  },
};

function ResizeHost() {
  const containerRef = useRef<HTMLDivElement>(null);
  const sidebar = useChatSidebarState();
  return (
    <div ref={containerRef} data-testid="resize-host">
      <div data-testid="sidebar-open">{String(sidebar.open)}</div>
      <PanelResizeHandle
        label="Width of the chat sidebar"
        edge="right"
        width={sidebar.width}
        bounds={CHAT_SIDEBAR_BOUNDS}
        variable={CHAT_SIDEBAR_WIDTH_VARIABLE}
        containerRef={containerRef}
        onWidthChange={sidebar.setWidth}
        onCollapse={() => sidebar.setOpen(false)}
      />
    </div>
  );
}

beforeEach(() => {
  window.localStorage.clear();
  Element.prototype.setPointerCapture = vi.fn();
});

describe('ChatSidebar', () => {
  it('renders collapsible job folders with chats and selects chats across jobs', () => {
    const onSelectChat = vi.fn();
    const onNewChat = vi.fn();

    render(
      <ChatSidebar
        matterName="EP 21 000 000.0"
        jobs={JOBS}
        activeJobId="j1"
        activeChatId="c1"
        jobStates={JOB_STATES}
        sessionMetaById={SESSION_META}
        open={true}
        onClose={vi.fn()}
        onSelectChat={onSelectChat}
        onNewChat={onNewChat}
        onRenameChat={vi.fn(async () => undefined)}
        onRemoveChat={vi.fn(async () => undefined)}
      />
    );

    expect(screen.getByTestId('sidebar-chat-c1')).toHaveAttribute('aria-current', 'page');
    expect(screen.getByText('Claim 1 novelty vs D1')).toBeInTheDocument();
    expect(screen.getByText('Pre-filing formal check')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('sidebar-chat-c3'));
    expect(onSelectChat).toHaveBeenCalledWith('j2', 'c3');

    fireEvent.click(screen.getByTestId('sidebar-job-new-chat-j2'));
    expect(onNewChat).toHaveBeenCalledWith('j2');

    // Collapsing a job hides its chats and shows the count
    fireEvent.click(screen.getByRole('button', { name: 'Reply to Art. 94(3)' }));
    expect(screen.queryByTestId('sidebar-chat-c1')).not.toBeInTheDocument();
    expect(screen.getByText('2')).toBeInTheDocument();
  });

  it('filters chats live via search and clears with Escape', () => {
    render(
      <ChatSidebar
        matterName="EP 21 000 000.0"
        jobs={JOBS}
        activeJobId="j1"
        activeChatId="c1"
        jobStates={JOB_STATES}
        sessionMetaById={SESSION_META}
        open={true}
        onClose={vi.fn()}
        onSelectChat={vi.fn()}
        onNewChat={vi.fn()}
        onRenameChat={vi.fn(async () => undefined)}
        onRemoveChat={vi.fn(async () => undefined)}
      />
    );

    const search = screen.getByTestId('chat-sidebar-search');
    fireEvent.change(search, { target: { value: 'Shore' } });

    expect(screen.getByTestId('sidebar-chat-c2')).toBeInTheDocument();
    expect(screen.queryByTestId('sidebar-chat-c1')).not.toBeInTheDocument();
    expect(screen.queryByTestId('sidebar-chat-c3')).not.toBeInTheDocument();

    fireEvent.keyDown(search, { key: 'Escape' });
    expect(screen.getByTestId('sidebar-chat-c1')).toBeInTheDocument();
  });

  it('supports inline rename and removing a chat from its job', async () => {
    const onRenameChat = vi.fn(async () => undefined);
    const onRemoveChat = vi.fn(async () => undefined);

    render(
      <ChatSidebar
        matterName="EP 21 000 000.0"
        jobs={JOBS}
        activeJobId="j1"
        activeChatId="c1"
        jobStates={JOB_STATES}
        sessionMetaById={SESSION_META}
        open={true}
        onClose={vi.fn()}
        onSelectChat={vi.fn()}
        onNewChat={vi.fn()}
        onRenameChat={onRenameChat}
        onRemoveChat={onRemoveChat}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'Rename Claim 1 novelty vs D1' }));
    const input = screen.getByRole('textbox', { name: 'Rename chat' });
    fireEvent.change(input, { target: { value: 'Novelty over D1 & D2' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(onRenameChat).toHaveBeenCalledWith('c1', 'Novelty over D1 & D2');

    fireEvent.click(screen.getByRole('button', { name: 'Remove Basis check: Shore A' }));
    expect(onRemoveChat).toHaveBeenCalledWith('j1', 'c2');
  });

  it('tracks live streaming and unread completion dots from session status events', () => {
    render(
      <ChatSidebar
        matterName="EP 21 000 000.0"
        jobs={JOBS}
        activeJobId="j1"
        activeChatId="c1"
        jobStates={JOB_STATES}
        sessionMetaById={SESSION_META}
        open={true}
        onClose={vi.fn()}
        onSelectChat={vi.fn()}
        onNewChat={vi.fn()}
        onRenameChat={vi.fn(async () => undefined)}
        onRemoveChat={vi.fn(async () => undefined)}
      />
    );

    act(() => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_STATUS_UPDATE, {
          detail: { sessionId: 'c2', streamState: 'streaming' },
        })
      );
    });
    expect(screen.getByLabelText('Working')).toBeInTheDocument();

    act(() => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_STATUS_UPDATE, {
          detail: { sessionId: 'c2', streamState: 'idle' },
        })
      );
    });
    expect(screen.getByLabelText('Finished')).toBeInTheDocument();
  });

  it('renders nothing when collapsed or hidden by zoom', () => {
    const { rerender } = render(
      <ChatSidebar
        matterName="EP 21 000 000.0"
        jobs={JOBS}
        activeJobId="j1"
        activeChatId="c1"
        jobStates={JOB_STATES}
        sessionMetaById={SESSION_META}
        open={false}
        onClose={vi.fn()}
        onSelectChat={vi.fn()}
        onNewChat={vi.fn()}
        onRenameChat={vi.fn(async () => undefined)}
        onRemoveChat={vi.fn(async () => undefined)}
      />
    );
    expect(screen.queryByTestId('chat-sidebar')).not.toBeInTheDocument();

    rerender(
      <ChatSidebar
        matterName="EP 21 000 000.0"
        jobs={JOBS}
        activeJobId="j1"
        activeChatId="c1"
        jobStates={JOB_STATES}
        sessionMetaById={SESSION_META}
        open={true}
        hidden={true}
        onClose={vi.fn()}
        onSelectChat={vi.fn()}
        onNewChat={vi.fn()}
        onRenameChat={vi.fn(async () => undefined)}
        onRemoveChat={vi.fn(async () => undefined)}
      />
    );
    expect(screen.queryByTestId('chat-sidebar')).not.toBeInTheDocument();
  });
});

describe('chatSidebarState and drag-to-collapse', () => {
  it('persists width changes and collapses when dragged well past the minimum width', () => {
    render(<ResizeHost />);
    const handle = screen.getByRole('separator', { name: 'Width of the chat sidebar' });

    expect(handle).toHaveAttribute('aria-valuenow', '248');
    expect(screen.getByTestId('sidebar-open')).toHaveTextContent('true');

    // Drag wider
    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: 250 });
    fireEvent.pointerMove(handle, { pointerId: 1, clientX: 310 });
    fireEvent.pointerUp(handle, { pointerId: 1, clientX: 310 });

    expect(handle).toHaveAttribute('aria-valuenow', '308');
    expect(JSON.parse(window.localStorage.getItem(CHAT_SIDEBAR_STORAGE_KEY) ?? '{}')).toEqual({
      open: true,
      width: 308,
    });

    // Drag far left below collapse threshold (< 200 * 0.65 = 130): collapses while keeping saved width
    fireEvent.pointerDown(handle, { button: 0, pointerId: 2, clientX: 308 });
    fireEvent.pointerMove(handle, { pointerId: 2, clientX: 80 });
    fireEvent.pointerUp(handle, { pointerId: 2, clientX: 80 });

    expect(screen.getByTestId('sidebar-open')).toHaveTextContent('false');
    expect(JSON.parse(window.localStorage.getItem(CHAT_SIDEBAR_STORAGE_KEY) ?? '{}')).toEqual({
      open: false,
      width: 308,
    });
  });

  it('safely reads malformed storage and formats compact relative timestamps', () => {
    expect(readChatSidebarState(undefined)).toEqual({ open: true, width: 248 });
    window.localStorage.setItem(CHAT_SIDEBAR_STORAGE_KEY, '{bad-json');
    expect(readChatSidebarState(window.localStorage)).toEqual({ open: true, width: 248 });

    const now = Date.parse('2026-12-25T12:00:00.000Z');
    expect(formatCompactRelativeTime('2026-12-25T11:59:30.000Z', now)).toBe('now');
    expect(formatCompactRelativeTime('2026-12-25T11:46:00.000Z', now)).toBe('14m');
    expect(formatCompactRelativeTime('2026-12-25T10:00:00.000Z', now)).toBe('2h');
    expect(formatCompactRelativeTime('2026-12-22T12:00:00.000Z', now)).toBe('3d');
  });
});
