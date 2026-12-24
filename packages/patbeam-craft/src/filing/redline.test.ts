import { strToU8, zipSync } from 'fflate';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  acceptDocxChanges,
  buildFilingPair,
  buildRedlineModel,
  checkBasis,
  proposeDocxChanges,
  readDocxParagraphs,
  redlineBetween,
  rejectDocxChanges,
  type RedlineBlock,
  type RedlineModel,
} from '../index.js';

const FIXTURES = ['claims.docx', 'claims-with-comments.docx'].map((name) => new Uint8Array(readFileSync(new URL(`../../fixtures/${name}`, import.meta.url))));

/** One item is one paragraph. An array is a table with one row. */
function docx(...body: (string | string[])[]): Uint8Array {
  const paragraph = (text: string) => `<w:p><w:r><w:t xml:space="preserve">${text}</w:t></w:r></w:p>`;
  const xml = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>';
  const blocks = body.map((block) => (typeof block === 'string' ? paragraph(block) : `<w:tbl><w:tr>${block.map((cell) => `<w:tc>${paragraph(cell)}</w:tc>`).join('')}</w:tr></w:tbl>`));
  return zipSync({
    '[Content_Types].xml': strToU8(
      `${xml}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`,
    ),
    '_rels/.rels': strToU8(
      `${xml}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>`,
    ),
    'word/document.xml': strToU8(`${xml}<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>${blocks.join('')}</w:body></w:document>`),
  });
}

/** The paragraphs with text, without the runs of one state. */
function textWithout(model: RedlineModel, state: 'ins' | 'del'): string[] {
  const walk = (blocks: readonly RedlineBlock[]): string[] =>
    blocks.flatMap((block) =>
      block.kind === 'table'
        ? block.rows.flatMap((row) => row.cells.flatMap((cell) => walk(cell.blocks)))
        : [block.runs.filter((run) => run.state !== state).map((run) => run.text).join('')],
    );
  return walk(model.blocks).filter((text) => text.trim());
}

/** `{+added+}` and `{-deleted-}` for each paragraph. */
function marked(model: RedlineModel): string[] {
  return model.blocks.map((block) =>
    block.kind === 'table'
      ? 'table'
      : block.runs.map((run) => (run.state === 'ins' ? `{+${run.text}+}` : run.state === 'del' ? `{-${run.text}-}` : run.text)).join(''),
  );
}

const textsOf = (file: Uint8Array) => readDocxParagraphs(file).map((paragraph) => paragraph.baseText).filter((text) => text.trim());
const between = (earlier: Uint8Array, later: Uint8Array) => redlineBetween(earlier, later, { earlierChanges: 'accepted' }).model;

const CLAIMS = [
  '1. A gripper comprising a finger (12) and a pad (14).',
  '2. The gripper of claim 1, wherein the pad (14) is made of silicone.',
  '3. The gripper of claim 1, wherein the pad (14) is clamped.',
  '4. The gripper of claim 1, wherein the finger (12) ends in a flange.',
];

describe('redlineBetween', () => {
  it('gives back the full text of both versions, for many changed files', () => {
    let seed = 7;
    const random = (limit: number) => (seed = (seed * 48271) % 2147483647) % limit;
    const vocabulary = 'the pad of a gripper is made from soft silicone and has (14) ridges, wherein 5 mm'.split(' ');
    const sentence = () => Array.from({ length: 3 + random(9) }, () => vocabulary[random(vocabulary.length)]).join(' ');
    for (let round = 0; round < 120; round += 1) {
      const earlier: (string | string[])[] = Array.from({ length: 1 + random(7) }, () => (random(5) === 0 ? [sentence(), sentence()] : sentence()));
      const later = earlier.flatMap((block): (string | string[])[] => {
        const act = random(5);
        if (act === 0) return [];
        if (act === 1) return [sentence(), block];
        if (act === 2 && typeof block === 'string') return [block.replace(/ \S+/, ` ${sentence()}`)];
        return [block];
      });
      const [before, after] = [docx(...earlier), docx(...later, 'End.')];
      const model = between(before, after);
      expect(textWithout(model, 'del')).toEqual(textsOf(after));
      expect(textWithout(model, 'ins').sort()).toEqual(textsOf(before).sort());
      const ids = model.changes.map((change) => change.id);
      expect(new Set(ids).size).toBe(ids.length);
    }
  });

  it('shows a deleted claim as deleted, not as a change of each claim after it', () => {
    const [first, , clamped, flange] = CLAIMS;
    const later = [first, clamped.replace('3.', '2.'), flange.replace('4.', '3.').replace('a flange', 'a circular flange')];
    expect(marked(between(docx(...CLAIMS), docx(...later)))).toEqual([
      first,
      `{-${CLAIMS[1]}-}`,
      '{-3-}{+2+}. The gripper of claim 1, wherein the pad (14) is clamped.',
      '{-4-}{+3+}. The gripper of claim 1, wherein the finger (12) ends in a{+ circular+} flange.',
    ]);
  });

  it('gives the marked-up copy of a filing pair the same match', () => {
    const [first, , clamped, flange] = CLAIMS;
    const later = [first, clamped.replace('3.', '2.'), flange.replace('4.', '3.')];
    const pair = buildFilingPair(docx(...CLAIMS), docx(...later));
    if (!pair.ok) throw new Error(pair.message);
    const marks = readDocxParagraphs(pair.markedUpDocx).map(({ runs }) => runs.filter((run) => run.strike || run.underline).map((run) => (run.strike ? `-${run.text}` : `+${run.text}`)));
    expect(marks).toEqual([[], [`-${CLAIMS[1]}`], ['-3', '+2'], ['-4', '+3']]);
  });

  it('reads open tracked changes of the earlier version as the caller says', () => {
    for (const original of FIXTURES) {
      const clean = acceptDocxChanges(original, 'all');
      if (!clean.ok) throw new Error('fixture');
      const target = readDocxParagraphs(clean.docx).find(({ baseText }) => baseText.includes('sensor'));
      if (!target) throw new Error('fixture');
      const staged = proposeDocxChanges(
        clean.docx,
        [{ paraId: target.paraId, baseTextHash: target.baseTextHash, operations: [{ kind: 'insert', targetText: 'sensor', newText: ' module' }] }],
        'Mara Keller',
        '2026-12-24T09:00:00Z',
      );
      if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
      const accepted = acceptDocxChanges(staged.docx, 'all');
      const rejected = rejectDocxChanges(staged.docx, 'all');
      if (!accepted.ok || !rejected.ok) throw new Error('fixture');

      const open = redlineBetween(staged.docx, accepted.docx, { earlierChanges: 'rejected' });
      expect(open.hasEarlierChanges).toBe(true);
      expect(open.model.changes.map(({ kind, insertedText }) => [kind, insertedText.trim()])).toEqual([['insert', 'module']]);
      expect(redlineBetween(staged.docx, accepted.docx, { earlierChanges: 'accepted' }).model.changes).toEqual([]);
      expect(redlineBetween(rejected.docx, accepted.docx, { earlierChanges: 'rejected' }).hasEarlierChanges).toBe(false);
    }
  });

  it('gives the basis check the same rows as tracked changes', () => {
    const later = [`${CLAIMS[0].slice(0, -1)} that is clamped in a recess.`, ...CLAIMS.slice(1)];
    const text = { kind: 'pdf' as const, pages: [{ sheet: 1, text: '[0001] A gripper comprising a finger 12 and a pad 14 that is clamped in a recess.' }] };
    const source = { markedSha256: 'a', sha256: 'a', text };
    const result = checkBasis(between(docx(...CLAIMS), docx(...later)), source);
    if (!result.ok) throw new Error(result.reason);
    expect(result.items.map((item) => [item.result, item.claim, item.text])).toEqual([['same-words', 1, 'that is clamped in a recess']]);
    expect(checkBasis(between(docx(...CLAIMS), docx(...CLAIMS)), source)).toEqual({ ok: false, reason: 'no-tracked-changes' });
  });

  it('changes nothing in a file with no difference', () => {
    for (const original of FIXTURES) {
      const clean = acceptDocxChanges(original, 'all');
      if (!clean.ok) throw new Error('fixture');
      expect(between(clean.docx, clean.docx)).toEqual(buildRedlineModel(clean.docx));
    }
  });
});
