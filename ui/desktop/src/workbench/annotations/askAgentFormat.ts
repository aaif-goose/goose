import { type AnnotationAnchorKind, isAnnotationId } from './annotationTypes';
import { normalizeQuoteText } from './quoteAnchor';

/**
 * "Ask the agent" on an annotation (ADR 0002, "`@agent` on an annotation").
 *
 * The composer gets three things:
 * - a short block that a person can read: the quote, then `— D1, p. 4`,
 * - one line that the agent can read: `[annotation <id> in <document>, p. <page>]`. The agent
 *   reads the full annotation with `read_annotation(id)`,
 * - for a figure box, the PNG crop of the region as an image.
 */

export interface AskAgentInput {
  annotationId: string;
  /** The path of the document, relative to the matter folder. */
  document: string;
  /** The page, from 1. */
  page: number;
  kind?: AnnotationAnchorKind;
  quote?: string;
  /** The short name in the readable block. Default: from the file name. */
  docLabel?: string;
  /** The PNG crop of a figure box, as a data URL. */
  cropDataUrl?: string;
}

export interface AskAgentImage {
  dataUrl: string;
  mimeType: 'image/png';
  /** The data with no `data:` prefix, for an image block. */
  base64: string;
}

export interface AskAgentPrompt {
  /**
   * For the `appendQuote` prop of `ChatInput`. `ChatInput` puts `> ` before each line itself, so
   * these lines have none.
   */
  appendQuote: string;
  /** The same block as Markdown, with the pointer line below the quote block. */
  markdown: string;
  /** `[annotation <id> in <document>, p. <page>]` */
  pointer: string;
  image?: AskAgentImage;
}

export interface AnnotationPointer {
  annotationId: string;
  document: string;
  page: number;
}

/** A quote in the readable block is short. The agent reads the full text with `read_annotation`. */
export const MAX_READABLE_QUOTE_CHARS = 280;

const PNG_DATA_URL = /^data:image\/png;base64,([A-Za-z0-9+/]+={0,2})$/;
const POINTER_LINE =
  /^\s*(?:>\s*)*\[annotation ([A-Za-z0-9][A-Za-z0-9_-]{0,127}) in (.+), p\. ([1-9]\d{0,5})\]\s*$/;

/** A document name on one line: the pointer is one line. */
function oneLine(value: string): string {
  let result = '';
  for (const char of value) {
    const code = char.charCodeAt(0);
    result += code <= 0x1f || code === 0x7f || code === 0x2028 || code === 0x2029 ? ' ' : char;
  }
  return result.trim();
}

/**
 * The short name of a document for the readable block: `D1` for `D1 WO 2016-041573 A1.pdf`,
 * else the file name with no extension.
 */
export function shortDocumentLabel(document: string): string {
  const name = oneLine(document).split('/').pop() ?? '';
  const base = name.replace(/\.[A-Za-z0-9]{1,5}$/, '') || name;
  const citation = /^([A-Z]{1,2}\d{1,3})(?=[\s_.-])/.exec(base);
  if (citation) return citation[1];
  return base.length > 40 ? `${base.slice(0, 39).trimEnd()}…` : base;
}

export function formatAnnotationPointer(pointer: AnnotationPointer): string {
  if (!isAnnotationId(pointer.annotationId)) {
    throw new Error(`Not an annotation id: ${pointer.annotationId}`);
  }
  if (!Number.isInteger(pointer.page) || pointer.page < 1) {
    throw new Error(`Not a page number: ${pointer.page}`);
  }
  const document = oneLine(pointer.document);
  if (!document) throw new Error('The annotation has no document');
  return `[annotation ${pointer.annotationId} in ${document}, p. ${pointer.page}]`;
}

/** The pointers in a text, in their order. Each pointer is a line of its own. */
export function findAnnotationPointers(value: string): AnnotationPointer[] {
  const pointers: AnnotationPointer[] = [];
  for (const line of value.split(/\r?\n/)) {
    const match = POINTER_LINE.exec(line);
    if (!match) continue;
    pointers.push({ annotationId: match[1], document: match[2], page: Number(match[3]) });
  }
  return pointers;
}

export function parseAnnotationPointer(value: string): AnnotationPointer | null {
  return findAnnotationPointers(value)[0] ?? null;
}

function readableQuote(input: AskAgentInput): string {
  const quote = normalizeQuoteText(input.quote ?? '');
  if (!quote) return input.kind === 'figure' || input.cropDataUrl ? 'Figure region' : 'Annotation';
  const short =
    quote.length <= MAX_READABLE_QUOTE_CHARS
      ? quote
      : `${quote.slice(0, MAX_READABLE_QUOTE_CHARS - 1).trimEnd()}…`;
  // A quote that has the form of a pointer line gets quotation marks: only the real pointer
  // line is read as a pointer.
  return POINTER_LINE.test(short) ? `“${short}”` : short;
}

export function formatAskAgentPrompt(input: AskAgentInput): AskAgentPrompt {
  const pointer = formatAnnotationPointer(input);
  const label = oneLine(input.docLabel ?? '') || shortDocumentLabel(input.document);
  const quote = readableQuote(input);
  const source = `— ${label}, p. ${input.page}`;

  const png = input.cropDataUrl ? PNG_DATA_URL.exec(input.cropDataUrl) : null;
  return {
    appendQuote: [quote, source, pointer].join('\n'),
    markdown: `> ${quote}\n> ${source}\n\n${pointer}`,
    pointer,
    ...(png && input.cropDataUrl
      ? { image: { dataUrl: input.cropDataUrl, mimeType: 'image/png', base64: png[1] } }
      : {}),
  };
}
