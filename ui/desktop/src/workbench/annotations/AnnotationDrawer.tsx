import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { ArrowUp, CircleDot, TriangleAlert, X } from 'lucide-react';
import { cn } from '../../utils';
import { smallIconButtonClass } from '../panes/paneStyles';
import { isOnOtherVersion } from './annotationOps';
import type { AnnotationRecord, AnnotationState, AnnotationThreadEntry } from './annotationTypes';
import './annotations.css';

export interface AnnotationDrawerProps {
  /** The path of the document in front, relative to the matter folder. */
  document: string;
  /** The name that shows in the head. Default: the file name. */
  documentLabel?: string;
  /** The annotations of the matter, or only those of this document. Keep the list in its order. */
  annotations: readonly AnnotationRecord[];
  /** The annotation whose thread is open, or null. */
  activeAnnotationId: string | null;
  onActiveAnnotationChange: (id: string | null) => void;
  /** Go to the page of the annotation and flash its mark. */
  onJumpToAnnotation: (annotation: AnnotationRecord) => void;
  /** A note of the person in the thread. */
  onReply: (annotation: AnnotationRecord, body: string) => void;
  /**
   * "Ask the agent" on an open annotation. Text in the field is first saved with `onReply`, and
   * is also given here as the question.
   */
  onAskAgent: (annotation: AnnotationRecord, question?: string) => void;
  /** Resolve keeps the annotation and its thread. It moves to "Resolved". */
  onResolve: (annotation: AnnotationRecord) => void;
  onReopen: (annotation: AnnotationRecord) => void;
  /** The SHA-256 of the file as it is now: an annotation of another version says so. */
  currentSha256?: string;
  /** The annotations whose passage is not in this version (`useMissingAnnotationIds`). */
  missingAnnotationIds?: ReadonlySet<string>;
  /** Without it, the drawer shows no close button. */
  onClose?: () => void;
  className?: string;
}

const TABS: Array<{ id: AnnotationState; label: string }> = [
  { id: 'open', label: 'Open' },
  { id: 'resolved', label: 'Resolved' },
];

const timeFormat = new Intl.DateTimeFormat(undefined, {
  day: 'numeric',
  month: 'short',
  hour: '2-digit',
  minute: '2-digit',
});

function formatTime(iso: string | undefined): string {
  const time = iso ? Date.parse(iso) : NaN;
  return Number.isFinite(time) ? timeFormat.format(time) : '';
}

function initialsOf(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters = words.slice(0, 2).map((word) => Array.from(word)[0] ?? '');
  return letters.join('').toUpperCase() || '?';
}

function answersLabel(count: number): string {
  if (count <= 0) return '';
  return count === 1 ? '1 answer' : `${count} answers`;
}

const pillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2.5 text-xs font-medium text-text-secondary transition-colors duration-150 hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const primaryPillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full bg-background-inverse px-2.5 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

function ThreadEntry({ entry }: { entry: AnnotationThreadEntry }) {
  const isAgent = entry.role === 'agent';
  return (
    <li className="border-t border-border-secondary px-3 py-2 first:border-t-0">
      <div className="mb-0.5 flex min-w-0 items-center gap-1.5 text-xs">
        {isAgent ? (
          <span
            className="grid size-[18px] flex-none place-items-center rounded-md bg-background-tertiary text-text-info"
            aria-hidden="true"
          >
            <CircleDot className="size-3" />
          </span>
        ) : (
          <span
            className="grid size-[18px] flex-none place-items-center rounded-full bg-background-tertiary text-[8.5px] font-semibold text-text-secondary"
            aria-hidden="true"
          >
            {initialsOf(entry.author)}
          </span>
        )}
        <span className="min-w-0 truncate font-medium text-text-primary">{entry.author}</span>
        {isAgent && (
          <span className="flex-none rounded-full border border-border-secondary px-1.5 text-[10px] font-medium leading-4 text-text-tertiary">
            Agent
          </span>
        )}
        <time className="ml-auto flex-none text-text-tertiary" dateTime={entry.createdAt}>
          {formatTime(entry.createdAt)}
        </time>
      </div>
      <p className="whitespace-pre-wrap text-[13px] leading-[19px] text-text-secondary [overflow-wrap:anywhere]">
        {entry.body}
      </p>
    </li>
  );
}

interface ThreadProps {
  annotation: AnnotationRecord;
  isMissing: boolean;
  isOtherVersion: boolean;
  onJump: () => void;
  onReply: (body: string) => void;
  onAskAgent: (question?: string) => void;
  onResolve: () => void;
  onReopen: () => void;
}

function Thread({
  annotation,
  isMissing,
  isOtherVersion,
  onJump,
  onReply,
  onAskAgent,
  onResolve,
  onReopen,
}: ThreadProps) {
  const [draft, setDraft] = useState('');
  const isOpen = annotation.state === 'open';
  const quote = annotation.anchor.quote?.trim();

  const sendReply = () => {
    const body = draft.trim();
    if (!body) return;
    onReply(body);
    setDraft('');
  };

  const askAgent = () => {
    const question = draft.trim();
    if (question) {
      onReply(question);
      setDraft('');
    }
    onAskAgent(question || undefined);
  };

  const resolvedLine = [
    annotation.resolvedBy ? `Resolved by ${annotation.resolvedBy}` : 'Resolved',
    formatTime(annotation.resolvedAt),
  ]
    .filter(Boolean)
    .join(' · ');

  return (
    <div className="pb-1">
      <button
        type="button"
        onClick={onJump}
        title="Show on the page"
        className="pb-anno-drawer-quote mx-3 mb-1.5 mt-0.5 block w-[calc(100%-24px)] rounded-r-sm py-px pl-2.5 text-left transition-colors duration-150 hover:bg-background-tertiary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
      >
        {quote ? (
          <span className="line-clamp-3 font-serif text-[13px] leading-5 text-text-primary [overflow-wrap:anywhere]">
            {quote}
          </span>
        ) : (
          <span className="text-xs text-text-secondary">
            Figure box on page {annotation.anchor.page}
          </span>
        )}
      </button>

      {(isMissing || isOtherVersion) && (
        <p className="mx-3 mb-1.5 flex items-start gap-1.5 rounded-md bg-background-warning/40 px-2 py-1.5 text-xs leading-[17px] text-text-warning">
          <TriangleAlert className="mt-px size-3 flex-none" aria-hidden="true" />
          <span>
            {isMissing
              ? 'Not found in this version. The file changed, and this text is not on the page now.'
              : 'The file changed after this annotation was made.'}
          </span>
        </p>
      )}

      {annotation.thread.length > 0 && (
        <ol>
          {annotation.thread.map((entry) => (
            <ThreadEntry key={entry.id} entry={entry} />
          ))}
        </ol>
      )}

      {isOpen && (
        <div className="mx-2 mt-1 flex items-end gap-1 rounded-lg border border-border-secondary bg-background-primary py-1 pl-2.5 pr-1 focus-within:border-border-primary">
          <textarea
            rows={1}
            value={draft}
            placeholder={annotation.thread.length > 0 ? 'Add a note' : 'Write a comment'}
            aria-label="Note"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                sendReply();
              }
            }}
            className="block max-h-[100px] min-h-[22px] min-w-0 flex-1 resize-none bg-transparent py-0.5 text-[13px] leading-[19px] text-text-primary outline-none [field-sizing:content] placeholder:text-text-tertiary"
          />
          <button
            type="button"
            className={smallIconButtonClass}
            onClick={sendReply}
            disabled={!draft.trim()}
            title="Save the note"
            aria-label="Save the note"
          >
            <ArrowUp className="size-3.5" />
          </button>
        </div>
      )}

      <div className="flex min-w-0 items-center gap-1.5 px-2 pt-2">
        {isOpen ? (
          <>
            <button
              type="button"
              className={primaryPillClass}
              onClick={askAgent}
              title="Send this annotation to the agent"
            >
              <CircleDot className="size-3.5" aria-hidden="true" />
              Ask the agent
            </button>
            <span className="min-w-0 flex-1" />
            <button type="button" className={pillClass} onClick={onResolve}>
              Resolve
            </button>
          </>
        ) : (
          <>
            <span className="min-w-0 flex-1 truncate pl-1 text-xs text-text-tertiary">
              {resolvedLine}
            </span>
            <button type="button" className={pillClass} onClick={onReopen}>
              Reopen
            </button>
          </>
        )}
      </div>
    </div>
  );
}

function AnnotationDrawerInner({
  document: documentPath,
  documentLabel,
  annotations,
  activeAnnotationId,
  onActiveAnnotationChange,
  onJumpToAnnotation,
  onReply,
  onAskAgent,
  onResolve,
  onReopen,
  currentSha256,
  missingAnnotationIds,
  onClose,
  className,
}: AnnotationDrawerProps) {
  const [tab, setTab] = useState<AnnotationState>('open');
  const activeRowRef = useRef<HTMLDivElement | null>(null);

  // The number of an annotation is its place among the annotations of the document. Resolve
  // does not change it, so the number in the drawer and on the page stay the same.
  const numbered = useMemo(
    () =>
      annotations
        .filter((annotation) => annotation.document === documentPath)
        .map((annotation, index) => ({ annotation, number: index + 1 })),
    [annotations, documentPath]
  );
  const openCount = numbered.filter((item) => item.annotation.state === 'open').length;
  const counts: Record<AnnotationState, number> = {
    open: openCount,
    resolved: numbered.length - openCount,
  };
  const shown = numbered.filter((item) => item.annotation.state === tab);

  // An annotation that opens from its mark on the page shows in its list.
  const [seenActiveId, setSeenActiveId] = useState(activeAnnotationId);
  if (seenActiveId !== activeAnnotationId) {
    setSeenActiveId(activeAnnotationId);
    const active = numbered.find((item) => item.annotation.id === activeAnnotationId);
    if (active && active.annotation.state !== tab) setTab(active.annotation.state);
  }

  useEffect(() => {
    const row = activeRowRef.current;
    if (activeAnnotationId && row && typeof row.scrollIntoView === 'function') {
      row.scrollIntoView({ block: 'nearest' });
    }
  }, [activeAnnotationId, tab]);

  const label = documentLabel ?? documentPath.split('/').pop() ?? documentPath;

  return (
    <aside
      className={cn(
        'pb-anno-drawer flex h-full min-h-0 w-full min-w-0 flex-col bg-background-primary text-[13px] text-text-secondary',
        className
      )}
      aria-label="Annotations"
    >
      <header className="flex h-10 flex-none items-center gap-2 border-b border-border-secondary pl-3.5 pr-2">
        <h2 className="flex-none text-[13px] font-medium text-text-primary">Annotations</h2>
        <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary" title={label}>
          {label}
        </span>
        {onClose && (
          <button
            type="button"
            className={smallIconButtonClass}
            onClick={onClose}
            title="Hide the annotations"
            aria-label="Hide the annotations"
          >
            <X className="size-3.5" />
          </button>
        )}
      </header>

      <div className="flex flex-none px-3 pb-1 pt-2.5">
        <div
          role="tablist"
          aria-label="Which annotations"
          className="inline-flex flex-none items-center rounded-full border border-border-secondary bg-background-secondary p-0.5"
        >
          {TABS.map((option) => (
            <button
              key={option.id}
              type="button"
              role="tab"
              aria-selected={tab === option.id}
              onClick={() => setTab(option.id)}
              className={cn(
                'inline-flex h-6 items-center gap-1.5 rounded-full px-2.5 text-xs font-medium transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary',
                tab === option.id
                  ? 'bg-background-primary text-text-primary shadow-sm'
                  : 'text-text-tertiary hover:text-text-primary'
              )}
            >
              {option.label}
              <span className="tabular-nums text-text-tertiary">{counts[option.id]}</span>
            </button>
          ))}
        </div>
      </div>

      <div role="tabpanel" className="min-h-0 flex-1 overflow-y-auto p-1.5">
        {shown.length === 0 ? (
          <p className="px-2 py-2.5 text-xs leading-[18px] text-text-tertiary">
            {tab === 'open'
              ? 'Select text in the document, or hold Shift and draw a box on a figure. Then write a comment, or ask the agent. Each annotation stays at its place until you resolve it.'
              : 'No resolved annotation yet. A resolved annotation stays at its place as a quiet mark, with its thread.'}
          </p>
        ) : (
          shown.map(({ annotation, number }) => {
            const isActive = annotation.id === activeAnnotationId;
            const isResolved = annotation.state === 'resolved';
            const isMissing = missingAnnotationIds?.has(annotation.id) ?? false;
            const first = annotation.thread[0];
            const detail = [
              `p. ${annotation.anchor.page}`,
              annotation.anchor.kind === 'figure' ? 'Figure box' : '',
              answersLabel(annotation.thread.length - 1),
              isMissing ? 'Not found in this version' : '',
            ]
              .filter(Boolean)
              .join(' · ');
            return (
              <div
                key={annotation.id}
                ref={isActive ? activeRowRef : undefined}
                className={cn('rounded-lg', isActive && 'mb-1 bg-background-secondary pb-1.5')}
              >
                <button
                  type="button"
                  aria-expanded={isActive}
                  onClick={() => {
                    if (isActive) {
                      onActiveAnnotationChange(null);
                      return;
                    }
                    onActiveAnnotationChange(annotation.id);
                    onJumpToAnnotation(annotation);
                  }}
                  className={cn(
                    'flex w-full min-w-0 items-start gap-2.5 rounded-md px-2 py-[7px] text-left transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary',
                    !isActive && 'hover:bg-background-secondary'
                  )}
                >
                  <span
                    className="pb-anno-drawer-pin mt-0.5"
                    data-state={annotation.state}
                    aria-hidden="true"
                  >
                    {number}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span
                      className={cn(
                        'block truncate font-medium',
                        isResolved ? 'text-text-tertiary' : 'text-text-primary'
                      )}
                    >
                      {first ? first.body : 'No note yet'}
                    </span>
                    <span className="block truncate text-xs text-text-tertiary">{detail}</span>
                  </span>
                </button>
                {isActive && (
                  <Thread
                    key={annotation.id}
                    annotation={annotation}
                    isMissing={isMissing}
                    isOtherVersion={isOnOtherVersion(annotation, currentSha256)}
                    onJump={() => onJumpToAnnotation(annotation)}
                    onReply={(body) => onReply(annotation, body)}
                    onAskAgent={(question) => onAskAgent(annotation, question)}
                    onResolve={() => {
                      onResolve(annotation);
                      onActiveAnnotationChange(null);
                    }}
                    onReopen={() => {
                      onReopen(annotation);
                      setTab('open');
                    }}
                  />
                )}
              </div>
            );
          })
        )}
      </div>
    </aside>
  );
}

/**
 * The annotations of the document in front: "Open" and "Resolved", the thread of the one that
 * is active, a field for a note, "Ask the agent", "Resolve" and "Reopen". It holds no data: the
 * shell keeps the list and the active annotation.
 */
export const AnnotationDrawer = memo(AnnotationDrawerInner);
