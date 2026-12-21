/**
 * The annotation of a document, as it is in `<matter folder>/.patbeam/annotations/<id>.json`.
 *
 * The shape is the one that `AnnotationFileSchema` of `packages/patbeam-mcp/src/pdf-passages.ts`
 * reads, so that `read_annotation(id)` gets each file that the workbench writes (ADR 0002).
 */

export type AnnotationState = 'open' | 'resolved';

// The shapes below are type aliases, not interfaces: an alias is assignable to the IPC types of
// `src/matter/types.ts` (`MatterAnnotation`, `MatterAnnotationAnchor`), which take other keys too.

/** A passage is selected text. A figure is a box that the person drew (it has no text). */
export type AnnotationAnchorKind = 'passage' | 'figure';

/** Who wrote a thread entry. An entry of the agent shows that it is the agent's. */
export type AnnotationThreadRole = 'attorney' | 'agent';

/** A rectangle in PDF points. The origin is the top left of the page as it shows. */
export interface QuadRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type AnnotationAnchor = {
  kind: AnnotationAnchorKind;
  /** The path of the document, relative to the matter folder. The same as on the annotation. */
  document?: string;
  /** The SHA-256 of the version of the file that the anchor points to. */
  sha256?: string;
  /** The page, from 1. */
  page: number;
  /**
   * One `[x, y, width, height]` for each line of the passage, in PDF points with the origin at
   * the top left of the page. A figure box is one quad.
   */
  quads: number[][];
  /** The selected text, with each run of white space as one space. Absent for a figure box. */
  quote?: string;
  /** The text before and after the quote. They tell a repeated phrase apart. */
  prefix?: string;
  suffix?: string;
};

export type AnnotationThreadEntry = {
  id: string;
  /** The name that shows: the person, or the agent. */
  author: string;
  role: AnnotationThreadRole;
  body: string;
  /** ISO 8601. */
  createdAt: string;
};

export type AnnotationRecord = {
  /** `a_<ULID>`. It is also the name of the file. */
  id: string;
  /** The path of the document, relative to the matter folder, with `/`. */
  document: string;
  sha256?: string;
  anchor: AnnotationAnchor;
  /** Oldest first. An entry is never removed and never moves. */
  thread: AnnotationThreadEntry[];
  state: AnnotationState;
  jobId?: string;
  createdAt?: string;
  updatedAt?: string;
  /** Set while the state is `resolved`. Resolve never deletes the annotation. */
  resolvedAt?: string;
  resolvedBy?: string;
};

/** A selection or a drawn box that is not an annotation yet. */
export type AnnotationDraft = {
  anchor: AnnotationAnchor;
  /** The drawn region as a PNG data URL. Only for a figure box. */
  cropDataUrl?: string;
};

/** The same rule as `patbeam-mcp`: the id is safe as a file name. */
export const ANNOTATION_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;

export function isAnnotationId(value: unknown): value is string {
  return typeof value === 'string' && ANNOTATION_ID_PATTERN.test(value);
}

/** A quad of a file is used only when it has four finite numbers and a size. */
export function quadToRect(quad: readonly number[] | undefined): QuadRect | null {
  if (!quad || quad.length < 4) return null;
  const [x, y, width, height] = quad;
  if (![x, y, width, height].every((value) => Number.isFinite(value))) return null;
  if (width <= 0 || height <= 0) return null;
  return { x, y, width, height };
}

export function rectToQuad(rect: QuadRect): number[] {
  return [roundPoint(rect.x), roundPoint(rect.y), roundPoint(rect.width), roundPoint(rect.height)];
}

/** Two decimals of a PDF point are below one device pixel at each zoom of the pane. */
export function roundPoint(value: number): number {
  return Math.round(value * 100) / 100;
}

export function unionOfQuads(quads: readonly (readonly number[])[]): QuadRect | null {
  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  for (const quad of quads) {
    const rect = quadToRect(quad);
    if (!rect) continue;
    left = Math.min(left, rect.x);
    top = Math.min(top, rect.y);
    right = Math.max(right, rect.x + rect.width);
    bottom = Math.max(bottom, rect.y + rect.height);
  }
  if (!Number.isFinite(left)) return null;
  return { x: left, y: top, width: right - left, height: bottom - top };
}
