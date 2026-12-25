import { useEffect, useState } from 'react';
import {
  type BasisSuggestion,
  type BasisSuggestions,
  readBasisAnswer,
  requestBasisSuggestions,
} from '@patbeam/craft';
import type { MatterBasisAnswer } from '../../matter/types';
import type { BasisContextValue } from './basisContext';
import type { CheckedClaims } from './useBasisCheck';

interface Read {
  checked: CheckedClaims;
  kept: MatterBasisAnswer;
  suggestions: BasisSuggestions | undefined;
}

export interface RowSuggestions {
  /** By the `key` of the row. */
  of: ReadonlyMap<string, BasisSuggestion>;
  /** The rows that AI had no usable answer for, or that changed after the question. */
  missing: number;
}

/**
 * The suggestions of the kept answer for the claims as they are now, or null when there are none.
 * Each quote is looked for again in the application, also when the file comes from a shared folder.
 */
export function useBasisSuggestions(
  basis: BasisContextValue,
  documentPath: string,
  checked: CheckedClaims | null
): { suggestions: RowSuggestions | null; ask: () => void } {
  const kept = basis.answers.find((answer) => answer.document === documentPath);
  const [read, setRead] = useState<Read | null>(null);
  useEffect(() => {
    if (!checked || !kept) return undefined;
    // The rows are on screen before a long application holds the thread.
    const timer = window.setTimeout(() => {
      const { model, source, result } = checked;
      setRead({ checked, kept, suggestions: readBasisAnswer(model, source, result, kept) });
    }, 0);
    return () => window.clearTimeout(timer);
  }, [checked, kept]);

  const found =
    read && read.checked === checked && read.kept === kept && read.suggestions?.ok
      ? read.suggestions
      : null;
  return {
    suggestions: found && {
      of: new Map(found.suggestions.map((suggestion) => [suggestion.key, suggestion])),
      missing: found.unanswered.length + found.notAsked.length,
    },
    ask: () => {
      if (!checked) return;
      const { model, source, result } = checked;
      const request = requestBasisSuggestions(model, source, result);
      if (request) basis.ai.ask({ document: documentPath, sha256: source.sha256, request });
    },
  };
}
