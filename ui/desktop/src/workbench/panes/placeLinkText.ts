import type { RedlineBlock, RedlineModel } from '@patbeam/craft';

/**
 * The text of an open document, for the place link. Each function is pure.
 *
 * A PDF page gives the text of its pdf.js items with the rule of the quote anchors
 * (`quoteAnchor.ts`): a space between two items, a line feed at a line end. After the white space
 * rule this is the text of the text layer, so a quote from here is found on the page.
 */

/** A text item of pdf.js (`page.getTextContent()`). */
export interface PdfTextItem {
  str: string;
  hasEOL?: boolean;
}

function isWhiteSpace(char: string): boolean {
  return /\s/u.test(char);
}

export function rawTextOfPdfItems(items: readonly PdfTextItem[]): string {
  const parts: string[] = [];
  let last = '';
  for (const { str, hasEOL } of items) {
    if (str.length > 0) {
      if (last !== '' && !isWhiteSpace(last) && !isWhiteSpace(str[0])) parts.push(' ');
      parts.push(str);
      last = str[str.length - 1];
    }
    if (hasEOL && last !== '' && last !== '\n') {
      parts.push('\n');
      last = '\n';
    }
  }
  return parts.join('');
}

function pushBlocks(blocks: readonly RedlineBlock[], lines: string[]): void {
  for (const block of blocks) {
    if (block.kind === 'table') {
      for (const row of block.rows) for (const cell of row.cells) pushBlocks(cell.blocks, lines);
      continue;
    }
    // The text as it reads with each pending change accepted: a deleted run is not text.
    const text = block.runs
      .filter((run) => run.state !== 'del')
      .map((run) => run.text)
      .join('');
    lines.push(block.list?.label ? `${block.list.label} ${text}` : text);
  }
}

/** One paragraph on each line. A paragraph of a list starts with its number, as Word shows it. */
export function textOfRedline(model: RedlineModel): string {
  const lines: string[] = [];
  pushBlocks(model.blocks, lines);
  return lines.join('\n');
}

/** The text of the read-only preview of a Word file, one block on each line. */
export function textOfDocxHtml(html: string): string {
  const body = new DOMParser().parseFromString(html, 'text/html').body;
  const blocks = body.querySelectorAll('p, li, h1, h2, h3, h4, h5, h6');
  if (blocks.length === 0) return body.textContent ?? '';
  return Array.from(blocks, (block) => block.textContent ?? '').join('\n');
}
