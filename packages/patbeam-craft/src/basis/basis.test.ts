import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  basisSourceFromDocx,
  buildRedlineModel,
  checkBasis,
  createWordFinder,
  describeBasisPlace,
  type BasisCheckResult,
  type BasisChoice,
  type BasisItem,
  type BasisSourcePage,
  type BasisSourceText,
} from '../index.js';
import { docx } from './testDocx.js';

const pdf = (...pages: (string | Partial<BasisSourcePage>)[]): BasisSourceText => ({
  kind: 'pdf',
  pages: pages.map((page, index) => ({ sheet: index + 1, text: '', ...(typeof page === 'string' ? { text: page } : page) })),
});

const check = (claims: string, text: BasisSourceText | string) =>
  checkBasis(buildRedlineModel(docx(claims)), { markedSha256: 'a', sha256: 'a', text: typeof text === 'string' ? pdf(text) : text });

function itemsOf(result: BasisCheckResult): BasisItem[] {
  if (!result.ok) throw new Error(result.reason);
  return result.items;
}

const results = (claims: string, text: BasisSourceText | string) => itemsOf(check(claims, text)).map((item) => item.result);

function sameWords(item: BasisItem) {
  if (item.result !== 'same-words') throw new Error(`${item.result}: ${JSON.stringify(item)}`);
  return item;
}

const GRIPPER = [
  '[0021] The finger 12 has a recess 22 that holds the compliant pad 14. The pad 14 is',
  'clamped in the recess 22 by means of a spring 26.',
  '[0022] The finger 12 ends in a circular flange 24, with which it is attached to the drive.',
  '7',
];
const GRIPPER_2 = [
  '[0023] In one embodiment, the compliant pad 14 is made of a sili-',
  'cone elastomer. The pad 14 then adapts to the shape of the object.',
  '[0024] Preferably, the silicone elastomer has a Shore A hardness of 20 to 40 and is reinforced by a fibre layer 18, which prevents tearing.',
  '8',
];
const APPLICATION = pdf({ sheet: 9, text: GRIPPER.join('\n') }, { sheet: 10, text: GRIPPER_2.join('\n') });
const CLAIMS = [
  '1. A gripper (10) comprising a finger (12) with a {+circular +}recess (22), and a compliant pad (14) that is {-clamped-}{+glued+} in the recess (22){- by means of a spring (26)-}{+, wherein the compliant pad (14) is made of a silicone elastomer+}.',
  '2. The gripper (10) according to claim 1, {+wherein the silicone elastomer has a Shore A hardness of 20 to 40+}.',
].join('\n');

describe('basis check: the example of the ticket', () => {
  it('gives each result with its claim and place', () => {
    const items = itemsOf(check(CLAIMS, APPLICATION));
    expect(items.map((item) => [item.claim, item.text, item.result])).toEqual([
      [1, 'circular', 'different-context'],
      [1, 'glued', 'not-found'],
      [1, 'by means of a spring (26)', 'deletion'],
      [1, 'compliant pad (14) is made of a silicone elastomer', 'same-words'],
      [2, 'silicone elastomer has a Shore A hardness of 20 to 40', 'same-words'],
    ]);
    expect(items[1]).toMatchObject({ replaces: ['clamped'] });
    expect(sameWords(items[3]).places.map(describeBasisPlace)).toEqual(['[0023], page 8']);
    // "Reinforced by a fibre layer" is in the sentence and not in claim 2 or claim 1.
    expect(sameWords(items[4]).places[0].alsoInSentence).toEqual([{ term: 'fibre layer', sign: '18' }]);
  });

  it('gives the longest part of the phrase for a different context', () => {
    const [item] = itemsOf(check(CLAIMS, APPLICATION));
    expect(item).toMatchObject({ longest: { phrase: 'circular', places: [{ paragraph: '0022', printedPage: 7 }] } });
  });

  it('gives the place of each word when the addition is not there as a phrase', () => {
    const [item] = itemsOf(check('1. A gripper with {+an elastomer spring+}.', APPLICATION));
    expect(item).toMatchObject({ result: 'different-context', parts: [{ text: 'spring' }, { text: 'elastomer' }] });
  });

  it('gives the longest parts of a long addition, then the words that are in no part', () => {
    const source = pdf('The coating layer is formed on a surface of the body facing a metal electrode. It has a hardness of 20 to 40. It goes with the arm for a motor.');
    const [item] = itemsOf(check('1. A gripper, wherein {+a coating layer (33) is formed on a surface of the body (31) for facing a metal electrode with a hardness of 20 to 40+}.', source));
    if (item.result !== 'different-context') throw new Error(item.result);
    expect(item.longest).toBeUndefined();
    expect(item.parts?.map(({ text }) => text)).toEqual(['coating layer (33) is formed on a surface of the body', 'hardness of 20 to 40', 'facing a metal electrode', 'for', 'with']);
  });
});

describe('basis check: parts of an addition', () => {
  it('gives a part one time when the addition has it two times', () => {
    const [item] = itemsOf(check('1. A gripper, wherein {+the other pads are placed below and the other pads are placed above+}.', 'The other pads are placed here. Below and above it is the arm.'));
    expect(item).toMatchObject({ result: 'different-context', parts: [{ text: 'other pads are placed' }, { text: 'below' }, { text: 'and' }, { text: 'above' }] });
  });
});

describe('basis check: deleted claims', () => {
  it('gives a deleted claim its own number, and not the number of the claim before it', () => {
    const claims = ['1. A gripper with {+a pad+}.', '{-2. The gripper of claim 1 with a spring,-}', '{-wherein the spring is long.-}', '{-3-}{+2+}. The gripper of claim 1 with {-an arm-}.'].join('\n');
    const items = itemsOf(check(claims, 'The gripper has a pad.')).flatMap((item) => (item.result === 'deletion' ? [item] : []));
    expect(items.map(({ claim, isClaimDeleted, text }) => [claim, isClaimDeleted ?? false, text])).toEqual([
      [2, true, '2. The gripper of claim 1 with a spring,'],
      [2, true, 'wherein the spring is long.'],
      [2, false, 'an arm'],
    ]);
  });

  it('keeps the number of the claim for a deleted paragraph inside it', () => {
    const [item] = itemsOf(check('1. A gripper with a pad,\n{-and with a spring,-}\nand with an arm.', 'The gripper has a pad.'));
    expect(item).toMatchObject({ claim: 1, result: 'deletion' });
    expect(item).not.toHaveProperty('isClaimDeleted');
  });

  it('does not call a claim deleted when its rest goes to the claim before it', () => {
    const [item] = itemsOf(check('1. A gripper with a pad,\n{-2. The gripper of claim 1, wherein-}\nthe pad is soft.\n3. A finger.', 'The gripper has a pad.'));
    expect(item).toMatchObject({ claim: 1, result: 'deletion', text: '2. The gripper of claim 1, wherein' });
    expect(item).not.toHaveProperty('isClaimDeleted');
  });
});

describe('basis check: renumbered claims', () => {
  const run = (...lines: string[]) => {
    const result = check(lines.join('\n'), 'The gripper has a pad.');
    if (!result.ok) throw new Error(result.reason);
    const { items, uncompared, renumbering } = result;
    return {
      rows: items.map((item) => (item.result === 'deletion' && item.isClaimDeleted ? `claim ${item.claim}` : item.text)),
      uncompared: uncompared.map(({ text }) => text),
      renumbering: renumbering && { claims: renumbering.claims.map(({ from, to }) => `${from}>${to}`), references: renumbering.references },
    };
  };
  const START = ['1. A gripper with a pad.', '{-2. The gripper of claim 1 with an arm.-}'];

  it('has no row for a new number and for a reference to the same claim', () => {
    expect(run(...START, '{-3-}{+2+}. The gripper of claim 1.', '{-4-}{+3+}. The gripper of claim {-3-}{+2+}.', '1{-0-}{+1+}. A finger.')).toEqual({
      rows: ['claim 2'],
      uncompared: [],
      renumbering: { claims: ['3>2', '4>3', '10>11'], references: 1 },
    });
  });

  it.each([
    ['another claim', '{-3-}{+1+}', ['3'], ['1']],
    ['a deleted claim', '{-2-}{+1+}', ['2'], ['1']],
    ['an added claim', '3{+ or 1+}', [], ['or 1']],
  ])('keeps a reference that now names %s', (_name, reference, rows, uncompared) => {
    const found = run(...START, '{-3-}{+2+}. The gripper of claim 1.', `{-4-}{+3+}. The gripper of claim ${reference}.`);
    expect(found.rows).toEqual(['claim 2', ...rows]);
    expect(found.uncompared).toEqual(uncompared);
    expect(found.renumbering?.references).toBe(0);
  });

  it('compares each claim of a range', () => {
    const claims = [...START, '{-3-}{+2+}. A finger.', '{-4-}{+3+}. A finger.', '{-5-}{+4+}. A finger.'];
    expect(run(...claims, '{-6-}{+5+}. The finger of claims {-3-}{+2+} to {-5-}{+4+}.').renumbering?.references).toBe(1);
    // Claim 2 of the old range is deleted, so the range is not the same.
    expect(run(...claims, '{-6-}{+5+}. The finger of claims 1 to {-5-}{+4+}.').rows).toEqual(['claim 2', '5']);
    expect(run(...claims, '{-6-}{+5+}. The finger of claims {-3-}{+2+} {-to-}{+and+} {-5-}{+4+}.').renumbering?.references).toBe(0);
  });

  it('works when the punctuation or the full number changes with it', () => {
    const { rows, renumbering } = run(...START, '{-3.-}{+2.+} A finger.', '{-4.-}{+3.+} The finger of claim {-3,-}{+2,+} with an arm.');
    expect([rows, renumbering]).toEqual([['claim 2'], { claims: ['3>2', '4>3'], references: 1 }]);
  });

  it('keeps other text that changes with the number', () => {
    expect(run(...START, '{-3. A finger-}{+2. A finger+} with a pad.').rows).toContain('3. A finger');
    expect(run(...START, '{-3-}{+2+}. The gripper {-of claim 1 and an arm-}.').rows).toEqual(['claim 2', 'of claim 1 and an arm']);
  });

  it.each([
    ['de', '{-3-}{+2+}. Greifer nach einem der Ansprüche {-3-}{+2+} bis {-4-}{+3+}, wobei das Kissen weich ist.', 'Der Greifer hat ein Kissen und eine Feder mit der Aussparung.'],
    ['fr', '{-3-}{+2+}. Pince selon la revendication {-3-}{+2+}, dans laquelle le doigt est en silicone.', 'La pince est courte et le doigt est en acier avec les vis.'],
  ])('knows the references in %s', (_language, claim, source) => {
    const result = check([`1. ${claim.slice(claim.indexOf('. ') + 2).replace(/\{.*?\}/g, '1')}`, claim, '{-4-}{+3+}. Pince, Greifer.'].join('\n'), source);
    expect(result).toMatchObject({ ok: true, items: [], uncompared: [], renumbering: { references: 1 } });
  });

  it('keeps the references when one new number is already accepted, because the old number is lost', () => {
    const claims = ['1. A gripper.', '{-2. An arm.-}', '{-3-}{+2+}. A finger.', '3. A pad.'];
    expect(run(...claims, '{-5-}{+4+}. The pad of claim {-4-}{+3+}.', '{-6-}{+5+}. The finger of claim {-3-}{+2+}.')).toMatchObject({
      rows: ['claim 2', '4', '3'],
      renumbering: { claims: ['3>2', '5>4', '6>5'], references: 0 },
    });
  });
});

describe('basis check: the cover page', () => {
  const COVER = pdf(
    ['(19)', '(11) EP 3 002 511 A1', '(12) EUROPEAN PATENT APPLICATION', '(43) Date of publication:', '30.03.2016', '(84) Designated Contracting States:', 'AL MA', '(30) Priority: 30.09.2014', '(54) GRIPPER DEVICE', '(57) A gripper has a pad and an electrode assembly', '(22) with an arm made of soft silicone and a spring (26).'].join('\n'),
  );

  it('does not take the codes of the fields for reference signs', () => {
    const [item] = itemsOf(check('1. A gripper, wherein {+an arm made of soft silicone+}.', COVER));
    // "(22)" starts a line of the abstract too, and there it is the sign of a part.
    expect(sameWords(item).places[0].alsoInSentence).toEqual([
      { term: 'electrode assembly', sign: '22' },
      { term: 'spring', sign: '26' },
    ]);
  });

  it('does not join the words of two fields', () => {
    expect(results('1. A gripper, wherein {+a patent application date of publication+}.', COVER)).toEqual(['different-context']);
  });
});

describe('basis check: the cover page of a publication', () => {
  const COVER = '(11) EP 1 234 567 A1\n(21) Application number: 15186929.4\n(22) Date of filing: 25.09.2015\n(54) GRIPPER\n(57) A gripper has a pad made of soft silicone.';
  const CLAIM = '1. A gripper, wherein {+the pad is made of soft silicone+}.';
  const FILED = 'The pad is made of soft silicone.';

  it('is not a basis, because the abstract is only technical information', () => {
    const claim = '1. A gripper {+has a pad made of soft silicone+}.';
    expect(check(claim, pdf(COVER, 'The gripper has an arm.'))).toMatchObject({ coverSheet: 1, unreadSheets: [], items: [{ result: 'not-found' }] });
  });

  it('is never the first place, and the other pages keep their numbers', () => {
    const [item] = itemsOf(check(CLAIM, pdf(`${COVER}\n${FILED}`, FILED)));
    expect(sameWords(item).places.map((place) => place.parts[0].sheet)).toEqual([2]);
  });

  it('cannot be chosen by hand', () => {
    const text = pdf(COVER, 'The gripper has an arm.');
    const [open] = itemsOf(check(CLAIM, text));
    if (open.result === 'deletion') throw new Error('no addition');
    const choice = { key: open.key, sha256: 'a', sheet: 1, quote: 'pad made of soft silicone' };
    expect(itemsOf(checkBasis(buildRedlineModel(docx(CLAIM)), { markedSha256: 'a', sha256: 'a', text }, [choice]))[0].result).not.toBe('chosen');
  });

  it('is only the first page, and only with the codes of a publication', () => {
    const signs = `The assembly\n(22) has a cap\n(24) and a pin\n(26) on a rod\n(28). ${FILED}`;
    expect(check(CLAIM, pdf(signs))).not.toHaveProperty('coverSheet');
    expect(results(CLAIM, pdf(signs))).toEqual(['same-words']);
    expect(results(CLAIM, pdf('Description', `${COVER}\n${FILED}`))).toEqual(['same-words']);
  });

  it('stays in a search for words, because an abstract can be prior art', () => {
    expect(createWordFinder(pdf(COVER, 'The gripper has an arm.')).find('a pad made of soft silicone')?.places).toHaveLength(1);
  });
});

describe('basis check: context', () => {
  // Must reject: a search for the added words only.
  it.each([
    ['another noun', '1. A finger with a {+circular +}recess.', 'The finger has a recess and a circular flange.'],
    ['another noun after two words', '1. A finger with a {+circular steel +}recess.', 'The finger with a circular steel flange has a recess.'],
    ['two words between commas', '1. A finger with a recess, {+circular steel,+} in the housing.', 'The finger has a circular steel flange.'],
    ['a short phrase between commas', '1. A finger with a recess, {+circular,+} in the housing.', 'The finger has a circular flange.'],
    ['a compound with a hyphen', '1. A pad that is made of {+silicone+}.', 'A pad that is made of silicone-free rubber.'],
    ['a prefix with a hyphen', '1. The finger has a {+circular recess+}.', 'The finger has a non-circular recess.'],
    ['the end of one sentence and the start of the next', '1. The finger holds {+the pad the spring+} is steel.', 'The finger holds the pad. The spring is steel.'],
  ])('is not "Same words" for %s', (_name, claims, source) => {
    const added = /\{\+(.*?),?\+\}/.exec(claims)?.[1] ?? '';
    expect(added.replace(/^the /, '').split(' ').every((word) => source.toLowerCase().includes(word)), 'a word search finds the addition').toBe(true);
    expect(results(claims, source)).not.toContain('same-words');
  });

  it('ends the phrase at claim language, which a description does not use', () => {
    const source = 'The pad is made of silicone. The gripper has a motor in the base.';
    for (const connector of ['wherein', 'characterized in that', 'characterised in that', 'whereby']) {
      expect(results(`1. A gripper with a pad, ${connector} {+the pad is made of silicone+}.`, source)).toEqual(['same-words']);
    }
    expect(results('1. A gripper.\n{+2. The gripper according to any one of claims 1 to 3, wherein the pad is made of silicone.+}', source)).toEqual(['different-context', 'same-words']);
  });

  it('separates the features of one long addition at a semicolon', () => {
    const items = itemsOf(check('1. A gripper{+; wherein the pad is made of silicone; and the gripper has a motor in the base+}.', 'The pad is made of silicone. The gripper has a motor in the base.'));
    expect(items.map((item) => [item.text, item.result])).toEqual([
      ['pad is made of silicone', 'same-words'],
      ['gripper has a motor in the base', 'same-words'],
    ]);
  });
});

describe('basis check: values', () => {
  it.each([
    ['a decimal number', 'a layer with a thickness of {+5 mm+}', 'a layer with a thickness of 1.5 mm'],
    ['the start of a range', 'a hardness of the pad {+of 20+}', 'a hardness of the pad of 20 to 40'],
    ['the end of a range', 'a layer with {+40 mm+}', 'a layer with 20-40 mm'],
    ['a negative number', 'cooled to {+5 °C+}', 'cooled to -5 °C'],
    ['the letter case of a unit', 'a pressure of {+5 MPa+} in the line', 'a pressure of 5 mPa in the line'],
    ['a power', 'a rate of {+10^2^ per second+}', 'a rate of 102 per second'],
    ['a power that is not in the claim', 'an area with {+10 m+}', 'an area with 10 m² of film'],
    ['a count that looks like a sign', 'a film {+comprising layers+}', 'a film comprising 5 layers of silicone'],
    ['a count after a verb', 'the film {+receives layers+}', 'the film receives 5 layers of silicone'],
    ['the number of a formula', 'a compound {+of the formula (1)+}', 'a compound of the formula (2)'],
    ['the number of a step', 'heat is applied {+in step (3)+}', 'heat is applied in step (4)'],
    ['a decimal sign', 'a layer with {+1.5 mm+}', 'a layer with 1,5 mm'],
  ])('is not "Same words" for %s', (_name, claims, source) => {
    expect(results(`1. A gripper, wherein ${claims}.`, `Now ${source}.`)).not.toContain('same-words');
  });

  it.each([
    ['a value with its unit', 'a layer with a thickness of {+1.5 mm+}', 'a layer with a thickness of 1.5mm'],
    ['a range', 'a hardness of {+20 – 40 Shore+}', 'a hardness of 20-40 Shore'],
    ['a power', 'an area of {+10^2^ m^2^+}', 'an area of 10² m²'],
  ])('is "Same words" for %s', (_name, claims, source) => {
    expect(results(`1. A gripper, wherein ${claims}.`, `Now ${source}.`)).toEqual(['same-words']);
  });
});

describe('basis check: what the comparison ignores', () => {
  it.each([
    ['letter case, white space and articles', 'Now A Compliant   Pad\nis fixed to an arm.'],
    ['line-end hyphens', 'Now the com-\npliant pad is fixed to the arm.'],
    ['soft hyphens', 'Now the com\u00adpliant pad is fixed to the arm.'],
    ['ligatures', 'Now the compliant pad is ﬁxed to the arm.'],
    ['reference signs', 'Now the compliant pad 14 is fixed to the arm 16. The pad 14, the arm 16.'],
    ['reference signs in parentheses', 'Now the compliant pad (14, 14a) is fixed to the arm (16).'],
  ])('%s', (_name, source) => {
    expect(results('1. A gripper, wherein the {+compliant pad (14) is fixed+} to the arm (16).', source)).toEqual(['same-words']);
  });

  it('reads "(11 a)" as the reference sign "(11a)"', () => {
    const claim = '1. Dissipateur, dans lequel {+la patte (11a) est formée sur la surface (S)+} du corps.';
    const text = (sign: string) => `Le dissipateur est décrit dans la figure. Une patte (${sign}) est formée sur la surface (S) du corps avec les fils.`;
    expect(results(claim, text('11 a'))).toEqual(['same-words']);
    expect(results(claim, text('11 a, 11 b'))).toEqual(['same-words']);
  });

  it.each(['5 m', '5 g', '5 s', '5 h', '5 l', '5 d', '5 A', '5 V', '5 C', '5 mm'])('does not read the measure "(%s)" as a reference sign', (measure) => {
    const source = `The beam is long. The beam has a certain length (${measure}) between the two walls.`;
    expect(results(`1. A frame, wherein {+the beam has a certain length (${measure.replace('5', '6')})+} between the two walls.`, source)).not.toEqual(['same-words']);
  });

  it('keeps a word that only looks like an article', () => {
    expect(results('1. A cream, wherein {+the cream holds vitamin A in water+}.', 'The cream holds vitamin in water.')).not.toContain('same-words');
  });

  it('uses no word stems and no synonyms', () => {
    expect(results('1. A gripper, wherein {+the pads are fixed to the arm+}.', 'The pad is attached to the arm.')).toEqual(['not-found']);
  });
});

describe('basis check: places', () => {
  /** The oracle is not the code under test: it looks for the quote in the page text itself. */
  const holds = (pageText: string, quote: string) => pageText.replace(/\u00ad/g, '').replace(/\s+/g, ' ').includes(quote);

  it('opens each place at the quoted words', () => {
    if (APPLICATION.kind !== 'pdf') throw new Error('pdf');
    const { pages } = APPLICATION;
    const places = itemsOf(check(CLAIMS, APPLICATION)).flatMap((item) => (item.result === 'same-words' ? item.places : []));
    expect(places.length).toBeGreaterThan(1);
    for (const part of places.flatMap((place) => place.parts)) {
      expect(holds(pages.find((page) => page.sheet === part.sheet)?.text ?? '', part.quote), part.quote).toBe(true);
    }
  });

  describe('the quote for a letter', () => {
    const readingOf = (claims: string, text: string) => {
      const [part] = sameWords(itemsOf(check(claims, text))[0]).places[0].parts;
      return { quote: part.quote, reading: part.reading };
    };

    it('joins a word that the line end divides, as the claim spells it', () => {
      expect(readingOf('1. A gripper, wherein {+the pad is made of silicone+}.', 'The pad is made of sili-\ncone.')).toEqual({ quote: 'pad is made of sili- cone', reading: 'pad is made of silicone' });
      expect(readingOf('1. A gripper, wherein {+the pad is self-adhesive+}.', 'The pad is self-\nadhesive.')).toEqual({ quote: 'pad is self- adhesive', reading: 'pad is self-adhesive' });
      expect(readingOf('1. A gripper, wherein {+the pad is long+}.', 'The pad is long.').reading).toBeUndefined();
    });

    it('has no line numbers of the margin', () => {
      const lines = Array.from({ length: 16 }, (_unused, index) => `word${index + 1} of the text`);
      lines[8] = 'the pad is made';
      lines[9] = 'of silicone';
      const text = lines.map((line, index) => ((index + 1) % 5 === 0 ? `${index + 1} ${line}` : line)).join('\n');
      expect(readingOf('1. A gripper, wherein {+the pad is made of silicone+}.', text)).toEqual({ quote: 'pad is made 10 of silicone', reading: 'pad is made of silicone' });
    });

    it('joins a word in a chosen passage only when the application shows its spelling', () => {
      const chosen = (text: string) => {
        const claims = '1. A gripper, wherein the pad is {+glued+}.';
        const [open] = itemsOf(check(claims, text));
        if (open.result === 'deletion') throw new Error('no addition');
        const choice = { key: open.key, sha256: 'a', sheet: 1, quote: 'an adhe- sive layer' };
        const [item] = itemsOf(checkBasis(buildRedlineModel(docx(claims)), { markedSha256: 'a', sha256: 'a', text: pdf(text) }, [choice]));
        if (item.result !== 'chosen') throw new Error(item.result);
        return item.places[0].parts[0].reading;
      };
      expect(chosen('The arm has an adhe-\nsive layer. The adhesive is long.')).toBe('an adhesive layer');
      expect(chosen('The arm has an adhe-\nsive layer.')).toBeUndefined();
    });
  });

  it('keeps the unchanged bracket after an addition', () => {
    const [item] = itemsOf(check('1. A gripper, wherein the pad is on {-an arm (T-}{+a surface (S+}).', 'The pad is on a surface (S).'));
    expect(item).toMatchObject({ result: 'same-words', text: 'surface (S', before: 'pad is on a ', after: ')', places: [{ parts: [{ quote: 'pad is on a surface (S)' }] }] });
  });

  it('extends a chosen passage to full words', () => {
    const claims = '1. A gripper, wherein the pad is {+glued+}.';
    const text = pdf('[0036] In place of the spring 26, an adhesive layer can hold the pad.');
    const [open] = itemsOf(check(claims, text));
    if (open.result === 'deletion') throw new Error('no addition');
    const choice = { key: open.key, sha256: 'a', sheet: 1, quote: 'n place of the spring 26, an adhes' };
    const [item] = itemsOf(checkBasis(buildRedlineModel(docx(claims)), { markedSha256: 'a', sha256: 'a', text }, [choice]));
    expect(item).toMatchObject({ result: 'chosen', places: [{ paragraph: '0036', parts: [{ quote: 'In place of the spring 26, an adhesive' }] }] });
  });

  it('gives the text around each place, so that equal words on one page are not mixed', () => {
    const text = 'The arm has a silicone elastomer. A second arm has a silicone elastomer too.';
    const [item] = itemsOf(check('1. A gripper with {+a silicone elastomer+}.', pdf(text)));
    if (item.result !== 'different-context') throw new Error(item.result);
    const parts = (item.longest?.places ?? []).flatMap((place) => place.parts);
    expect(parts).toHaveLength(2);
    expect(parts.map(({ prefix, quote, suffix }) => `${prefix}${quote}${suffix}`)).toEqual([text, text]);
    expect(parts[0].prefix).toBe('The arm has ');
  });

  it('finds a passage that goes on to the next page, past the page number and the running title', () => {
    const page = (text: string, number: number) => `WO 2021/000000 PCT/EP2020/000000\n${text}\n${number}`;
    const [item] = itemsOf(check('1. A gripper, wherein {+the pad is made of a silicone elastomer+}.', pdf(page('The motor turns.', 1), page('The pad is made of', 2), page('a silicone elastomer. The arm is long.', 3))));
    expect(sameWords(item).places).toMatchObject([{ printedPage: 2, parts: [{ sheet: 2, quote: 'pad is made of' }, { sheet: 3, quote: 'silicone elastomer' }] }]);
  });

  it('does not take the page of the file for the printed page', () => {
    const [item] = itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', pdf('Request for grant', 'The motor turns.\n1', 'The pad is made of silicone.\n2')));
    expect(describeBasisPlace(sameWords(item).places[0])).toBe('page 2');
    const [plain] = itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', pdf('The motor turns.', 'The pad is made of silicone.')));
    expect(describeBasisPlace(sameWords(plain).places[0])).toBe('sheet 2 of the PDF');
    // One number at the end of one page can be anything.
    const [single] = itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', pdf('The motor turns.', 'The pad is made of silicone.\n14')));
    expect(describeBasisPlace(sameWords(single).places[0])).toBe('sheet 2 of the PDF');
  });

  it('gives a line only between two printed line numbers', () => {
    const lines = Array.from({ length: 16 }, (_unused, index) => `word${index + 1} of the text`);
    lines[11] = 'the pad is made of silicone';
    const text = lines.map((line, index) => ((index + 1) % 5 === 0 ? `${index + 1} ${line}` : line)).join('\n');
    const place = (pageText: string) => sameWords(itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', pdf(`${pageText}\n1`, 'The end.\n2')))[0]).places[0];
    expect(describeBasisPlace(place(text))).toBe('page 1, line 12');
    // One line is missing from the text of the page: the count is wrong, so no line is given.
    expect(describeBasisPlace(place(text.replace('word13 of the text\n', '')))).toBe('page 1');
  });

  it('does not take a cited paragraph, a gap or the claims for the paragraph', () => {
    const paragraphOf = (text: string) => sameWords(itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', text))[0]).places[0].paragraph;
    expect(paragraphOf('[0001] The motor of D1, see\n[0042] of that document. The pad is made of silicone.\n[0002] The end.')).toBe('0001');
    expect(paragraphOf('[0001] The motor turns.\n[0002] The arm.\nThe pad is made of silicone.\n[0004] The end.\n[0005] The end.')).toBeUndefined();
    expect(paragraphOf('[0001] The motor turns.\n[0002] The arm.\nClaims\n1. A gripper, the pad is made of silicone.')).toBeUndefined();
  });
});

describe('basis check: the source', () => {
  it('reports pages with no text', () => {
    const result = check('1. A gripper with a {+glued +}pad.', pdf('The motor turns.\n1', '2', 'The pad is long.\n3'));
    expect(result).toMatchObject({ ok: true, unreadSheets: [2], items: [{ result: 'not-found', missingWords: ['glued'] }] });
    // The words on both sides of an unread page are not one passage.
    expect(results('1. A gripper, wherein {+the pad is made of silicone+}.', pdf('The pad is made', '', 'of silicone.'))).not.toContain('same-words');
  });

  it('says that a passage is from OCR', () => {
    const result = check('1. A gripper, wherein {+the pad is made of silicone+}.', pdf({ text: 'The pad is made of silicone.', fromOcr: true }));
    expect(result).toMatchObject({ hasOcrText: true, items: [{ places: [{ fromOcr: true }] }] });
  });

  it('stops when the file changed, has no text, or is in another language', () => {
    const model = buildRedlineModel(docx(CLAIMS));
    expect(checkBasis(model, { markedSha256: 'a', sha256: 'b', text: APPLICATION })).toEqual({ ok: false, reason: 'source-changed' });
    expect(check(CLAIMS, pdf('', '2'))).toEqual({ ok: false, reason: 'source-has-no-text' });
    expect(check(CLAIMS, 'Der Greifer ist mit einem Finger und einer Feder versehen, wobei das Kissen aus Silikon ist.')).toMatchObject({
      ok: false,
      reason: 'different-languages',
      languages: { claims: 'en', source: 'de' },
    });
    expect(check('1. A gripper.', APPLICATION)).toEqual({ ok: false, reason: 'no-tracked-changes' });
  });

  describe('claims from after the filing in the same PDF', () => {
    const CLAIM = '1. A gripper, wherein {+the pad is made of silicone+}.';
    const filed = 'The motor turns.\n1. A gripper with a pad of the gripper.';
    const later = '1. A gripper, wherein the pad is made of silicone.';

    it.each([
      'Amended claims in accordance with Rule 137(2)\nEPC.',
      'Amended claims in accordance with Rule 86(2) EPC.',
      'Geänderte Patentansprüche gemäss Regel 137(2) EPÜ.',
      'Revendications modifiées conformément à la règle 137(2) CBE.',
      'AMENDED CLAIMS\nreceived by the International Bureau on 3 May 2021 (03.05.2021)',
    ])('are not a basis: %s', (heading) => {
      const result = check(CLAIM, pdf(filed, `The arm is long.\n${heading}\n${later}`, later, '', 'The pad 14 is long.'));
      expect(result).toMatchObject({ ok: true, laterClaimsSheet: 2, unreadSheets: [4] });
      expect(itemsOf(result)[0]).toMatchObject({ result: 'not-found', missingWords: ['made', 'silicone'] });
    });

    it('do not hide the same words in the text as filed or in the drawings after them', () => {
      const heading = `Amended claims in accordance with Rule 137(2) EPC.\n${later}`;
      const sheets = (source: BasisSourceText) => sameWords(itemsOf(check(CLAIM, source))[0]).places.map((place) => place.parts[0].sheet);
      expect(sheets(pdf(later, heading))).toEqual([1]);
      expect(sheets(pdf(filed, heading, later, { text: 'The pad is made of silicone.', fromOcr: true }))).toEqual([4]);
    });

    it('do not start at the remark on the cover page', () => {
      const remark = 'Remarks:\nAmended claims in accordance with Rule 137(2)\nEPC.';
      expect(check(CLAIM, pdf(remark, later, `The end.\n${remark.slice(9)}\n1. A motor.`))).toMatchObject({ laterClaimsSheet: 3, items: [{ result: 'same-words', places: [{ parts: [{ sheet: 2 }] }] }] });
    });

    it('are left out to the end of a scan', () => {
      const scan = [filed, `Amended claims in accordance with Rule 137(2) EPC.\n${later}`, later].map((text) => ({ text, fromOcr: true }));
      expect(results(CLAIM, pdf(...scan))).toEqual(['not-found']);
    });

    it('cannot be chosen by hand', () => {
      const text = pdf(filed, `Amended claims in accordance with Rule 137(2) EPC.\n${later}`);
      const [open] = itemsOf(check(CLAIM, text));
      if (open.result === 'deletion') throw new Error('no addition');
      const choice = { key: open.key, sha256: 'a', sheet: 2, quote: 'made of silicone' };
      expect(itemsOf(checkBasis(buildRedlineModel(docx(CLAIM)), { markedSha256: 'a', sha256: 'a', text }, [choice]))[0].result).toBe('not-found');
    });

    it('are not assumed from a sentence of the description', () => {
      const text = 'The motor turns.\nThe amended claims are long. The pad is made of silicone.';
      expect(check(CLAIM, text)).not.toHaveProperty('laterClaimsSheet');
      expect(results(CLAIM, text)).toEqual(['same-words']);
    });
  });

  it('reads a Word file as filed, and refuses one with tracked changes', () => {
    const source = basisSourceFromDocx(docx('Description\n[0001] The motor turns.\n[0002] The pad is made of silicone.'));
    expect(source).toBeDefined();
    const [item] = itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', source!));
    expect(sameWords(item).places.map(describeBasisPlace)).toEqual(['[0002]']);
    const plain = basisSourceFromDocx(docx('The motor turns.\nThe pad is made of silicone.'));
    expect(describeBasisPlace(sameWords(itemsOf(check('1. A gripper, wherein {+the pad is made of silicone+}.', plain!))[0]).places[0])).toBe('paragraph 2 of the Word file');
    expect(basisSourceFromDocx(docx('The {+motor+} turns.'))).toBeUndefined();
    // A heading and the paragraph below it are not one passage.
    const heading = basisSourceFromDocx(docx('The pad of the gripper is\nmade of silicone'));
    expect(results('1. A gripper, wherein {+the pad of the gripper is made of silicone+}.', heading!)).not.toContain('same-words');
  });

  it('changes no bytes', () => {
    const claims = docx(CLAIMS);
    const source = docx('The pad is made of silicone.');
    const before = [claims.slice(), source.slice()];
    checkBasis(buildRedlineModel(claims), { markedSha256: 'a', sha256: 'a', text: basisSourceFromDocx(source)! });
    expect([claims, source]).toEqual(before);
  });
});

describe('basis check: a passage that the person chose', () => {
  const choose = (claims: string, source: BasisSourceText, quote: string, extra: Partial<BasisChoice> = {}) => {
    const model = buildRedlineModel(docx(claims));
    const input = { markedSha256: 'a', sha256: 'a', text: source };
    const first = itemsOf(checkBasis(model, input)).find((item) => 'key' in item);
    if (!first || !('key' in first)) throw new Error('no addition');
    return { key: first.key, items: (changed = claims) => itemsOf(checkBasis(buildRedlineModel(docx(changed)), input, [{ key: first.key, sha256: 'a', quote, ...extra }])) };
  };
  const GLUED = '1. A gripper, wherein the pad is {-clamped-}{+glued+} in the recess.';

  it('gives its place, and does not call it the same words', () => {
    const { items } = choose(GLUED, APPLICATION, 'pad 14 then adapts to the shape', { sheet: 10 });
    expect(items()).toMatchObject([{ result: 'chosen', text: 'glued', replaces: ['clamped'], places: [{ paragraph: '0023', printedPage: 8 }] }]);
  });

  it('gives all passages in the order of the choice', () => {
    const { items } = choose(GLUED, APPLICATION, 'elastomer has a Shore', { sheet: 10, more: [{ sheet: 10, quote: 'pad 14 then adapts' }] });
    expect(items()).toMatchObject([{ result: 'chosen', places: [{ paragraph: '0024' }, { paragraph: '0023' }] }]);
  });

  it('is open again when one of its passages is not in the application', () => {
    const { items } = choose(GLUED, APPLICATION, 'pad 14 then adapts', { sheet: 10, more: [{ sheet: 10, quote: 'an adhesive' }] });
    expect(items()[0].result).toBe('not-found');
  });

  it('takes a selection that starts inside a word and goes over a line end', () => {
    const { items } = choose(GLUED, APPLICATION, 'licone elastomer has a Sho', { sheet: 10 });
    expect(items()).toMatchObject([{ result: 'chosen', places: [{ paragraph: '0024' }] }]);
    expect(choose(GLUED, APPLICATION, 'made of a sili- cone', { sheet: 10 }).items()[0].result).toBe('chosen');
  });

  it('does not count when the words, the file or the passage are different', () => {
    expect(choose(GLUED, APPLICATION, 'pad 14 then adapts', { sheet: 10 }).items(GLUED.replace('glued', 'bonded'))[0].result).toBe('not-found');
    expect(choose(GLUED, APPLICATION, 'pad 14 then adapts', { sheet: 10, sha256: 'b' }).items()[0].result).toBe('not-found');
    expect(choose(GLUED, APPLICATION, 'pad 14 then adapts', { sheet: 9 }).items()[0].result).toBe('not-found');
    expect(choose(GLUED, APPLICATION, 'an adhesive', { sheet: 10 }).items()[0].result).toBe('not-found');
  });

  it('stays when the attorney changes another claim, and never hides "Same words"', () => {
    const { items } = choose(GLUED, APPLICATION, 'pad 14 then adapts', { sheet: 10 });
    expect(items(`${GLUED}\n{+2. A drive.+}`)[0].result).toBe('chosen');
    const same = choose('1. A gripper, wherein {+the pad is made of silicone+}.', pdf('The pad is made of silicone.'), 'pad is', { sheet: 1 });
    expect(same.items()[0].result).toBe('same-words');
  });

  it('gives two equal additions their own keys', () => {
    const items = itemsOf(check('1. A pad; {+a glued pad+}; a finger; {+a glued pad+}.', APPLICATION));
    expect(new Set(items.map((item) => 'key' in item && item.key)).size).toBe(2);
  });
});

describe('basis check: the position of an addition', () => {
  it('is in the accepted text of its paragraph', () => {
    const model = buildRedlineModel(docx(CLAIMS));
    const accepted = new Map(model.blocks.flatMap((block) => (block.kind === 'paragraph' ? [[block.paraId, block.runs.filter((run) => run.state !== 'del').map((run) => run.text).join('')]] : [])));
    for (const item of itemsOf(check(CLAIMS, APPLICATION))) {
      if ('range' in item) expect(accepted.get(item.paraId)?.slice(item.range.start, item.range.end)).toBe(item.text);
    }
  });
});

describe('basis check: no change is lost', () => {
  it('puts each tracked change in a row or in the list of what was not compared', () => {
    for (const bytes of [
      docx(CLAIMS),
      docx('1. A gripper{+ (10)+} with a pad{+,+} {+wherein+} the {+pad+}{-old-} is {-round-}{+flat; and the arm is long+}{- (3)-}.\n{+2. A pad.+}\n{-3. An arm.-}'),
      docx('1. A gripper.\n{-2. An arm.-}\n{-3-}{+2+}. A pad.\n{-4-}{+3+}. The pad of claim {-3-}{+2+}.'),
      new Uint8Array(readFileSync(new URL('../../fixtures/claims-with-comments.docx', import.meta.url))),
    ]) {
      const model = buildRedlineModel(bytes);
      const result = checkBasis(model, { markedSha256: 'a', sha256: 'a', text: pdf('The motor of the arm turns.') });
      if (!result.ok) throw new Error(result.reason);
      const listed = new Set([...result.items, ...result.uncompared, ...(result.renumbering ? [result.renumbering] : [])].flatMap((row) => row.changeIds));
      const tracked = model.changes.filter((change) => `${change.insertedText}${change.deletedText}`.trim()).flatMap((change) => change.revisionIds);
      expect(tracked.filter((id) => !listed.has(id))).toEqual([]);
      expect(tracked.length).toBeGreaterThan(0);
    }
  });
});

describe('basis check: three languages', () => {
  it.each([
    ['de', '1. Greifer (10) mit einem Kissen (14), dadurch gekennzeichnet, dass {+das Kissen (14) mit einer Feder verbunden ist+}.', 'Der Greifer ist kurz. Es ist vorgesehen, dass ein Kissen 14 mit der Feder verbunden ist.', 'same-words'],
    ['de', '1. Greifer, wobei {+das Kissen eine Vorder- und Rückseite hat+}.', 'Der Greifer ist kurz und das Kissen eine Vorder-\nund Rückseite hat.', 'same-words'],
    ['de', '1. Greifer mit {+einer runden+} Aussparung und dem Kissen.', 'Der Greifer hat eine Aussparung und einen runden Flansch mit dem Kissen.', 'different-context'],
    ['fr', "1. Pince (10) avec un doigt, caractérisée en ce que {+l'élément (14) est fixé à la base+}.", "La pince est courte. Dans ce mode, un élément 14 est fixé à une base avec les vis.", 'same-words'],
    ['fr', "1. Pince selon la revendication 1, dans laquelle {+le doigt est en silicone+}.", 'La pince est courte et le doigt est en acier avec les vis.', 'not-found'],
  ])('%s: %s', (language, claims, source, expected) => {
    const result = check(claims, source);
    expect(itemsOf(result).map((item) => item.result)).toEqual([expected]);
    expect(result).toMatchObject({ language });
  });
});

describe('basis check: no false "Same words"', () => {
  function random(seed: number): () => number {
    let state = seed;
    return () => {
      state = (state * 1664525 + 1013904223) >>> 0;
      return state / 2 ** 32;
    };
  }
  /** Written apart from the code under test: only letters and digits, no signs, no articles. */
  const plain = (text: string) =>
    ` ${text
      .replace(/-\n/g, '')
      .replace(/ \(\d+\)/g, '')
      .toLowerCase()
      .replace(/([.,;])/g, ' $1 ')
      .split(/\s+/)
      .filter((word) => word && !['a', 'an', 'the'].includes(word))
      .join(' ')} `;

  it('has the full phrase in the source for each one', () => {
    const next = random(20261221);
    const pick = <T>(list: readonly T[]) => list[Math.floor(next() * list.length)];
    const nouns = ['pad', 'recess', 'flange', 'spring', 'arm'];
    const adjectives = ['circular', 'flat', 'compliant'];
    const verbs = ['holds', 'is fixed to', 'presses', 'is next to'];
    const nounPhrase = () => `${pick(['a', 'the'])} ${next() < 0.4 ? `${pick(adjectives)} ` : ''}${pick(nouns)}`;
    const sentence = () => `${nounPhrase()} ${pick(verbs)} ${nounPhrase()}`;
    let same = 0;
    let fuzzyIsWrong = 0;
    for (let round = 0; round < 1500; round += 1) {
      const source = Array.from({ length: 24 }, () => `The ${sentence().replace(/^\w+ /, '')}${pick([', and ', '. ', '; '])}`)
        .join('')
        .replace(/ /g, () => (next() < 0.15 ? '\n' : ' '));
      const words = sentence().split(' ');
      const from = Math.floor(next() * words.length);
      const to = from + 1 + Math.floor(next() * (words.length - from));
      const claim = `1. A gripper of the art and of the kind, wherein ${[...words.slice(0, from), `{+${words.slice(from, to).join(' ')}+}`, ...words.slice(to)].join(' ')}.`;
      // The oracle makes the phrase from the generated words, not from the result.
      const inPhrase = words.map((word, index) => ({ word, isAdded: index >= from && index < to })).filter(({ word }) => !['a', 'the'].includes(word));
      const firstAdded = inPhrase.findIndex(({ isAdded }) => isAdded);
      const lastAdded = inPhrase.findLastIndex(({ isAdded }) => isAdded);
      const phrase = ` ${inPhrase.slice(Math.max(0, firstAdded - 4), lastAdded + 5).map(({ word }) => word).join(' ')} `;
      for (const item of itemsOf(check(claim, pdf(source)))) {
        const isThere = plain(source).includes(phrase);
        if (item.result === 'same-words') {
          same += 1;
          expect(isThere, `${claim}\n${source}`).toBe(true);
        } else if ('phrase' in item && !isThere && phrase.trim().split(' ').every((word) => plain(source).includes(` ${word} `))) fuzzyIsWrong += 1;
      }
    }
    // The texts have true matches, and many places where a comparison of single words is wrong.
    expect(same).toBeGreaterThan(50);
    expect(fuzzyIsWrong).toBeGreaterThan(200);
  });
});
