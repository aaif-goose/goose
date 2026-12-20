import { describeDocxSaveOnDisk } from './docxStagedChanges';
import { HistoryEngine } from './historyEngine';
import { HistoryWatcher } from './historyWatcher';

export interface MatterHistoryHandle {
  engine: HistoryEngine;
  /** Resolves when the first version and the catch-up of changes made while closed are kept. */
  ready: Promise<void>;
  release: () => void;
}

interface SharedSession {
  engine: HistoryEngine;
  watcher: HistoryWatcher;
  ready: Promise<void>;
  users: number;
}

/**
 * One engine and one watcher for each history store, shared by the windows that open the same
 * matter. Two engines on one store would race on its one ref.
 */
const sessions = new Map<string, SharedSession>();

export function acquireMatterHistory(input: {
  matterId: string;
  matterFolder: string;
  userDataDir: string;
  onError?: (error: unknown) => void;
}): MatterHistoryHandle {
  const probe = new HistoryEngine(input);
  const key = `${probe.gitdir}\u0000${probe.matterFolder}`;
  let session = sessions.get(key);
  if (!session) {
    const engine = probe;
    const watcher = new HistoryWatcher({
      folderPath: engine.matterFolder,
      engine,
      describeDocxSave: (relativePath) => describeDocxSaveOnDisk(engine, relativePath),
      onError: input.onError,
    });
    const ready = (async () => {
      const { created } = await engine.ensureInitialized();
      if (!created) {
        await engine.takeSnapshot({ kind: 'saved' });
      }
    })();
    ready.catch((error) => input.onError?.(error));
    watcher.start();
    session = { engine, watcher, ready: ready.catch(() => undefined), users: 0 };
    sessions.set(key, session);
  }
  session.users++;

  let released = false;
  const current = session;
  return {
    engine: current.engine,
    ready: current.ready,
    release: () => {
      if (released) return;
      released = true;
      current.users--;
      if (current.users > 0) return;
      current.watcher.stop();
      sessions.delete(key);
    },
  };
}
