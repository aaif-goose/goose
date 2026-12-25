import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  type BasisCheckResult,
  type BasisSource,
  checkBasis,
  type RedlineModel,
} from '@patbeam/craft';
import type { BasisContextValue } from './basisContext';
import { type BasisSourceRead, readBasisSource, readSheetsWithOcr } from './basisSource';

/** A result with the claims and the application that it is about. */
export interface CheckedClaims {
  model: RedlineModel;
  source: BasisSource;
  result: Extract<BasisCheckResult, { ok: true }>;
}

export type BasisCheckState =
  | { status: 'no-source' }
  | { status: 'checking' }
  | { status: 'unreadable' }
  | { status: 'tracked-changes' }
  | { status: 'done'; result: BasisCheckResult; checked: CheckedClaims | null };

export type OcrState = 'idle' | 'reading' | 'failed';

const NO_SHEETS: readonly number[] = [];

interface Done {
  model: RedlineModel;
  input: unknown;
  result: BasisCheckResult;
  checked: CheckedClaims | null;
}

/**
 * The basis check of one Word file. It runs again when the claims, the application or a choice
 * changes. An old result never shows with new claims: its positions are not correct there.
 */
export function useBasisCheck(
  basis: BasisContextValue | null,
  documentPath: string | undefined,
  model: RedlineModel | null,
  isOn: boolean
): { state: BasisCheckState; ocr: OcrState; readWithOcr?: () => void } {
  const source = basis?.source;
  const sourcePath = source?.document;
  const files = basis?.files;
  const revision = basis?.sourceRevision;
  const [read, setRead] = useState<BasisSourceRead | null>(null);
  const [ocr, setOcr] = useState<OcrState>('idle');

  useEffect(() => {
    setRead(null);
    setOcr('idle');
    if (!isOn || !sourcePath || !files) return undefined;
    let isCurrent = true;
    void readBasisSource(sourcePath, files).then((next) => {
      if (isCurrent) setRead(next);
    });
    return () => {
      isCurrent = false;
    };
  }, [isOn, sourcePath, files, revision]);

  const markedSha256 = source?.sha256;
  const allChoices = basis?.choices;
  const input = useMemo(
    () =>
      read?.ok && markedSha256
        ? {
            source: { markedSha256, sha256: read.sha256, text: read.text },
            choices: (allChoices ?? []).filter((choice) => choice.document === documentPath),
          }
        : null,
    [read, markedSha256, allChoices, documentPath]
  );

  const [done, setDone] = useState<Done | null>(null);
  useEffect(() => {
    if (!isOn || !model || !input) return undefined;
    // "Checking…" is on screen before a long application holds the thread.
    const timer = window.setTimeout(() => {
      const { source, choices } = input;
      const result = checkBasis(model, source, choices);
      const checked = result.ok ? { model, source, result } : null;
      setDone({ model, input, result, checked });
    }, 0);
    return () => window.clearTimeout(timer);
  }, [isOn, model, input]);

  const ocrPdfPage = files?.ocrPdfPage;
  const unreadSheets = done?.result.ok ? done.result.unreadSheets : NO_SHEETS;
  const readWithOcr = useCallback(() => {
    if (!read?.ok || read.text.kind !== 'pdf' || !sourcePath || !ocrPdfPage) return;
    const sheets = read.text.pages
      .filter((page) => !/\p{L}{2}/u.test(page.text) || unreadSheets.includes(page.sheet))
      .map((page) => page.sheet);
    setOcr('reading');
    void readSheetsWithOcr(sourcePath, read.text, sheets, ocrPdfPage).then(
      ({ text, readCount }) => {
        setRead((current) => (current === read ? { ...read, text } : current));
        setOcr(readCount > 0 ? 'idle' : 'failed');
      }
    );
  }, [read, sourcePath, ocrPdfPage, unreadSheets]);

  let state: BasisCheckState = { status: 'checking' };
  if (source === null) state = { status: 'no-source' };
  else if (read && !read.ok) state = { status: read.reason };
  else if (done && done.model === model && done.input === input) {
    state = { status: 'done', result: done.result, checked: done.checked };
  }
  return { state, ocr, ...(ocrPdfPage ? { readWithOcr } : {}) };
}
