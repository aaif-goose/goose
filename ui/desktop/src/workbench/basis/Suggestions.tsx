import { type ReactNode, useId } from 'react';
import { LoaderCircle } from 'lucide-react';
import { type BasisPlace, type BasisSuggestion, describeBasisPlace } from '@patbeam/craft';
import { Button } from '../../components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '../../components/ui/dialog';
import { cn } from '../../utils';
import type { AiService } from './aiService';
import { actionClass, placeClass } from './styles';
import type { BasisAi, BasisAiProblem } from './useBasisAi';
import { sheetRanges } from './sheetRanges';
import type { BasisSuggestionsState, RowDraft } from './useBasisSuggestions';

const LETTERS = 'ABC';
const cardClass =
  'mx-2 mt-2 flex flex-col items-start gap-1.5 rounded-lg bg-background-secondary px-2.5 py-2 text-xs leading-[17px] text-text-primary';

const quoteOf = (place: BasisPlace) =>
  place.parts.map((part) => part.reading ?? part.quote).join(' ');

function problemText(problem: BasisAiProblem): string {
  switch (problem.reason) {
    case 'no-service':
      return 'No AI service is connected. Connect one in the settings, for example with an API key.';
    case 'own-agent':
      return `${problem.serviceName} runs its own agent with its own tools, so PatBeam sent nothing to it. For suggestions, choose a service that answers a plain question, for example one with an API key or ChatGPT.`;
    case 'unreadable-answer':
      return 'PatBeam could not read the answer of the AI service. You can try again.';
    case 'failed':
      return `The AI service gave no answer: ${problem.message}`;
    case 'not-saved':
      return 'The answer of the AI service is here, but PatBeam could not save it in the matter folder. You can save it again without a new question.';
  }
}

/** The button for all rows, and what happens with the question. */
export function SuggestCard({
  ai,
  documentPath,
  state: { rows, suggestions, ask },
}: {
  ai: BasisAi;
  documentPath: string;
  state: BasisSuggestionsState;
}) {
  const { state: question } = ai;
  const isBusy = question?.status === 'starting' || question?.status === 'reading';
  if (isBusy && question.question.document === documentPath) {
    return (
      <div role="status" className={cardClass}>
        <span className="flex items-center gap-1.5 font-medium">
          <LoaderCircle className="size-3.5 animate-spin" aria-hidden="true" />
          AI is reading the application…
        </span>
        <span>This can take a minute. PatBeam then looks for each quote in the application.</span>
        <button type="button" className={actionClass} onClick={ai.dismiss}>
          Stop waiting
        </button>
      </div>
    );
  }
  const askButton = (label: string) => (
    <button type="button" className={actionClass} disabled={isBusy} onClick={ask}>
      {label}
    </button>
  );
  if (question?.status === 'problem' && question.question.document === documentPath) {
    return (
      <div role="alert" className={cardClass}>
        <span className="[overflow-wrap:anywhere]">{problemText(question.problem)}</span>
        <span className="flex flex-wrap gap-1.5">
          {question.problem.reason === 'not-saved' ? (
            <button type="button" className={actionClass} onClick={ai.saveAgain}>
              Save again
            </button>
          ) : (
            askButton('Try again')
          )}
          <button type="button" className={actionClass} onClick={ai.dismiss}>
            Close
          </button>
        </span>
      </div>
    );
  }
  if (!rows || rows.open + rows.sameWords === 0) return null;
  if (suggestions) {
    const { missing, newSheets, lostSheets } = suggestions;
    if (lostSheets.length > 0) {
      return (
        <div className={cardClass}>
          Some suggestions can be about pages that have no text now: {sheetRanges(lostSheets)} of
          the PDF. Read these pages with OCR to see them again.
        </div>
      );
    }
    if (missing === 0 && newSheets.length === 0) return null;
    return (
      <div className={cardClass}>
        <span>
          {newSheets.length > 0 &&
            `AI did not see the text of these pages: ${sheetRanges(newSheets)} of the PDF. `}
          {missing > 0 &&
            (missing === 1
              ? '1 row has no answer from AI. '
              : `${missing} rows have no answer from AI. `)}
          A new question is about all rows and takes the place of these suggestions.
        </span>
        {askButton('Ask again')}
      </div>
    );
  }
  const { open } = rows;
  return (
    <div className={cardClass}>
      {open > 0 && (
        <span className="font-medium">
          {open === 1 ? '1 addition has no basis yet' : `${open} additions have no basis yet`}
        </span>
      )}
      <span>
        {open > 0
          ? 'AI can look for passages with the same meaning in the application as filed. It also adds notes to the “Same words” rows.'
          : 'AI can look for a condition in the application that a “Same words” row leaves out.'}
      </span>
      {askButton('Suggest passages')}
    </div>
  );
}

/** Before the first question of a matter. Nothing goes out before the yes. */
export function TurnOnAiDialog({
  service,
  sourceName,
  onYes,
  onNo,
}: {
  service: AiService;
  sourceName: string;
  onYes: () => void;
  onNo: () => void;
}) {
  return (
    <Dialog open onOpenChange={(open) => !open && onNo()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Turn on AI for this matter?</DialogTitle>
          <DialogDescription>
            PatBeam sends this text to your AI service, {service.name}:
          </DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3 text-sm leading-5 text-text-primary">
          <ul className="list-disc pl-5">
            <li>the application as filed ({sourceName})</li>
            <li>the new claims and the added texts</li>
          </ul>
          <p>
            <strong className="font-medium">Your new claims can still be secret.</strong> An
            application is also secret until it is published.
          </p>
          <p>The word check works without AI. You can turn AI off at any time.</p>
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onNo}>
            Not now
          </Button>
          <Button type="button" onClick={onYes}>
            Turn on for this matter
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function Tag({ children }: { children: ReactNode }) {
  return <span className="mt-1 block text-xs font-medium text-text-primary">{children}</span>;
}

type Options = Extract<BasisSuggestion, { kind: 'options' }>['options'];

function OptionList({
  options,
  picked,
  onPick,
  onShow,
  onUse,
  onNone,
}: {
  options: Options;
  picked: readonly number[];
  onPick: (picked: readonly number[]) => void;
  onShow: (place: BasisPlace) => void;
  onUse: (places: BasisPlace[]) => void;
  onNone: () => void;
}) {
  const id = useId();
  const toggle = (index: number) =>
    onPick(picked.includes(index) ? picked.filter((other) => other !== index) : [...picked, index]);
  return (
    <div className="mt-1.5 flex flex-col gap-1.5 text-xs leading-[17px] text-text-primary">
      <Tag>{options.length > 1 ? 'Suggested by AI. Choose one or more.' : 'Suggested by AI'}</Tag>
      {options.map(({ place, meaning, weakPoint }, index) => (
        <div
          key={index}
          className={cn(
            'rounded-lg border bg-background-primary px-2 py-1.5',
            picked.includes(index) ? 'border-border-info' : 'border-border-secondary'
          )}
        >
          <label className="flex items-start gap-1.5 font-medium" htmlFor={`${id}-${index}`}>
            <input
              id={`${id}-${index}`}
              type="checkbox"
              className="mt-0.5 flex-none"
              checked={picked.includes(index)}
              onChange={() => toggle(index)}
            />
            <span className="[overflow-wrap:anywhere]">
              {LETTERS[index]}. {meaning}
            </span>
          </label>
          <q className="mt-1 block text-text-secondary [overflow-wrap:anywhere]">
            {quoteOf(place)}
          </q>
          <button type="button" className={cn(placeClass, 'mt-1')} onClick={() => onShow(place)}>
            {describeBasisPlace(place)}
            {place.fromOcr ? ', from OCR' : ''}
          </button>
          <p className="mt-1 [overflow-wrap:anywhere]">
            <strong className="font-medium">Weak point:</strong> {weakPoint ?? 'AI saw none.'}
          </p>
        </div>
      ))}
      <div className="flex flex-wrap gap-1.5">
        <button
          type="button"
          className={actionClass}
          disabled={picked.length === 0}
          onClick={() => onUse(picked.map((index) => options[index].place))}
        >
          {picked.length === 0
            ? 'Use as basis'
            : `Use ${picked.map((index) => LETTERS[index]).join(' and ')} as basis`}
        </button>
        <button type="button" className={actionClass} onClick={onNone}>
          None of these
        </button>
      </div>
    </div>
  );
}

/** What AI suggests for one row: short, and in full for the row that is selected. */
export function RowSuggestion({
  suggestion,
  draft,
  onDraft,
  isCurrent,
  onShow,
  onUse,
}: {
  suggestion: BasisSuggestion;
  draft: RowDraft;
  onDraft: (draft: RowDraft) => void;
  isCurrent: boolean;
  onShow: (place: BasisPlace) => void;
  onUse: (places: BasisPlace[]) => void;
}) {
  switch (suggestion.kind) {
    case 'no-note':
      return null;
    case 'note': {
      if (!isCurrent) return <Tag>AI note</Tag>;
      const { place, text } = suggestion.note;
      return (
        <div className="mt-1.5 rounded-lg border border-border-secondary bg-background-primary px-2 py-1.5 text-xs leading-[17px] text-text-primary [overflow-wrap:anywhere]">
          <strong className="font-medium">AI note:</strong> {text}
          <q className="mt-1 block text-text-secondary">{quoteOf(place)}</q>
          <button type="button" className={cn(placeClass, 'mt-1')} onClick={() => onShow(place)}>
            {describeBasisPlace(place)}
          </button>
        </div>
      );
    }
    case 'no-passage':
      return (
        <>
          <Tag>AI found no passage</Tag>
          {isCurrent && (
            <p className="mt-0.5 text-xs leading-[17px] text-text-secondary [overflow-wrap:anywhere]">
              {suggestion.reason}
            </p>
          )}
        </>
      );
    case 'options': {
      const { options } = suggestion;
      if (draft.isRefused) {
        return (
          <>
            <Tag>No suggestion fits</Tag>
            {isCurrent && (
              <button
                type="button"
                className={cn(actionClass, 'mt-1.5')}
                onClick={() => onDraft({ ...draft, isRefused: false })}
              >
                Show the suggestions again
              </button>
            )}
          </>
        );
      }
      if (!isCurrent) {
        return (
          <Tag>
            {options.length === 1
              ? '1 passage suggested by AI'
              : `${options.length} passages suggested by AI`}
          </Tag>
        );
      }
      return (
        <OptionList
          options={options}
          picked={draft.picked}
          onPick={(picked) => onDraft({ ...draft, picked })}
          onShow={onShow}
          onUse={onUse}
          onNone={() => onDraft({ ...draft, isRefused: true })}
        />
      );
    }
  }
}
