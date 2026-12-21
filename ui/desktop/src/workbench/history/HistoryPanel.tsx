import { memo, useCallback, useEffect, useState } from 'react';
import { HardDrive, X } from 'lucide-react';
import type { MatterElectronAPI } from '../../matter/types';
import type { HistoryStats, HistoryVersion } from '../../history/historyTypes';
import { cn } from '../../utils';
import { smallIconButtonClass } from '../panes/paneStyles';
import { actorLabel, formatHistoryTime, formatMegabytes, plainErrorMessage } from './historyFormat';

export type HistoryApi = Pick<
  MatterElectronAPI,
  'listFileHistory' | 'restoreFileVersion' | 'getHistoryStats' | 'onHistoryChanged'
>;

export interface HistoryPanelProps {
  /** The path of the document, relative to the matter folder. */
  document: string;
  /** The name in the head. Default: the file name. */
  documentLabel?: string;
  api: HistoryApi;
  /** False for a file that PatBeam cannot compare (an image): no "Compare with now". */
  canCompare: boolean;
  onCompare: (version: HistoryVersion) => void;
  onRestored?: (label: string) => void;
  onClose?: () => void;
  className?: string;
}

const pillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2.5 text-xs font-medium text-text-secondary transition-colors duration-150 hover:text-text-primary disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const primaryPillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full bg-background-inverse px-2.5 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

function HistoryPanelInner({
  document: documentPath,
  documentLabel,
  api,
  canCompare,
  onCompare,
  onRestored,
  onClose,
  className,
}: HistoryPanelProps) {
  const [versions, setVersions] = useState<HistoryVersion[] | null>(null);
  const [stats, setStats] = useState<HistoryStats | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmingId, setConfirmingId] = useState<string | null>(null);
  const [restoringId, setRestoringId] = useState<string | null>(null);

  const reload = useCallback(
    async (isCurrent: () => boolean) => {
      try {
        const [list, nextStats] = await Promise.all([
          api.listFileHistory(documentPath),
          api.getHistoryStats(),
        ]);
        if (!isCurrent()) return;
        setVersions(list);
        setStats(nextStats);
        setError(null);
      } catch (reason) {
        if (!isCurrent()) return;
        setError(plainErrorMessage(reason));
      }
    },
    [api, documentPath]
  );

  useEffect(() => {
    let current = true;
    const isCurrent = () => current;
    setVersions(null);
    setConfirmingId(null);
    void reload(isCurrent);
    const unsubscribe = api.onHistoryChanged(() => void reload(isCurrent));
    return () => {
      current = false;
      unsubscribe();
    };
  }, [api, reload]);

  const restore = async (version: HistoryVersion) => {
    setRestoringId(version.id);
    try {
      const result = await api.restoreFileVersion(version.id, documentPath);
      setConfirmingId(null);
      onRestored?.(result.label);
      await reload(() => true);
    } catch (reason) {
      setError(plainErrorMessage(reason));
    } finally {
      setRestoringId(null);
    }
  };

  const label = documentLabel ?? documentPath.split('/').pop() ?? documentPath;
  const notKept = stats?.notKept.some((file) => file.path === documentPath) ?? false;

  return (
    <aside
      aria-label="History"
      className={cn(
        'flex h-full min-h-0 w-full min-w-0 flex-col bg-background-primary text-[13px] text-text-secondary',
        className
      )}
    >
      <header className="flex h-10 flex-none items-center gap-2 border-b border-border-secondary pl-3.5 pr-2">
        <h2 className="flex-none text-[13px] font-medium text-text-primary">History</h2>
        <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary" title={label}>
          {label}
        </span>
        {onClose && (
          <button
            type="button"
            className={smallIconButtonClass}
            onClick={onClose}
            title="Hide the history"
            aria-label="Hide the history"
          >
            <X className="size-3.5" />
          </button>
        )}
      </header>

      <div className="flex flex-none flex-wrap items-center gap-x-2 gap-y-1 px-3.5 pb-1 pt-2.5 text-xs text-text-tertiary">
        <span className="inline-flex h-[22px] shrink-0 items-center gap-1 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2 font-medium text-text-secondary">
          <HardDrive className="size-3 flex-none" aria-hidden="true" />
          Kept on this computer
        </span>
        {stats && (
          <span className="whitespace-nowrap tabular-nums">
            {formatMegabytes(stats.bytesOnDisk)} for this matter
          </span>
        )}
      </div>

      {error && (
        <p
          role="alert"
          className="mx-3.5 mt-1.5 rounded-md bg-background-secondary px-2.5 py-2 text-xs leading-[18px] text-text-danger"
        >
          {error}
        </p>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto p-1.5">
        {notKept && (
          <p className="px-2 py-2.5 text-xs leading-[18px] text-text-tertiary">
            This file is 200 MB or more, so PatBeam does not keep its versions. Saving it is not
            affected.
          </p>
        )}
        {versions === null && !error ? (
          <p className="px-2 py-2.5 text-xs text-text-tertiary">Loading the history…</p>
        ) : versions && versions.length === 0 && !notKept ? (
          <p className="px-2 py-2.5 text-xs leading-[18px] text-text-tertiary">
            No version yet. PatBeam keeps a version each time this file is saved.
          </p>
        ) : (
          <ol className="flex flex-col">
            {versions?.map((version, index) => {
              const confirming = confirmingId === version.id;
              const restoring = restoringId === version.id;
              return (
                <li
                  key={version.id}
                  className={cn(
                    'rounded-lg px-2 py-[7px] transition-colors duration-150',
                    confirming ? 'mb-1 bg-background-secondary' : 'hover:bg-background-secondary'
                  )}
                >
                  <div className="flex min-w-0 items-baseline gap-2">
                    <span className="min-w-0 flex-1 truncate font-medium text-text-primary">
                      {version.label}
                    </span>
                    {index === 0 && (
                      <span className="flex-none rounded-full border border-border-secondary px-1.5 text-[10px] font-medium leading-4 text-text-tertiary">
                        Latest
                      </span>
                    )}
                  </div>
                  <div className="truncate text-xs text-text-tertiary">
                    <time dateTime={new Date(version.timestamp).toISOString()}>
                      {formatHistoryTime(version.timestamp)}
                    </time>
                    {' · '}
                    {actorLabel(version.actor)}
                  </div>
                  {confirming ? (
                    <div className="mt-2 flex flex-col gap-2">
                      <p className="text-xs leading-[18px] text-text-secondary">
                        Put this version back? The file as it is now stays in History.
                      </p>
                      <div className="flex gap-1.5">
                        <button
                          type="button"
                          className={primaryPillClass}
                          disabled={restoring}
                          onClick={() => void restore(version)}
                        >
                          {restoring ? 'Restoring…' : 'Restore'}
                        </button>
                        <button
                          type="button"
                          className={pillClass}
                          disabled={restoring}
                          onClick={() => setConfirmingId(null)}
                        >
                          Cancel
                        </button>
                      </div>
                    </div>
                  ) : (
                    <div className="mt-1.5 flex gap-1.5">
                      {canCompare && (
                        <button
                          type="button"
                          className={pillClass}
                          onClick={() => onCompare(version)}
                        >
                          Compare with now
                        </button>
                      )}
                      <button
                        type="button"
                        className={pillClass}
                        aria-label={`Restore the version of ${formatHistoryTime(version.timestamp)}`}
                        onClick={() => setConfirmingId(version.id)}
                      >
                        Restore
                      </button>
                    </div>
                  )}
                </li>
              );
            })}
          </ol>
        )}
      </div>
    </aside>
  );
}

/**
 * The History of one document: each kept version with its date, a plain label and who made it,
 * "Compare with now" and "Restore". Restore asks once, then puts the old version back as a new
 * version: nothing is lost.
 */
export const HistoryPanel = memo(HistoryPanelInner);
