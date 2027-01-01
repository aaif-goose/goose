import { acquireWakelock } from '../utils/wakelock';

/**
 * Holds a wake lock while a session on this window's ACP connection reports an
 * active run.
 *
 * This covers runs the server starts on this connection without a local
 * submitMessage() call; Live voice delegation is the case today. It does not
 * cover a session that was already running when it was opened, or a run that
 * survives a reload: the server sends run updates only to the connection that
 * issued the prompt, so this window never hears about those.
 */
const sessionsWithActiveRun = new Set<string>();
let releaseWakelock: (() => void) | undefined;

export function syncRunWakelock(sessionId: string, hasActiveRun: boolean): void {
  const wasActive = sessionsWithActiveRun.has(sessionId);
  if (hasActiveRun === wasActive) {
    return;
  }

  if (hasActiveRun) {
    sessionsWithActiveRun.add(sessionId);
  } else {
    sessionsWithActiveRun.delete(sessionId);
  }

  if (sessionsWithActiveRun.size > 0) {
    releaseWakelock ??= acquireWakelock();
  } else if (releaseWakelock) {
    releaseWakelock();
    releaseWakelock = undefined;
  }
}

/**
 * Drops every run lease. Called when the ACP connection is lost: a dead
 * connection can no longer deliver the update that clears `activeRunId`, so
 * its run state cannot justify keeping the machine awake.
 */
export function clearRunWakelocks(): void {
  sessionsWithActiveRun.clear();
  releaseWakelock?.();
  releaseWakelock = undefined;
}

export function resetRunWakelockForTests(): void {
  clearRunWakelocks();
}
