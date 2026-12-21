import {
  type CSSProperties,
  type ReactNode,
  createElement,
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  Check,
  ChevronDown,
  ChevronUp,
  ExternalLink,
  LoaderCircle,
  Sparkles,
  X,
} from 'lucide-react';
import type { DocxInlineRun, UnsupportedReason } from '@patbeam/craft';
import { AGENT_CHANGE_AUTHOR, isAgentChangeAuthor } from '../../history/docxStagedChanges';
import type { DocxRedline, DocxReviewOutcome } from '../../matter/types';
import { cn } from '../../utils';
import {
  deskClass,
  pillButtonClass,
  smallIconButtonClass,
  toolRowClass,
} from '../panes/paneStyles';
import {
  type ReviewBlock,
  type ReviewChange,
  type ReviewParagraph,
  buildReviewView,
  describeChange,
  headingLevelOf,
} from './reviewView';
import { stagedCountOf, useDocxRedline } from './useDocxRedline';
import './docxSheet.css';

export interface ReviewPaneProps {
  /** The name of the document, for assistive technology. */
  title: string;
  /**
   * Reads the tracked changes of the .docx (IPC `docx:read-redline`). Keep its identity stable
   * (`useCallback`): a new function loads again.
   */
  loadRedline: () => Promise<DocxRedline>;
  /** Change it when the file is saved (its modified time): the pane then shows the new text. */
  revisionKey?: string | number;
  /** Accepts the tracked changes with these ids. Without it and `onReject`, the pane only shows. */
  onAccept?: (revisionIds: string[]) => Promise<DocxReviewOutcome>;
  onReject?: (revisionIds: string[]) => Promise<DocxReviewOutcome>;
  /** Without it, no "Open in Word" button shows. */
  onOpenInWord?: () => void;
}

type ReviewMode = 'accept' | 'reject';
type Resolve = (mode: ReviewMode, target: ReviewChange | 'all') => void;

const UPDATED_NOTE_MS = 6000;
const NO_CHANGES: readonly ReviewChange[] = [];
const ACT_FAILED = 'That did not work. The document shows as it is on disk now.';

const WORD_ONLY_NOTE: Record<UnsupportedReason, string> = {
  field: 'This paragraph holds a Word field. Change it in Word.',
  'content-control': 'This paragraph holds a Word content control. Change it in Word.',
  'section-break': 'This paragraph ends a section. Change it in Word.',
};

const changePillClass =
  'inline-flex h-5 flex-none items-center gap-1 rounded-full pl-[5px] pr-1.5 text-[11px] font-medium leading-none transition-opacity duration-150 disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const toolPillClass =
  'inline-flex h-6 flex-none items-center gap-1 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2 text-xs font-medium text-text-secondary transition-colors duration-150 hover:text-text-primary disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const primaryToolPillClass =
  'inline-flex h-6 flex-none items-center gap-1 whitespace-nowrap rounded-full bg-background-inverse px-2 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

function changesWord(count: number): string {
  return count === 1 ? 'change' : 'changes';
}

function counterLabel(total: number, staged: number): string {
  if (total === 0) return 'No staged changes';
  if (staged === total) return `${total} staged ${changesWord(total)}`;
  if (staged === 0) return `${total} tracked ${changesWord(total)}`;
  return `${total} changes · ${staged} staged`;
}

function Run({ run }: { run: DocxInlineRun }) {
  const lines = [
    run.underline ? 'underline' : null,
    run.strike || run.state === 'del' ? 'line-through' : null,
  ].filter(Boolean);
  const style: CSSProperties | undefined =
    lines.length > 0 ? { textDecorationLine: lines.join(' ') } : undefined;
  const weight = cn(run.bold && 'font-semibold', run.italic && 'italic');
  let content: ReactNode = run.text;
  if (run.verticalAlign === 'superscript') content = <sup>{content}</sup>;
  if (run.verticalAlign === 'subscript') content = <sub>{content}</sub>;

  if (run.state === 'ins') {
    return (
      <ins
        className={cn(
          'rounded-sm bg-background-success/20 py-0.5 text-text-primary',
          !run.underline && 'no-underline',
          weight
        )}
        style={style}
      >
        {content}
      </ins>
    );
  }
  if (run.state === 'del') {
    return (
      <del
        className={cn(
          'rounded-sm bg-background-danger/15 py-0.5 text-text-tertiary decoration-text-danger/60',
          weight
        )}
        style={style}
      >
        {content}
      </del>
    );
  }
  const commented = run.commentIds.length > 0;
  if (!weight && !style && !commented) return <>{content}</>;
  return (
    <span
      className={cn(weight, commented && 'border-b border-dotted border-text-tertiary')}
      style={style}
    >
      {content}
    </span>
  );
}

interface ChangeControlsProps {
  entry: ReviewChange;
  disabled: boolean;
  canResolve: boolean;
  onResolve: Resolve;
}

const ChangeControls = memo(function ChangeControls({
  entry,
  disabled,
  canResolve,
  onResolve,
}: ChangeControlsProps) {
  const { change } = entry;
  const author = change.author || 'Unknown author';
  const what = `the change of ${author}: ${describeChange(change)}`;
  return (
    <span className="mx-1.5 inline-flex select-none flex-wrap items-center gap-[3px] align-[1px]">
      <span
        className="inline-flex h-5 max-w-[140px] items-center gap-1 rounded-full bg-background-secondary px-1.5 text-[11px] font-medium leading-none text-text-secondary"
        title={`Change of ${author}`}
      >
        {isAgentChangeAuthor(change.author) && (
          <Sparkles className="size-[11px] flex-none" aria-hidden="true" />
        )}
        <span className="truncate">{author}</span>
      </span>
      {canResolve && (
        <>
          <button
            type="button"
            className={cn(
              changePillClass,
              'bg-background-inverse text-text-inverse hover:opacity-90'
            )}
            disabled={disabled}
            aria-label={`Accept ${what}`}
            onClick={() => onResolve('accept', entry)}
          >
            <Check className="size-[11px]" aria-hidden="true" />
            Accept
          </button>
          <button
            type="button"
            className={cn(
              changePillClass,
              'border-[0.5px] border-border-primary bg-background-secondary text-text-secondary hover:text-text-primary'
            )}
            disabled={disabled}
            aria-label={`Reject ${what}`}
            onClick={() => onResolve('reject', entry)}
          >
            <X className="size-[11px]" aria-hidden="true" />
            Reject
          </button>
        </>
      )}
    </span>
  );
});

interface ParagraphProps {
  paragraph: ReviewParagraph;
  /** The change in front, when it is in this paragraph. */
  currentKey: string | null;
  disabled: boolean;
  canResolve: boolean;
  onResolve: Resolve;
}

const Paragraph = memo(function Paragraph({
  paragraph,
  currentKey,
  disabled,
  canResolve,
  onResolve,
}: ParagraphProps) {
  const { block, pieces, changesWithoutText, notes } = paragraph;
  if (pieces.length === 0 && changesWithoutText.length === 0) return null;

  const controls = (entry: ReviewChange) => (
    <ChangeControls
      key={`controls:${entry.key}`}
      entry={entry}
      disabled={disabled}
      canResolve={canResolve}
      onResolve={onResolve}
    />
  );
  const text = (
    <>
      {pieces.map((piece, index) => {
        const runs = piece.runs.map((run, runIndex) => <Run key={runIndex} run={run} />);
        if (!piece.change) return <span key={index}>{runs}</span>;
        return (
          <span key={index}>
            <span
              data-change-key={piece.change.key}
              className={cn(
                'rounded-sm',
                piece.change.key === currentKey && 'ring-1 ring-ring-info ring-offset-2'
              )}
            >
              {runs}
            </span>
            {piece.endsChange && controls(piece.change)}
          </span>
        );
      })}
      {changesWithoutText.map((entry) => (
        <span key={entry.key} data-change-key={entry.key}>
          {controls(entry)}
        </span>
      ))}
      {block.unsupportedReason && (
        <span className="sr-only"> {WORD_ONLY_NOTE[block.unsupportedReason]}</span>
      )}
    </>
  );

  const indent = block.list ? block.list.level * 24 : 0;
  const level = headingLevelOf(block.styleId);
  const element = createElement(
    level ? `h${level}` : 'p',
    {
      className: cn('whitespace-pre-wrap', block.list && 'pb-review-list'),
      style: indent ? { marginLeft: indent } : undefined,
      title: block.unsupportedReason ? WORD_ONLY_NOTE[block.unsupportedReason] : undefined,
    },
    block.list ? (
      <>
        <span className="pb-review-list-label">{block.list.label ?? ''}</span>
        <span className="min-w-0">{text}</span>
      </>
    ) : (
      text
    )
  );

  return (
    <>
      {element}
      {notes.map((note) => (
        <div
          key={note.id}
          role="note"
          className="pb-review-note"
          style={indent ? { marginLeft: indent } : undefined}
        >
          <span className="font-medium text-text-primary">{note.author || 'Unknown author'}</span>{' '}
          {note.text}
        </div>
      ))}
    </>
  );
});

interface BlocksProps {
  blocks: readonly ReviewBlock[];
  currentKey: string | null;
  disabled: boolean;
  canResolve: boolean;
  onResolve: Resolve;
}

function Blocks({ blocks, currentKey, ...rest }: BlocksProps) {
  return (
    <>
      {blocks.map((block) =>
        block.kind === 'paragraph' ? (
          <Paragraph
            key={block.key}
            paragraph={block}
            currentKey={
              currentKey !== null && block.changeKeys.includes(currentKey) ? currentKey : null
            }
            {...rest}
          />
        ) : (
          <table key={block.key}>
            <tbody>
              {block.rows.map((row, rowIndex) => (
                <tr key={rowIndex}>
                  {row.cells.map((cell, cellIndex) => (
                    <td key={cellIndex} colSpan={cell.colSpan > 1 ? cell.colSpan : undefined}>
                      <Blocks blocks={cell.blocks} currentKey={currentKey} {...rest} />
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        )
      )}
    </>
  );
}

function hasText(blocks: readonly ReviewBlock[]): boolean {
  return blocks.some((block) =>
    block.kind === 'paragraph'
      ? block.pieces.length > 0 || block.changesWithoutText.length > 0
      : block.rows.some((row) => row.cells.some((cell) => hasText(cell.blocks)))
  );
}

/**
 * The review of a Word file: its text with each tracked change at its place, and Accept and
 * Reject for each one. The attorney types in Word; this pane follows each save. It is a review
 * pane, not a page layout.
 */
export const ReviewPane = memo(function ReviewPane({
  title,
  loadRedline,
  revisionKey,
  onAccept,
  onReject,
  onOpenInWord,
}: ReviewPaneProps) {
  const { state, replace, reload } = useDocxRedline(loadRedline, revisionKey);
  const redline = state.status === 'ready' ? state.redline : null;
  const view = useMemo(() => (redline ? buildReviewView(redline.model) : null), [redline]);
  const changes = view?.changes ?? NO_CHANGES;
  const canResolve = Boolean(onAccept && onReject);

  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [confirmingAll, setConfirmingAll] = useState<ReviewMode | null>(null);
  const [currentKey, setCurrentKey] = useState<string | null>(null);
  const scrollerRef = useRef<HTMLDivElement | null>(null);

  const updates = state.status === 'ready' ? state.updates : 0;
  const stagedAdded = state.status === 'ready' ? state.stagedAdded : 0;
  const [updatedNote, setUpdatedNote] = useState<string | null>(null);
  useEffect(() => {
    if (updates === 0) return undefined;
    setUpdatedNote(
      stagedAdded > 0
        ? `${AGENT_CHANGE_AUTHOR} staged ${stagedAdded} ${changesWord(stagedAdded)}`
        : 'Updated from Word'
    );
    setConfirmingAll(null);
    const timer = window.setTimeout(() => setUpdatedNote(null), UPDATED_NOTE_MS);
    return () => window.clearTimeout(timer);
  }, [updates, stagedAdded]);

  // The change in front went (accepted, rejected, or changed in Word): the one that took its
  // place comes in front, so a review goes on from where it was.
  const currentIndexRef = useRef(-1);
  useEffect(() => {
    if (currentKey === null) return;
    const index = changes.findIndex((entry) => entry.key === currentKey);
    if (index >= 0) {
      currentIndexRef.current = index;
      return;
    }
    setCurrentKey(changes[Math.min(currentIndexRef.current, changes.length - 1)]?.key ?? null);
  }, [changes, currentKey]);

  const changesRef = useRef(changes);
  changesRef.current = changes;
  const currentKeyRef = useRef(currentKey);
  currentKeyRef.current = currentKey;

  const step = useCallback((delta: 1 | -1) => {
    const all = changesRef.current;
    if (all.length === 0) return;
    const at = all.findIndex((entry) => entry.key === currentKeyRef.current);
    const first = delta === 1 ? 0 : all.length - 1;
    const { key } = all[at < 0 ? first : (at + delta + all.length) % all.length];
    setCurrentKey(key);
    const marks = scrollerRef.current?.querySelectorAll<HTMLElement>('[data-change-key]') ?? [];
    const target = [...marks].find((element) => element.dataset.changeKey === key);
    const calm = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    target?.scrollIntoView?.({ block: 'center', behavior: calm ? 'auto' : 'smooth' });
  }, []);

  const resolve = useCallback<Resolve>(
    (mode, target) => {
      const act = mode === 'accept' ? onAccept : onReject;
      if (!act || busyRef.current) return;
      const revisionIds =
        target === 'all'
          ? [...new Set(changesRef.current.flatMap((entry) => entry.change.revisionIds))]
          : [...target.change.revisionIds];
      busyRef.current = true;
      setBusy(true);
      setNotice(null);
      setConfirmingAll(null);
      act(revisionIds)
        .then(
          (outcome: DocxReviewOutcome) => {
            if (outcome.ok) {
              replace(outcome.redline);
            } else {
              setNotice(outcome.message);
              reload();
            }
          },
          () => {
            setNotice(ACT_FAILED);
            reload();
          }
        )
        .finally(() => {
          busyRef.current = false;
          setBusy(false);
        });
    },
    [onAccept, onReject, replace, reload]
  );

  const total = changes.length;
  const currentAt =
    currentKey === null ? -1 : changes.findIndex((entry) => entry.key === currentKey);

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col">
      <div className={toolRowClass}>
        {redline && (
          <span
            className={cn(
              'inline-flex h-[22px] flex-none items-center rounded-full border border-border-secondary bg-background-secondary px-2 font-medium tabular-nums text-text-secondary',
              confirmingAll && '@max-[520px]:hidden'
            )}
          >
            {counterLabel(total, stagedCountOf(redline))}
          </span>
        )}
        {total > 0 && !confirmingAll && (
          <span role="group" aria-label="Go to a change" className="flex flex-none items-center">
            <button
              type="button"
              className={smallIconButtonClass}
              onClick={() => step(-1)}
              aria-label="Previous change"
              title="Previous change"
            >
              <ChevronUp className="size-3.5" aria-hidden="true" />
            </button>
            {currentAt >= 0 && (
              <span className="px-0.5 tabular-nums text-text-tertiary @max-[360px]:hidden">
                {currentAt + 1} of {total}
              </span>
            )}
            <button
              type="button"
              className={smallIconButtonClass}
              onClick={() => step(1)}
              aria-label="Next change"
              title="Next change"
            >
              <ChevronDown className="size-3.5" aria-hidden="true" />
            </button>
          </span>
        )}
        <span
          role="status"
          className={cn(
            'ml-1 flex min-w-0 items-center gap-1 text-text-secondary transition-opacity duration-300',
            updatedNote && !confirmingAll ? 'opacity-100' : 'opacity-0'
          )}
        >
          {updatedNote && !confirmingAll && (
            <>
              <Check className="size-3.5 flex-none text-text-success" aria-hidden="true" />
              <span className="truncate">{updatedNote}</span>
            </>
          )}
        </span>
        <div className="min-w-0 flex-1" />
        {canResolve && confirmingAll ? (
          <span role="group" aria-label="Confirm" className="flex min-w-0 items-center gap-1.5">
            <span className="min-w-0 truncate text-text-primary">
              {confirmingAll === 'accept' ? 'Accept' : 'Reject'} all {total} changes?
            </span>
            <button
              type="button"
              className={primaryToolPillClass}
              disabled={busy}
              onClick={() => resolve(confirmingAll, 'all')}
            >
              {confirmingAll === 'accept' ? 'Yes, accept all' : 'Yes, reject all'}
            </button>
            <button type="button" className={toolPillClass} onClick={() => setConfirmingAll(null)}>
              Cancel
            </button>
          </span>
        ) : (
          canResolve &&
          total > 1 && (
            <>
              <button
                type="button"
                className={toolPillClass}
                disabled={busy}
                onClick={() => setConfirmingAll('accept')}
              >
                Accept all
              </button>
              <button
                type="button"
                className={toolPillClass}
                disabled={busy}
                onClick={() => setConfirmingAll('reject')}
              >
                Reject all
              </button>
            </>
          )
        )}
        {onOpenInWord && (
          <button
            type="button"
            className={cn(pillButtonClass, 'h-6 px-2')}
            onClick={onOpenInWord}
            aria-label="Open in Word"
            title="Type in Word. This pane shows each save"
          >
            <ExternalLink className="size-3.5 text-text-tertiary" aria-hidden="true" />
            <span className="@max-[520px]:hidden">Open in Word</span>
          </button>
        )}
      </div>

      {notice && (
        <div
          role="alert"
          className="flex flex-none items-start gap-2 border-b border-border-secondary bg-background-secondary px-3 py-1.5 text-xs leading-[18px] text-text-danger"
        >
          <span className="min-w-0 flex-1">{notice}</span>
          <button
            type="button"
            className={smallIconButtonClass}
            onClick={() => setNotice(null)}
            aria-label="Hide this message"
            title="Hide this message"
          >
            <X className="size-3.5" aria-hidden="true" />
          </button>
        </div>
      )}

      <div
        ref={scrollerRef}
        tabIndex={0}
        role="region"
        aria-label={title}
        aria-busy={busy}
        className={cn('@container min-h-0 flex-1 overflow-auto outline-none', deskClass)}
      >
        {state.status === 'loading' ? (
          <div className="flex h-full items-center justify-center gap-2 text-xs text-text-secondary">
            <LoaderCircle className="size-3.5 animate-spin" />
            Opening…
          </div>
        ) : !view ? (
          <div className="flex h-full flex-col items-center justify-center gap-1 px-6 text-center">
            <p className="text-sm font-medium text-text-primary">This document cannot show here</p>
            <p className="max-w-xs text-xs leading-relaxed text-text-secondary">
              Word can have it open and locked, or the file is damaged or not a Word document.
              {onOpenInWord ? ' Open it in Word to check it.' : ''}
            </p>
          </div>
        ) : (
          <div className="p-5 @max-[520px]:p-2.5">
            {hasText(view.blocks) ? (
              <article className="pb-docx-sheet mx-auto max-w-[680px] rounded-[4px] border-[0.5px] border-border-primary bg-background-primary px-9 pb-10 pt-8 text-text-primary shadow-sm @max-[520px]:px-5 @max-[520px]:pt-6">
                <Blocks
                  blocks={view.blocks}
                  currentKey={currentKey}
                  disabled={busy}
                  canResolve={canResolve}
                  onResolve={resolve}
                />
              </article>
            ) : (
              <p className="py-10 text-center text-xs text-text-secondary">
                This document has no text yet.
              </p>
            )}
          </div>
        )}
      </div>
    </div>
  );
});
