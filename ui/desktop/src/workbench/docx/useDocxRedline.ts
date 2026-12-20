import { useCallback, useEffect, useRef, useState } from 'react';
import { isAgentChangeAuthor } from '../../history/docxStagedChanges';
import type { DocxRedline } from '../../matter/types';

export type DocxRedlineState =
  | { status: 'loading' }
  | { status: 'failed' }
  | {
      status: 'ready';
      redline: DocxRedline;
      /** Counts the times the file brought a different text after the first load. */
      updates: number;
      /** The staged changes of the agent that the last such update added. */
      stagedAdded: number;
    };

const RETRY_DELAY_MS = 700;

const signatures = new WeakMap<DocxRedline, string>();

function signatureOf(redline: DocxRedline): string {
  let signature = signatures.get(redline);
  if (signature === undefined) {
    signature = JSON.stringify(redline.model);
    signatures.set(redline, signature);
  }
  return signature;
}

export function stagedCountOf(redline: DocxRedline): number {
  let total = 0;
  for (const [author, count] of Object.entries(redline.authorCounts)) {
    if (isAgentChangeAuthor(author)) total += count;
  }
  return total;
}

/**
 * Loads the tracked changes of a Word file, and loads them again when `revisionKey` changes (the
 * file changed on disk). A reload is silent: the old text stays until the new text is ready, and
 * a file that an editor is saving gets one more try. A reload that brings the same text changes
 * nothing, so the pane does not draw again and shows no "Updated" note. That is the case after
 * the pane's own Accept or Reject, which puts its result in with `replace`.
 *
 * Keep the identity of `load` stable (`useCallback`): a new function loads again.
 */
export function useDocxRedline(
  load: () => Promise<DocxRedline>,
  revisionKey: string | number | undefined
): { state: DocxRedlineState; replace: (redline: DocxRedline) => void; reload: () => void } {
  const [state, setState] = useState<DocxRedlineState>({ status: 'loading' });
  const [reloads, setReloads] = useState(0);
  /** `replace` retires each load that started before it: its answer is older than the act. */
  const generationRef = useRef(0);

  useEffect(() => {
    const generation = generationRef.current;
    let cancelled = false;
    let retryTimer: number | null = null;
    const retired = () => cancelled || generationRef.current !== generation;

    const attempt = (isRetry: boolean) => {
      load().then(
        (redline) => {
          if (retired()) return;
          setState((previous) => {
            if (previous.status !== 'ready') {
              return { status: 'ready', redline, updates: 0, stagedAdded: 0 };
            }
            if (signatureOf(previous.redline) === signatureOf(redline)) return previous;
            return {
              status: 'ready',
              redline,
              updates: previous.updates + 1,
              stagedAdded: Math.max(0, stagedCountOf(redline) - stagedCountOf(previous.redline)),
            };
          });
        },
        () => {
          if (retired()) return;
          if (!isRetry) {
            retryTimer = window.setTimeout(() => attempt(true), RETRY_DELAY_MS);
          } else {
            setState((previous) => (previous.status === 'ready' ? previous : { status: 'failed' }));
          }
        }
      );
    };
    attempt(false);

    return () => {
      cancelled = true;
      if (retryTimer !== null) window.clearTimeout(retryTimer);
    };
  }, [load, revisionKey, reloads]);

  const replace = useCallback((redline: DocxRedline) => {
    generationRef.current++;
    setState((previous) => ({
      status: 'ready',
      redline,
      updates: previous.status === 'ready' ? previous.updates : 0,
      stagedAdded: 0,
    }));
  }, []);

  const reload = useCallback(() => setReloads((count) => count + 1), []);

  return { state, replace, reload };
}
