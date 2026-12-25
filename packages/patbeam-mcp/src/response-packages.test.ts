import { copyFile, mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { EXAMPLE_OFFER } from '../../patbeam-craft/src/response/fixture.js';
import { findPassageInPdf } from './pdf-passages.js';
import { createPatBeamMcpServer } from './server.js';

const FIXTURE_PDF = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '../fixtures/ep-sample.pdf'
);
const QUOTE = 'Artikel 94';

let root: string;
let link: string;
let page: number;

beforeAll(async () => {
  root = await mkdtemp(path.join(os.tmpdir(), 'patbeam-packages-test-'));
  await copyFile(FIXTURE_PDF, path.join(root, 'filed.pdf'));
  const passage = await findPassageInPdf({ root, file: 'filed.pdf', quote: QUOTE });
  if (!passage.found) throw new Error('The fixture does not have the quote.');
  ({ link, page } = passage);
});

afterAll(() => rm(root, { recursive: true, force: true }));

function offerWithBasis(basis: { quote: string; place: string; link?: string }[]) {
  const offer = structuredClone(EXAMPLE_OFFER);
  offer.packages[1].choices![0].options[0].basis = basis;
  return offer;
}

async function call(offer: unknown) {
  const { tools } = createPatBeamMcpServer({ env: { PATBEAM_MATTER_ROOT: root } });
  const tool = tools.find(({ name }) => name === 'offer_response_packages')!;
  const result = await tool.call(offer as Record<string, unknown>);
  const text = result.content[0].type === 'text' ? result.content[0].text : '{}';
  return { isError: result.isError === true, ...JSON.parse(text) };
}

describe('offer_response_packages', () => {
  it('accepts packages whose linked basis is in the PDF, and names the options without basis', async () => {
    const result = await call(offerWithBasis([{ quote: QUOTE, place: 'page 1', link }]));
    expect(result.isError).toBe(false);
    expect(result.offered).toHaveLength(3);
    expect(result.recommended).toBe('B');
    expect(result.options_without_basis).toEqual([
      'Package B, option “The coating thickness of para. [0031]”',
    ]);
    expect(result.next).toContain('stop');
  });

  it('refuses a linked quote that the PDF does not have, but accepts it without the link', async () => {
    const quote = 'a ceramic coating that nobody described';
    const refused = await call(offerWithBasis([{ quote, place: 'page 1', link }]));
    expect(refused.isError).toBe(true);
    expect(refused.error).toContain(`“${quote}” is not in filed.pdf`);
    expect((await call(offerWithBasis([{ quote, place: 'page 1' }]))).isError).toBe(false);
  });

  it('refuses a link to the wrong page', async () => {
    const wrong = link.replace(`page=${page}`, `page=${page + 1}`);
    const result = await call(offerWithBasis([{ quote: QUOTE, place: 'page 1', link: wrong }]));
    expect(result.error).toContain(`is on page ${page} of filed.pdf`);
  });

  it('says which package leaves an objection out', async () => {
    const offer = offerWithBasis([]);
    offer.packages[2].answers.pop();
    const result = await call(offer);
    expect(result.isError).toBe(true);
    expect(result.error).toContain('Package C does not answer objection O3.');
  });

  it('publishes a closed JSON schema with the required parts', () => {
    const { tools } = createPatBeamMcpServer({ env: {} });
    const schema = tools.find(({ name }) => name === 'offer_response_packages')!.inputSchema;
    expect(schema.type).toBe('object');
    expect(schema.required).toEqual([
      'office_action',
      'objections',
      'packages',
      'recommendation',
    ]);
  });
});
