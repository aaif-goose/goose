import type { DocxInlineRun, RedlineBlock, RedlineChange, RedlineModel } from '@patbeam/craft';

/** One change of the model with a key that is unique in the pane (a file can repeat a `w:id`). */
export interface ReviewChange {
  key: string;
  change: RedlineChange;
}

/** A stretch of runs of a paragraph: plain text, or the text of one change. */
export interface ReviewPiece {
  change?: ReviewChange;
  runs: DocxInlineRun[];
  /** True for the last stretch of its change: the Accept and Reject pair goes after it. */
  endsChange: boolean;
}

export interface ReviewNote {
  id: string;
  author: string;
  text: string;
}

export interface ReviewParagraph {
  kind: 'paragraph';
  key: string;
  block: Extract<RedlineBlock, { kind: 'paragraph' }>;
  pieces: ReviewPiece[];
  /** Changes that hold no text (an empty insertion): their pair goes at the end of the paragraph. */
  changesWithoutText: ReviewChange[];
  /** The comments on the paragraph, with the reason of each change. */
  notes: ReviewNote[];
  changeKeys: string[];
}

export interface ReviewTable {
  kind: 'table';
  key: string;
  rows: { cells: { colSpan: number; blocks: ReviewBlock[] }[] }[];
}

export type ReviewBlock = ReviewParagraph | ReviewTable;

export interface ReviewView {
  blocks: ReviewBlock[];
  /** The changes in reading order. */
  changes: ReviewChange[];
}

/**
 * The model of a Word file as the pane draws it: each change sits once at its paragraph, with
 * its text and its comments. `model.changes` is in reading order, grouped by paragraph, so the
 * walk takes the changes of each paragraph in turn.
 */
export function buildReviewView(model: RedlineModel): ReviewView {
  const commentsById = new Map(model.comments.map((comment) => [comment.id, comment]));
  const changes: ReviewChange[] = [];
  let cursor = 0;

  const build = (blocks: readonly RedlineBlock[], path: string): ReviewBlock[] =>
    blocks.map((block, index): ReviewBlock => {
      const key = `${path}${index}`;
      if (block.kind === 'table') {
        return {
          kind: 'table',
          key,
          rows: block.rows.map((row, rowIndex) => ({
            cells: row.cells.map((cell, cellIndex) => ({
              colSpan: cell.colSpan,
              blocks: build(cell.blocks, `${key}.${rowIndex}.${cellIndex}.`),
            })),
          })),
        };
      }

      const own: ReviewChange[] = [];
      while (cursor < model.changes.length && model.changes[cursor].paraId === block.paraId) {
        const change = model.changes[cursor];
        own.push({ key: `${cursor}:${change.id}`, change });
        cursor++;
      }
      changes.push(...own);

      const byRevision = new Map<string, ReviewChange>();
      for (const entry of own) {
        for (const id of entry.change.revisionIds)
          if (!byRevision.has(id)) byRevision.set(id, entry);
      }
      const pieces: ReviewPiece[] = [];
      const lastPieceOf = new Map<ReviewChange, ReviewPiece>();
      for (const run of block.runs) {
        const change = run.changeId === undefined ? undefined : byRevision.get(run.changeId);
        let piece = pieces[pieces.length - 1];
        if (!piece || piece.change !== change) {
          piece = { change, runs: [], endsChange: false };
          pieces.push(piece);
        }
        piece.runs.push(run);
        if (change) lastPieceOf.set(change, piece);
      }
      for (const piece of lastPieceOf.values()) piece.endsChange = true;

      const noteIds = new Set<string>();
      for (const run of block.runs) for (const id of run.commentIds) noteIds.add(id);
      for (const entry of own) for (const id of entry.change.commentIds) noteIds.add(id);
      const notes = [...noteIds].flatMap((id) => {
        const comment = commentsById.get(id);
        return comment ? [{ id, author: comment.author, text: comment.text }] : [];
      });

      return {
        kind: 'paragraph',
        key,
        block,
        pieces,
        changesWithoutText: own.filter((entry) => !lastPieceOf.has(entry)),
        notes,
        changeKeys: own.map((entry) => entry.key),
      };
    });

  return { blocks: build(model.blocks, ''), changes };
}

function quote(text: string): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  return `“${flat.length > 60 ? `${flat.slice(0, 57)}…` : flat}”`;
}

/** What a change does, in words, for the name of its buttons. */
export function describeChange(change: RedlineChange): string {
  if (change.kind === 'replace') {
    return `${quote(change.deletedText)} becomes ${quote(change.insertedText)}`;
  }
  if (change.kind === 'insert') {
    return change.insertedText ? `adds ${quote(change.insertedText)}` : 'adds an empty line';
  }
  return change.deletedText ? `removes ${quote(change.deletedText)}` : 'removes an empty line';
}

const HEADING_STYLE_RE = /^(?:heading|berschrift|titre)\s*([1-6])$/i;

/** The heading level of a Word paragraph style (English, German and French names), or null. */
export function headingLevelOf(styleId: string | undefined): 1 | 2 | 3 | 4 | 5 | 6 | null {
  if (!styleId) return null;
  if (/^title$/i.test(styleId)) return 1;
  const match = HEADING_STYLE_RE.exec(styleId);
  return match ? (Number(match[1]) as 1 | 2 | 3 | 4 | 5 | 6) : null;
}
