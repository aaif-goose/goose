export type WordDiffKind = 'same' | 'added' | 'removed';

export interface WordDiffPart {
  kind: WordDiffKind;
  text: string;
}

/** Above this many changed words, the changed middle shows as one removed and one added block. */
export const DEFAULT_MAX_EDITS = 1500;

/** Words and the spaces between them, in order: joined again they give the text back. */
export function tokenizeWords(text: string): string[] {
  return text.split(/(\s+)/).filter((token) => token.length > 0);
}

function isWord(token: string): boolean {
  return /\S/.test(token);
}

/**
 * Myers' O(ND) shortest edit script over tokens. Returns null when more than `maxEdits` edits
 * are needed. The trace keeps only the diagonals each step can reach, so memory is O(D²).
 */
function shortestEdits(a: string[], b: string[], maxEdits: number): WordDiffPart[] | null {
  const n = a.length;
  const m = b.length;
  const max = n + m;
  const offset = max + 1;
  const v = new Int32Array(2 * max + 3);
  const trace: Int32Array[] = [];
  const limit = Math.min(max, maxEdits);

  for (let d = 0; d <= limit; d++) {
    trace.push(v.slice(offset - d, offset + d + 1));
    for (let k = -d; k <= d; k += 2) {
      let x =
        k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1])
          ? v[offset + k + 1]
          : v[offset + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x++;
        y++;
      }
      v[offset + k] = x;
      if (x >= n && y >= m) {
        return backtrack(trace, a, b, d);
      }
    }
  }
  return null;
}

function backtrack(trace: Int32Array[], a: string[], b: string[], finalD: number): WordDiffPart[] {
  const reversed: WordDiffPart[] = [];
  let x = a.length;
  let y = b.length;
  for (let d = finalD; d > 0; d--) {
    const previous = trace[d];
    const at = (k: number) => previous[k + d];
    const k = x - y;
    const previousK = k === -d || (k !== d && at(k - 1) < at(k + 1)) ? k + 1 : k - 1;
    const previousX = at(previousK);
    const previousY = previousX - previousK;
    while (x > previousX && y > previousY) {
      reversed.push({ kind: 'same', text: a[--x] });
      y--;
    }
    if (x === previousX) {
      reversed.push({ kind: 'added', text: b[--y] });
    } else {
      reversed.push({ kind: 'removed', text: a[--x] });
    }
  }
  while (x > 0 && y > 0) {
    reversed.push({ kind: 'same', text: a[--x] });
    y--;
  }
  return reversed.reverse();
}

function merge(parts: WordDiffPart[]): WordDiffPart[] {
  const merged: WordDiffPart[] = [];
  for (const part of parts) {
    if (!part.text) continue;
    const last = merged[merged.length - 1];
    if (last && last.kind === part.kind) {
      last.text += part.text;
    } else {
      merged.push({ ...part });
    }
  }
  return merged;
}

/**
 * The tokens of `after` compared with `before`, one part for each token, in reading order. Above
 * `maxEdits` changed tokens, the changed middle is all of `before` removed, then all of `after`
 * added.
 */
export function diffTokens(
  before: readonly string[],
  after: readonly string[],
  maxEdits = DEFAULT_MAX_EDITS
): WordDiffPart[] {
  const a = [...before];
  const b = [...after];

  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }

  const middleA = a.slice(start, endA);
  const middleB = b.slice(start, endB);
  const part = (kind: WordDiffKind) => (text: string) => ({ kind, text });
  const middle = shortestEdits(middleA, middleB, maxEdits) ?? [
    ...middleA.map(part('removed')),
    ...middleB.map(part('added')),
  ];

  return [...a.slice(0, start).map(part('same')), ...middle, ...a.slice(endA).map(part('same'))];
}

/**
 * The words of `after` compared with `before`: "same", "added" and "removed" parts in reading
 * order. The same and removed parts join to `before`; the same and added parts join to `after`.
 */
export function diffWords(
  before: string,
  after: string,
  maxEdits = DEFAULT_MAX_EDITS
): WordDiffPart[] {
  return merge(diffTokens(tokenizeWords(before), tokenizeWords(after), maxEdits));
}

export function countChangedWords(parts: readonly WordDiffPart[]): {
  added: number;
  removed: number;
} {
  let added = 0;
  let removed = 0;
  for (const part of parts) {
    if (part.kind === 'same') continue;
    const words = tokenizeWords(part.text).filter(isWord).length;
    if (part.kind === 'added') added += words;
    else removed += words;
  }
  return { added, removed };
}
