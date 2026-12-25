import { useCallback, useEffect, useState } from 'react';
import {
  type BasisSuggestion,
  type BasisSuggestions,
  basisRowsToAsk,
  readBasisAnswer,
  requestBasisSuggestions,
} from '@patbeam/craft';
import type { MatterBasisAnswer } from '../../matter/types';
import type { BasisContextValue } from './basisContext';
import type { CheckedClaims } from './useBasisCheck';

interface Read {
  checked: CheckedClaims;
  kept: MatterBasisAnswer | undefined;
  rows: SuggestibleRows;
  suggestions: BasisSuggestions | undefined;
}

/** The rows that a question would be about. */
export interface SuggestibleRows {
  /** Rows with no basis yet. */
  open: number;
  sameWords: number;
}

export interface RowSuggestions {
  /** By the `key` of the row. */
  of: ReadonlyMap<string, BasisSuggestion>;
  /** The rows that AI had no usable answer for, or that changed after the question. */
  missing: number;
  /** The pages that got their text from OCR after the question, so AI did not see them. */
  newSheets: number[];
  /** The pages that had text in the question and have none now. Their quotes cannot be checked. */
  lostSheets: number[];
}

/** What the person did with the suggestions of one row, before a choice. */
export interface RowDraft {
  /** In the order of the choice: the table has the passages in this order. */
  picked: readonly number[];
  isRefused: boolean;
}
const NO_DRAFT: RowDraft = { picked: [], isRefused: false };

export interface BasisSuggestionsState {
  /** Null while PatBeam reads the rows. */
  rows: SuggestibleRows | null;
  /** Null when there is no answer about this application. */
  suggestions: RowSuggestions | null;
  ask: () => void;
  draftOf: (key: string) => RowDraft;
  setDraft: (key: string, draft: RowDraft) => void;
}

/**
 * The suggestions of the kept answer for the claims as they are now. Each quote is looked for again
 * in the application, also when the file comes from a shared folder.
 */
export function useBasisSuggestions(
  basis: BasisContextValue,
  documentPath: string,
  checked: CheckedClaims | null
): BasisSuggestionsState {
  const kept = basis.answers.find((answer) => answer.document === documentPath);
  const [read, setRead] = useState<Read | null>(null);
  useEffect(() => {
    if (!checked) return undefined;
    // The rows are on screen before a long application holds the thread.
    const timer = window.setTimeout(() => {
      const { model, source, result } = checked;
      const items = basisRowsToAsk(model, result);
      const sameWords = items.filter((item) => item.result === 'same-words').length;
      setRead({
        checked,
        kept,
        rows: { open: items.length - sameWords, sameWords },
        suggestions: kept && readBasisAnswer(model, source, result, kept),
      });
    }, 0);
    return () => window.clearTimeout(timer);
  }, [checked, kept]);

  // A choice in one row makes a new check, so the drafts of the other rows are not in the rows.
  const [drafts, setDrafts] = useState<ReadonlyMap<string, RowDraft>>(new Map());
  const draftId = (key: string) => `${documentPath}\n${kept?.answeredAt}\n${key}`;
  const ask = basis.ai.ask;

  const current = read && read.checked === checked && read.kept === kept ? read : null;
  const found = current?.suggestions?.ok ? current.suggestions : null;
  const unreadNow = checked?.result.unreadSheets ?? [];
  const unreadThen = kept?.unreadSheets ?? [];
  return {
    rows: current?.rows ?? null,
    suggestions: found && {
      of: new Map(found.suggestions.map((suggestion) => [suggestion.key, suggestion])),
      missing: found.unanswered.length + found.notAsked.length,
      newSheets: unreadThen.filter((sheet) => !unreadNow.includes(sheet)),
      lostSheets: unreadNow.filter((sheet) => !unreadThen.includes(sheet)),
    },
    ask: useCallback(() => {
      if (!checked) return;
      const { model, source, result } = checked;
      const request = requestBasisSuggestions(model, source, result);
      if (!request) return;
      const { unreadSheets } = result;
      ask({ document: documentPath, sha256: source.sha256, unreadSheets, request });
    }, [checked, documentPath, ask]),
    draftOf: (key) => drafts.get(draftId(key)) ?? NO_DRAFT,
    setDraft: (key, draft) => setDrafts((now) => new Map(now).set(draftId(key), draft)),
  };
}
