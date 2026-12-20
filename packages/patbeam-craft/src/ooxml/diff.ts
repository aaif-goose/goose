/** Replace `[start, end)` of the old text by `insert`. */
export interface TextHunk {
  start: number;
  end: number;
  insert: string;
}

const TOKEN = /\s+|[\p{L}\p{N}_]+|[^\s\p{L}\p{N}_]/gu;

// Above this many table cells the diff marks the whole changed middle as one hunk.
const MAX_TABLE_CELLS = 4_000_000;

/**
 * The smallest set of whole-word changes that turns `before` into `after`.
 * A hunk never starts or ends inside a word, so a redline shows whole words.
 */
export function diffWords(before: string, after: string): TextHunk[] {
  const a = before.match(TOKEN) ?? [];
  const b = after.match(TOKEN) ?? [];
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const n = a.length - head - tail;
  const m = b.length - head - tail;

  // lcs[i * (m + 1) + j] is the longest common subsequence of a[head + i ..] and b[head + j ..].
  const width = m + 1;
  const lcs = n * m <= MAX_TABLE_CELLS ? new Uint32Array((n + 1) * width) : undefined;
  if (lcs) {
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        lcs[i * width + j] =
          a[head + i] === b[head + j]
            ? lcs[(i + 1) * width + j + 1] + 1
            : Math.max(lcs[(i + 1) * width + j], lcs[i * width + j + 1]);
      }
    }
  }

  const hunks: TextHunk[] = [];
  let offset = 0;
  for (let i = 0; i < head; i++) offset += a[i].length;
  let open: TextHunk | undefined;
  const change = (): TextHunk => {
    if (!open) {
      open = { start: offset, end: offset, insert: '' };
      hunks.push(open);
    }
    return open;
  };
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (lcs && i < n && j < m && a[head + i] === b[head + j]) {
      offset += a[head + i].length;
      open = undefined;
      i++;
      j++;
    } else if (i < n && (j === m || !lcs || lcs[(i + 1) * width + j] >= lcs[i * width + j + 1])) {
      const hunk = change();
      offset += a[head + i].length;
      hunk.end = offset;
      i++;
    } else {
      change().insert += b[head + j];
      j++;
    }
  }

  // Two changes with only white space between them read better as one.
  const merged: TextHunk[] = [];
  for (const hunk of hunks) {
    const last = merged[merged.length - 1];
    const gap = last ? before.slice(last.end, hunk.start) : '';
    if (last && /^\s+$/.test(gap)) {
      last.insert += gap + hunk.insert;
      last.end = hunk.end;
    } else {
      merged.push({ ...hunk });
    }
  }
  return merged;
}
