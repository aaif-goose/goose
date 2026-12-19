import type { PaneTabKind, TabInput } from './paneReducer';

const KIND_BY_EXTENSION: Record<string, PaneTabKind> = {
  pdf: 'pdf',
  docx: 'docx',
  md: 'markdown',
  markdown: 'markdown',
  txt: 'markdown',
  png: 'image',
  jpg: 'image',
  jpeg: 'image',
  webp: 'image',
  svg: 'image',
};

/** The pane kind for a file, by its extension. Null: no pane shows this kind of file. */
export function paneKindForPath(path: string): PaneTabKind | null {
  const extension = /\.([a-z0-9]+)$/i.exec(path)?.[1]?.toLowerCase();
  return extension ? (KIND_BY_EXTENSION[extension] ?? null) : null;
}

/**
 * The tab for a file of the matter, ready for `paneActions.openTab` or `openBeside`.
 * `path` is relative to the matter folder. Null: no pane shows this kind of file.
 */
export function tabForFile(file: { path: string; name?: string; page?: number }): TabInput | null {
  const kind = paneKindForPath(file.path);
  if (!kind) return null;
  const title = file.name?.trim() || file.path.split('/').pop() || file.path;
  const tab: TabInput = { kind, title, path: file.path };
  if (file.page !== undefined) tab.page = file.page;
  return tab;
}
