import { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { useNavigate, useLocation, useSearchParams } from 'react-router';
import { useChatContext } from '../contexts/ChatContext';
import { getSessionDisplayName } from '../sessions';
import { AppEvents } from '../constants/events';
import type { Session } from '../types/session';
import {
  acpGetSessionListItem,
  acpListRecentSessions,
  type SessionListItem,
} from '../acp/sessions';
import { groupSessionsByProject } from '../utils/projectSessions';

const MAX_RECENT_SESSIONS = 25;

function pairSessionPath(sessionId: string): string {
  const searchParams = new URLSearchParams({ resumeSessionId: sessionId });
  return `/pair?${searchParams.toString()}`;
}

export function prependUnique(
  prev: SessionListItem[],
  session: SessionListItem
): SessionListItem[] {
  if (session.archivedAt || prev.some((s) => s.id === session.id)) return prev;
  return [session, ...prev].slice(0, MAX_RECENT_SESSIONS);
}

function mergeWithEmptyLocals(
  prev: SessionListItem[],
  listed: SessionListItem[]
): SessionListItem[] {
  const emptyLocals = prev.filter(
    (local) => local.messageCount === 0 && !listed.some((s) => s.id === local.id)
  );
  return [...emptyLocals, ...listed].slice(0, MAX_RECENT_SESSIONS);
}

export function sessionToListItem(s: Session): SessionListItem {
  return {
    id: s.id,
    name: getSessionDisplayName(s),
    workingDir: s.working_dir,
    updatedAt: s.updated_at,
    messageCount: s.message_count,
    lastMessageAt: s.last_message_at ?? undefined,
    createdAt: s.created_at,
    archivedAt: s.archived_at ?? undefined,
    projectId: s.project_id ?? undefined,
    providerId: s.provider_name ?? undefined,
    modelId: s.model_config?.model_name ?? undefined,
    userSetName: s.user_set_name ?? undefined,
    hasRecipe: !!s.recipe,
  };
}

export function useNavigationSessions() {
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const chatContext = useChatContext();

  const [recentSessions, setRecentSessions] = useState<SessionListItem[]>([]);
  const [isLoadingSessions, setIsLoadingSessions] = useState(true);
  const latestFetchIdRef = useRef(0);
  const recentSessionsByProject = useMemo(
    () => groupSessionsByProject(recentSessions),
    [recentSessions]
  );
  const lastSessionIdRef = useRef<string | null>(null);
  // A list response that started before a mutation must not undo it.
  const mutationVersionRef = useRef(0);

  const activeSessionId = searchParams.get('resumeSessionId') ?? undefined;
  const currentSessionId =
    location.pathname === '/pair' ? searchParams.get('resumeSessionId') : null;

  useEffect(() => {
    if (currentSessionId) {
      lastSessionIdRef.current = currentSessionId;
    }
  }, [currentSessionId]);

  const fetchSessions = useCallback(async (preserveDrafts = false) => {
    const fetchId = ++latestFetchIdRef.current;
    setIsLoadingSessions(true);
    try {
      while (fetchId === latestFetchIdRef.current) {
        const version = mutationVersionRef.current;
        const sessions = await acpListRecentSessions(MAX_RECENT_SESSIONS);
        if (fetchId !== latestFetchIdRef.current) return;
        if (version !== mutationVersionRef.current) continue;

        setRecentSessions((prev) =>
          preserveDrafts ? mergeWithEmptyLocals(prev, sessions) : sessions
        );
        return;
      }
    } catch (error) {
      console.error('Failed to fetch sessions:', error);
    } finally {
      if (fetchId === latestFetchIdRef.current) {
        setIsLoadingSessions(false);
      }
    }
  }, []);

  useEffect(() => {
    if (!activeSessionId) return;
    if (recentSessions.some((s) => s.id === activeSessionId)) return;

    let cancelled = false;
    acpGetSessionListItem(activeSessionId)
      .then((item) => {
        if (!cancelled) setRecentSessions((prev) => prependUnique(prev, item));
      })
      .catch((error) => {
        console.error('Failed to fetch active session:', error);
      });
    return () => {
      cancelled = true;
    };
  }, [activeSessionId, recentSessions]);

  useEffect(() => {
    let pollingTimeouts: ReturnType<typeof setTimeout>[] = [];
    let isPolling = false;

    const handleSessionCreated = (event: Event) => {
      const { session } = (event as CustomEvent<{ session?: Session }>).detail || {};
      if (session) {
        setRecentSessions((prev) => prependUnique(prev, sessionToListItem(session)));
      }

      if (isPolling) return;
      isPolling = true;

      const pollIntervalMs = 300;
      const maxPollDurationMs = 10000;
      const maxPolls = maxPollDurationMs / pollIntervalMs;
      let pollCount = 0;

      const pollForUpdates = async () => {
        pollCount++;
        const version = mutationVersionRef.current;
        try {
          const listed = await acpListRecentSessions(MAX_RECENT_SESSIONS);
          if (version === mutationVersionRef.current) {
            setRecentSessions((prev) => mergeWithEmptyLocals(prev, listed));
          }
        } catch (error) {
          console.error('Failed to poll sessions:', error);
        }

        if (pollCount < maxPolls) {
          const timeout = setTimeout(pollForUpdates, pollIntervalMs);
          pollingTimeouts.push(timeout);
        } else {
          isPolling = false;
        }
      };

      pollForUpdates();
    };

    window.addEventListener(AppEvents.SESSION_CREATED, handleSessionCreated);
    return () => {
      window.removeEventListener(AppEvents.SESSION_CREATED, handleSessionCreated);
      pollingTimeouts.forEach(clearTimeout);
    };
  }, []);

  useEffect(() => {
    const handleSessionDeleted = (event: Event) => {
      const { sessionId } = (event as CustomEvent<{ sessionId: string }>).detail;
      const version = ++mutationVersionRef.current;

      setRecentSessions((prev) => prev.filter((session) => session.id !== sessionId));

      if (lastSessionIdRef.current === sessionId) {
        lastSessionIdRef.current = null;
      }
      acpListRecentSessions(MAX_RECENT_SESSIONS)
        .then((sessions) => {
          if (version !== mutationVersionRef.current) return;
          setRecentSessions(sessions.filter((session) => session.id !== sessionId));
        })
        .catch((error) => console.error('Failed to fetch sessions:', error));
    };

    const handleSessionRenamed = (event: Event) => {
      const { sessionId, newName, userInitiated } = (
        event as CustomEvent<{ sessionId: string; newName: string; userInitiated?: boolean }>
      ).detail;
      mutationVersionRef.current++;

      setRecentSessions((prev) =>
        prev.map((session) =>
          session.id === sessionId
            ? { ...session, name: newName, ...(userInitiated && { user_set_name: true }) }
            : session
        )
      );
    };

    const handleArchiveChanged = (event: Event) => {
      const { sessionId, archived } = (
        event as CustomEvent<{ sessionId: string; archived: boolean }>
      ).detail;
      mutationVersionRef.current++;
      if (archived) {
        setRecentSessions((prev) => prev.filter((session) => session.id !== sessionId));
      }
      void fetchSessions(true);
    };

    window.addEventListener(AppEvents.SESSION_DELETED, handleSessionDeleted);
    window.addEventListener(AppEvents.SESSION_RENAMED, handleSessionRenamed);
    window.addEventListener(AppEvents.SESSION_ARCHIVE_CHANGED, handleArchiveChanged);

    return () => {
      window.removeEventListener(AppEvents.SESSION_DELETED, handleSessionDeleted);
      window.removeEventListener(AppEvents.SESSION_RENAMED, handleSessionRenamed);
      window.removeEventListener(AppEvents.SESSION_ARCHIVE_CHANGED, handleArchiveChanged);
    };
  }, [fetchSessions]);

  useEffect(() => {
    const streamStates = new Map<string, string>();
    let latestRefreshId = 0;

    const handleStatusUpdate = (event: Event) => {
      const { sessionId, streamState } = (
        event as CustomEvent<{ sessionId: string; streamState: string }>
      ).detail;
      const previousStreamState = streamStates.get(sessionId);
      streamStates.set(sessionId, streamState);

      // A rename by another process, such as `goose session rename`, sends no
      // notification, so reload the names when a turn ends or a session loads again.
      const turnOrLoadFinished =
        streamState === 'idle' &&
        (previousStreamState === 'streaming' || previousStreamState === 'loading');
      if (!turnOrLoadFinished) return;

      const refreshId = ++latestRefreshId;
      const version = mutationVersionRef.current;
      acpListRecentSessions(MAX_RECENT_SESSIONS)
        .then((listed) => {
          if (refreshId !== latestRefreshId || version !== mutationVersionRef.current) return;
          setRecentSessions((prev) => mergeWithEmptyLocals(prev, listed));
        })
        .catch((error) => console.error('Failed to refresh sessions:', error));
    };

    window.addEventListener(AppEvents.SESSION_STATUS_UPDATE, handleStatusUpdate);
    return () => window.removeEventListener(AppEvents.SESSION_STATUS_UPDATE, handleStatusUpdate);
  }, []);

  const handleNavClick = useCallback(
    (path: string) => {
      if (path === '/pair') {
        const sessionId =
          currentSessionId || lastSessionIdRef.current || chatContext?.chat?.sessionId;
        if (sessionId && sessionId.length > 0) {
          navigate(pairSessionPath(sessionId));
        } else {
          navigate('/');
        }
      } else {
        navigate(path);
      }
    },
    [navigate, currentSessionId, chatContext?.chat?.sessionId]
  );

  const handleSessionClick = useCallback(
    (sessionId: string) => {
      navigate(pairSessionPath(sessionId));
    },
    [navigate]
  );

  return {
    recentSessions,
    recentSessionsByProject,
    isLoadingSessions,
    activeSessionId,
    fetchSessions,
    handleNavClick,
    handleSessionClick,
  };
}
