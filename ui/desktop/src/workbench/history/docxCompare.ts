import { DocxFormatError, readDocxParagraphs, type DocxParagraph } from '@patbeam/craft';
import { diffTokens, diffWords, type WordDiffPart } from './wordDiff';

export type DocxParagraphDiff =
  /** A stretch of paragraphs with the same text in both versions. */
  | { kind: 'same'; count: number }
  | { kind: 'changed' | 'added' | 'removed'; parts: WordDiffPart[] };

export interface DocxComparison {
  paragraphs: DocxParagraphDiff[];
  /** True when a version holds tracked changes: the compare reads them as accepted. */
  hasTrackedChanges: boolean;
}

/** Word keeps the id of a paragraph across saves. A file with no ids matches by the text. */
function matchKey(paragraph: DocxParagraph): string {
  return paragraph.paraIdSource === 'w14'
    ? `id:${paragraph.paraId}`
    : `text:${paragraph.baseTextHash}`;
}

function read(docx: Uint8Array): DocxParagraph[] {
  try {
    return readDocxParagraphs(docx);
  } catch (error) {
    if (error instanceof DocxFormatError) {
      throw new Error('One of the two versions cannot be read as a Word document.', {
        cause: error,
      });
    }
    throw error;
  }
}

/**
 * Two versions of a Word file, paragraph by paragraph (ADR 0002: "paragraphs are matched, then
 * words are compared"). A paragraph of `before` and one of `after` with the same id are one
 * paragraph: its words are compared. A paragraph on one side only is added or removed. The text
 * of a paragraph is its text with every tracked change accepted, as in the compare of Word.
 */
export function compareDocx(before: Uint8Array, after: Uint8Array): DocxComparison {
  const allBefore = read(before);
  const allAfter = read(after);
  const withText = (paragraph: DocxParagraph) => paragraph.baseText.trim() !== '';
  const a = allBefore.filter(withText);
  const b = allAfter.filter(withText);

  const paragraphs: DocxParagraphDiff[] = [];
  const pushSame = () => {
    const last = paragraphs[paragraphs.length - 1];
    if (last?.kind === 'same') last.count++;
    else paragraphs.push({ kind: 'same', count: 1 });
  };

  // The paragraphs between two matches that are on one side only.
  let removed: DocxParagraph[] = [];
  let added: DocxParagraph[] = [];
  const flushGap = () => {
    for (let index = 0; index < Math.max(removed.length, added.length); index++) {
      const gone = removed[index];
      const came = added[index];
      // Without ids, an edited paragraph matches nothing. It is the one at the same place.
      if (gone && came && gone.paraIdSource !== 'w14' && came.paraIdSource !== 'w14') {
        paragraphs.push({ kind: 'changed', parts: diffWords(gone.baseText, came.baseText) });
        continue;
      }
      if (gone)
        paragraphs.push({ kind: 'removed', parts: [{ kind: 'removed', text: gone.baseText }] });
      if (came) paragraphs.push({ kind: 'added', parts: [{ kind: 'added', text: came.baseText }] });
    }
    removed = [];
    added = [];
  };

  let i = 0;
  let j = 0;
  for (const step of diffTokens(a.map(matchKey), b.map(matchKey))) {
    if (step.kind === 'removed') {
      removed.push(a[i++]);
    } else if (step.kind === 'added') {
      added.push(b[j++]);
    } else {
      flushGap();
      const was = a[i++];
      const is = b[j++];
      if (was.baseText === is.baseText) pushSame();
      else paragraphs.push({ kind: 'changed', parts: diffWords(was.baseText, is.baseText) });
    }
  }
  flushGap();

  return {
    paragraphs,
    hasTrackedChanges: [...allBefore, ...allAfter].some(
      (paragraph) => paragraph.trackedChanges.length > 0
    ),
  };
}
