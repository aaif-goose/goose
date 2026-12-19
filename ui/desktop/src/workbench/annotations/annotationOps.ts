import { generateUlid } from '@patbeam/craft';
import {
  type AnnotationAnchor,
  type AnnotationRecord,
  type AnnotationThreadEntry,
  type AnnotationThreadRole,
  isAnnotationId,
  quadToRect,
  rectToQuad,
} from './annotationTypes';

/**
 * The changes of an annotation, as pure functions. The shell keeps the list and writes each
 * changed annotation to its file. No function here removes an annotation or a thread entry:
 * the discussion of a matter stays complete (ADR 0002, "Resolve").
 */

/** The folder of the annotation files, relative to the matter folder. */
export const ANNOTATIONS_FOLDER = '.patbeam/annotations';

type Clock = Date | string | undefined;

function isoTime(now: Clock): string {
  if (typeof now === 'string') return now;
  return (now ?? new Date()).toISOString();
}

function timeOf(now: Clock): number {
  const time = typeof now === 'string' ? Date.parse(now) : (now ?? new Date()).getTime();
  return Number.isFinite(time) ? time : Date.now();
}

export function newAnnotationId(now?: Clock): string {
  return `a_${generateUlid(timeOf(now))}`;
}

export function annotationFileName(id: string): string {
  if (!isAnnotationId(id)) throw new Error(`Not an annotation id: ${id}`);
  return `${id}.json`;
}

export interface NewThreadEntry {
  author: string;
  role: AnnotationThreadRole;
  body: string;
  id?: string;
}

function makeEntry(entry: NewThreadEntry, now: Clock): AnnotationThreadEntry | null {
  const body = entry.body.trim();
  const author = entry.author.trim();
  if (!body || !author) return null;
  return {
    id: entry.id ?? `e_${generateUlid(timeOf(now))}`,
    author,
    role: entry.role,
    body,
    createdAt: isoTime(now),
  };
}

export interface CreateAnnotationInput {
  /** The path of the document, relative to the matter folder. */
  document: string;
  /** The SHA-256 of the file as it is now. */
  sha256?: string;
  anchor: AnnotationAnchor;
  jobId?: string;
  /** The first comment. Without it the annotation starts with an empty thread ("Ask the agent"). */
  firstEntry?: NewThreadEntry;
  id?: string;
  now?: Clock;
}

export function createAnnotation(input: CreateAnnotationInput): AnnotationRecord {
  const document = input.document.replace(/\\/g, '/');
  const createdAt = isoTime(input.now);
  const first = input.firstEntry ? makeEntry(input.firstEntry, input.now) : null;
  const id = input.id ?? newAnnotationId(input.now);
  if (!isAnnotationId(id)) throw new Error(`Not an annotation id: ${id}`);
  return {
    id,
    document,
    ...(input.sha256 ? { sha256: input.sha256 } : {}),
    anchor: {
      ...input.anchor,
      document,
      ...(input.sha256 ? { sha256: input.sha256 } : {}),
    },
    thread: first ? [first] : [],
    state: 'open',
    ...(input.jobId ? { jobId: input.jobId } : {}),
    createdAt,
    updatedAt: createdAt,
  };
}

/** Adds an entry at the end of the thread. An entry with no text changes nothing. */
export function addThreadEntry(
  annotation: AnnotationRecord,
  entry: NewThreadEntry,
  now?: Clock
): AnnotationRecord {
  const made = makeEntry(entry, now);
  if (!made) return annotation;
  return { ...annotation, thread: [...annotation.thread, made], updatedAt: made.createdAt };
}

/** Resolve keeps the annotation and its full thread. Only the state changes. */
export function resolveAnnotation(
  annotation: AnnotationRecord,
  by: string,
  now?: Clock
): AnnotationRecord {
  if (annotation.state === 'resolved') return annotation;
  const resolvedAt = isoTime(now);
  return {
    ...annotation,
    state: 'resolved',
    resolvedAt,
    ...(by.trim() ? { resolvedBy: by.trim() } : {}),
    updatedAt: resolvedAt,
  };
}

export function reopenAnnotation(annotation: AnnotationRecord, now?: Clock): AnnotationRecord {
  if (annotation.state === 'open') return annotation;
  const { resolvedAt: _resolvedAt, resolvedBy: _resolvedBy, ...rest } = annotation;
  return { ...rest, state: 'open', updatedAt: isoTime(now) };
}

export type AnnotationAction =
  | { type: 'create'; annotation: AnnotationRecord }
  | { type: 'reply'; id: string; entry: NewThreadEntry; now?: Clock }
  | { type: 'resolve'; id: string; by: string; now?: Clock }
  | { type: 'reopen'; id: string; now?: Clock }
  /** Annotations read from the matter folder (the first read, or a file that changed on disk). */
  | { type: 'load'; annotations: readonly AnnotationRecord[] };

function replaceOne(
  list: readonly AnnotationRecord[],
  id: string,
  change: (annotation: AnnotationRecord) => AnnotationRecord
): readonly AnnotationRecord[] {
  const index = list.findIndex((annotation) => annotation.id === id);
  if (index === -1) return list;
  const next = change(list[index]);
  if (next === list[index]) return list;
  const copy = list.slice();
  copy[index] = next;
  return copy;
}

/**
 * The list of the annotations of a matter. No action makes it shorter, and each annotation keeps
 * its place in the list, so the number on its mark does not change.
 */
export function annotationsReducer(
  list: readonly AnnotationRecord[],
  action: AnnotationAction
): readonly AnnotationRecord[] {
  switch (action.type) {
    case 'create':
      if (list.some((annotation) => annotation.id === action.annotation.id)) return list;
      return [...list, action.annotation];
    case 'reply':
      return replaceOne(list, action.id, (annotation) =>
        addThreadEntry(annotation, action.entry, action.now)
      );
    case 'resolve':
      return replaceOne(list, action.id, (annotation) =>
        resolveAnnotation(annotation, action.by, action.now)
      );
    case 'reopen':
      return replaceOne(list, action.id, (annotation) => reopenAnnotation(annotation, action.now));
    case 'load': {
      let next: AnnotationRecord[] | null = null;
      for (const loaded of action.annotations) {
        const index = (next ?? list).findIndex((annotation) => annotation.id === loaded.id);
        if (index === -1) {
          next = [...(next ?? list), loaded];
          continue;
        }
        const current = (next ?? list)[index];
        // The last write of one object wins. A copy from disk that is older than the one in
        // memory, or that lost a thread entry, does not replace it.
        const isOlder =
          (current.updatedAt ?? '') > (loaded.updatedAt ?? '') ||
          loaded.thread.length < current.thread.length;
        if (isOlder || sameAnnotation(current, loaded)) continue;
        next ??= list.slice();
        next[index] = loaded;
      }
      return next ?? list;
    }
    default:
      return list;
  }
}

function sameAnnotation(a: AnnotationRecord, b: AnnotationRecord): boolean {
  return a === b || serializeAnnotation(a) === serializeAnnotation(b);
}

// ───── The file ─────

function cleanAnchor(anchor: AnnotationAnchor): AnnotationAnchor {
  return {
    kind: anchor.kind,
    ...(anchor.document ? { document: anchor.document } : {}),
    ...(anchor.sha256 ? { sha256: anchor.sha256 } : {}),
    page: anchor.page,
    quads: anchor.quads.map((quad) => quad.slice(0, 4)),
    ...(anchor.quote !== undefined ? { quote: anchor.quote } : {}),
    ...(anchor.prefix !== undefined ? { prefix: anchor.prefix } : {}),
    ...(anchor.suffix !== undefined ? { suffix: anchor.suffix } : {}),
  };
}

/** The annotation as the plain object of its file: a fixed order of keys and no empty key. */
export function toAnnotationFile(annotation: AnnotationRecord): AnnotationRecord {
  return {
    id: annotation.id,
    document: annotation.document,
    ...(annotation.sha256 ? { sha256: annotation.sha256 } : {}),
    anchor: cleanAnchor(annotation.anchor),
    thread: annotation.thread.map((entry) => ({
      id: entry.id,
      author: entry.author,
      role: entry.role,
      body: entry.body,
      createdAt: entry.createdAt,
    })),
    state: annotation.state,
    ...(annotation.jobId ? { jobId: annotation.jobId } : {}),
    ...(annotation.createdAt ? { createdAt: annotation.createdAt } : {}),
    ...(annotation.updatedAt ? { updatedAt: annotation.updatedAt } : {}),
    ...(annotation.resolvedAt ? { resolvedAt: annotation.resolvedAt } : {}),
    ...(annotation.resolvedBy ? { resolvedBy: annotation.resolvedBy } : {}),
  };
}

export function serializeAnnotation(annotation: AnnotationRecord): string {
  return `${JSON.stringify(toAnnotationFile(annotation), null, 2)}\n`;
}

function text(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value.trim() : undefined;
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

const AGENT_ROLES = new Set(['agent', 'assistant']);

/**
 * Reads the object of an annotation file. It accepts each form that `patbeam-mcp` accepts (an
 * agent can write a file): `text` for `body`, `region` for a box, the other names of a role.
 * It gives null for an object that is not an annotation of a PDF page.
 */
export function parseAnnotationRecord(value: unknown): AnnotationRecord | null {
  if (!isObject(value) || !isAnnotationId(value.id)) return null;
  const document = text(value.document)?.replace(/\\/g, '/');
  if (!document || !isObject(value.anchor) || !Array.isArray(value.thread)) return null;

  const rawAnchor = value.anchor;
  const page = rawAnchor.page;
  if (typeof page !== 'number' || !Number.isInteger(page) || page < 1) return null;
  const quote = typeof rawAnchor.quote === 'string' ? rawAnchor.quote : undefined;
  const rawKind = rawAnchor.kind;
  if (rawKind === 'paragraph') return null;
  const kind =
    rawKind === 'figure' || rawKind === 'region'
      ? 'figure'
      : rawKind === 'passage' || quote?.trim()
        ? 'passage'
        : 'figure';
  const quads: number[][] = [];
  if (Array.isArray(rawAnchor.quads)) {
    for (const quad of rawAnchor.quads) {
      const rect = Array.isArray(quad) ? quadToRect(quad as number[]) : null;
      if (rect) quads.push(rectToQuad(rect));
    }
  }

  const thread: AnnotationThreadEntry[] = [];
  value.thread.forEach((entry, index) => {
    if (!isObject(entry)) return;
    const author = text(entry.author);
    const createdAt = text(entry.createdAt);
    const body =
      typeof entry.body === 'string'
        ? entry.body
        : typeof entry.text === 'string'
          ? entry.text
          : null;
    if (!author || !createdAt || body === null) return;
    thread.push({
      id: text(entry.id) ?? `e_${index + 1}`,
      author,
      role: AGENT_ROLES.has(String(entry.role)) ? 'agent' : 'attorney',
      body,
      createdAt,
    });
  });

  const sha256 = text(value.sha256) ?? text(rawAnchor.sha256);
  const state = value.state === 'resolved' ? 'resolved' : 'open';
  const jobId = text(value.jobId);
  const createdAt = text(value.createdAt);
  const updatedAt = text(value.updatedAt);
  const resolvedAt = text(value.resolvedAt);
  const resolvedBy = text(value.resolvedBy);
  return {
    id: value.id,
    document,
    ...(sha256 ? { sha256 } : {}),
    anchor: {
      kind,
      document,
      ...(sha256 ? { sha256 } : {}),
      page,
      quads,
      ...(quote !== undefined ? { quote } : {}),
      ...(typeof rawAnchor.prefix === 'string' ? { prefix: rawAnchor.prefix } : {}),
      ...(typeof rawAnchor.suffix === 'string' ? { suffix: rawAnchor.suffix } : {}),
    },
    thread,
    state,
    ...(jobId ? { jobId } : {}),
    ...(createdAt ? { createdAt } : {}),
    ...(updatedAt ? { updatedAt } : {}),
    ...(state === 'resolved' && resolvedAt ? { resolvedAt } : {}),
    ...(state === 'resolved' && resolvedBy ? { resolvedBy } : {}),
  };
}

/** True when the file is not the version that the annotation was made on. */
export function isOnOtherVersion(
  annotation: AnnotationRecord,
  currentSha256: string | undefined
): boolean {
  const made = annotation.sha256 ?? annotation.anchor.sha256;
  if (!made || !currentSha256) return false;
  return made.toLowerCase() !== currentSha256.toLowerCase();
}
