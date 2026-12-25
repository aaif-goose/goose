import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  MatterBasis,
  MatterElectronAPI,
  SaveBasisAnswerPayload,
  SaveBasisChoicePayload,
} from '../../matter/types';

const NO_CHOICES: MatterBasis['choices'] = [];
const NO_ANSWERS: MatterBasis['answers'] = [];

export interface MatterBasisState {
  /** `undefined` while it loads. */
  source: MatterBasis['source'] | undefined;
  choices: MatterBasis['choices'];
  answers: MatterBasis['answers'];
  refresh: () => void;
  markSource: (path: string | null) => Promise<void>;
  saveChoice: (choice: SaveBasisChoicePayload) => Promise<void>;
  removeChoice: (document: string, key: string) => Promise<void>;
  saveAnswer: (answer: SaveBasisAnswerPayload) => Promise<void>;
}

/** The marked application and the chosen passages of the open matter. */
export function useMatterBasis(
  folderPath: string | null | undefined,
  api: MatterElectronAPI | undefined,
  onError: (message: string) => void
): MatterBasisState {
  const [state, setState] = useState<{ folder: string; basis: MatterBasis } | null>(null);
  const folderRef = useRef(folderPath);
  folderRef.current = folderPath;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  const run = useCallback(
    async (act: (matter: MatterElectronAPI) => Promise<MatterBasis>) => {
      const folder = folderRef.current;
      if (!folder || !api?.readBasis) return;
      try {
        const basis = await act(api);
        if (folderRef.current === folder) setState({ folder, basis });
      } catch (error) {
        onErrorRef.current(error instanceof Error ? error.message : String(error));
      }
    },
    [api]
  );

  const refresh = useCallback(() => void run((matter) => matter.readBasis()), [run]);
  useEffect(refresh, [refresh, folderPath]);

  const current = state && state.folder === folderPath ? state.basis : null;
  return {
    source: current?.source ?? (current ? null : undefined),
    choices: current?.choices ?? NO_CHOICES,
    answers: current?.answers ?? NO_ANSWERS,
    refresh,
    markSource: useCallback((path) => run((matter) => matter.markBasisSource(path)), [run]),
    saveChoice: useCallback((choice) => run((matter) => matter.saveBasisChoice(choice)), [run]),
    saveAnswer: useCallback((answer) => run((matter) => matter.saveBasisAnswer(answer)), [run]),
    removeChoice: useCallback(
      (document, key) => run((matter) => matter.removeBasisChoice(document, key)),
      [run]
    ),
  };
}
