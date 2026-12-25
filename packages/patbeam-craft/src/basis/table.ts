import { encodeXmlPart } from '../ooxml/package.js';
import { escapeXmlText } from '../ooxml/xml.js';
import { writeZip } from '../ooxml/zip.js';
import { describePlaceIn, type BasisCheckResult, type BasisItem } from './check.js';
import type { BasisUncompared } from './additions.js';
import type { BasisPlace } from './source.js';
import { renumberingNote } from './renumbering.js';
import { basisWords, type BasisWords } from './words.js';

const MAX_PLACES = 5;

export interface BasisTableRow {
  claim?: string;
  /** The amended words between the words around them. A deletion has only `deleted`. */
  before: string;
  added: string;
  after: string;
  deleted: string[];
  /** The full claim is deleted, so the row needs no basis. */
  isClaimDeleted?: true;
  /**
   * One entry for the same words, with all their places. One entry for each passage that the
   * attorney chose. Absent when there is none: the attorney must add the basis.
   */
  basis?: { quote: string; place: string }[];
}

type CheckedBasis = Extract<BasisCheckResult, { ok: true }>;

export interface BasisTable {
  /** In the language of the application. The notes are for the attorney and stay in English. */
  words: BasisWords;
  rows: BasisTableRow[];
  /** What the attorney must look at before the table goes into a letter. */
  notes: string[];
}

function quoteOfPlace(place: BasisPlace): string {
  return place.parts.map((part) => part.reading ?? part.quote).join(' ');
}

function placesOf(item: BasisItem): BasisPlace[] {
  return item.result === 'same-words' || item.result === 'chosen' ? item.places : [];
}

function basisOf(item: BasisItem, words: BasisWords): BasisTableRow['basis'] {
  const places = placesOf(item);
  if (places.length === 0) return undefined;
  if (item.result === 'chosen') return places.map((place) => ({ quote: quoteOfPlace(place), place: describePlaceIn(words, place) }));
  const names = [...new Set(places.map((place) => describePlaceIn(words, place)))];
  const more = names.length - MAX_PLACES;
  return [{ quote: quoteOfPlace(places[0]), place: names.slice(0, MAX_PLACES).join('; ') + (more > 0 ? `; ${words.more(more)}` : '') }];
}

function tableRow(item: BasisItem, words: BasisWords): BasisTableRow {
  const isClaimDeleted = item.result === 'deletion' && item.isClaimDeleted;
  const claim = item.claim === undefined ? {} : { claim: isClaimDeleted ? words.deletedClaim(item.claim) : String(item.claim) };
  if (item.result === 'deletion') return { ...claim, before: '', added: '', after: '', deleted: [item.text], ...(isClaimDeleted ? { isClaimDeleted } : {}) };
  const basis = basisOf(item, words);
  return {
    ...claim,
    before: item.before,
    added: item.text,
    after: item.after,
    deleted: item.replaces,
    ...(basis ? { basis } : {}),
  };
}

function count(number: number, one: string, many: string): string {
  return number === 1 ? `1 ${one}` : `${number} ${many}`;
}

export function laterClaimsNote(sheet: number): string {
  return `The PDF also has claims from after the filing. They start on page ${sheet} and are not a basis, so PatBeam did not use them.`;
}

export function coverPageNote(sheet: number): string {
  return `Page ${sheet} is the cover page of the publication. Its abstract is not a basis (Article 85 EPC), so PatBeam did not use this page.`;
}

/** Each text one time: a reference sign can be in most of the claims. */
export function uncomparedTexts(uncompared: readonly BasisUncompared[]): string[] {
  return [...new Set(uncompared.map(({ text }) => text.trim()))];
}

/** The rows of the table for the reply letter. Each addition and each deletion has a row, but not a change of a claim number. */
export function basisTable(result: CheckedBasis): BasisTable {
  const words = basisWords(result.language);
  const rows = result.items.map((item) => tableRow(item, words));
  const open = rows.filter((row) => !row.basis && !row.isClaimDeleted).length;
  const { unreadSheets, laterClaimsSheet, uncompared, renumbering } = result;
  const notes = [
    ...(open > 0 ? [`${count(open, 'row has', 'rows have')} no basis yet.`] : []),
    ...(renumbering ? [renumberingNote(renumbering)] : []),
    ...(unreadSheets.length > 0
      ? [`${count(unreadSheets.length, 'page has', 'pages have')} no text and ${unreadSheets.length === 1 ? 'was' : 'were'} not checked. In the PDF: ${unreadSheets.join(', ')}.`]
      : []),
    ...(laterClaimsSheet === undefined ? [] : [laterClaimsNote(laterClaimsSheet)]),
    ...(result.items.some((item) => placesOf(item).some((place) => place.fromOcr)) ? ['Some quotes come from OCR. Compare them with the page.'] : []),
    ...(uncompared.length > 0 ? [`Not compared, because they have no words: ${uncomparedTexts(uncompared).map((text) => `“${text}”`).join(', ')}.`] : []),
  ];
  return { words, rows, notes };
}

type RunStyle = 'bold' | 'underline' | 'strike' | 'grey';

const RUN_STYLE: Record<RunStyle, string> = {
  bold: '<w:b/>',
  underline: '<w:u w:val="single"/>',
  strike: '<w:strike/>',
  grey: '<w:color w:val="595959"/>',
};

function run(text: string, style?: RunStyle): string {
  // XML 1.0 has no form for these characters, and Word refuses a file that has one.
  const safe = text.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\ufffe\uffff]/g, ' ');
  return `<w:r>${style ? `<w:rPr>${RUN_STYLE[style]}</w:rPr>` : ''}<w:t xml:space="preserve">${escapeXmlText(safe)}</w:t></w:r>`;
}

function paragraph(...runs: string[]): string {
  return `<w:p>${runs.join('')}</w:p>`;
}

/** The first column holds "Revendication" in bold on one line. */
const COLUMN_WIDTHS = [1700, 3663, 3663];

function tableRowXml(cells: string[], isHeader = false): string {
  const properties = `<w:trPr><w:cantSplit/>${isHeader ? '<w:tblHeader/>' : ''}</w:trPr>`;
  return `<w:tr>${properties}${cells.map((content, index) => `<w:tc><w:tcPr><w:tcW w:w="${COLUMN_WIDTHS[index]}" w:type="dxa"/></w:tcPr>${content}</w:tc>`).join('')}</w:tr>`;
}

function amendmentXml({ before, added, after, deleted }: BasisTableRow, words: BasisWords): string {
  if (!added) return paragraph(run(`${words.deleted} `), run(deleted.join(' … '), 'strike'));
  const runs = [...(before ? [run(before)] : []), run(added, 'underline'), ...(after ? [run(after)] : [])];
  return paragraph(...runs) + (deleted.length > 0 ? paragraph(run(`${words.replaces} `), run(deleted.join(' … '), 'strike')) : '');
}

const MAIN = 'http://schemas.openxmlformats.org/wordprocessingml/2006/main';
const XML = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n';

/** A new Word file with the table. `sourceName` is the file that is marked as filed. */
export function basisTableDocx({ words, rows, notes }: BasisTable, names: { sourceName: string; claimsName: string }): Uint8Array {
  const border = ['top', 'left', 'bottom', 'right', 'insideH', 'insideV'].map((side) => `<w:${side} w:val="single" w:sz="4" w:space="0" w:color="808080"/>`).join('');
  const table = [
    '<w:tbl><w:tblPr>',
    `<w:tblW w:w="${COLUMN_WIDTHS.reduce((sum, width) => sum + width, 0)}" w:type="dxa"/><w:tblBorders>${border}</w:tblBorders><w:tblLayout w:type="fixed"/>`,
    '<w:tblCellMar><w:top w:w="60" w:type="dxa"/><w:left w:w="100" w:type="dxa"/><w:bottom w:w="60" w:type="dxa"/><w:right w:w="100" w:type="dxa"/></w:tblCellMar></w:tblPr>',
    `<w:tblGrid>${COLUMN_WIDTHS.map((width) => `<w:gridCol w:w="${width}"/>`).join('')}</w:tblGrid>`,
    tableRowXml([words.claim, words.amendment, words.basis].map((title) => paragraph(run(title, 'bold'))), true),
    ...rows.map((row) =>
      tableRowXml([
        paragraph(run(row.claim ?? '–')),
        amendmentXml(row, words),
        row.basis ? row.basis.map(({ quote, place }) => paragraph(run(words.quote(quote))) + paragraph(run(place, 'grey'))).join('') : row.isClaimDeleted ? paragraph(run(words.claimDeleted)) : paragraph(run(words.basisToAdd, 'bold')),
      ]),
    ),
    '</w:tbl>',
  ].join('');
  const body = [
    paragraph(run(words.title, 'bold')),
    paragraph(run(`${words.claims} ${names.claimsName}`)),
    paragraph(run(`${words.application} ${names.sourceName}`)),
    table,
    paragraph(),
    ...(notes.length > 0 ? [paragraph(run('Check before you file, then delete these lines:', 'bold')), ...notes.map((note) => paragraph(run(note)))] : []),
  ].join('');
  const parts: [string, string][] = [
    [
      '[Content_Types].xml',
      '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>',
    ],
    [
      '_rels/.rels',
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>',
    ],
    [
      'word/_rels/document.xml.rels',
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>',
    ],
    [
      'word/styles.xml',
      `<w:styles xmlns:w="${MAIN}"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:cs="Arial" w:eastAsia="Arial"/><w:sz w:val="20"/><w:szCs w:val="20"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="80" w:line="264" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>`,
    ],
    [
      'word/document.xml',
      `<w:document xmlns:w="${MAIN}"><w:body>${body}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr></w:body></w:document>`,
    ],
  ];
  return writeZip({ entries: [], comment: new Uint8Array(0) }, new Map(parts.map(([name, xml]) => [name, encodeXmlPart(XML + xml)])));
}
