import {
  type CSSProperties,
  type ReactNode,
  createElement,
  memo,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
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
  BasisContext,
  BasisList,
  type BasisMark,
  type BasisMarks,
  cutRun,
  firstPlaceOf,
  marksOf,
  useBasisCheck,
  useVersionComparison,
} from '../basis';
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
  /** The path in the matter. With it and a `BasisContext`, the "Basis" button shows. */
  documentPath?: string;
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
const NO_MARKS: BasisMarks = new Map();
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

interface BasisView {
  marks: BasisMarks;
  currentIndex: number | null;
  onSelect: (index: number) => void;
}

/** Each result has its own line, so that the colour is never the only sign. */
const BASIS_MARK_CLASS: Record<BasisMark['result'], string> = {
  'same-words': 'bg-background-success/20 decoration-text-success decoration-solid',
  'different-context': 'bg-background-warning/20 decoration-text-warning decoration-dashed',
  'not-found': 'bg-background-danger/20 decoration-text-danger decoration-dotted',
  chosen: 'bg-background-info/20 decoration-text-info decoration-double',
  deletion: '',
};

function basisMarkedText(
  run: DocxInlineRun,
  offset: number,
  marks: readonly BasisMark[],
  basis: BasisView
): ReactNode {
  return cutRun(run, offset, marks).map(({ text, mark }, index) =>
    mark ? (
      // The list has the same place as a button, for the keyboard and assistive technology.
      <mark
        key={index}
        data-basis-mark={mark.index}
        className={cn(
          'cursor-pointer rounded-sm py-0.5 text-inherit underline decoration-2 underline-offset-4',
          BASIS_MARK_CLASS[mark.result],
          mark.index === basis.currentIndex && 'ring-1 ring-ring-info ring-offset-1'
        )}
        onClick={() => basis.onSelect(mark.index)}
      >
        {text}
      </mark>
    ) : (
      <span key={index} className="rounded-sm bg-background-tertiary py-0.5">
        {text}
      </span>
    )
  );
}

function Run({ run, marked }: { run: DocxInlineRun; marked?: ReactNode }) {
  const lines = [
    run.underline ? 'underline' : null,
    run.strike || run.state === 'del' ? 'line-through' : null,
  ].filter(Boolean);
  const style: CSSProperties | undefined =
    lines.length > 0 ? { textDecorationLine: lines.join(' ') } : undefined;
  const weight = cn(run.bold && 'font-semibold', run.italic && 'italic');
  let content: ReactNode = marked ?? run.text;
  if (run.verticalAlign === 'superscript') content = <sup>{content}</sup>;
  if (run.verticalAlign === 'subscript') content = <sub>{content}</sub>;

  if (run.state === 'ins') {
    return (
      <ins
        className={cn(
          'rounded-sm py-0.5 text-text-primary',
          marked === undefined && 'bg-background-success/20',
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
  /** Set while the "Basis" list is open: the additions then show their result. */
  basis: BasisView | null;
}

const Paragraph = memo(function Paragraph({
  paragraph,
  currentKey,
  disabled,
  canResolve,
  onResolve,
  basis,
}: ParagraphProps) {
  const { block, pieces, changesWithoutText, notes } = paragraph;
  if (pieces.length === 0 && changesWithoutText.length === 0) return null;

  const marks = basis?.marks.get(block.paraId);
  const offsets = new Map<DocxInlineRun, number>();
  let length = 0;
  for (const run of block.runs) {
    offsets.set(run, length);
    if (run.state !== 'del') length += run.text.length;
  }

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
        const runs = piece.runs.map((run, runIndex) => (
          <Run
            key={runIndex}
            run={run}
            {...(basis && run.state === 'ins'
              ? { marked: basisMarkedText(run, offsets.get(run) ?? 0, marks ?? [], basis) }
              : {})}
          />
        ));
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
            {piece.endsChange && !basis && controls(piece.change)}
          </span>
        );
      })}
      {(basis ? [] : changesWithoutText).map((entry) => (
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
  basis: BasisView | null;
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
  documentPath,
  loadRedline,
  revisionKey,
  onAccept,
  onReject,
  onOpenInWord,
}: ReviewPaneProps) {
  const { state, replace, reload } = useDocxRedline(loadRedline, revisionKey);
  const redline = state.status === 'ready' ? state.redline : null;

  const basis = useContext(BasisContext);
  const [basisOn, setBasisOn] = useState(false);
  const hasNoChanges = redline?.model.changes.length === 0;
  const canCheckBasis = Boolean(
    basis &&
    documentPath &&
    redline &&
    (!hasNoChanges || basis.history) &&
    basis.source?.document !== documentPath
  );
  const showsBasis = canCheckBasis && basisOn;
  const comparison = useVersionComparison(
    basis,
    documentPath,
    redline?.model ?? null,
    showsBasis && hasNoChanges
  );
  const comparedModel = comparison?.status === 'done' ? comparison.redline.model : null;
  const basisModel = comparison ? comparedModel : (redline?.model ?? null);

  const model = comparedModel ?? redline?.model;
  const view = useMemo(() => (model ? buildReviewView(model) : null), [model]);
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

  const [basisIndex, setBasisIndex] = useState<number | null>(null);
  const check = useBasisCheck(basis, documentPath, basisModel, showsBasis);
  const basisItems =
    check.state.status === 'done' && check.state.result.ok ? check.state.result.items : null;
  const marks = useMemo(() => (basisItems ? marksOf(basisItems) : null), [basisItems]);
  const showPlace = basis?.showPlace;

  // The rows are in reading order, so another number of rows means that the place is not the same.
  // A new check has no rows for a moment: the row stays selected, for example after a choice.
  const rowCount = basisItems?.length;
  const lastRowCountRef = useRef(rowCount);
  useLayoutEffect(() => {
    if (rowCount === undefined || rowCount === lastRowCountRef.current) return;
    lastRowCountRef.current = rowCount;
    setBasisIndex(null);
  }, [rowCount]);

  const selectFromList = useCallback((index: number) => {
    setBasisIndex(index);
    scrollerRef.current
      ?.querySelector(`[data-basis-mark="${index}"]`)
      ?.scrollIntoView?.({ block: 'nearest' });
  }, []);
  const selectFromText = useCallback(
    (index: number) => {
      setBasisIndex(index);
      const place = basisItems ? firstPlaceOf(basisItems[index]) : undefined;
      if (place) showPlace?.(place.parts[0]);
    },
    [basisItems, showPlace]
  );
  const basisView = useMemo<BasisView | null>(
    () =>
      showsBasis
        ? { marks: marks ?? NO_MARKS, currentIndex: basisIndex, onSelect: selectFromText }
        : null,
    [showsBasis, marks, basisIndex, selectFromText]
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
            {comparedModel
              ? `${total} ${changesWord(total)} since the version`
              : counterLabel(total, stagedCountOf(redline))}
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
        {canResolve && confirmingAll && !showsBasis ? (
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
          !showsBasis &&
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
        {canCheckBasis && (
          <button
            type="button"
            className={cn(
              toolPillClass,
              showsBasis && 'bg-background-inverse text-text-inverse hover:text-text-inverse'
            )}
            aria-pressed={showsBasis}
            title="Compare each addition with the application as filed"
            onClick={() => {
              setConfirmingAll(null);
              if (!basisOn) basis?.refresh();
              setBasisOn(!basisOn);
            }}
          >
            Basis
          </button>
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

      <div className="@container flex min-h-0 flex-1">
        <div className="flex min-h-0 min-w-0 flex-1 flex-row @max-[560px]:flex-col">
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
                <p className="text-sm font-medium text-text-primary">
                  This document cannot show here
                </p>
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
                      basis={basisView}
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
          {showsBasis && basis && documentPath && (
            <BasisList
              basis={basis}
              documentPath={documentPath}
              state={check.state}
              ocr={check.ocr}
              comparison={comparison}
              readWithOcr={check.readWithOcr}
              currentIndex={basisIndex}
              onSelect={selectFromList}
              className="w-[272px] flex-none border-l border-border-secondary @max-[560px]:h-1/2 @max-[560px]:w-full @max-[560px]:border-l-0 @max-[560px]:border-t"
            />
          )}
        </div>
      </div>
    </div>
  );
});
