import {
  type Dispatch,
  type MouseEvent,
  type SyntheticEvent,
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { ArrowLeft, ArrowRight } from 'lucide-react';
import { cn } from '../../utils';
import { type PaneAction, paneActions } from './paneReducer';
import {
  NO_PLACE_LINK,
  type PlaceLinkAnnotation,
  type PlaceLinkDocument,
  type PlaceLinkTarget,
  describePlaceLink,
  resolvePlaceLinks,
} from './placeLinkResolver';

/** The tab in front of one pane, with its text. */
export interface PlaceLinkSide {
  tabId: string;
  document: PlaceLinkDocument;
}

export interface PlaceLinkProps {
  /**
   * The tabs in front of the two panes, or null for a tab that is not a document. Keep the
   * identity of each `document` stable while its place and its text are the same: the links are
   * found again only when one of them changes.
   */
  left: PlaceLinkSide | null;
  right: PlaceLinkSide | null;
  /** The annotations of the matter. Keep the identity stable. */
  annotations?: readonly PlaceLinkAnnotation[];
  dispatch: Dispatch<PaneAction>;
  /** Shows the place in the tab for a moment, after the pane went to its page. */
  onShowPlace?: (tabId: string, link: PlaceLinkTarget) => void;
}

type Direction = 'right' | 'left';

const NOTICE_MS = 1800;

function stop(event: SyntheticEvent): void {
  event.stopPropagation();
}

/** A press on an arrow must not take the selection of the pane: it is the place in front. */
function keepSelection(event: MouseEvent): void {
  event.preventDefault();
}

function shake(element: HTMLElement): void {
  if (typeof element.animate !== 'function') return;
  if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return;
  element.animate(
    [
      { transform: 'translateX(0)' },
      { transform: 'translateX(-2px)' },
      { transform: 'translateX(2px)' },
      { transform: 'translateX(0)' },
    ],
    { duration: 300, easing: 'ease-out' }
  );
}

/**
 * The two arrows on the divider between two panes. An arrow goes from the place in front of one
 * pane to the matching place of the other pane. When the texts state no such place, the arrow is
 * quiet and a press says "No linked place here": the other pane does not move.
 */
export const PlaceLink = memo(function PlaceLink({
  left,
  right,
  annotations,
  dispatch,
  onShowPlace,
}: PlaceLinkProps) {
  const leftDocument = left?.document ?? null;
  const rightDocument = right?.document ?? null;
  const links = useMemo(
    () => resolvePlaceLinks(leftDocument, rightDocument, annotations),
    [leftDocument, rightDocument, annotations]
  );

  const [notice, setNotice] = useState<Direction | null>(null);
  const noticeTimerRef = useRef<number | null>(null);
  const clearNoticeTimer = () => {
    if (noticeTimerRef.current !== null) window.clearTimeout(noticeTimerRef.current);
    noticeTimerRef.current = null;
  };
  useEffect(() => clearNoticeTimer, []);

  const arrows: Array<{
    direction: Direction;
    link: PlaceLinkTarget | null;
    target: PlaceLinkSide | null;
  }> = [
    { direction: 'right', link: links.leftToRight, target: right },
    { direction: 'left', link: links.rightToLeft, target: left },
  ];

  return (
    // The divider takes a press, a double click and the keys for its width. An arrow is not the
    // divider: none of its events go up to it.
    <div
      className="relative grid gap-1"
      onPointerDown={stop}
      onMouseDown={keepSelection}
      onDoubleClick={stop}
      onKeyDown={stop}
    >
      {arrows.map(({ direction, link, target }) => {
        const description = describePlaceLink(link, target?.document.title ?? '');
        const Icon = direction === 'right' ? ArrowRight : ArrowLeft;
        return (
          <button
            key={direction}
            type="button"
            title={description}
            aria-label={link ? description : `${NO_PLACE_LINK} (to the ${direction})`}
            onClick={(event) => {
              clearNoticeTimer();
              if (!link || !target) {
                setNotice(direction);
                noticeTimerRef.current = window.setTimeout(() => setNotice(null), NOTICE_MS);
                shake(event.currentTarget);
                return;
              }
              setNotice(null);
              if (link.page !== undefined) {
                dispatch(paneActions.jumpToPage(target.tabId, link.page));
              }
              onShowPlace?.(target.tabId, link);
            }}
            className={cn(
              'inline-flex h-6 w-6 items-center justify-center rounded-full border bg-background-primary shadow-sm transition-colors duration-150',
              'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary',
              link
                ? 'border-border-primary text-text-secondary hover:border-border-info hover:text-text-primary'
                : 'border-border-secondary text-text-tertiary/60 hover:text-text-tertiary'
            )}
          >
            <Icon className="size-3" aria-hidden="true" />
          </button>
        );
      })}
      {notice && (
        <span
          role="status"
          className={cn(
            'pointer-events-none absolute left-full ml-2 whitespace-nowrap rounded-full border border-border-secondary bg-background-primary px-2.5 py-1 text-xs text-text-secondary shadow-sm',
            notice === 'right' ? 'top-0' : 'bottom-0'
          )}
        >
          {NO_PLACE_LINK}
        </span>
      )}
    </div>
  );
});
