import { DEFAULT_AGENT_AUTHORS, DocxFormatError, buildRedlineModel } from '@patbeam/craft';

/** The model-agnostic author that PatBeam's tool writes on its tracked changes (`propose_docx_changes`). */
export const AGENT_CHANGE_AUTHOR = 'PatBeam';

const NORMALIZED_AGENT_AUTHORS = new Set(
  DEFAULT_AGENT_AUTHORS.map((author) => author.trim().toLowerCase())
);

/** True for tracked changes authored by PatBeam (or legacy agent author names). */
export function isAgentChangeAuthor(author: string): boolean {
  return NORMALIZED_AGENT_AUTHORS.has(author.trim().toLowerCase());
}

export interface DocxSaveDescription {
  kind: 'agent-staged';
  count: number;
}

/**
 * The changes of the agent that wait for the attorney, counted as the review pane shows them:
 * a replacement is one change. A file that is not a readable `.docx` holds none.
 */
export function countStagedChanges(docxBytes: Uint8Array): number {
  try {
    return buildRedlineModel(docxBytes).changes.filter((change) =>
      isAgentChangeAuthor(change.author)
    ).length;
  } catch (error) {
    if (error instanceof DocxFormatError) return 0;
    throw error;
  }
}

/**
 * What a new state of a `.docx` is to the history. When it holds more staged changes of the
 * agent than the version kept before it, it is "PatBeam staged N changes". Null: a plain save.
 */
export function describeDocxSave(
  previous: Uint8Array | null,
  current: Uint8Array
): DocxSaveDescription | null {
  const now = countStagedChanges(current);
  if (now === 0) return null;
  const added = now - (previous ? countStagedChanges(previous) : 0);
  return added > 0 ? { kind: 'agent-staged', count: added } : null;
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  return (
    a.byteLength === b.byteLength && Buffer.from(a.buffer, a.byteOffset, a.byteLength).equals(b)
  );
}

/** `describeDocxSave` for the file in the matter folder against its newest kept version. */
export async function describeDocxSaveOnDisk(
  history: {
    readCurrentFile: (relativePath: string) => Promise<Uint8Array | null>;
    readLatestKeptFile: (relativePath: string) => Promise<Uint8Array | null>;
  },
  relativePath: string
): Promise<DocxSaveDescription | null> {
  const [current, previous] = await Promise.all([
    history.readCurrentFile(relativePath),
    history.readLatestKeptFile(relativePath),
  ]);
  if (!current || (previous && sameBytes(previous, current))) return null;
  return describeDocxSave(previous, current);
}
