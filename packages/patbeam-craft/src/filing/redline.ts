import { diffWords } from '../ooxml/diff.js';
import { DocxFormatError } from '../ooxml/errors.js';
import { openDocx } from '../ooxml/package.js';
import type { DocxInlineRun } from '../ooxml/paragraphs.js';
import {
  acceptDocxChanges,
  buildRedlineModel,
  rejectDocxChanges,
  type RedlineBlock,
  type RedlineChange,
  type RedlineModel,
} from '../ooxml/review.js';
import { scanDocument } from '../ooxml/scan.js';
import { alignParagraphs } from './pair.js';

type ParagraphBlock = Extract<RedlineBlock, { kind: 'paragraph' }>;

export interface VersionRedline {
  /** The later version, with each difference as an insertion or a deletion. */
  model: RedlineModel;
  /** The earlier version has tracked changes, so its text depends on `earlierChanges`. */
  hasEarlierChanges: boolean;
}

function resolved(docx: Uint8Array, mode: 'accept' | 'reject'): { docx: Uint8Array; count: number } {
  const result = (mode === 'accept' ? acceptDocxChanges : rejectDocxChanges)(docx, 'all');
  if (!result.ok) throw new DocxFormatError(result.refusals[0]?.message ?? 'The tracked changes cannot be read.');
  return { docx: result.docx, count: result.resolved.length };
}

/** The paragraphs in the order of `scanDocument().paragraphs`, each with the block of the body that holds it. */
function paragraphsOf(blocks: readonly RedlineBlock[], top?: RedlineBlock): { block: ParagraphBlock; top: RedlineBlock }[] {
  return blocks.flatMap((block) =>
    block.kind === 'paragraph'
      ? [{ block, top: top ?? block }]
      : block.rows.flatMap((row) => row.cells.flatMap((cell) => paragraphsOf(cell.blocks, top ?? block))),
  );
}

const textOf = (block: ParagraphBlock) => block.runs.map((run) => run.text).join('');

function cutRuns(runs: readonly DocxInlineRun[], start: number, end: number, change?: { state: 'ins' | 'del'; changeId: string }): DocxInlineRun[] {
  const cut: DocxInlineRun[] = [];
  let at = 0;
  for (const run of runs) {
    const text = run.text.slice(Math.max(0, start - at), Math.max(0, end - at));
    if (text) cut.push({ ...run, text, ...change });
    at += run.text.length;
  }
  return cut;
}

/**
 * The differences between two versions of a Word file, in the form of tracked changes. The
 * paragraphs are matched as for the marked-up copy of a filing pair. No file is changed.
 *
 * `earlierChanges` says what the tracked changes of the earlier version are: `accepted` for a
 * version that was filed, `rejected` when they are amendments that were still open.
 */
export function redlineBetween(
  earlierDocx: Uint8Array,
  laterDocx: Uint8Array,
  { earlierChanges }: { earlierChanges: 'accepted' | 'rejected' },
): VersionRedline {
  const earlier = resolved(earlierDocx, earlierChanges === 'accepted' ? 'accept' : 'reject');
  const later = resolved(laterDocx, 'accept');
  const laterModel = buildRedlineModel(later.docx);
  const before = paragraphsOf(buildRedlineModel(earlier.docx).blocks);
  const after = paragraphsOf(laterModel.blocks);
  const scanOf = (docx: Uint8Array) => scanDocument(openDocx(docx).documentXml).paragraphs;

  let count = 0;
  const amended = new Map<RedlineBlock, { block: ParagraphBlock; changes: RedlineChange[] }>();
  const amend = (was: ParagraphBlock | undefined, is: ParagraphBlock | undefined) => {
    const block = is ?? { ...was!, paraId: `deleted-${was!.paraId}` };
    const oldRuns = was?.runs ?? [];
    const newRuns = is?.runs ?? [];
    const oldText = was ? textOf(was) : '';
    const newText = is ? textOf(is) : '';
    const runs: DocxInlineRun[] = [];
    const changes: RedlineChange[] = [];
    let at = 0;
    let shift = 0;
    for (const hunk of diffWords(oldText, newText)) {
      const start = hunk.start + shift;
      const end = start + hunk.insert.length;
      const changeId = `version-${(count += 1)}`;
      const deletedText = oldText.slice(hunk.start, hunk.end);
      runs.push(
        ...cutRuns(newRuns, at, start),
        ...cutRuns(oldRuns, hunk.start, hunk.end, { state: 'del', changeId }).map((run) => ({ ...run, commentIds: [] })),
        ...cutRuns(newRuns, start, end, { state: 'ins', changeId }),
      );
      changes.push({
        id: changeId,
        revisionIds: [changeId],
        kind: !deletedText ? 'insert' : hunk.insert ? 'replace' : 'delete',
        author: '',
        date: '',
        paraId: block.paraId,
        deletedText,
        insertedText: hunk.insert,
        commentIds: [],
      });
      at = end;
      shift = end - hunk.end;
    }
    runs.push(...cutRuns(newRuns, at, newText.length));
    return { block: { ...block, runs }, changes };
  };

  const deletedAfter = new Map<RedlineBlock | undefined, ReturnType<typeof amend>[]>();
  let previous: (typeof after)[number] | undefined;
  for (const step of alignParagraphs(scanOf(earlier.docx), scanOf(later.docx))) {
    if (step.kind === 'delete') {
      const { block, top } = before[step.baselineIndex];
      if (!textOf(block).trim()) continue;
      const wasInTable = top !== block;
      const anchor = previous && (wasInTable ? previous.block : previous.top);
      const list = deletedAfter.get(anchor) ?? [];
      deletedAfter.set(anchor, [...list, amend(block, undefined)]);
      continue;
    }
    previous = after[step.cleanIndex];
    amended.set(previous.block, amend(step.kind === 'match' ? before[step.baselineIndex].block : undefined, previous.block));
  }

  const changes: RedlineChange[] = [];
  const take = (paragraph: ReturnType<typeof amend>): RedlineBlock => {
    changes.push(...paragraph.changes);
    return paragraph.block;
  };
  const build = (blocks: readonly RedlineBlock[]): RedlineBlock[] =>
    blocks.flatMap((block) => {
      const own: RedlineBlock =
        block.kind === 'table'
          ? { ...block, rows: block.rows.map((row) => ({ cells: row.cells.map((cell) => ({ ...cell, blocks: build(cell.blocks) })) })) }
          : take(amended.get(block)!);
      return [own, ...(deletedAfter.get(block) ?? []).map(take)];
    });
  const first = (deletedAfter.get(undefined) ?? []).map(take);
  return {
    model: { blocks: [...first, ...build(laterModel.blocks)], changes, comments: laterModel.comments },
    hasEarlierChanges: earlier.count > 0,
  };
}
