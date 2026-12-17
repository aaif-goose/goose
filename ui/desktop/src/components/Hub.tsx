/**
 * Hub Component
 *
 * The empty-chat landing screen. Visually it's "Pair with no messages yet" —
 * a large time + greeting above a centered, narrower ChatInput. Enter
 * navigates to /pair immediately; Pair creates the session in the background.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { useLocation } from 'react-router';
import { defineMessages, useIntl } from '../i18n';
import { AppEvents } from '../constants/events';
import ChatInput from './ChatInput';
import { ChatInputCard } from './ChatInputCard';
import { ChatState } from '../types/chatState';
import 'react-toastify/dist/ReactToastify.css';
import { rememberHubSubmit, takeHubSubmit, View, ViewOptions } from '../utils/navigationUtils';
import { useConfig } from './ConfigContext';
import { getEffectiveWorkingDir, getInitialWorkingDir } from '../utils/workingDir';
import { createSession } from '../sessions';
import { acpDeleteSession } from '../acp/sessions';
import LoadingGoose from './LoadingGoose';
import { UserInput } from '../types/message';
import {
  createNextChatExtensionDraft,
  selectNextChatExtensions,
  type NextChatExtensionDraft,
} from '../utils/nextChatExtensions';
import { formatAcpError } from '../acp/errors';
import { toastError } from '../toasts';
import { formatClockDisplay } from '../utils/timeUtils';
import { acpGetLiveVoiceAvailability } from '../acp/liveVoice';
import type { LiveVoiceAvailabilityResponse_unstable } from '@aaif/goose-acp-client';
import { subscribeToAcpRecovery } from '../acp/acpConnection';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';

const i18n = defineMessages({
  goodMorning: { id: 'hub.goodMorning', defaultMessage: 'Good morning' },
  goodAfternoon: { id: 'hub.goodAfternoon', defaultMessage: 'Good afternoon' },
  goodEvening: { id: 'hub.goodEvening', defaultMessage: 'Good evening' },
});

function useClock() {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const interval = setInterval(() => setNow(new Date()), 30_000);
    return () => clearInterval(interval);
  }, []);

  return formatClockDisplay(now);
}

export default function Hub({
  setView,
  draftRef,
  liveVoice,
}: {
  setView: (view: View, viewOptions?: ViewOptions) => void;
  /** Unsent input of this screen, kept above the route outlet across the unmount. */
  draftRef: RefObject<string>;
  liveVoice: LiveVoiceController;
}) {
  const intl = useIntl();
  const { state } = useLocation();
  const locationWorkingDir = (state as { workingDir?: string } | null)?.workingDir;
  const { extensionsList } = useConfig();
  const [restoredSubmit] = useState(() => takeHubSubmit(draftRef));
  const pendingSubmit = restoredSubmit;
  const inheritedWorkingDir = pendingSubmit?.inheritedWorkingDir ?? locationWorkingDir;
  const [workingDir, setWorkingDir] = useState(
    pendingSubmit?.workingDir ?? inheritedWorkingDir ?? getInitialWorkingDir()
  );
  const userSelectedWorkingDirRef = useRef(pendingSubmit?.workingDir !== undefined);
  const creatingVoiceRef = useRef(false);
  const voiceGenerationRef = useRef(0);
  const [isCreatingVoice, setIsCreatingVoice] = useState(false);
  const [liveVoiceAvailability, setLiveVoiceAvailability] =
    useState<LiveVoiceAvailabilityResponse_unstable | null>(null);
  const [nextChatExtensionDraft, setNextChatExtensionDraft] =
    useState<NextChatExtensionDraft | null>(pendingSubmit?.extensionDraft ?? null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const { time, meridiem, hour } = useClock();

  // Re-resolve the working dir on mount: GOOSE_WORKING_DIR is fixed at window
  // creation, so a configured remote directory may have changed since then.
  useEffect(() => {
    let active = true;
    void getEffectiveWorkingDir(inheritedWorkingDir).then((dir) => {
      if (active && !userSelectedWorkingDirRef.current) setWorkingDir(dir);
    });
    return () => {
      active = false;
    };
  }, [inheritedWorkingDir]);

  useEffect(() => {
    return () => {
      voiceGenerationRef.current += 1;
    };
  }, []);

  useEffect(() => {
    let requestGeneration = 0;
    const requestAvailability = async () => {
      const generation = ++requestGeneration;
      try {
        const availability = await acpGetLiveVoiceAvailability();
        if (generation === requestGeneration) {
          setLiveVoiceAvailability(availability);
        }
      } catch {
        if (generation === requestGeneration) {
          setLiveVoiceAvailability(null);
        }
      }
    };

    void requestAvailability();
    const unsubscribe = subscribeToAcpRecovery((recovering) => {
      if (!recovering) {
        void requestAvailability();
      }
    });

    return () => {
      requestGeneration += 1;
      unsubscribe();
    };
  }, []);

  const greeting = useMemo(() => {
    if (hour < 12) return intl.formatMessage(i18n.goodMorning);
    if (hour < 18) return intl.formatMessage(i18n.goodAfternoon);
    return intl.formatMessage(i18n.goodEvening);
  }, [intl, hour]);

  const draftForMenu = useMemo(
    () => nextChatExtensionDraft ?? createNextChatExtensionDraft(extensionsList),
    [extensionsList, nextChatExtensionDraft]
  );

  // rAF is more reliable than autoFocus across async render boundaries.
  useEffect(() => {
    const frameId = requestAnimationFrame(() => {
      inputRef.current?.focus();
    });
    return () => cancelAnimationFrame(frameId);
  }, []);

  const handleNextChatExtensionDraftChange = useCallback((draft: NextChatExtensionDraft) => {
    setNextChatExtensionDraft(draft);
  }, []);

  const handleWorkingDirChange = useCallback((dir: string) => {
    userSelectedWorkingDirRef.current = true;
    setWorkingDir(dir);
  }, []);

  const handleSubmit = (input: UserInput) => {
    if (creatingVoiceRef.current) return;
    const { msg: userMessage, images } = input;
    if (!(images.length > 0 || userMessage.trim())) return;

    // ChatInput only clears this draft when sessionId !== null, so the text
    // stays put until Pair clears it after session/new succeeds. Images and
    // Hub options are not in that string; Pair puts them back if creation fails.
    const explicitWorkingDir = userSelectedWorkingDirRef.current ? workingDir : undefined;
    rememberHubSubmit(draftRef, {
      text: userMessage,
      images,
      ...(explicitWorkingDir
        ? { workingDir: explicitWorkingDir }
        : inheritedWorkingDir
          ? { inheritedWorkingDir }
          : {}),
      extensionDraft: nextChatExtensionDraft,
    });
    const sessionOptions = nextChatExtensionDraft
      ? { extensionConfigs: selectNextChatExtensions(extensionsList, nextChatExtensionDraft) }
      : {};

    setView('pair', {
      disableAnimation: true,
      fromHub: true,
      initialMessage: { msg: userMessage, images },
      // An explicit pick is the directory to use. An inherited folder is not
      // final: Pair still re-resolves it against the backend.
      ...(explicitWorkingDir
        ? { workingDir: explicitWorkingDir }
        : inheritedWorkingDir
          ? { inheritedWorkingDir }
          : {}),
      ...sessionOptions,
    });
  };

  const handleStartLiveVoice = async () => {
    if (liveVoice.activeSessionId) {
      setView('pair', { resumeSessionId: liveVoice.activeSessionId });
      return;
    }
    if (creatingVoiceRef.current) return;

    creatingVoiceRef.current = true;
    setIsCreatingVoice(true);
    const generation = ++voiceGenerationRef.current;
    const sessionOptions = nextChatExtensionDraft
      ? { extensionConfigs: selectNextChatExtensions(extensionsList, nextChatExtensionDraft) }
      : { allExtensions: extensionsList };

    try {
      const dir = userSelectedWorkingDirRef.current
        ? workingDir
        : await getEffectiveWorkingDir(inheritedWorkingDir);
      if (generation !== voiceGenerationRef.current) return;

      const session = await createSession(dir, sessionOptions);
      if (generation !== voiceGenerationRef.current) {
        void acpDeleteSession(session.id).catch(() => {});
        return;
      }
      setNextChatExtensionDraft(null);
      window.dispatchEvent(new CustomEvent(AppEvents.SESSION_CREATED));
      window.dispatchEvent(
        new CustomEvent(AppEvents.ADD_ACTIVE_SESSION, {
          detail: { sessionId: session.id },
        })
      );
      setView('pair', {
        disableAnimation: true,
        resumeSessionId: session.id,
        startLiveVoice: true,
      });
    } catch (error) {
      if (generation !== voiceGenerationRef.current) return;
      console.error('Failed to create session:', error);
      toastError({ title: "Couldn't start chat", msg: formatAcpError(error) });
    } finally {
      if (generation === voiceGenerationRef.current) {
        creatingVoiceRef.current = false;
        setIsCreatingVoice(false);
      }
    }
  };

  return (
    <div className="flex flex-col h-full min-h-0 items-center justify-center px-6 relative">
      <div className="w-full max-w-3xl">
        <div className="flex items-baseline gap-2 mb-1">
          <span className="text-6xl font-light text-text-primary tracking-tight tabular-nums">
            {time}
          </span>
          {meridiem ? (
            <span className="text-2xl font-light text-text-secondary">{meridiem}</span>
          ) : null}
        </div>
        <p className="text-xl text-text-secondary mb-6">{greeting}</p>

        <ChatInputCard>
          <ChatInput
            sessionId={null}
            draftRef={draftRef}
            handleSubmit={handleSubmit}
            chatState={isCreatingVoice ? ChatState.LoadingConversation : ChatState.Idle}
            hasActiveRun={false}
            onStop={() => {}}
            initialValue=""
            initialImages={pendingSubmit?.images}
            setView={setView}
            totalTokens={0}
            accumulatedInputTokens={0}
            accumulatedOutputTokens={0}
            droppedFiles={[]}
            onFilesProcessed={() => {}}
            messages={[]}
            disableAnimation={false}
            workingDir={workingDir}
            onWorkingDirChange={handleWorkingDirChange}
            inputRef={inputRef}
            nextChatExtensionDraft={draftForMenu}
            onNextChatExtensionDraftChange={handleNextChatExtensionDraftChange}
            liveVoice={{
              availability: isCreatingVoice ? null : liveVoiceAvailability,
              phase: 'idle',
              muted: false,
              activeInAnotherSession: liveVoice.activeSessionId !== null,
              start: handleStartLiveVoice,
              stop: liveVoice.stop,
              toggleMute: liveVoice.toggleMute,
            }}
          />
        </ChatInputCard>
      </div>

      {isCreatingVoice && (
        <div className="absolute bottom-4 left-4 z-20 pointer-events-none">
          <LoadingGoose chatState={ChatState.LoadingConversation} />
        </div>
      )}
    </div>
  );
}
