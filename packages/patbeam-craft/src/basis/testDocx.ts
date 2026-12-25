import { strToU8, zipSync } from 'fflate';

const escapeXml = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');

/** A Word file from marked text: `{+added+}`, `{-deleted-}`, `^superscript^`. One line is one paragraph. */
export function docx(marked: string): Uint8Array {
  let id = 100;
  const run = (text: string, tag: 't' | 'delText') =>
    text
      .split('^')
      .map((part, index) => part && `<w:r>${index % 2 ? '<w:rPr><w:vertAlign w:val="superscript"/></w:rPr>' : ''}<w:${tag} xml:space="preserve">${escapeXml(part)}</w:${tag}></w:r>`)
      .join('');
  const paragraphs = marked.split('\n').map((line) => {
    const runs = line.split(/(\{\+.*?\+\}|\{-.*?-\})/).map((part) => {
      const attributes = `w:id="${id}" w:author="Mara Keller" w:date="2026-12-21T09:00:00Z"`;
      if (part.startsWith('{+')) return (id += 1) && `<w:ins ${attributes}>${run(part.slice(2, -2), 't')}</w:ins>`;
      if (part.startsWith('{-')) return (id += 1) && `<w:del ${attributes}>${run(part.slice(2, -2), 'delText')}</w:del>`;
      return run(part, 't');
    });
    return `<w:p>${runs.join('')}</w:p>`;
  });
  const xml = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>';
  return zipSync({
    '[Content_Types].xml': strToU8(
      `${xml}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`,
    ),
    '_rels/.rels': strToU8(
      `${xml}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>`,
    ),
    'word/document.xml': strToU8(
      `${xml}<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>${paragraphs.join('')}</w:body></w:document>`,
    ),
  });
}
