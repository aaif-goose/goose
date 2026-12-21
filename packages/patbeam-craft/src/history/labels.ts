import { normalizeRelativePath } from '../matter/ulid.js';

export const HISTORY_SNAPSHOT_KINDS = [
  'saved',
  'saved-in-word',
  'agent-created',
  'agent-staged',
  'accepted',
  'rejected',
  'filing-pair',
  'signed',
  'before-restore',
  'restored',
  'first',
] as const;

export type HistorySnapshotKind = (typeof HISTORY_SNAPSHOT_KINDS)[number];

export type HistorySnapshotActor = 'person' | 'agent' | 'app';

export const PATBEAM_KIND_TRAILER = 'PatBeam-Kind';
export const PATBEAM_FILES_TRAILER = 'PatBeam-Files';

const HISTORY_SNAPSHOT_KIND_SET = new Set<string>(HISTORY_SNAPSHOT_KINDS);

const KIND_TO_ACTOR: Record<HistorySnapshotKind, HistorySnapshotActor> = {
  saved: 'person',
  'saved-in-word': 'person',
  'agent-created': 'agent',
  'agent-staged': 'agent',
  accepted: 'person',
  rejected: 'person',
  'filing-pair': 'person',
  signed: 'person',
  'before-restore': 'person',
  restored: 'person',
  first: 'app',
};

export interface FormatHistoryCommitMessageInput {
  kind: HistorySnapshotKind;
  files: readonly string[];
  count?: number;
  restoredDateLabel?: string;
}

export interface ParsedHistoryCommitMessage {
  subject: string;
  kind: HistorySnapshotKind | null;
  actor: HistorySnapshotActor | null;
  files: string[];
  trailers: Record<string, string>;
}

export function isHistorySnapshotKind(value: string): value is HistorySnapshotKind {
  return HISTORY_SNAPSHOT_KIND_SET.has(value);
}

export function getHistorySnapshotActor(kind: HistorySnapshotKind): HistorySnapshotActor {
  return KIND_TO_ACTOR[kind];
}

function validateCount(count: number | undefined, kind: HistorySnapshotKind): number | undefined {
  if (count === undefined) {
    return undefined;
  }
  if (!Number.isInteger(count) || count < 1) {
    throw new RangeError(`Snapshot count for "${kind}" must be a positive integer, got: ${count}`);
  }
  return count;
}

function pluralizeChanges(count: number): string {
  return `${count} ${count === 1 ? 'change' : 'changes'}`;
}

function validateSingleLineValue(value: string, fieldName: string): string {
  if (/[\r\n\0]/.test(value)) {
    throw new Error(`${fieldName} must not contain line breaks or control characters`);
  }
  return value.trim();
}

/**
 * Formats the attorney-facing single-line history label for a snapshot kind.
 * Strictly contains zero Git terminology.
 */
export function formatHistorySubject(
  input: Omit<FormatHistoryCommitMessageInput, 'files'>
): string {
  const { kind, restoredDateLabel } = input;
  const count = validateCount(input.count, kind);

  switch (kind) {
    case 'saved':
      return 'Saved';
    case 'saved-in-word':
      return 'Saved in Word';
    case 'agent-created':
      return 'PatBeam made this file';
    case 'agent-staged':
      return count !== undefined ? `PatBeam staged ${pluralizeChanges(count)}` : 'PatBeam staged changes';
    case 'accepted':
      return count !== undefined ? `You accepted ${pluralizeChanges(count)}` : 'You accepted changes';
    case 'rejected':
      return count !== undefined ? `You rejected ${pluralizeChanges(count)}` : 'You rejected changes';
    case 'filing-pair':
      return 'Filing pair made';
    case 'signed':
      return 'Signed';
    case 'before-restore':
      return 'Before restore';
    case 'restored': {
      if (restoredDateLabel !== undefined) {
        const cleaned = validateSingleLineValue(restoredDateLabel, 'restoredDateLabel');
        if (cleaned.length > 0) {
          return `Restored the version of ${cleaned}`;
        }
      }
      return 'Restored an earlier version';
    }
    case 'first':
      return 'First version in PatBeam';
  }
}

function normalizeHistoryFiles(files: readonly string[]): string[] {
  const seen = new Set<string>();
  const normalized: string[] = [];

  for (const file of files) {
    if (/[\r\n]/.test(file)) {
      throw new Error(`History file path must not contain line breaks: ${file}`);
    }
    const clean = normalizeRelativePath(file);
    if (!seen.has(clean)) {
      seen.add(clean);
      normalized.push(clean);
    }
  }

  return normalized;
}

/**
 * Formats a hidden-history snapshot message with a plain attorney-facing subject
 * and structured `PatBeam-Kind` / `PatBeam-Files` trailers.
 */
export function formatHistoryCommitMessage(input: FormatHistoryCommitMessageInput): string {
  const subject = formatHistorySubject(input);
  const normalizedFiles = normalizeHistoryFiles(input.files);

  const lines = [
    subject,
    '',
    `${PATBEAM_KIND_TRAILER}: ${input.kind}`,
    normalizedFiles.length > 0
      ? `${PATBEAM_FILES_TRAILER}: ${normalizedFiles.join(', ')}`
      : `${PATBEAM_FILES_TRAILER}:`,
  ];

  return lines.join('\n');
}

const TRAILER_LINE_RE = /^([A-Za-z][A-Za-z0-9-]*):(?:\s+(.*)|\s*)$/;

/**
 * Parses a hidden-history snapshot message back into its subject, kind, actor,
 * file list, and raw trailer map. Never guesses an unknown kind.
 */
export function parseHistoryCommitMessage(raw: string): ParsedHistoryCommitMessage {
  const normalized = raw.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');

  let subjectIndex = -1;
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].trim().length > 0) {
      subjectIndex = i;
      break;
    }
  }

  if (subjectIndex === -1) {
    return {
      subject: '',
      kind: null,
      actor: null,
      files: [],
      trailers: {},
    };
  }

  const subject = lines[subjectIndex].trim();

  // Trim trailing empty lines before inspecting the final trailer block
  let lastNonEmpty = lines.length - 1;
  while (lastNonEmpty > subjectIndex && lines[lastNonEmpty].trim().length === 0) {
    lastNonEmpty--;
  }

  const trailers: Record<string, string> = {};

  if (lastNonEmpty > subjectIndex) {
    // Walk backward to the blank line separating the final paragraph (trailer block)
    let blockStart = lastNonEmpty;
    while (blockStart > subjectIndex && lines[blockStart - 1].trim().length > 0) {
      blockStart--;
    }

    // Only treat the final paragraph as trailers if separated from the subject by a blank line
    // and every line in the paragraph conforms to `Key: value` trailer syntax.
    const separatedByBlankLine =
      blockStart > subjectIndex + 1 && lines[blockStart - 1].trim().length === 0;

    if (separatedByBlankLine) {
      const candidatePairs: Array<[string, string]> = [];
      let allTrailers = true;

      for (let i = blockStart; i <= lastNonEmpty; i++) {
        const match = TRAILER_LINE_RE.exec(lines[i]);
        if (!match) {
          allTrailers = false;
          break;
        }
        candidatePairs.push([match[1], (match[2] ?? '').trim()]);
      }

      if (allTrailers) {
        for (const [key, value] of candidatePairs) {
          trailers[key] = value;
        }
      }
    }
  }

  const rawKind = findTrailerValue(trailers, PATBEAM_KIND_TRAILER);
  const kind = rawKind !== undefined && isHistorySnapshotKind(rawKind) ? rawKind : null;
  const actor = kind !== null ? getHistorySnapshotActor(kind) : null;

  const rawFiles = findTrailerValue(trailers, PATBEAM_FILES_TRAILER);
  const files =
    rawFiles !== undefined && rawFiles.length > 0
      ? rawFiles
          .split(',')
          .map((entry) => entry.trim())
          .filter((entry) => entry.length > 0)
      : [];

  return {
    subject,
    kind,
    actor,
    files,
    trailers,
  };
}

function findTrailerValue(trailers: Record<string, string>, targetKey: string): string | undefined {
  if (Object.prototype.hasOwnProperty.call(trailers, targetKey)) {
    return trailers[targetKey];
  }
  const lowerTarget = targetKey.toLowerCase();
  for (const [key, value] of Object.entries(trailers)) {
    if (key.toLowerCase() === lowerTarget) {
      return value;
    }
  }
  return undefined;
}
