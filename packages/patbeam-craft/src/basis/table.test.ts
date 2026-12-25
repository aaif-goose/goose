import { describe, expect, it } from 'vitest';
import { basisTable, basisTableDocx, readDocxParagraphs, readZip, readZipEntry, type BasisCheckResult, type BasisItem, type BasisPlace } from '../index.js';

const place = (paragraph: string, quote: string, fromOcr = false): BasisPlace => ({ paragraph, printedPage: 8, parts: [{ sheet: 9, quote }], fromOcr });
const row = { paraId: 'p', changeIds: ['1'], authors: ['Mara Keller'], key: 'k', range: { start: 0, end: 1 }, replaces: [], phrase: '', before: '', after: '' };

const ITEMS: BasisItem[] = [
  { ...row, claim: 1, result: 'same-words', text: 'made of <silicone> & more', before: 'pad (14) is ', after: ' elastomer', places: ['0034', '0035', '0036', '0037', '0038', '0039', '0040'].map((number) => ({ ...place(number, 'pad 14 is made'), alsoInSentence: [{ term: 'fibre layer', sign: '18' }] })) },
  { ...row, claim: 1, result: 'not-found', text: 'glued', replaces: ['clamped'], missingWords: ['glued'] },
  { ...row, claim: 2, result: 'different-context', text: 'circular', longest: { phrase: 'circular', places: [place('0022', 'circular')] } },
  { ...row, claim: 2, result: 'chosen', text: 'bonded', places: [place('0036', 'an adhesive layer', true), place('0012', 'bonded to the plate')] },
  { claim: 3, paraId: 'p', changeIds: ['9'], authors: ['Mara Keller'], text: 'by means of a spring (26)', result: 'deletion' },
];
const result = (changes: Partial<Extract<BasisCheckResult, { ok: true }>> = {}) => ({ ok: true as const, items: ITEMS, uncompared: [], unreadSheets: [], hasOcrText: false, language: 'en' as const, ...changes });

describe('the basis table', () => {
  it('gives a basis only for the same words and for a passage that the attorney chose', () => {
    const { rows } = basisTable(result());
    expect(rows.map(({ basis }) => basis?.map(({ quote }) => quote))).toEqual([['pad 14 is made'], undefined, undefined, ['an adhesive layer', 'bonded to the plate'], undefined]);
    expect(rows[3].basis?.map(({ place: name }) => name)).toEqual(['[0036], page 8', '[0012], page 8']);
    expect(rows[0].basis?.[0].place).toBe('[0034], page 8; [0035], page 8; [0036], page 8; [0037], page 8; [0038], page 8; and 2 more');
  });

  it('tells the attorney what is open', () => {
    const { notes } = basisTable(result({ unreadSheets: [12, 13], laterClaimsSheet: 7, uncompared: [{ paraId: 'p', changeIds: ['3'], authors: [], text: '(26)' }] as never }));
    expect(notes).toEqual([
      '3 rows have no basis yet.',
      '2 pages have no text and were not checked. In the PDF: 12, 13.',
      'The PDF also has claims from after the filing. They start on page 7 and are not a basis, so PatBeam did not use them.',
      'Some quotes come from OCR. Compare them with the page.',
      'Not compared, because they have no words: “(26)”.',
    ]);
    expect(basisTable(result({ items: [ITEMS[0]] })).notes).toEqual([]);
  });

  it('lists new claim numbers, and each text with no words one time', () => {
    const uncompared = ['(26)', ' (26)', '(10)'].map((text) => ({ paraId: 'p', changeIds: ['3'], text }));
    const renumbering = { claims: [{ from: 3, to: 2 }, { from: 9, to: 4 }], references: 2, changeIds: ['5'] };
    expect(basisTable(result({ items: [ITEMS[0]], uncompared, renumbering })).notes).toEqual([
      'Claims renumbered: 3 to 2, 9 to 4. 2 references follow the new numbers.',
      'Not compared, because they have no words: “(26)”, “(10)”.',
    ]);
  });

  it.each([
    ['en', '2 (deleted)', 'Claim deleted'],
    ['de', '2 (gestrichen)', 'Anspruch gestrichen'],
    ['fr', '2 (supprimée)', 'Revendication supprimée'],
  ] as const)('needs no basis for a claim that is deleted in full: %s', (language, claim, text) => {
    const deleted: BasisItem = { claim: 2, isClaimDeleted: true, paraId: 'p', changeIds: ['9'], authors: ['Mara Keller'], text: '2. The gripper with a spring.', result: 'deletion' };
    const table = basisTable(result({ items: [ITEMS[0], deleted], language }));
    expect(table.rows.map((row) => row.claim)).toEqual(['1', claim]);
    expect(table.notes).toEqual([]);
    const texts = readDocxParagraphs(basisTableDocx(table, { sourceName: 'a', claimsName: 'b' })).map((paragraph) => paragraph.baseText);
    expect(texts).toContain(text);
    expect(texts).not.toContain(table.words.basisToAdd);
  });

  it('writes each row to a Word file that opens again, with no hint of the check in it', () => {
    const file = basisTableDocx(basisTable(result()), { sourceName: 'A & B.pdf', claimsName: 'Claims.docx' });
    const texts = readDocxParagraphs(file).map((paragraph) => paragraph.baseText);
    expect(texts).toContain('Application as filed: A & B.pdf');
    expect(texts).toContain('pad (14) is made of <silicone> & more elastomer');
    expect(texts).toContain('Replaces: clamped');
    expect(texts).toContain('Deleted: by means of a spring (26)');
    expect(texts.filter((text) => text === 'Basis to be added')).toHaveLength(3);
    expect(texts.join('\n')).not.toContain('fibre layer');
  });

  it.each([
    ['de', ['Grundlage der Änderungen', 'Ursprünglich eingereichte Anmeldung: A.pdf', 'Anspruch', 'Änderung', 'Ersetzt: clamped', 'Gestrichen: by means of a spring (26)', 'Grundlage zu ergänzen', '„pad 14 is made“'], '[0034], Seite 8; [0035], Seite 8; [0036], Seite 8; [0037], Seite 8; [0038], Seite 8; und 2 weitere Stellen'],
    ['fr', ['Fondement des modifications', 'Demande telle que déposée\u00a0: A.pdf', 'Revendication', 'Modification', 'Remplace\u00a0: clamped', 'Supprimé\u00a0: by means of a spring (26)', 'Fondement à compléter', '«\u00a0pad 14 is made\u00a0»'], '[0034], page 8; [0035], page 8; [0036], page 8; [0037], page 8; [0038], page 8; et 2 autres passages'],
  ] as const)('is in the language of the application: %s', (language, words, place) => {
    const table = { ...basisTable(result({ language })), notes: [] };
    const texts = readDocxParagraphs(basisTableDocx(table, { sourceName: 'A.pdf', claimsName: 'Claims.docx' })).map((paragraph) => paragraph.baseText);
    expect(texts).toEqual(expect.arrayContaining([...words, place]));
    expect(texts.join('\n')).not.toMatch(/\b(?:Claim|Amendment|Basis|Deleted|Replaces|Application)\b/);
  });

  it('leaves out characters that Word refuses', () => {
    const item = { ...ITEMS[1], text: 'a\u0001b' } as BasisItem;
    const file = basisTableDocx(basisTable(result({ items: [item] })), { sourceName: 'a', claimsName: 'b' });
    const xml = new TextDecoder().decode(readZipEntry(readZip(file), 'word/document.xml'));
    expect(xml).toContain('a b');
    expect(xml).not.toContain('\u0001');
  });
});
