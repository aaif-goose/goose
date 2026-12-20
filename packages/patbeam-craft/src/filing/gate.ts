import { openDocx } from '../ooxml/package.js';
import { pendingChangesByAuthor, type PendingDocxChange } from '../ooxml/review.js';
import { scanDocument } from '../ooxml/scan.js';

export const DEFAULT_AGENT_AUTHORS = ['Claude', 'PatBeam', 'PatBeam Agent'] as const;

export interface FilingGateFileInput {
  path: string;
  docxBytes: Uint8Array;
}

export interface FilingGateOptions {
  /**
   * Author names that identify agent-staged changes (matched case-insensitively
   * after trimming whitespace). Defaults to `DEFAULT_AGENT_AUTHORS`.
   */
  agentAuthors?: readonly string[];
}

export interface FilingGateBlocker {
  path: string;
  changeId: string;
  paraId?: string;
  author: string;
  kind: 'ins' | 'del' | 'other';
  element: string;
  date: string;
  text: string;
}

export type FilingGateResult =
  | { allowed: true; blockers: [] }
  | { allowed: false; blockers: FilingGateBlocker[] };

function normalizeAuthor(author: string): string {
  return author.trim().toLowerCase();
}

function toBlocker(path: string, change: PendingDocxChange): FilingGateBlocker {
  return {
    path,
    changeId: change.id,
    ...(change.paraId !== undefined ? { paraId: change.paraId } : {}),
    author: change.author,
    kind: change.kind,
    element: change.element,
    date: change.date,
    text: change.text,
  };
}

/**
 * Checks whether any `.docx` file still contains pending tracked changes
 * authored by an agent.
 *
 * Reads the `.docx` bytes directly via `pendingChangesByAuthor` — never trusts
 * UI state. Human attorney tracked changes do NOT block the gate.
 */
export function checkStagedChangeGate(
  files: readonly FilingGateFileInput[],
  options: FilingGateOptions = {},
): FilingGateResult {
  const configuredAuthors = options.agentAuthors ?? DEFAULT_AGENT_AUTHORS;
  const normalizedTargets = new Set(
    configuredAuthors.map(normalizeAuthor).filter((author) => author.length > 0),
  );

  const blockers: FilingGateBlocker[] = [];

  for (const file of files) {
    // Discover all raw author spellings present in the document that match
    // case-insensitively after trimming, then read the pending changes through
    // `pendingChangesByAuthor` (the canonical OOXML byte-level reader).
    const pkg = openDocx(file.docxBytes);
    const scan = scanDocument(pkg.documentXml);

    const matchedRawAuthors = new Set<string>();
    for (const revision of scan.revisions) {
      if (normalizedTargets.has(normalizeAuthor(revision.author))) {
        matchedRawAuthors.add(revision.author);
      }
    }

    if (matchedRawAuthors.size === 0) continue;

    if (matchedRawAuthors.size === 1) {
      const [onlyAuthor] = matchedRawAuthors;
      for (const change of pendingChangesByAuthor(file.docxBytes, onlyAuthor)) {
        blockers.push(toBlocker(file.path, change));
      }
      continue;
    }

    // Multiple agent-author spellings present: query each via
    // `pendingChangesByAuthor` and emit in original document order.
    const queues = new Map<string, PendingDocxChange[]>();
    for (const rawAuthor of matchedRawAuthors) {
      queues.set(rawAuthor, pendingChangesByAuthor(file.docxBytes, rawAuthor));
    }
    for (const revision of scan.revisions) {
      const queue = queues.get(revision.author);
      if (!queue || queue.length === 0) continue;
      const next = queue.shift();
      if (next) blockers.push(toBlocker(file.path, next));
    }
  }

  if (blockers.length > 0) {
    return { allowed: false, blockers };
  }
  return { allowed: true, blockers: [] };
}
