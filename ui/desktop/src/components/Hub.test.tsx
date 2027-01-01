/**
 * @vitest-environment jsdom
 */
import { act, render, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { MemoryRouter } from 'react-router';
import Hub from './Hub';
import { IntlTestWrapper } from '../i18n/test-utils';
import { createSession } from '../sessions';
import { UserInput } from '../types/message';
import { acpGetLiveVoiceAvailability } from '../acp/liveVoice';
import { subscribeToAcpRecovery } from '../acp/acpConnection';
import { AppEvents } from '../constants/events';
import type { DroppedFile } from '../hooks/useFileDrop';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';

type ChatInputCapture = {
  draftRef?: { current: string };
  handleSubmit: (input: UserInput) => void;
  workingDir: string;
  onWorkingDirChange: (dir: string) => void;
  liveVoice?: {
    availability: { status: string; message: string } | null;
    start: () => Promise<void>;
  };
  onNextChatExtensionDraftChange?: (draft: { selectedNames: Set<string> }) => void;
};

type Session = Awaited<ReturnType<typeof createSession>>;

const liveVoice: LiveVoiceController = {
  activeSessionId: null,
  liveVoiceSessionId: null,
  phase: 'idle',
  muted: false,
  start: vi.fn(),
  stop: vi.fn(),
  toggleMute: vi.fn(),
};

const captured = vi.hoisted(() => ({ chatInput: null as ChatInputCapture | null }));

vi.mock('./ChatInput', () => ({
  default: (props: ChatInputCapture) => {
    captured.chatInput = props;
    return <div data-testid="chat-input" />;
  },
}));

vi.mock('./LoadingGoose', () => ({ default: () => <div /> }));

vi.mock('./ConfigContext', () => ({
  useConfig: () => ({ extensionsList: [] }),
}));

vi.mock('../sessions', () => ({ createSession: vi.fn() }));

vi.mock('../utils/workingDir', () => ({
  getInitialWorkingDir: () => '/tmp/goose',
  getEffectiveWorkingDir: (inheritedWorkingDir?: string) =>
    Promise.resolve(inheritedWorkingDir ?? '/tmp/goose'),
}));

vi.mock('../utils/nextChatExtensions', () => ({
  createNextChatExtensionDraft: () => ({}),
  selectNextChatExtensions: () => [],
}));

vi.mock('../acp/errors', () => ({ formatAcpError: (error: unknown) => String(error) }));

vi.mock('../toasts', () => ({ toastError: vi.fn() }));

vi.mock('../acp/liveVoice', () => ({ acpGetLiveVoiceAvailability: vi.fn() }));

vi.mock('../acp/acpConnection', () => ({ subscribeToAcpRecovery: vi.fn() }));

const DRAFT = 'a half-written thought';
const TYPED_WHILE_STARTING = 'and one more thought';

/** Holds session creation open, so the test can edit the draft while it is pending. */
function pendingSession() {
  const settle: { started?: () => void; failed?: () => void } = {};
  vi.mocked(createSession).mockImplementation(
    () =>
      new Promise<Session>((resolve, reject) => {
        settle.started = () => resolve({ id: 'session-1' } as Session);
        settle.failed = () => reject(new Error('no agent'));
      })
  );
  return settle;
}

function renderHub(
  draftRef: { current: string },
  setView = vi.fn(),
  initialWorkingDir?: string,
  filesRef?: { current: DroppedFile[] }
) {
  return render(
    <IntlTestWrapper>
      <MemoryRouter initialEntries={[{ pathname: '/', state: { workingDir: initialWorkingDir } }]}>
        <Hub setView={setView} draftRef={draftRef} filesRef={filesRef} liveVoice={liveVoice} />
      </MemoryRouter>
    </IntlTestWrapper>
  );
}

async function submit() {
  await act(async () => {
    captured.chatInput?.handleSubmit({ msg: DRAFT, images: [] });
  });
}

describe('Hub', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    liveVoice.activeSessionId = null;
    liveVoice.liveVoiceSessionId = null;
    liveVoice.phase = 'idle';
    captured.chatInput = null;
    vi.mocked(acpGetLiveVoiceAvailability).mockRejectedValue(new Error('ACP unavailable'));
    vi.mocked(subscribeToAcpRecovery).mockReturnValue(() => undefined);
  });

  it.each([undefined, '/projects/payments'])(
    'starts in the inherited folder unless another folder is selected (%s)',
    async (selectedDir) => {
      vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);
      renderHub({ current: '' }, vi.fn(), '/projects/website');

      await waitFor(() => expect(captured.chatInput?.workingDir).toBe('/projects/website'));
      if (selectedDir) {
        await act(async () => captured.chatInput?.onWorkingDirChange(selectedDir));
      }
      await submit();
      expect(createSession).toHaveBeenCalledWith(selectedDir ?? '/projects/website', {
        allExtensions: [],
      });
    }
  );

  it('requests Live voice availability again after ACP recovers', async () => {
    let recoveryChanged: ((recovering: boolean) => void) | undefined;
    const available = { status: 'ready' as const, message: 'Start Live voice' };
    vi.mocked(acpGetLiveVoiceAvailability)
      .mockRejectedValueOnce(new Error('ACP disconnected'))
      .mockResolvedValueOnce(available);
    vi.mocked(subscribeToAcpRecovery).mockImplementation((listener) => {
      recoveryChanged = listener;
      return () => undefined;
    });

    renderHub({ current: '' });
    await waitFor(() => expect(acpGetLiveVoiceAvailability).toHaveBeenCalledTimes(1));

    act(() => recoveryChanged?.(true));
    act(() => recoveryChanged?.(false));

    await waitFor(() => {
      expect(acpGetLiveVoiceAvailability).toHaveBeenCalledTimes(2);
      expect(captured.chatInput?.liveVoice?.availability).toEqual(available);
    });
  });

  it('returns to the session with the active Live voice interaction', async () => {
    const setView = vi.fn();
    liveVoice.activeSessionId = 'session-with-live-voice';
    renderHub({ current: '' }, setView);

    await act(async () => captured.chatInput?.liveVoice?.start?.());

    expect(setView).toHaveBeenCalledWith('pair', {
      resumeSessionId: 'session-with-live-voice',
    });
    expect(createSession).not.toHaveBeenCalled();
  });

  it('starts a chat with no extensions when the user cleared the picker', async () => {
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);
    renderHub({ current: '' });

    // Touching the picker is what turns "not specified" into a real choice, and
    // clearing it is the case the composer already promises in a toast.
    await act(async () => {
      captured.chatInput?.onNextChatExtensionDraftChange?.({ selectedNames: new Set() });
    });
    await submit();

    expect(createSession).toHaveBeenCalledWith('/tmp/goose', { extensionConfigs: [] });
  });

  it('leaves the set unspecified when the picker was never touched', async () => {
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);
    renderHub({ current: '' });

    await submit();

    expect(createSession).toHaveBeenCalledWith('/tmp/goose', { allExtensions: [] });
  });

  it('hands the draft to the input', () => {
    const draftRef = { current: DRAFT };
    renderHub(draftRef);

    expect(captured.chatInput?.draftRef).toBe(draftRef);
  });

  it('drops the draft once the chat starts', async () => {
    const session = pendingSession();
    const draftRef = { current: DRAFT };
    renderHub(draftRef);

    await submit();
    await act(async () => session.started?.());

    expect(draftRef.current).toBe('');
  });

  it('keeps the draft when the chat fails to start', async () => {
    const session = pendingSession();
    const draftRef = { current: DRAFT };
    renderHub(draftRef);

    await submit();
    await act(async () => session.failed?.());

    expect(draftRef.current).toBe(DRAFT);
  });

  // The input stays editable while the session is being created, so what is in the
  // draft when creation ends is not necessarily what was submitted.
  it('keeps text typed while the chat was starting', async () => {
    const session = pendingSession();
    const draftRef = { current: DRAFT };
    renderHub(draftRef);

    await submit();
    draftRef.current = TYPED_WHILE_STARTING;
    await act(async () => session.started?.());

    expect(draftRef.current).toBe(TYPED_WHILE_STARTING);
  });

  it('keeps text typed while a failing chat was starting', async () => {
    const session = pendingSession();
    const draftRef = { current: DRAFT };
    renderHub(draftRef);

    await submit();
    draftRef.current = TYPED_WHILE_STARTING;
    await act(async () => session.failed?.());

    expect(draftRef.current).toBe(TYPED_WHILE_STARTING);
  });

  it('leaves the draft empty when the input was cleared while the chat was starting', async () => {
    const session = pendingSession();
    const draftRef = { current: DRAFT };
    renderHub(draftRef);

    await submit();
    draftRef.current = '';
    await act(async () => session.failed?.());

    expect(draftRef.current).toBe('');
  });

  it('forwards attachments from the composer into the new session', async () => {
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);
    const setView = vi.fn();
    const created: CustomEvent[] = [];
    const listener = (event: Event) => created.push(event as CustomEvent);
    window.addEventListener(AppEvents.ADD_ACTIVE_SESSION, listener);
    renderHub({ current: '' }, setView);

    const attachments = [{ path: '/workspace/report.pdf', name: 'report.pdf' }];
    await act(async () => {
      captured.chatInput?.handleSubmit({ msg: '', images: [], attachments });
    });
    window.removeEventListener(AppEvents.ADD_ACTIVE_SESSION, listener);

    expect(setView).toHaveBeenCalledWith('pair', {
      disableAnimation: true,
      resumeSessionId: 'session-1',
      initialMessage: { msg: '', images: [], attachments },
    });
    expect(created.some((event) => event.detail?.initialMessage?.attachments?.length === 1)).toBe(
      true
    );
  });

  it('clears submitted files from the shared ref but keeps ones added meanwhile', async () => {
    const settle = pendingSession();
    const submitted: DroppedFile = {
      id: 'picked-1',
      path: '/workspace/report.pdf',
      name: 'report.pdf',
      type: 'application/pdf',
      isImage: false,
    };
    const addedMeanwhile: DroppedFile = {
      id: 'picked-2',
      path: '/workspace/other.pdf',
      name: 'other.pdf',
      type: 'application/pdf',
      isImage: false,
    };
    const filesRef = { current: [submitted] };
    renderHub({ current: '' }, vi.fn(), undefined, filesRef);

    await act(async () => {
      captured.chatInput?.handleSubmit({
        msg: '',
        images: [],
        attachments: [{ path: submitted.path, name: submitted.name }],
      });
    });
    filesRef.current = [submitted, addedMeanwhile];
    await act(async () => settle.started?.());

    expect(filesRef.current.map((file) => file.id)).toEqual(['picked-2']);
  });
});
