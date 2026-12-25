import { createHash } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { proposeDocxChanges, readDocxParagraphs } from '@patbeam/craft';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { parsePatbeamOpenLink } from './passage-links.js';
import { createPatBeamMcpServer } from './server.js';

const FIXTURE_PDF = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'fixtures', 'ep-sample.pdf');

interface Row {
  result: string;
  text: string;
  places?: { place: string; quote: string; link?: string }[];
  words_not_in_application?: string[];
  chosen_by_attorney?: { quote: string; link?: string }[];
  [key: string]: unknown;
}
interface Output {
  code?: string;
  rows: Row[];
  notice: string;
}

describe('check_basis', () => {
  let root: string;
  const { tools } = createPatBeamMcpServer({ env: {} });
  const tool = (name: string) => tools.find((candidate) => candidate.name === name)!;
  const check = async (file = 'Ansprüche.docx') => {
    const answer = await tool('check_basis').call({ root, file });
    return { isError: Boolean(answer.isError), output: JSON.parse((answer.content[0] as { text: string }).text) as Output };
  };
  const mark = async (document: string, sha256?: string) => {
    const bytes = await readFile(path.join(root, document));
    await mkdir(path.join(root, '.patbeam', 'basis'), { recursive: true });
    await writeFile(
      path.join(root, '.patbeam', 'basis', 'source.json'),
      JSON.stringify({ document, sha256: sha256 ?? createHash('sha256').update(bytes).digest('hex'), markedAt: '2026-12-22T08:00:00Z' })
    );
  };

  beforeEach(async () => {
    root = await mkdtemp(path.join(os.tmpdir(), 'patbeam-mcp-basis-'));
    await copyFile(FIXTURE_PDF, path.join(root, 'Anmeldung.pdf'));
    const claims = path.join(root, 'Ansprüche.docx');
    await tool('write_docx').call({
      file_path: claims,
      markdown: 'Vorrichtung nach einem der Ansprüche mit einer Klemme und einem Gehäuse.\n\nVerfahren zur Herstellung der Vorrichtung mit einem Schritt.',
    });
    const bytes = new Uint8Array(await readFile(claims));
    const [first, second] = readDocxParagraphs(bytes).filter((paragraph) => paragraph.baseText);
    const staged = proposeDocxChanges(
      bytes,
      [
        { paraId: first.paraId, baseTextHash: first.baseTextHash, operations: [{ kind: 'insert', newText: ', die Frist berechnet sich nach den Bestimmungen' }] },
        { paraId: second.paraId, baseTextHash: second.baseTextHash, operations: [{ kind: 'insert', newText: ', verklebte Quantenpunkte' }] },
      ],
      'Mara Keller'
    );
    if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
    await writeFile(claims, staged.docx);
  });
  afterEach(() => rm(root, { recursive: true, force: true }));

  it('is read-only and changes no file', async () => {
    await mark('Anmeldung.pdf');
    const before = await readFile(path.join(root, 'Ansprüche.docx'));
    expect(tool('check_basis').annotations?.readOnlyHint).toBe(true);
    expect((await check()).isError).toBe(false);
    expect(await readFile(path.join(root, 'Ansprüche.docx'))).toEqual(before);
    expect((await readdir(root)).sort()).toEqual(['.patbeam', 'Anmeldung.pdf', 'Ansprüche.docx']);
  });

  it('gives the place with a link that the workbench opens, and says that it is not a verdict', async () => {
    await mark('Anmeldung.pdf');
    const { output } = await check();
    const [found, missing] = output.rows;
    expect(found.result).toBe('same-words');
    const place = found.places![0];
    expect(place.quote).toContain('Frist berechnet sich nach den Bestimmungen');
    expect(parsePatbeamOpenLink(place.link!)).toMatchObject({ doc: 'Anmeldung.pdf', page: 1, quote: place.quote });
    expect(missing.result).toBe('not-found');
    expect(missing.words_not_in_application).toEqual(['verklebte', 'Quantenpunkte']);
    expect(output.notice).toContain('does not mean that the amendment is allowed');
  });

  it('shows the passage that the attorney chose', async () => {
    await mark('Anmeldung.pdf');
    const sha256 = createHash('sha256').update(await readFile(FIXTURE_PDF)).digest('hex');
    // The key is not in the output, so the test takes it from the check itself.
    const { checkBasis, buildRedlineModel } = await import('@patbeam/craft');
    const model = buildRedlineModel(await readFile(path.join(root, 'Ansprüche.docx')));
    const raw = checkBasis(model, { markedSha256: 'a', sha256: 'a', text: { kind: 'pdf', pages: [{ sheet: 1, text: 'Die Anmeldung.' }] } });
    if (!raw.ok) throw new Error(raw.reason);
    const row = raw.items.find((item) => item.text.includes('Quantenpunkte'));
    if (!row || row.result === 'deletion') throw new Error('no row');
    const choice = { document: 'Ansprüche.docx', key: row.key, sha256, sheet: 1, quote: 'Mitteilung gemäß Artikel 94 (3) EPÜ', chosenAt: '2026-12-22T08:00:00Z' };
    await writeFile(path.join(root, '.patbeam', 'basis', 'choice.json'), JSON.stringify(choice));
    const { output } = await check();
    expect(output.rows[1]).toMatchObject({ result: 'chosen', chosen_by_attorney: [{ quote: choice.quote }] });
    const more = [{ sheet: 1, quote: 'Frist berechnet sich' }];
    await writeFile(path.join(root, '.patbeam', 'basis', 'choice.json'), JSON.stringify({ ...choice, more }));
    expect((await check()).output.rows[1].chosen_by_attorney?.map(({ quote }) => quote)).toEqual([choice.quote, more[0].quote]);
    await writeFile(path.join(root, '.patbeam', 'basis', 'choice.json'), JSON.stringify({ ...choice, document: 'Andere.docx' }));
    expect((await check()).output.rows[1].result).toBe('not-found');
  });

  it('refuses when no file is marked, when the file changed and outside the matter', async () => {
    expect(await check()).toMatchObject({ isError: true, output: { code: 'no-source-marked' } });
    await mark('Anmeldung.pdf', '0'.repeat(64));
    expect(await check()).toMatchObject({ isError: true, output: { code: 'source-changed' } });
    await rm(path.join(root, 'Anmeldung.pdf'));
    expect(await check()).toMatchObject({ isError: true, output: { code: 'source-unreadable' } });
    expect((await check('../Ansprüche.docx')).isError).toBe(true);
  });
});
