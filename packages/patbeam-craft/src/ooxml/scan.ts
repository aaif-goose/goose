import { DocxFormatError } from './errors.js';
import { attribute, attributes, child, descendants, elements, parseXml, textContent, type XmlNode } from './xml.js';

export const W_NAMESPACE = 'http://schemas.openxmlformats.org/wordprocessingml/2006/main';
export const W_NAMESPACE_STRICT = 'http://purl.oclc.org/ooxml/wordprocessingml/main';

/** Why the engine reads a paragraph and refuses to change it. */
export type UnsupportedReason = 'field' | 'content-control' | 'section-break';

export type RunState = 'normal' | 'ins' | 'del';

/**
 * What a child of `<w:r>` is to an edit:
 * - `text`: a `<w:t>`, which can be cut between two characters,
 * - `char`: one character that is an element (a tab, a line break),
 * - `object`: no text, and never deleted by the engine (a drawing, a footnote reference),
 * - `anchor`: no text, and must survive a deletion around it (a comment reference),
 * - `marker`: no text and no meaning to the reader (a cached page break).
 */
export type PieceKind = 'text' | 'char' | 'object' | 'anchor' | 'marker';

const PIECE_KINDS: Record<string, PieceKind> = {
  'w:t': 'text',
  'w:delText': 'text',
  'w:tab': 'char',
  'w:br': 'char',
  'w:cr': 'char',
  'w:noBreakHyphen': 'char',
  'w:softHyphen': 'char',
  'w:commentReference': 'anchor',
  'w:annotationRef': 'anchor',
  'w:lastRenderedPageBreak': 'marker',
};

const PIECE_CHARS: Record<string, string> = {
  'w:tab': '\t',
  'w:br': '\n',
  'w:cr': '\n',
  'w:noBreakHyphen': '‑',
  'w:softHyphen': '­',
};

const TRACKED_WRAPPERS: Record<string, RunState> = {
  'w:ins': 'ins',
  'w:moveTo': 'ins',
  'w:del': 'del',
  'w:moveFrom': 'del',
};

const TRACKED_ELEMENTS = new Set([
  ...Object.keys(TRACKED_WRAPPERS),
  'w:rPrChange',
  'w:pPrChange',
  'w:sectPrChange',
  'w:tblPrChange',
  'w:tblPrExChange',
  'w:tcPrChange',
  'w:trPrChange',
  'w:tblGridChange',
  'w:numberingChange',
  'w:cellIns',
  'w:cellDel',
  'w:cellMerge',
]);

/** Inside one of these, `<w:ins/>` and `<w:del/>` mark a paragraph end, a row or a number, and hold no text. */
const MARK_PARENTS = new Set(['w:rPr', 'w:trPr', 'w:numPr']);

const FIELD_PIECES = new Set(['w:fldChar', 'w:instrText', 'w:delInstrText']);

const INLINE_CONTAINERS = new Set(['w:hyperlink', 'w:smartTag', 'w:customXml', 'w:dir', 'w:bdo']);

const INLINE_MARKERS = new Set([
  'w:bookmarkStart',
  'w:bookmarkEnd',
  'w:proofErr',
  'w:permStart',
  'w:permEnd',
  'w:moveFromRangeStart',
  'w:moveFromRangeEnd',
  'w:moveToRangeStart',
  'w:moveToRangeEnd',
  'w:customXmlInsRangeStart',
  'w:customXmlInsRangeEnd',
  'w:customXmlDelRangeStart',
  'w:customXmlDelRangeEnd',
  'w:customXmlMoveFromRangeStart',
  'w:customXmlMoveFromRangeEnd',
  'w:customXmlMoveToRangeStart',
  'w:customXmlMoveToRangeEnd',
]);

export interface PieceScan {
  readonly node: XmlNode;
  readonly kind: PieceKind;
  readonly text: string;
}

export interface RevisionScan {
  readonly node: XmlNode;
  readonly element: string;
  /** `ins` and `del` hold runs. Each other tracked change (a format, a move, a row) is `other`. */
  readonly kind: 'ins' | 'del' | 'other';
  readonly id: string;
  readonly author: string;
  readonly date: string;
  readonly paragraph: ParagraphScan | undefined;
  readonly text: string;
}

export interface RunScan {
  readonly node: XmlNode;
  readonly rPr: XmlNode | undefined;
  readonly pieces: PieceScan[];
  readonly state: RunState;
  /** The nearest tracked change around the run. */
  readonly revision: RevisionScan | undefined;
  /** The outermost tracked element around the run. */
  readonly wrapper: XmlNode | undefined;
  /** True when the run properties hold a tracked change of their own. */
  readonly trackedFormatting: boolean;
  /** The comments whose range is open at this run. */
  readonly commentIds: readonly string[];
  /** Where the run starts in the base text of its paragraph. */
  readonly offset: number;
  /** How many characters of the base text the run holds: none when it is deleted. */
  readonly length: number;
  readonly text: string;
}

export interface CommentRangeScan {
  readonly id: string;
  start: XmlNode | undefined;
  end: XmlNode | undefined;
  startParagraph: ParagraphScan | undefined;
  endParagraph: ParagraphScan | undefined;
  reference: { run: RunScan; piece: PieceScan } | undefined;
  /** True when the range holds text that is not a tracked insertion or deletion. */
  coversPlainText: boolean;
  readonly revisions: Set<RevisionScan>;
}

export interface ParagraphScan {
  readonly node: XmlNode;
  readonly index: number;
  readonly paraId: string;
  readonly paraIdSource: 'w14' | 'positional';
  pPr: XmlNode | undefined;
  readonly runs: RunScan[];
  /** Base-text offsets of the things with no text that the engine never deletes. */
  readonly objectOffsets: number[];
  /** The text with every tracked change accepted. */
  baseText: string;
  unsupportedReason: UnsupportedReason | undefined;
  readonly revisions: RevisionScan[];
  readonly commentIds: string[];
}

export type BlockScan =
  | { kind: 'paragraph'; paragraph: ParagraphScan }
  | { kind: 'table'; rows: { cells: { node: XmlNode; blocks: BlockScan[] }[] }[] };

export interface DocumentScan {
  readonly xml: string;
  readonly root: XmlNode;
  readonly namespace: string;
  /** Each paragraph that is not inside another paragraph (a text box), in document order. */
  readonly paragraphs: ParagraphScan[];
  readonly blocks: BlockScan[];
  /** Every tracked change of the document, in document order. */
  readonly revisions: RevisionScan[];
  readonly commentRanges: Map<string, CommentRangeScan>;
}

/** The text of the runs below a node, with deleted text included. */
export function inlineText(xml: string, node: XmlNode): string {
  let text = '';
  for (const candidate of descendants(node)) {
    const kind = PIECE_KINDS[candidate.name];
    if (kind === 'text') text += textContent(xml, candidate);
    else if (kind === 'char') text += PIECE_CHARS[candidate.name];
  }
  return text;
}

/** Yields the structural children of a body, a table, a row or a cell, looking through content controls. */
function* structural(container: XmlNode, insideSdt: boolean): Generator<[XmlNode, boolean]> {
  for (const element of elements(container)) {
    if (element.name === 'w:sdt') {
      const content = child(element, 'w:sdtContent');
      if (content) yield* structural(content, true);
    } else if (element.name === 'w:customXml') {
      yield* structural(element, insideSdt);
    } else {
      yield [element, insideSdt];
    }
  }
}

export function scanDocument(xml: string): DocumentScan {
  const root = parseXml(xml);
  const document = child(root, 'w:document');
  const body = document && child(document, 'w:body');
  const namespace = document && attribute(xml, document, 'xmlns:w');
  if (!document || !body || (namespace !== W_NAMESPACE && namespace !== W_NAMESPACE_STRICT)) {
    throw new DocxFormatError('Not a Word document: no <w:document> with a <w:body> in the WordprocessingML namespace.');
  }

  const scan: DocumentScan = { xml, root, namespace, paragraphs: [], blocks: [], revisions: [], commentRanges: new Map() };
  const revisionByNode = new Map<XmlNode, RevisionScan>();
  const paragraphByNode = new Map<XmlNode, ParagraphScan>();
  const openComments = new Map<string, CommentRangeScan>();

  const commentRange = (id: string): CommentRangeScan => {
    let range = scan.commentRanges.get(id);
    if (!range) {
      range = {
        id,
        start: undefined,
        end: undefined,
        startParagraph: undefined,
        endParagraph: undefined,
        reference: undefined,
        coversPlainText: false,
        revisions: new Set(),
      };
      scan.commentRanges.set(id, range);
    }
    return range;
  };

  const registerRevision = (node: XmlNode, paragraph: ParagraphScan | undefined): RevisionScan => {
    const attrs = attributes(xml, node);
    const holdsRuns = (node.name === 'w:ins' || node.name === 'w:del') && !MARK_PARENTS.has(node.parent?.name ?? '');
    const revision: RevisionScan = {
      node,
      element: node.name,
      kind: holdsRuns ? (node.name === 'w:ins' ? 'ins' : 'del') : 'other',
      id: attrs.get('w:id') ?? '',
      author: attrs.get('w:author') ?? '',
      date: attrs.get('w:date') ?? '',
      paragraph,
      text: TRACKED_WRAPPERS[node.name] ? inlineText(xml, node) : '',
    };
    revisionByNode.set(node, revision);
    scan.revisions.push(revision);
    paragraph?.revisions.push(revision);
    return revision;
  };

  const scanParagraph = (node: XmlNode, insideSdt: boolean): ParagraphScan => {
    const index = scan.paragraphs.length;
    const paraId = attribute(xml, node, 'w14:paraId');
    const paragraph: ParagraphScan = {
      node,
      index,
      paraId: paraId ?? `pos-${index + 1}`,
      paraIdSource: paraId ? 'w14' : 'positional',
      pPr: undefined,
      runs: [],
      objectOffsets: [],
      baseText: '',
      unsupportedReason: insideSdt ? 'content-control' : undefined,
      revisions: [],
      commentIds: [],
    };
    scan.paragraphs.push(paragraph);
    paragraphByNode.set(node, paragraph);
    const refuse = (reason: UnsupportedReason) => {
      paragraph.unsupportedReason ??= reason;
    };
    const noteComment = (id: string) => {
      if (!paragraph.commentIds.includes(id)) paragraph.commentIds.push(id);
    };

    const scanRun = (
      runNode: XmlNode,
      state: RunState,
      revision: RevisionScan | undefined,
      wrapper: XmlNode | undefined,
    ) => {
      const pieces: PieceScan[] = [];
      const offset = paragraph.baseText.length;
      let text = '';
      let rPr: XmlNode | undefined;
      let trackedFormatting = false;
      const references: PieceScan[] = [];
      for (const piece of elements(runNode)) {
        if (piece.name === 'w:rPr') {
          rPr = piece;
          trackedFormatting = [...descendants(piece)].some((candidate) => TRACKED_ELEMENTS.has(candidate.name));
          continue;
        }
        if (FIELD_PIECES.has(piece.name)) refuse('field');
        const kind = PIECE_KINDS[piece.name] ?? 'object';
        const pieceText = kind === 'text' ? textContent(xml, piece) : kind === 'char' ? PIECE_CHARS[piece.name] : '';
        const scanned = { node: piece, kind, text: pieceText };
        pieces.push(scanned);
        if (kind === 'object' && state !== 'del') paragraph.objectOffsets.push(offset + text.length);
        if (piece.name === 'w:commentReference') references.push(scanned);
        text += pieceText;
      }
      const run: RunScan = {
        node: runNode,
        rPr,
        pieces,
        state,
        revision,
        wrapper,
        trackedFormatting,
        commentIds: [...openComments.keys()],
        offset,
        length: state === 'del' ? 0 : text.length,
        text,
      };
      paragraph.runs.push(run);
      if (state !== 'del') paragraph.baseText += text;
      for (const piece of references) {
        const id = attribute(xml, piece.node, 'w:id') ?? '';
        commentRange(id).reference = { run, piece };
        noteComment(id);
      }
      if (text.length > 0) {
        for (const range of openComments.values()) {
          if (revision && revision.kind !== 'other') range.revisions.add(revision);
          else range.coversPlainText = true;
        }
      }
    };

    const walk = (parent: XmlNode, state: RunState, revision: RevisionScan | undefined, wrapper: XmlNode | undefined) => {
      for (const element of elements(parent)) {
        const tracked = TRACKED_WRAPPERS[element.name];
        if (element.name === 'w:pPr' && parent === node) {
          paragraph.pPr = element;
          if (child(element, 'w:sectPr')) refuse('section-break');
        } else if (element.name === 'w:r') {
          scanRun(element, state, revision, wrapper);
        } else if (tracked) {
          const inner = registerRevision(element, paragraph);
          walk(element, state === 'del' ? 'del' : tracked, inner, wrapper ?? element);
        } else if (element.name === 'w:sdt') {
          refuse('content-control');
          const content = child(element, 'w:sdtContent');
          if (content) walk(content, state, revision, wrapper);
        } else if (element.name === 'w:fldSimple') {
          refuse('field');
          walk(element, state, revision, wrapper);
        } else if (INLINE_CONTAINERS.has(element.name)) {
          walk(element, state, revision, wrapper);
        } else if (element.name === 'w:commentRangeStart') {
          const range = commentRange(attribute(xml, element, 'w:id') ?? '');
          range.start = element;
          range.startParagraph = paragraph;
          openComments.set(range.id, range);
          noteComment(range.id);
        } else if (element.name === 'w:commentRangeEnd') {
          const range = commentRange(attribute(xml, element, 'w:id') ?? '');
          range.end = element;
          range.endParagraph = paragraph;
          openComments.delete(range.id);
        } else if (!INLINE_MARKERS.has(element.name) && state !== 'del') {
          paragraph.objectOffsets.push(paragraph.baseText.length);
        }
      }
    };
    walk(node, 'normal', undefined, undefined);
    return paragraph;
  };

  const scanBlocks = (container: XmlNode, insideSdt: boolean): BlockScan[] => {
    const blocks: BlockScan[] = [];
    for (const [element, inSdt] of structural(container, insideSdt)) {
      if (element.name === 'w:p') {
        blocks.push({ kind: 'paragraph', paragraph: scanParagraph(element, inSdt) });
      } else if (element.name === 'w:tbl') {
        const rows = [];
        for (const [row, rowInSdt] of structural(element, inSdt)) {
          if (row.name !== 'w:tr') continue;
          const cells = [];
          for (const [cell, cellInSdt] of structural(row, rowInSdt)) {
            if (cell.name === 'w:tc') cells.push({ node: cell, blocks: scanBlocks(cell, cellInSdt) });
          }
          rows.push({ cells });
        }
        blocks.push({ kind: 'table', rows });
      }
    }
    return blocks;
  };
  scan.blocks.push(...scanBlocks(body, false));

  // The tracked changes that are not around runs of a listed paragraph: a format, a row, a paragraph end, a text box.
  const collectRest = (node: XmlNode, paragraph: ParagraphScan | undefined) => {
    const here = paragraphByNode.get(node) ?? paragraph;
    if (TRACKED_ELEMENTS.has(node.name) && !revisionByNode.has(node)) registerRevision(node, here);
    for (const candidate of node.children) collectRest(candidate, here);
  };
  collectRest(root, undefined);
  scan.revisions.sort((a, b) => a.node.start - b.node.start);
  return scan;
}
