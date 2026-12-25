import { type ComponentRef, type ReactNode, useEffect, useRef, useState } from 'react';
import { LoaderCircle } from 'lucide-react';
import {
  type BasisCheckResult,
  type BasisItem,
  type BasisPlace,
  type BasisSuggestion,
  type BasisTable,
  basisTable,
  coverPageNote,
  describeBasisPlace,
  laterClaimsNote,
  renumberingNote,
  uncomparedTexts,
} from '@patbeam/craft';
import { cn } from '../../utils';
import { BasisTableDialog } from './BasisTableDialog';
import { actionClass, placeClass } from './styles';
import { RowSuggestion, SuggestCard, TurnOnAiDialog } from './Suggestions';
import { useBasisSuggestions } from './useBasisSuggestions';
import type { BasisContextValue } from './basisContext';
import type { BasisCheckState, OcrState } from './useBasisCheck';
import type { VersionComparison } from './useVersionComparison';
import { VersionChoice } from './VersionChoice';

const MAX_PLACES = 5;

const versionDate = new Intl.DateTimeFormat('en-GB', { dateStyle: 'long', timeStyle: 'short' });

/** The words stay in the text colour: the status colours are too light for small text. */
const RESULT_DOT: Record<BasisItem['result'], string> = {
  'same-words': 'bg-background-success',
  'different-context': 'bg-background-warning',
  'not-found': 'bg-background-danger',
  chosen: 'bg-background-info',
  deletion: 'bg-border-primary',
};

function resultText(item: BasisItem, isIncomplete: boolean): string {
  switch (item.result) {
    case 'same-words':
      return 'Same words';
    case 'different-context':
      return item.longest
        ? `Part of the phrase found: “${item.longest.phrase}”`
        : item.parts?.[0]?.text.includes(' ')
          ? 'Parts found, but not together'
          : 'Words found, but not together';
    case 'not-found':
      return isIncomplete
        ? 'No exact words found in the text that was read'
        : 'No exact words found';
    case 'chosen':
      return 'Chosen by you';
    case 'deletion':
      return item.isClaimDeleted ? 'Claim deleted' : 'Deleted. Check by hand.';
  }
}

function plural(count: number, word: string): string {
  return `${count} ${word}${count === 1 ? '' : 's'}`;
}

function countText(items: readonly BasisItem[]): string {
  const additions = items.filter((item) => item.result !== 'deletion').length;
  const deletions = items.reduce(
    (total, item) => total + (item.result === 'deletion' ? 1 : item.replaces.length),
    0
  );
  return `${plural(additions, 'addition')}, ${plural(deletions, 'deletion')}`;
}

/** "12 to 14, 20" */
export function sheetRanges(sheets: readonly number[]): string {
  const ranges: [number, number][] = [];
  for (const sheet of sheets) {
    const last = ranges.at(-1);
    if (last && sheet === last[1] + 1) last[1] = sheet;
    else ranges.push([sheet, sheet]);
  }
  return ranges.map(([from, to]) => (from === to ? `${from}` : `${from} to ${to}`)).join(', ');
}

/** The first place of a row: a click on the row goes there. */
export function firstPlaceOf(item: BasisItem): BasisPlace | undefined {
  switch (item.result) {
    case 'same-words':
    case 'chosen':
      return item.places[0];
    case 'different-context':
      return item.longest?.places[0] ?? item.parts?.[0]?.place;
    default:
      return undefined;
  }
}

function Places({
  places,
  onShow,
}: {
  places: readonly { place: BasisPlace; label?: string }[];
  onShow: (place: BasisPlace) => void;
}) {
  return (
    <span className="flex flex-wrap gap-x-2 gap-y-0.5">
      {places.slice(0, MAX_PLACES).map(({ place, label }, index) => (
        <button key={index} type="button" className={placeClass} onClick={() => onShow(place)}>
          {label ? `${label}: ` : ''}
          {describeBasisPlace(place)}
          {place.fromOcr ? ', from OCR' : ''}
        </button>
      ))}
      {places.length > MAX_PLACES && <span>and {places.length - MAX_PLACES} more</span>}
    </span>
  );
}

function placesOf(item: BasisItem): { place: BasisPlace; label?: string }[] {
  switch (item.result) {
    case 'same-words':
    case 'chosen':
      return item.places.map((place) => ({ place }));
    case 'different-context':
      return item.longest
        ? item.longest.places.map((place) => ({ place }))
        : (item.parts ?? []).map(({ text, place }) => ({ place, label: `“${text}”` }));
    default:
      return [];
  }
}

interface RowProps {
  item: BasisItem;
  suggestion?: BasisSuggestion;
  isCurrent: boolean;
  isIncomplete: boolean;
  isChoosing: boolean;
  documentPath: string;
  basis: BasisContextValue;
  onSelect: () => void;
}

function Row({
  item,
  suggestion,
  isCurrent,
  isIncomplete,
  isChoosing,
  documentPath,
  basis,
  onSelect,
}: RowProps) {
  const rowRef = useRef<ComponentRef<'li'>>(null);
  useEffect(() => {
    if (isCurrent) rowRef.current?.scrollIntoView?.({ block: 'nearest' });
  }, [isCurrent]);

  const show = (place: BasisPlace) => {
    onSelect();
    basis.showPlace(place.parts[0]);
  };
  const first = firstPlaceOf(item);
  const parts =
    item.result === 'same-words'
      ? [
          ...new Map(
            item.places.flatMap((place) => place.alsoInSentence).map((part) => [part.sign, part])
          ).values(),
        ]
      : [];
  const canChoose =
    item.result === 'different-context' || item.result === 'not-found' || item.result === 'chosen';

  return (
    <li
      ref={rowRef}
      data-basis-row={item.result}
      className={cn('rounded-lg px-2.5 py-2', isCurrent && 'bg-background-secondary')}
    >
      <button
        type="button"
        aria-current={isCurrent}
        onClick={() => (first ? show(first) : onSelect())}
        className="block w-full rounded-sm text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
      >
        <span className="flex items-baseline gap-1.5 text-xs font-medium text-text-primary">
          <span
            className={cn('size-2 flex-none rounded-full', RESULT_DOT[item.result])}
            aria-hidden="true"
          />
          {resultText(item, isIncomplete)}
        </span>
        <span className="mt-0.5 block text-[13px] leading-[18px] text-text-secondary [overflow-wrap:anywhere]">
          {item.result !== 'deletion' && item.before}
          <span className="font-medium text-text-primary">{item.text}</span>
          {item.result !== 'deletion' && item.after}
        </span>
      </button>
      <div className="mt-0.5 flex flex-col gap-0.5 text-xs leading-[17px] text-text-secondary">
        {item.claim !== undefined && (
          <span>
            Claim {item.claim}
            {item.result === 'deletion' && item.isClaimDeleted ? ' (deleted)' : ''}
          </span>
        )}
        {item.result !== 'deletion' && item.replaces.length > 0 && (
          <span>Replaces: {item.replaces.join(' … ')}</span>
        )}
        <Places places={placesOf(item)} onShow={show} />
        {parts.length > 0 && (
          <span>
            Also in this sentence: {parts.map(({ term, sign }) => `${term} (${sign})`).join(', ')}
          </span>
        )}
      </div>
      {suggestion && (
        <RowSuggestion
          suggestion={suggestion}
          isCurrent={isCurrent}
          onShow={show}
          onUse={(places) =>
            basis.choosePlaces({ document: documentPath, key: suggestion.key }, places)
          }
        />
      )}
      {isCurrent && (
        <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
          {isChoosing ? (
            <ChoosingNote basis={basis} />
          ) : (
            <>
              {canChoose && (
                <button
                  type="button"
                  className={actionClass}
                  onClick={() => basis.startChoosing({ document: documentPath, key: item.key })}
                >
                  {item.result === 'chosen' ? 'Choose another passage' : 'Choose a passage'}
                </button>
              )}
              {item.result === 'chosen' && (
                <button
                  type="button"
                  className={actionClass}
                  onClick={() => basis.removeChoice({ document: documentPath, key: item.key })}
                >
                  Remove
                </button>
              )}
              <button
                type="button"
                className={actionClass}
                onClick={() => basis.askAgent(documentPath, item)}
              >
                Ask the agent
              </button>
            </>
          )}
        </div>
      )}
    </li>
  );
}

/** The words that are selected in a tab with this file, or an empty text. */
function selectionIn(path: string): string {
  const selection = document.getSelection();
  const node = selection?.anchorNode;
  const element = node instanceof Element ? node : node?.parentElement;
  const isInSource = element?.closest<HTMLElement>('[data-pane-path]')?.dataset.panePath === path;
  return isInSource ? (selection?.toString().trim() ?? '') : '';
}

function ChoosingNote({ basis }: { basis: BasisContextValue }) {
  const path = basis.source?.document ?? '';
  const isWord = /\.docx$/i.test(path);
  const [selected, setSelected] = useState('');
  useEffect(() => {
    if (!isWord) return undefined;
    const read = () => setSelected(selectionIn(path));
    document.addEventListener('selectionchange', read);
    return () => document.removeEventListener('selectionchange', read);
  }, [isWord, path]);

  return (
    <>
      <span role="status" className="text-xs leading-[17px] text-text-primary">
        Select the words in {basis.sourceName}, then choose “Use as basis”.
      </span>
      {isWord && (
        <button
          type="button"
          className={actionClass}
          disabled={!selected}
          // The selection stays while the pointer is on the button.
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => basis.chooseQuote(selected)}
        >
          Use as basis
        </button>
      )}
      <button type="button" className={actionClass} onClick={basis.cancelChoosing}>
        Cancel
      </button>
    </>
  );
}

function Message({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-col items-start gap-2 px-3 py-4 text-[13px] leading-[19px] text-text-primary">
      {children}
    </div>
  );
}

function MarkButtons({ basis }: { basis: BasisContextValue }) {
  return (
    <>
      {basis.candidate && (
        <button
          type="button"
          className={actionClass}
          onClick={() => basis.candidate && basis.markSource(basis.candidate.path)}
        >
          <span className="max-w-[220px] truncate">Mark {basis.candidate.name} as filed</span>
        </button>
      )}
      <button type="button" className={actionClass} onClick={basis.chooseFile}>
        {basis.candidate ? 'Choose another file' : 'Choose the file'}
      </button>
    </>
  );
}

function OcrButton({ ocr, onRead }: { ocr: OcrState; onRead?: () => void }) {
  if (!onRead) return null;
  if (ocr === 'failed') return <span>OCR found no text or is not on this computer.</span>;
  return (
    <button type="button" className={actionClass} disabled={ocr === 'reading'} onClick={onRead}>
      {ocr === 'reading' ? 'Reading…' : 'Read with OCR'}
    </button>
  );
}

function Refusal({
  result,
  basis,
  ocr,
  readWithOcr,
}: {
  result: Extract<BasisCheckResult, { ok: false }>;
  basis: BasisContextValue;
  ocr: OcrState;
  readWithOcr?: () => void;
}) {
  const name = basis.sourceName;
  switch (result.reason) {
    case 'source-changed':
      return (
        <Message>
          <p>
            <strong className="font-medium">{name} changed after you marked it as filed.</strong>{' '}
            The check stopped, because the text can be different.
          </p>
          <button
            type="button"
            className={actionClass}
            onClick={() => basis.source && basis.markSource(basis.source.document)}
          >
            Mark this version as filed
          </button>
        </Message>
      );
    case 'source-has-no-text':
      return (
        <Message>
          <p>{name} has no text. It can be a scan.</p>
          <OcrButton ocr={ocr} onRead={readWithOcr} />
        </Message>
      );
    case 'different-languages':
      return (
        <Message>
          The claims and {name} are in different languages. The check compares words, so it cannot
          run.
        </Message>
      );
    case 'no-tracked-changes':
      return <Message>This document has no tracked changes, so there is nothing to check.</Message>;
  }
}

export interface BasisListProps {
  basis: BasisContextValue;
  documentPath: string;
  state: BasisCheckState;
  ocr: OcrState;
  readWithOcr?: () => void;
  /** For a file with no tracked changes: the changes since a kept version. */
  comparison?: VersionComparison | null;
  currentIndex: number | null;
  onSelect: (index: number) => void;
  className?: string;
}

/** Each addition of the claims with the place of the same words in the application as filed. */
export function BasisList({
  basis,
  documentPath,
  state,
  ocr,
  readWithOcr,
  comparison,
  currentIndex,
  onSelect,
  className,
}: BasisListProps) {
  const result = state.status === 'done' && state.result.ok ? state.result : null;
  const { choosing, ai } = basis;
  const { suggestions, ask } = useBasisSuggestions(
    basis,
    documentPath,
    state.status === 'done' ? state.checked : null
  );
  // The choice of the version replaces these two messages.
  const waitsForVersion =
    comparison != null &&
    (state.status === 'checking'
      ? comparison.status === 'not-chosen' || comparison.status === 'failed'
      : state.status === 'done' &&
        !state.result.ok &&
        state.result.reason === 'no-tracked-changes');
  const [table, setTable] = useState<BasisTable | null>(null);
  const tableOf = (checked: NonNullable<typeof result>): BasisTable => {
    const made = basisTable(checked);
    if (comparison?.status !== 'done') return made;
    const { label, timestamp } = comparison.version;
    const note = `The amendments are the changes since the version “${label}” of ${versionDate.format(timestamp)}.`;
    return { ...made, notes: [note, ...made.notes] };
  };
  const unread = result?.unreadSheets ?? [];
  const uncompared = uncomparedTexts(result?.uncompared ?? []);
  return (
    <aside
      aria-label="Basis"
      className={cn('flex min-h-0 flex-col bg-background-primary', className)}
    >
      <div className="flex h-9 flex-none items-center gap-2 border-b border-border-secondary px-3 text-xs">
        <span className="font-medium text-text-primary">Basis</span>
        {result && (
          <span className="ml-auto truncate tabular-nums text-text-secondary">
            {countText(result.items)}
          </span>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {comparison && state.status !== 'no-source' && <VersionChoice comparison={comparison} />}
        {state.status === 'checking' && !waitsForVersion && (
          <div
            role="status"
            className="flex items-center gap-2 px-3 py-4 text-xs text-text-secondary"
          >
            <LoaderCircle className="size-3.5 animate-spin" aria-hidden="true" />
            Checking…
          </div>
        )}
        {state.status === 'no-source' && (
          <Message>
            <p>PatBeam does not know which file is the application as filed.</p>
            <MarkButtons basis={basis} />
          </Message>
        )}
        {state.status === 'unreadable' && (
          <Message>
            <p>{basis.sourceName} cannot be read. It can be moved, damaged or locked.</p>
            <MarkButtons basis={basis} />
          </Message>
        )}
        {state.status === 'tracked-changes' && (
          <Message>
            <p>
              {basis.sourceName} has tracked changes, so it is not clear which text was filed. Mark
              a file with no tracked changes.
            </p>
            <MarkButtons basis={basis} />
          </Message>
        )}
        {state.status === 'done' && !state.result.ok && !waitsForVersion && (
          <Refusal result={state.result} basis={basis} ocr={ocr} readWithOcr={readWithOcr} />
        )}
        {result && (
          <>
            {unread.length > 0 && (
              <div className="mx-2 mt-2 flex flex-col items-start gap-1.5 rounded-lg bg-background-warning/15 px-2.5 py-2 text-xs leading-[17px] text-text-primary">
                <span>
                  {unread.length === 1
                    ? '1 page has no text and was not checked: page '
                    : `${unread.length} pages have no text and were not checked: pages `}
                  {sheetRanges(unread)} of the PDF.
                </span>
                <OcrButton ocr={ocr} onRead={readWithOcr} />
              </div>
            )}
            {result.laterClaimsSheet !== undefined && (
              <p className="mx-2 mt-2 rounded-lg bg-background-secondary px-2.5 py-2 text-xs leading-[17px] text-text-primary">
                {laterClaimsNote(result.laterClaimsSheet)}
              </p>
            )}
            {result.coverSheet !== undefined && (
              <p className="mx-2 mt-2 px-2.5 text-xs leading-[17px] text-text-secondary">
                {coverPageNote(result.coverSheet)}
              </p>
            )}
            <SuggestCard
              ai={ai}
              documentPath={documentPath}
              items={result.items}
              suggestions={suggestions}
              onAsk={ask}
            />
            <ul className="flex flex-col gap-0.5 p-1.5">
              {result.items.map((item, index) => (
                <Row
                  key={index}
                  item={item}
                  suggestion={'key' in item ? suggestions?.of.get(item.key) : undefined}
                  isCurrent={index === currentIndex}
                  isIncomplete={unread.length > 0}
                  isChoosing={
                    choosing !== null &&
                    choosing.document === documentPath &&
                    item.result !== 'deletion' &&
                    choosing.key === item.key
                  }
                  documentPath={documentPath}
                  basis={basis}
                  onSelect={() => onSelect(index)}
                />
              ))}
            </ul>
            {result.renumbering && (
              <p className="px-4 pb-3 text-xs leading-[17px] text-text-secondary">
                {renumberingNote(result.renumbering)}
              </p>
            )}
            {uncompared.length > 0 && (
              <p className="px-4 pb-3 text-xs leading-[17px] text-text-secondary [overflow-wrap:anywhere]">
                Not compared, no words:{' '}
                {uncompared
                  .slice(0, 12)
                  .map((text) => `“${text}”`)
                  .join(' ')}
                {uncompared.length > 12 && ` and ${uncompared.length - 12} more`}
              </p>
            )}
          </>
        )}
      </div>
      <div className="flex flex-none flex-col items-start gap-2 border-t border-border-secondary px-3 py-2">
        <p className="text-xs leading-[17px] text-text-secondary">
          Compares words only. It does not decide if an amendment is allowed.
          {suggestions &&
            ' AI can miss a passage. PatBeam checked that each quote is in the application. You decide if it is a basis.'}
        </p>
        {ai.isOn && (
          <p className="text-xs leading-[17px] text-text-secondary">
            AI is on for this matter.{' '}
            <button type="button" className={placeClass} onClick={ai.turnOff}>
              Turn off
            </button>
          </p>
        )}
        {result && result.items.length > 0 && (
          <button type="button" className={actionClass} onClick={() => setTable(tableOf(result))}>
            Make basis table
          </button>
        )}
      </div>
      {ai.state?.status === 'needs-yes' && ai.state.question.document === documentPath && (
        <TurnOnAiDialog
          service={ai.state.service}
          sourceName={basis.sourceName}
          onYes={ai.allow}
          onNo={ai.dismiss}
        />
      )}
      {table && (
        <BasisTableDialog
          table={table}
          sourceName={basis.sourceName}
          onMake={() => basis.makeTable(documentPath, table)}
          onClose={() => setTable(null)}
        />
      )}
    </aside>
  );
}
