import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { BasisSuggestionRequest } from '@patbeam/craft';
import type { SaveBasisAnswerPayload } from '../../matter/types';
import { errorMessage } from '../../utils/conversionUtils';
import { allowedServices, allowService, turnOffAi } from './aiConsent';
import { type AiService, askAiService, findAiService, isOwnAgentError } from './aiService';

/** One question about one version of the claims and of the application. */
export interface BasisQuestion {
  /** The Word file with the claims. */
  document: string;
  /** SHA-256 of the application in the question. */
  sha256: string;
  /** The pages that have no text in the question. */
  unreadSheets: number[];
  request: BasisSuggestionRequest;
}

export type BasisAiProblem =
  | { reason: 'no-service' | 'unreadable-answer' }
  | { reason: 'own-agent'; serviceName: string }
  | { reason: 'failed'; message: string }
  /** The answer is here, but the matter does not have it. */
  | { reason: 'not-saved'; answer: SaveBasisAnswerPayload };

/** What happens with the last question. Null when nothing happens. */
export type BasisAiState =
  | { status: 'starting'; question: BasisQuestion }
  | { status: 'needs-yes'; question: BasisQuestion; service: AiService }
  | { status: 'reading'; question: BasisQuestion }
  | { status: 'problem'; question: BasisQuestion; problem: BasisAiProblem };

export interface BasisAi {
  state: BasisAiState | null;
  /** The person turned on AI for this matter. */
  isOn: boolean;
  /** Sends the question. The first time in a matter, it asks the person and sends nothing. */
  ask: (question: BasisQuestion) => void;
  /** The person says yes to the service and the text that `needs-yes` names. */
  allow: () => void;
  /** Saves the answer of `not-saved` again, with no new question. */
  saveAgain: () => void;
  /** Closes the question or the problem. An answer that is still to come is not kept. */
  dismiss: () => void;
  turnOff: () => void;
}

/** The questions to the AI service about the open matter, one at a time. */
export function useBasisAi(
  folder: string | null | undefined,
  saveAnswer: (answer: SaveBasisAnswerPayload) => Promise<boolean>
): BasisAi {
  const [state, setState] = useState<BasisAiState | null>(null);
  const [isOn, setIsOn] = useState(false);
  /** An answer counts only for the run that asked for it. */
  const runRef = useRef(0);

  useEffect(() => {
    setState(null);
    setIsOn(folder ? allowedServices(folder).length > 0 : false);
    return () => {
      runRef.current += 1;
    };
  }, [folder]);

  const save = useCallback(
    async (question: BasisQuestion, answer: SaveBasisAnswerPayload, run: number) => {
      const isSaved = await saveAnswer(answer);
      if (runRef.current !== run) return;
      const problem = { reason: 'not-saved', answer } as const;
      setState(isSaved ? null : { status: 'problem', question, problem });
    },
    [saveAnswer]
  );

  const send = useCallback(
    async (service: AiService, question: BasisQuestion, run: number) => {
      const { document, sha256, unreadSheets, request } = question;
      const stop = (problem: BasisAiProblem) => {
        if (runRef.current === run) setState({ status: 'problem', question, problem });
      };
      setState({ status: 'reading', question });
      try {
        const { answer, modelId } = await askAiService(service, request);
        if (runRef.current !== run) return;
        if (!request.read(answer).ok) return stop({ reason: 'unreadable-answer' });
        const { keys } = request;
        await save(question, { document, sha256, keys, unreadSheets, answer, modelId }, run);
      } catch (error) {
        stop(
          isOwnAgentError(error)
            ? { reason: 'own-agent', serviceName: service.name }
            : { reason: 'failed', message: errorMessage(error) }
        );
      }
    },
    [save]
  );

  const ask = useCallback(
    (question: BasisQuestion) => {
      if (!folder) return;
      const run = ++runRef.current;
      setState({ status: 'starting', question });
      void findAiService().then(
        (service) => {
          if (runRef.current !== run) return;
          if (!service) {
            setState({ status: 'problem', question, problem: { reason: 'no-service' } });
          } else if (service.runsOwnAgent) {
            const problem = { reason: 'own-agent', serviceName: service.name } as const;
            setState({ status: 'problem', question, problem });
          } else if (allowedServices(folder).includes(service.id)) {
            void send(service, question, run);
          } else {
            setState({ status: 'needs-yes', question, service });
          }
        },
        (error: unknown) => {
          if (runRef.current !== run) return;
          const problem = { reason: 'failed', message: errorMessage(error) } as const;
          setState({ status: 'problem', question, problem });
        }
      );
    },
    [folder, send]
  );

  const allow = useCallback(() => {
    if (!folder || state?.status !== 'needs-yes') return;
    allowService(folder, state.service.id);
    setIsOn(true);
    void send(state.service, state.question, ++runRef.current);
  }, [folder, state, send]);

  const saveAgain = useCallback(() => {
    if (state?.status !== 'problem' || state.problem.reason !== 'not-saved') return;
    void save(state.question, state.problem.answer, runRef.current);
  }, [state, save]);

  const dismiss = useCallback(() => {
    runRef.current += 1;
    setState(null);
  }, []);

  const turnOff = useCallback(() => {
    if (folder) turnOffAi(folder);
    setIsOn(false);
    dismiss();
  }, [folder, dismiss]);

  return useMemo(
    () => ({ state, isOn, ask, allow, saveAgain, dismiss, turnOff }),
    [state, isOn, ask, allow, saveAgain, dismiss, turnOff]
  );
}
