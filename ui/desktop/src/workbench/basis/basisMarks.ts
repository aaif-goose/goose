import type { BasisItem, DocxInlineRun } from '@patbeam/craft';

/** An addition in the text of its paragraph. */
export interface BasisMark {
  /** The index of the row in the list. */
  index: number;
  start: number;
  end: number;
  result: BasisItem['result'];
}

export type BasisMarks = ReadonlyMap<string, readonly BasisMark[]>;

export function marksOf(items: readonly BasisItem[]): BasisMarks {
  const marks = new Map<string, BasisMark[]>();
  items.forEach((item, index) => {
    if (item.result === 'deletion') return;
    const mark = { index, ...item.range, result: item.result };
    const list = marks.get(item.paraId);
    if (list) list.push(mark);
    else marks.set(item.paraId, [mark]);
  });
  return marks;
}

export interface MarkedText {
  text: string;
  mark?: BasisMark;
}

/** Cuts a run at the marks. `offset` is its place in the text of the paragraph without deletions. */
export function cutRun(
  run: DocxInlineRun,
  offset: number,
  marks: readonly BasisMark[]
): MarkedText[] {
  const end = offset + run.text.length;
  const parts: MarkedText[] = [];
  let at = offset;
  for (const mark of marks) {
    if (mark.end <= at || mark.start >= end) continue;
    const from = Math.max(at, mark.start);
    const to = Math.min(end, mark.end);
    if (from > at) parts.push({ text: run.text.slice(at - offset, from - offset) });
    parts.push({ text: run.text.slice(from - offset, to - offset), mark });
    at = to;
  }
  if (at < end) parts.push({ text: run.text.slice(at - offset) });
  return parts;
}
