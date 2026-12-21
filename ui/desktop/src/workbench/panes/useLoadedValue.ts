import { useEffect, useRef, useState } from 'react';

export type LoadedValue<T> =
  | { status: 'loading' }
  | { status: 'failed' }
  /** `reloads` counts the times a newer revision replaced the content after the first load. */
  | { status: 'ready'; value: T; reloads: number };

const RETRY_DELAY_MS = 700;

/**
 * Loads the content of a tab, and loads it again when `revisionKey` changes (the file changed on
 * disk). A reload is silent: the old content stays until the new content is ready, and a reload
 * that fails keeps the old content. A file that an editor is saving can fail once, so each load
 * has one more try.
 *
 * Keep the identity of `load` stable (`useCallback`): a new function loads again.
 */
export function useLoadedValue<T>(
  load: () => Promise<T>,
  revisionKey: string | number | undefined
): LoadedValue<T> {
  const [state, setState] = useState<LoadedValue<T>>({ status: 'loading' });
  const hasValueRef = useRef(false);

  useEffect(() => {
    let cancelled = false;
    let retryTimer: number | null = null;

    const attempt = (isRetry: boolean) => {
      load().then(
        (value) => {
          if (cancelled) return;
          hasValueRef.current = true;
          setState((previous) => ({
            status: 'ready',
            value,
            reloads: previous.status === 'ready' ? previous.reloads + 1 : 0,
          }));
        },
        () => {
          if (cancelled) return;
          if (!isRetry) {
            retryTimer = window.setTimeout(() => attempt(true), RETRY_DELAY_MS);
          } else if (!hasValueRef.current) {
            setState({ status: 'failed' });
          }
        }
      );
    };
    attempt(false);

    return () => {
      cancelled = true;
      if (retryTimer !== null) window.clearTimeout(retryTimer);
    };
  }, [load, revisionKey]);

  return state;
}
