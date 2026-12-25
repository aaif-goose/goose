import { describe, expect, it } from 'vitest';
import { basisRowsToAsk, buildRedlineModel, checkBasis, readBasisAnswer, requestBasisSuggestions, type BasisSourceText } from '../index.js';
import { docx } from './testDocx.js';

const DESCRIPTION = [
  '[0022] The gripper has two fingers 12. Each finger 12 has a pad 14.',
  '[0023] The pad 14 is fastened to the finger 12 by an adhesive layer 16. The silicone pad 14 is heated for 2 to 5 seconds.',
  '[0024] In one embodiment, the pad 14 is screwed to the finger 12.',
].join('\n');
const APPLICATION: BasisSourceText = {
  kind: 'pdf',
  pages: [
    { sheet: 1, text: 'EUROPEAN PATENT APPLICATION' },
    { sheet: 2, text: DESCRIPTION },
    { sheet: 3, text: 'Claims\n1. A gripper with a pad.' },
    { sheet: 4, text: 'Amended claims in accordance with Rule 137(2) EPC.\n1. A gripper with a pad that is welded to the finger.' },
  ],
};
const GLUED = '1. A gripper, wherein the pad is {-clamped-}{+glued+} to the finger.';
const SAME = '2. The gripper of claim 1, wherein {+the silicone pad is heated+}.';

function request(claims = GLUED, text = APPLICATION) {
  const model = buildRedlineModel(docx(claims));
  const source = { markedSha256: 'a', sha256: 'a', text };
  const result = checkBasis(model, source);
  if (!result.ok) throw new Error(result.reason);
  const made = requestBasisSuggestions(model, source, result);
  if (!made) throw new Error('nothing to ask');
  return { ...made, keys: result.items.flatMap((item) => ('key' in item ? [item.key] : [])) };
}

const GOOD = { sheet: 2, quote: 'the pad 14 is fastened to the finger 12 by an adhesive layer 16', meaning: 'An adhesive layer holds the pad.', weak_point: 'The claim does not name the layer.' };

/** The suggestions for one row with these options. */
function read(options: unknown[], none_reason: string | null = null) {
  const result = request().read(JSON.stringify([{ id: 1, options, none_reason }]));
  if (!result.ok) throw new Error(result.reason);
  return result;
}

describe('suggested passages: the question', () => {
  it('has the application, the claims with their changes and one row for each addition', () => {
    const { text } = request(`${GLUED}\n${SAME}`);
    expect(text).toContain('=== sheet 2 ===\n[0022] The gripper has two fingers 12.');
    expect(text).toContain('1. A gripper, wherein the pad is glued to the finger.\n2. The gripper of claim 1, wherein the silicone pad is heated.');
    const rows = JSON.parse(text.slice(text.lastIndexOf('#####') + 5));
    expect(rows).toEqual([
      { id: 1, task: 'find_passages', claim: 1, added: 'glued', with_words_around: 'pad is glued to the finger', replaces: ['clamped'] },
      { id: 2, task: 'check_context', claim: 2, added: 'silicone pad is heated', with_words_around: 'silicone pad is heated', found_on_sheets: [2] },
    ]);
  });

  it('has no claims from after the filing', () => {
    const { text } = request();
    expect(text).toContain('1. A gripper with a pad.');
    expect(text).not.toContain('welded');
    expect(text).not.toContain('sheet 4');
  });

  it('has no cover page, which names the applicant and the inventors', () => {
    const cover = '(21) Application number: 1\n(22) Date of filing: 2\n(72) Inventor: Mara Keller\n(54) GRIPPER';
    const { text } = request(GLUED, { kind: 'pdf', pages: [{ sheet: 1, text: cover }, { sheet: 2, text: DESCRIPTION }] });
    expect(text).toContain('=== sheet 2 ===');
    expect(text).not.toMatch(/sheet 1 |Keller/);
  });

  it('has no text from before the claims, and no name of an author', () => {
    const { text } = request(`{+Letter of Mara Keller, file K-1234+}\nClaims\n${GLUED}`);
    expect(text).toContain('glued');
    expect(text).not.toMatch(/K-1234|Keller/);

    const model = buildRedlineModel(docx(`{+Letter of Mara Keller+}\nClaims\n1. A gripper with a pad.`));
    const source = { markedSha256: 'a', sha256: 'a', text: APPLICATION };
    const result = checkBasis(model, source);
    if (!result.ok) throw new Error(result.reason);
    expect(result.items).toHaveLength(1);
    expect(basisRowsToAsk(model, result)).toEqual([]);
    expect(requestBasisSuggestions(model, source, result)).toBeUndefined();
  });

  it('is not made when each row has a passage that the attorney chose', () => {
    const model = buildRedlineModel(docx(GLUED));
    const source = { markedSha256: 'a', sha256: 'a', text: APPLICATION };
    const result = checkBasis(model, source, [{ key: request().keys[0], sha256: 'a', sheet: 2, quote: 'by an adhesive layer' }]);
    expect(result.ok && requestBasisSuggestions(model, source, result)).toBeUndefined();
  });
});

describe('suggested passages: the answer', () => {
  it('shows the text of the application, not the copy of the AI', () => {
    const { suggestions } = read([{ ...GOOD, quote: 'pad is fastened to a finger by adhesive layer' }]);
    expect(suggestions).toMatchObject([
      { kind: 'options', options: [{ place: { paragraph: '0023', parts: [{ sheet: 2, quote: 'pad 14 is fastened to the finger 12 by an adhesive layer' }] }, meaning: GOOD.meaning, weakPoint: GOOD.weak_point }] },
    ]);
  });

  it.each([
    ['one changed word', { quote: GOOD.quote.replace('adhesive', 'elastic') }],
    ['words that are only in the claims from after the filing', { quote: 'a pad that is welded to the finger' }],
    ['a false quote in the weak point', { weak_point: 'The text says “only by an elastic layer”.' }],
  ])('refuses %s, and does not call it "no passage"', (_name, change) => {
    expect(read([{ ...GOOD, ...change }])).toMatchObject({ suggestions: [], unanswered: [request().keys[0]], falseQuotes: 1 });
  });

  it('keeps a weak point that quotes the application or the claim', () => {
    const weak_point = 'The text says "by an adhesive … 16", and the claim says "glued" in place of "clamped".';
    expect(read([{ ...GOOD, weak_point }]).suggestions).toMatchObject([{ options: [{ weakPoint: weak_point }] }]);
  });

  it('refuses a false quote in single marks, and does not take an apostrophe for one', () => {
    for (const weak_point of ["The text says 'only by a screw'.", 'The text says ‘only by a screw’.', 'The text says ‚only by a screw‘.', "It says 'the finger's screw'."]) {
      expect(read([{ ...GOOD, weak_point }])).toMatchObject({ suggestions: [], falseQuotes: 1 });
    }
    for (const weak_point of ["The passage says 'by an adhesive layer'.", "The claims' pad and the fingers' end differ.", 'L’exemple n’a qu’une couche.']) {
      expect(read([{ ...GOOD, weak_point }])).toMatchObject({ suggestions: [{ options: [{ weakPoint: weak_point }] }] });
    }
  });

  it('refuses one word, which shows nothing', () => {
    expect(read([{ ...GOOD, quote: 'finger' }]).suggestions).toEqual([]);
  });

  it('uses the sheet when the words are in more than one place, and does not need it', () => {
    const text: BasisSourceText = { kind: 'pdf', pages: [{ sheet: 1, text: 'An adhesive layer is thin.' }, { sheet: 2, text: 'An adhesive layer is thick.' }] };
    const sheetFor = (sheet: unknown) => {
      const result = request(GLUED, text).read(JSON.stringify([{ id: 1, options: [{ ...GOOD, quote: 'adhesive layer is', sheet }] }]));
      const [suggestion] = result.ok ? result.suggestions : [];
      return suggestion?.kind === 'options' && suggestion.options[0].place.parts[0].sheet;
    };
    expect([2, 9, 'two', null].map(sheetFor)).toEqual([2, 1, 1, 1]);
  });

  it('gives three options at most, with no option two times', () => {
    const quotes = ['has two fingers', 'has two fingers', 'finger 12 has a pad', 'an adhesive layer', 'pad 14 is screwed', 'In one embodiment'];
    const [suggestion] = read(quotes.map((quote) => ({ ...GOOD, quote }))).suggestions;
    expect(suggestion.kind === 'options' && suggestion.options.map(({ place }) => place.parts[0].quote)).toEqual(['has two fingers', 'finger 12 has a pad', 'adhesive layer']);
  });

  it('gives the reason for "no passage", and has no weak point for "none seen"', () => {
    expect(read([], 'Only claim grammar.').suggestions).toMatchObject([{ kind: 'no-passage', reason: 'Only claim grammar.' }]);
    expect(read([]).unanswered).toHaveLength(1);
    expect(read([{ ...GOOD, weak_point: 'None seen.' }]).suggestions).not.toHaveProperty('0.options.0.weakPoint');
  });

  it('gives plain text on one line', () => {
    expect(read([{ ...GOOD, meaning: 'A\u202e layer\n\n<b>holds</b>' }]).suggestions).toMatchObject([{ options: [{ meaning: 'A layer <b>holds</b>' }] }]);
  });

  it('reads an answer with a code fence or a sentence around it', () => {
    const answer = JSON.stringify([{ id: 1, options: [GOOD], none_reason: null }]);
    for (const text of ['```json\n' + answer + '\n```', `Here is the answer [draft]:\n${answer}\nDone.`]) {
      expect(request().read(text)).toMatchObject({ ok: true, suggestions: [{ kind: 'options' }] });
    }
  });

  it.each(['', 'I cannot help with this.', '[{"id": 1, "options": [', '{"error": "limit"}'])('says that it cannot read "%s"', (answer) => {
    expect(request().read(answer)).toEqual({ ok: false, reason: 'unreadable-answer' });
  });

  it('ignores rows that are unknown, that come again or that have another form', () => {
    const { read: readAnswer, keys } = request(`${GLUED}\n${SAME}`);
    const other = { ...GOOD, quote: 'pad 14 is screwed to the finger' };
    const result = readAnswer(JSON.stringify([{ id: 9, options: [GOOD] }, null, 7, { id: 1, options: [GOOD, 'x', {}] }, { id: 1, options: [other] }, { id: 2, options: [GOOD] }]));
    expect(result).toMatchObject({ suggestions: [{ key: keys[0], options: [{ meaning: GOOD.meaning }] }], unanswered: [keys[1]] });
    expect(result.ok && result.suggestions).toHaveLength(1);
  });

  it('stays with the row of its question when the claims change before the answer comes', () => {
    const { read: readAnswer, keys } = request();
    const changed = request(`${GLUED.replace('glued', 'bonded')}\n2. The gripper of claim 1, {+wherein the finger is long+}.`);
    const result = readAnswer(JSON.stringify([{ id: 1, options: [GOOD] }]));
    expect(result).toMatchObject({ sha256: 'a', suggestions: [{ key: keys[0] }] });
    expect(changed.keys).not.toContain(keys[0]);
  });
});

describe('suggested passages: the note on "Same words"', () => {
  const note = { sheet: 2, quote: 'for 2 to 5 seconds', text: 'The claim leaves out this time.' };
  const readNote = (given: unknown, claims = SAME.replace('2. The gripper of claim 1', '1. A gripper')) => request(claims).read(JSON.stringify([{ id: 1, note: given }]));

  it('gives the words that the claim leaves out', () => {
    expect(readNote(note)).toMatchObject({ suggestions: [{ kind: 'note', note: { place: { paragraph: '0023', parts: [{ quote: 'for 2 to 5 seconds' }] }, text: note.text } }] });
  });

  it('gives no note when the claim, or a claim that it depends on, has these words', () => {
    const claims = `1. A gripper with a pad for 2 to 5 seconds.\n${SAME}`;
    expect(readNote(note, claims)).toMatchObject({ suggestions: [{ kind: 'no-note' }] });
    expect(readNote(null)).toMatchObject({ suggestions: [{ kind: 'no-note' }], unanswered: [] });
  });

  it('refuses a false quote and a row with no note', () => {
    expect(readNote({ ...note, quote: 'for 2 to 6 seconds' })).toMatchObject({ suggestions: [], falseQuotes: 1 });
    expect(readNote(undefined)).toMatchObject({ suggestions: [], unanswered: [expect.any(String)] });
  });
});

describe('suggested passages: a kept answer', () => {
  const NOTE = { sheet: 2, quote: 'for 2 to 5 seconds', text: 'The claim leaves out this time.' };
  const { keys } = request(`${GLUED}\n${SAME}`);
  const kept = { sha256: 'a', keys, answer: JSON.stringify([{ id: 1, options: [GOOD] }, { id: 2, note: NOTE }]) };
  const readKept = (claims: string, text = APPLICATION, sha256 = 'a') => {
    const model = buildRedlineModel(docx(claims));
    const source = { markedSha256: sha256, sha256, text };
    const result = checkBasis(model, source);
    if (!result.ok) throw new Error(result.reason);
    return { result, read: readBasisAnswer(model, source, result, kept) };
  };

  it('stays with its row, also when another row comes before it', () => {
    const { read: again, result } = readKept(`1. A gripper {+with a long arm+}, wherein the pad is {-clamped-}{+glued+} to the finger.\n${SAME}`);
    const [arm, glued] = result.items.flatMap((item) => ('key' in item ? [item.key] : []));
    expect(glued).toBe(keys[0]);
    expect(again).toMatchObject({ suggestions: [{ key: keys[0], kind: 'options' }, { key: keys[1], kind: 'note' }], unanswered: [], notAsked: [arm] });
  });

  it('gives nothing for a row with other words', () => {
    expect(readKept(GLUED.replace('glued', 'bonded')).read).toMatchObject({ suggestions: [], notAsked: [expect.any(String)] });
  });

  it('gives no note when the claim now has the words that it left out', () => {
    const { read: again } = readKept(`${GLUED.replace('A gripper', 'A gripper with a pad for 2 to 5 seconds')}\n${SAME}`);
    expect(again).toMatchObject({ suggestions: [{ kind: 'options' }, { key: keys[1], kind: 'no-note' }] });
  });

  it('does not count for another version of the application', () => {
    expect(readKept(GLUED, APPLICATION, 'b').read).toBeUndefined();
  });

  it('gives a passage that is a basis when the attorney chooses it, also over two pages', () => {
    const text: BasisSourceText = {
      kind: 'pdf',
      pages: [
        { sheet: 1, text: 'The gripper has a finger 12. The pad 14 is fastened' },
        { sheet: 2, text: 'to the finger 12 by an adhesive layer 16. The finger is long.' },
      ],
    };
    const { read: again } = readKept(GLUED, text);
    const [suggestion] = again?.ok ? again.suggestions : [];
    if (suggestion?.kind !== 'options') throw new Error('no option');
    const { parts } = suggestion.options[0].place;
    expect(parts).toHaveLength(2);
    const [first, ...more] = parts.map(({ sheet, quote }) => ({ sheet, quote }));
    const model = buildRedlineModel(docx(GLUED));
    const chosen = checkBasis(model, { markedSha256: 'a', sha256: 'a', text }, [{ key: keys[0], sha256: 'a', ...first, more }]);
    expect(chosen).toMatchObject({ items: [{ result: 'chosen', places: [{ parts: [{ sheet: 1 }] }, { parts: [{ sheet: 2 }] }] }] });
  });

  it('keeps the words of a passage that has one word before the page ends', () => {
    const text: BasisSourceText = {
      kind: 'pdf',
      pages: [
        { sheet: 1, text: 'The gripper has nonadhesive parts. The pad is fastened by an adhesive' },
        { sheet: 2, text: 'layer that is thin. The finger is long.' },
      ],
    };
    const passages = [{ sheet: 1, quote: 'adhesive' }, { sheet: 2, quote: 'layer that is thin' }];
    const chosen = checkBasis(buildRedlineModel(docx(GLUED)), { markedSha256: 'a', sha256: 'a', text }, [{ key: keys[0], sha256: 'a', ...passages[0], more: [passages[1]] }]);
    expect(chosen).toMatchObject({ items: [{ result: 'chosen', places: [{ parts: [{ quote: 'adhesive' }] }, { parts: [{ quote: 'layer that is thin' }] }] }] });
  });

  it('gives a passage that is a basis when its text has a soft hyphen in a word', () => {
    const text: BasisSourceText = { kind: 'docx', paragraphs: ['The pad 14 is fas\u00adtened to the finger 12 by an adhesive layer 16.'] };
    const chosen = checkBasis(buildRedlineModel(docx(GLUED)), { markedSha256: 'a', sha256: 'a', text }, [{ key: keys[0], sha256: 'a', quote: 'pad 14 is fastened to the finger' }]);
    expect(chosen).toMatchObject({ items: [{ result: 'chosen' }] });
  });

  it('gives a passage of a Word file that is a basis, also when two paragraphs have its words', () => {
    const line = 'The pad 14 is fastened to the finger 12 by an adhesive layer 16.';
    const text: BasisSourceText = { kind: 'docx', paragraphs: ['The gripper is new.', line, line] };
    const { read: again } = readKept(GLUED, text);
    const [suggestion] = again?.ok ? again.suggestions : [];
    if (suggestion?.kind !== 'options') throw new Error('no option');
    const { documentParagraph, parts } = suggestion.options[0].place;
    const choice = { key: keys[0], sha256: 'a', documentParagraph, quote: parts[0].quote };
    const chosen = checkBasis(buildRedlineModel(docx(GLUED)), { markedSha256: 'a', sha256: 'a', text }, [choice]);
    expect(documentParagraph).toBe(2);
    expect(chosen).toMatchObject({ items: [{ result: 'chosen', places: [{ documentParagraph: 2 }] }] });
  });
});
