import { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { useNavigate, useLocation, useSearchParams } from 'react-router';
import { useChatContext } from '../contexts/ChatContext';
import { getSessionDisplayName } from '../sessions';
import { AppEvents } from '../constants/events';
import type { Session } from '../types/session';
import {
  acpGetSessionListItem,
  acpGetSessionCostAggregate,
  acpListRecentSessions,
  type SessionListItem,
} from '../acp/sessions';
import type { SessionCostAggregateGroup } from '@aaif/goose-acp-client';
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
  if (prev.some((s) => s.id === session.id)) return prev;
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
    workingDirectoryGroupKey: s.working_directory_group_key,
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

export function useNavigationSessions(showProjectCosts: boolean) {
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const chatContext = useChatContext();

  const [recentSessions, setRecentSessions] = useState<SessionListItem[]>([]);
  const [isLoadingSessions, setIsLoadingSessions] = useState(true);
  const latestFetchIdRef = useRef(0);
  const latestCostFetchIdRef = useRef(0);
  const [projectCosts, setProjectCosts] = useState<SessionCostAggregateGroup[]>([]);
  const recentSessionsByProject = useMemo(() => {
    const groups = groupSessionsByProject(recentSessions);
    const costByDir = new Map(projectCosts.map((cost) => [cost.groupKey, cost]));
    return groups.map((group) => ({ ...group, cost: costByDir.get(group.path) }));
  }, [recentSessions, projectCosts]);
  const lastSessionIdRef = useRef<string | null>(null);
  // Bumped by each status refresh and by every rename or deletion, so a list
  // response that started earlier cannot undo a newer change.
  const statusRefreshVersionRef = useRef(0);

  const activeSessionId = searchParams.get('resumeSessionId') ?? undefined;
  const currentSessionId =
    location.pathname === '/pair' ? searchParams.get('resumeSessionId') : null;

  useEffect(() => {
    if (currentSessionId) {
      lastSessionIdRef.current = currentSessionId;
    }
  }, [currentSessionId]);

  const fetchSessions = useCallback(async () => {
    const fetchId = ++latestFetchIdRef.current;
    setIsLoadingSessions(true);
    try {
      const sessions = await acpListRecentSessions(MAX_RECENT_SESSIONS);
      if (fetchId === latestFetchIdRef.current) {
        setRecentSessions(sessions);
      }
    } catch (error) {
      console.error('Failed to fetch sessions:', error);
    } finally {
      if (fetchId === latestFetchIdRef.current) {
        setIsLoadingSessions(false);
      }
    }
  }, []);

  const refreshProjectCosts = useCallback(async () => {
    if (!showProjectCosts) return;

    const fetchId = ++latestCostFetchIdRef.current;
    const costs = await acpGetSessionCostAggregate().catch(() => []);
    if (fetchId === latestCostFetchIdRef.current) {
      setProjectCosts(costs);
    }
  }, [showProjectCosts]);

  useEffect(() => {
    if (showProjectCosts) {
      void refreshProjectCosts();
    } else {
      latestCostFetchIdRef.current++;
      setProjectCosts([]);
    }
  }, [showProjectCosts, refreshProjectCosts]);

  useEffect(() => {
    if (!activeSessionId) return;
    if (recentSessions.some((s) => s.id === activeSessionId)) return;

    acpGetSessionListItem(activeSessionId)
      .then((item) => {
        setRecentSessions((prev) => prependUnique(prev, item));
      })
      .catch((error) => {
        console.error('Failed to fetch active session:', error);
      });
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
        try {
          const listed = await acpListRecentSessions(MAX_RECENT_SESSIONS);
          setRecentSessions((prev) => mergeWithEmptyLocals(prev, listed));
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
    let fetchVersion = 0;

    const handleSessionDeleted = (event: Event) => {
      const { sessionId } = (event as CustomEvent<{ sessionId: string }>).detail;
      statusRefreshVersionRef.current++;
      void refreshProjectCosts();

      setRecentSessions((prev) => prev.filter((session) => session.id !== sessionId));

      if (lastSessionIdRef.current === sessionId) {
        lastSessionIdRef.current = null;
      }
      const version = ++fetchVersion;
      acpListRecentSessions(MAX_RECENT_SESSIONS)
        .then((sessions) => {
          if (version !== fetchVersion) return;
          setRecentSessions(sessions.filter((session) => session.id !== sessionId));
        })
        .catch((error) => console.error('Failed to fetch sessions:', error));
    };

    const handleSessionRenamed = (event: Event) => {
      const { sessionId, newName, userInitiated } = (
        event as CustomEvent<{ sessionId: string; newName: string; userInitiated?: boolean }>
      ).detail;
      statusRefreshVersionRef.current++;

      setRecentSessions((prev) =>
        prev.map((session) =>
          session.id === sessionId
            ? { ...session, name: newName, ...(userInitiated && { user_set_name: true }) }
            : session
        )
      );
    };

    window.addEventListener(AppEvents.SESSION_DELETED, handleSessionDeleted);
    window.addEventListener(AppEvents.SESSION_RENAMED, handleSessionRenamed);

    return () => {
      window.removeEventListener(AppEvents.SESSION_DELETED, handleSessionDeleted);
      window.removeEventListener(AppEvents.SESSION_RENAMED, handleSessionRenamed);
    };
  }, [refreshProjectCosts]);

  useEffect(() => {
    const streamStates = new Map<string, string>();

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
      void refreshProjectCosts();

      const version = ++statusRefreshVersionRef.current;
      acpListRecentSessions(MAX_RECENT_SESSIONS)
        .then((listed) => {
          if (version !== statusRefreshVersionRef.current) return;
          setRecentSessions((prev) => mergeWithEmptyLocals(prev, listed));
        })
        .catch((error) => console.error('Failed to refresh sessions:', error));
    };

    window.addEventListener(AppEvents.SESSION_STATUS_UPDATE, handleStatusUpdate);
    return () => window.removeEventListener(AppEvents.SESSION_STATUS_UPDATE, handleStatusUpdate);
  }, [refreshProjectCosts]);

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
