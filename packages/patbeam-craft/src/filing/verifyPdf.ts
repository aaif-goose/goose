import { readDocxParagraphs } from '../ooxml/paragraphs.js';

export interface PdfExpectedParagraph {
  paraId: string;
  /** 0-based paragraph index (matches `DocxParagraph.index`). */
  index: number;
  text: string;
}

export interface PdfParagraphMismatch {
  paraId: string;
  /** 1-based paragraph index in the source document. */
  paragraphIndex: number;
  kind: 'changed' | 'missing' | 'extra';
  expectedSnippet: string;
  actualSnippet: string;
}

export type PdfVerificationResult =
  | { ok: true; matchedParagraphs: number }
  | { ok: false; mismatches: PdfParagraphMismatch[] };

interface ExpectedToken {
  token: string;
  para: PdfExpectedParagraph;
  tokenIndexInPara: number;
}

interface ActualToken {
  token: string;
  lineIndex: number;
}

interface TokenDiffHunk {
  eStart: number;
  eEnd: number;
  aStart: number;
  aEnd: number;
}

const MAX_LCS_CELLS = 4_000_000;
const SNIPPET_CONTEXT_WORDS = 3;

const EXPLICIT_PAGE_NUMBER_LINE =
  /^(?:[-–—]\s*\d{1,4}\s*[-–—]|(?:page|seite)\s+\d{1,4}(?:\s*(?:of|von|\/)\s*\d{1,4})?)$/i;
const FRACTION_PAGE_NUMBER_LINE = /^\d{1,4}\s*\/\s*\d{1,4}$/;
const BARE_PAGE_NUMBER_LINE = /^\d{1,4}$/;

function normalizeUnicodeAndSpaces(text: string): string {
  return text
    .normalize('NFC')
    .replace(/\u00ad|\u200b|\ufeff/g, '')
    .replace(/[\u00a0\u2007\u202f]/g, ' ')
    .replace(/\u2011/g, '-');
}

function tokenizeLine(text: string): string[] {
  const trimmed = normalizeUnicodeAndSpaces(text).trim();
  return trimmed.length === 0 ? [] : trimmed.split(/\s+/);
}

function collectExpectedHyphenatedWords(paragraphs: readonly PdfExpectedParagraph[]): Set<string> {
  const words = new Set<string>();
  for (const para of paragraphs) {
    const normalized = normalizeUnicodeAndSpaces(para.text);
    for (const match of normalized.matchAll(/[\p{L}\p{N}]+-[\p{L}\p{N}]+/gu)) {
      words.add(match[0]);
      words.add(match[0].toLowerCase());
    }
  }
  return words;
}

function stripIsolatedPageNumbers(
  rawPdfText: string,
  expectedSingleLines: ReadonlySet<string>,
): string {
  const normalizedEndings = rawPdfText.replace(/\r\n?/g, '\n');
  const pages = normalizedEndings.split('\f');
  const hasMultiplePages = pages.length > 1;

  const cleanedPages = pages.map((page) => {
    const lines = page.split('\n');
    const nonEmptyIndices: number[] = [];
    for (let i = 0; i < lines.length; i++) {
      if (lines[i].trim().length > 0) nonEmptyIndices.push(i);
    }
    const firstNonEmpty = nonEmptyIndices[0];
    const lastNonEmpty = nonEmptyIndices[nonEmptyIndices.length - 1];

    const kept: string[] = [];
    for (let i = 0; i < lines.length; i++) {
      const trimmed = normalizeUnicodeAndSpaces(lines[i]).trim();
      if (trimmed.length === 0) {
        kept.push('');
        continue;
      }

      // Never strip a line that matches an actual expected paragraph (e.g., table cell "10").
      if (expectedSingleLines.has(trimmed)) {
        kept.push(lines[i]);
        continue;
      }

      const prevBlank = i === 0 || lines[i - 1].trim().length === 0;
      const nextBlank = i === lines.length - 1 || lines[i + 1].trim().length === 0;
      const isIsolated = prevBlank && nextBlank;
      const isPageEdge = i === firstNonEmpty || i === lastNonEmpty;

      if (EXPLICIT_PAGE_NUMBER_LINE.test(trimmed) && (isIsolated || isPageEdge)) {
        continue;
      }
      if (FRACTION_PAGE_NUMBER_LINE.test(trimmed) && isIsolated && (hasMultiplePages || isPageEdge)) {
        continue;
      }
      if (
        BARE_PAGE_NUMBER_LINE.test(trimmed) &&
        ((hasMultiplePages && isPageEdge && (prevBlank || nextBlank)) ||
          (!hasMultiplePages && i === lastNonEmpty && prevBlank && nonEmptyIndices.length > 1))
      ) {
        continue;
      }

      kept.push(lines[i]);
    }
    return kept.join('\n');
  });

  return cleanedPages.join('\n');
}

function normalizePdfToTokens(
  pdfText: string,
  expectedParagraphs: readonly PdfExpectedParagraph[],
): ActualToken[] {
  const expectedSingleLines = new Set(
    expectedParagraphs.map((p) => normalizeUnicodeAndSpaces(p.text).trim()).filter(Boolean),
  );
  const expectedHyphenated = collectExpectedHyphenatedWords(expectedParagraphs);

  const withoutPageNumbers = stripIsolatedPageNumbers(pdfText, expectedSingleLines);
  const normalized = normalizeUnicodeAndSpaces(withoutPageNumbers);

  // De-hyphenate words split across a PDF line break while preserving real hyphenated
  // compounds that exist in the expected source text.
  const dehyphenated = normalized.replace(
    /([\p{L}\p{N}]+)-[ \t]*\n[ \t]*([\p{L}\p{N}]+)/gu,
    (_whole, left: string, right: string) => {
      const hyphenated = `${left}-${right}`;
      if (expectedHyphenated.has(hyphenated) || expectedHyphenated.has(hyphenated.toLowerCase())) {
        return hyphenated;
      }
      return `${left}${right}`;
    },
  );

  const tokens: ActualToken[] = [];
  const lines = dehyphenated.split('\n');
  for (let lineIndex = 0; lineIndex < lines.length; lineIndex++) {
    const trimmed = lines[lineIndex].trim();
    if (trimmed.length === 0) continue;
    for (const token of trimmed.split(/\s+/)) {
      tokens.push({ token, lineIndex });
    }
  }
  return tokens;
}

function diffTokens(expected: readonly string[], actual: readonly string[]): TokenDiffHunk[] {
  let head = 0;
  while (head < expected.length && head < actual.length && expected[head] === actual[head]) {
    head++;
  }
  let tail = 0;
  while (
    tail < expected.length - head &&
    tail < actual.length - head &&
    expected[expected.length - 1 - tail] === actual[actual.length - 1 - tail]
  ) {
    tail++;
  }

  const n = expected.length - head - tail;
  const m = actual.length - head - tail;
  if (n === 0 && m === 0) return [];

  const hunks: TokenDiffHunk[] = [];
  let open: TokenDiffHunk | undefined;
  const getOpen = (eIdx: number, aIdx: number): TokenDiffHunk => {
    if (!open) {
      open = { eStart: eIdx, eEnd: eIdx, aStart: aIdx, aEnd: aIdx };
      hunks.push(open);
    }
    return open;
  };

  if (n * m <= MAX_LCS_CELLS) {
    const width = m + 1;
    const dp = new Uint32Array((n + 1) * width);
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        dp[i * width + j] =
          expected[head + i] === actual[head + j]
            ? dp[(i + 1) * width + (j + 1)] + 1
            : Math.max(dp[(i + 1) * width + j], dp[i * width + (j + 1)]);
      }
    }

    let i = 0;
    let j = 0;
    while (i < n || j < m) {
      if (i < n && j < m && expected[head + i] === actual[head + j]) {
        open = undefined;
        i++;
        j++;
      } else if (i < n && (j === m || dp[(i + 1) * width + j] >= dp[i * width + (j + 1)])) {
        const h = getOpen(head + i, head + j);
        i++;
        h.eEnd = head + i;
      } else {
        const h = getOpen(head + i, head + j);
        j++;
        h.aEnd = head + j;
      }
    }
    return hunks;
  }

  // Fallback for very large documents: greedy lookahead window resync.
  const WINDOW = 64;
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && expected[head + i] === actual[head + j]) {
      open = undefined;
      i++;
      j++;
      continue;
    }

    // Search smallest total skip within WINDOW that finds a match.
    let bestDi = -1;
    let bestDj = -1;
    let bestDist = Infinity;
    for (let di = 0; di <= WINDOW && i + di < n; di++) {
      for (let dj = 0; dj <= WINDOW && j + dj < m; dj++) {
        if (di === 0 && dj === 0) continue;
        if (di + dj >= bestDist) break;
        if (expected[head + i + di] === actual[head + j + dj]) {
          bestDi = di;
          bestDj = dj;
          bestDist = di + dj;
        }
      }
    }

    if (bestDi !== -1) {
      const h = getOpen(head + i, head + j);
      i += bestDi;
      j += bestDj;
      h.eEnd = head + i;
      h.aEnd = head + j;
    } else {
      const h = getOpen(head + i, head + j);
      i = n;
      j = m;
      h.eEnd = head + i;
      h.aEnd = head + j;
    }
  }

  return hunks;
}

function snippetAround(tokens: readonly string[], start: number, end: number): string {
  if (tokens.length === 0) return '';
  const from = Math.max(0, start - SNIPPET_CONTEXT_WORDS);
  const to = Math.min(tokens.length, end + SNIPPET_CONTEXT_WORDS);
  const prefix = from > 0 ? '...' : '';
  const suffix = to < tokens.length ? '...' : '';
  return `${prefix}${tokens.slice(from, to).join(' ')}${suffix}`;
}

/**
 * Verifies extracted PDF text word-by-word against expected source paragraphs.
 *
 * Normalizes benign PDF extraction artifacts (line breaks inside paragraphs,
 * line-break hyphenation, whitespace/NBSP/soft-hyphen/Unicode NFC, and isolated
 * page-number lines) without ever ignoring a real word change, addition, or omission.
 */
export function verifyPdfText(
  pdfText: string,
  expectedParagraphs: readonly PdfExpectedParagraph[],
): PdfVerificationResult {
  const nonEmptyExpected: { para: PdfExpectedParagraph; tokens: string[] }[] = [];
  const expectedTokens: ExpectedToken[] = [];

  for (const para of expectedParagraphs) {
    const tokens = tokenizeLine(para.text);
    if (tokens.length === 0) continue;
    nonEmptyExpected.push({ para, tokens });
    tokens.forEach((token, tokenIndexInPara) => {
      expectedTokens.push({ token, para, tokenIndexInPara });
    });
  }

  const actualTokens = normalizePdfToTokens(pdfText, expectedParagraphs);
  const expectedWords = expectedTokens.map((t) => t.token);
  const actualWords = actualTokens.map((t) => t.token);

  if (
    expectedWords.length === actualWords.length &&
    expectedWords.every((word, idx) => word === actualWords[idx])
  ) {
    return { ok: true, matchedParagraphs: nonEmptyExpected.length };
  }

  const hunks = diffTokens(expectedWords, actualWords);
  const mismatches: PdfParagraphMismatch[] = [];

  for (const hunk of hunks) {
    if (hunk.eStart < hunk.eEnd) {
      // Group expected tokens in this hunk by paragraph, preserving document order.
      const byPara = new Map<PdfExpectedParagraph, { start: number; end: number }>();
      for (let idx = hunk.eStart; idx < hunk.eEnd; idx++) {
        const para = expectedTokens[idx].para;
        const entry = byPara.get(para);
        if (!entry) {
          byPara.set(para, { start: idx, end: idx + 1 });
        } else {
          entry.end = idx + 1;
        }
      }

      const kind: 'changed' | 'missing' = hunk.aStart === hunk.aEnd ? 'missing' : 'changed';
      const actualSnippet =
        hunk.aStart === hunk.aEnd && actualWords.length === 0
          ? ''
          : snippetAround(actualWords, hunk.aStart, hunk.aEnd);

      for (const [para, range] of byPara) {
        const paraTokenEntry = nonEmptyExpected.find((entry) => entry.para === para);
        const isWholeParaMissing =
          kind === 'missing' &&
          paraTokenEntry !== undefined &&
          range.end - range.start === paraTokenEntry.tokens.length;

        const expectedSnippet = isWholeParaMissing
          ? paraTokenEntry.tokens.join(' ')
          : snippetAround(expectedWords, range.start, range.end);

        mismatches.push({
          paraId: para.paraId,
          paragraphIndex: para.index + 1,
          kind,
          expectedSnippet,
          actualSnippet: isWholeParaMissing ? '' : actualSnippet,
        });
      }
    } else if (hunk.aStart < hunk.aEnd) {
      // Pure extra token(s) present in PDF that do not exist in the source document.
      let owner: PdfExpectedParagraph | undefined;
      if (expectedTokens.length === 0) {
        owner = undefined;
      } else if (hunk.eStart === 0) {
        owner = expectedTokens[0].para;
      } else if (hunk.eStart >= expectedTokens.length) {
        owner = expectedTokens[expectedTokens.length - 1].para;
      } else {
        const prev = expectedTokens[hunk.eStart - 1].para;
        const next = expectedTokens[hunk.eStart].para;
        if (prev === next) {
          owner = prev;
        } else if (
          hunk.aStart > 0 &&
          actualTokens[hunk.aStart].lineIndex === actualTokens[hunk.aStart - 1].lineIndex
        ) {
          owner = prev;
        } else if (
          hunk.aEnd < actualTokens.length &&
          actualTokens[hunk.aEnd - 1].lineIndex === actualTokens[hunk.aEnd].lineIndex
        ) {
          owner = next;
        } else {
          owner = prev;
        }
      }

      mismatches.push({
        paraId: owner?.paraId ?? 'document',
        paragraphIndex: owner ? owner.index + 1 : 1,
        kind: 'extra',
        expectedSnippet:
          expectedWords.length === 0 ? '' : snippetAround(expectedWords, hunk.eStart, hunk.eStart),
        actualSnippet: snippetAround(actualWords, hunk.aStart, hunk.aEnd),
      });
    }
  }

  return { ok: false, mismatches };
}

/**
 * Verifies extracted PDF text against the paragraphs of a `.docx` file
 * (works for both a clean copy and a marked-up copy).
 */
export function verifyPdfAgainstDocx(
  pdfText: string,
  docxBytes: Uint8Array,
): PdfVerificationResult {
  const paragraphs = readDocxParagraphs(docxBytes).map((p) => ({
    paraId: p.paraId,
    index: p.index,
    text: p.baseText,
  }));
  return verifyPdfText(pdfText, paragraphs);
}
