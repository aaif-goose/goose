import type { PaneTabKind } from '../panes/paneReducer';

export type FilesScope = 'job' | 'matter';

export interface FilesMenuFile {
  /** The path relative to the matter folder. It is the identity of the file. */
  path: string;
  name: string;
  /** For the icon. `other` is a file that no pane shows. */
  kind: PaneTabKind | 'other';
  /** True when the job points to this file. */
  inJob: boolean;
  /** A short second line, for example the folder and the date. */
  detail?: string;
}

function plain(text: string): string {
  return text.normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase();
}

/**
 * The files of a scope that match the words of the search. Each word must be in the name or the
 * path. Case and accents do not count. A match in the name comes before a match in the path only.
 */
export function filterFiles(
  files: readonly FilesMenuFile[],
  scope: FilesScope,
  query: string
): FilesMenuFile[] {
  const inScope = scope === 'job' ? files.filter((file) => file.inJob) : [...files];
  const words = plain(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return inScope;

  const ranked: Array<{ file: FilesMenuFile; rank: number; index: number }> = [];
  inScope.forEach((file, index) => {
    const name = plain(file.name);
    const path = plain(file.path);
    if (!words.every((word) => name.includes(word) || path.includes(word))) return;
    const rank = name.startsWith(words[0]) ? 0 : words.every((word) => name.includes(word)) ? 1 : 2;
    ranked.push({ file, rank, index });
  });
  return ranked.sort((a, b) => a.rank - b.rank || a.index - b.index).map((entry) => entry.file);
}
