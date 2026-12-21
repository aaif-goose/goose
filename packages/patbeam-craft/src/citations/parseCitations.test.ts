import { describe, expect, it } from 'vitest';
import {
  extractReferenceNumerals,
  parsePatentCitations,
  type PatentCitation,
} from '../index.js';

function assertCitationSpanInvariants(text: string, citations: readonly PatentCitation[]): void {
  for (let i = 0; i < citations.length; i++) {
    const c = citations[i];
    expect(c.start).toBeGreaterThanOrEqual(0);
    expect(c.end).toBeLessThanOrEqual(text.length);
    expect(c.end).toBeGreaterThan(c.start);
    expect(text.slice(c.start, c.end)).toBe(c.raw);
    if (i > 0) {
      expect(c.start).toBeGreaterThanOrEqual(citations[i - 1].end);
    }
  }
}

type CitationExpectation = PatentCitation extends infer C
  ? C extends PatentCitation
    ? Omit<C, 'raw' | 'start' | 'end'>
    : never
  : never;

describe('@patbeam/craft patent citation parser', () => {
  it('parses all EN, DE, and FR document+paragraph, column/line, page/line, and figure forms', () => {
    const samples: Array<{
      text: string;
      expected: CitationExpectation;
    }> = [
      {
        text: 'See D1, [0042] for the sealing ring.',
        expected: { kind: 'paragraph', document: 'D1', paragraphStart: 42, paragraphEnd: 42 },
      },
      {
        text: 'As disclosed in D1, para. 42, the lever pivots.',
        expected: { kind: 'paragraph', document: 'D1', paragraphStart: 42, paragraphEnd: 42 },
      },
      {
        text: 'Siehe D2, Abs. [0018]-[0021] zur Federzunge.',
        expected: { kind: 'paragraph', document: 'D2', paragraphStart: 18, paragraphEnd: 21 },
      },
      {
        text: 'Compare D1, paragraphs [0031] to [0034] with claim 1.',
        expected: { kind: 'paragraph', document: 'D1', paragraphStart: 31, paragraphEnd: 34 },
      },
      {
        text: 'D1, col. 4, l. 18-25 discloses a spring-loaded clamp.',
        expected: { kind: 'column-line', document: 'D1', column: 4, lineStart: 18, lineEnd: 25 },
      },
      {
        text: 'See D1, column 4, lines 18 to 25 for details.',
        expected: { kind: 'column-line', document: 'D1', column: 4, lineStart: 18, lineEnd: 25 },
      },
      {
        text: 'In D1, p. 5, l. 12-15 the substrate is bonded.',
        expected: { kind: 'page-line', document: 'D1', page: 5, lineStart: 12, lineEnd: 15 },
      },
      {
        text: 'Vgl. D2, S. 5, Z. 12-15 der Beschreibung.',
        expected: { kind: 'page-line', document: 'D2', page: 5, lineStart: 12, lineEnd: 15 },
      },
      {
        text: 'As illustrated in Fig. 3, the channel is U-shaped.',
        expected: { kind: 'figure', figures: ['3'] },
      },
      {
        text: 'Referring to Figs. 2A and 2B, two embodiments are shown.',
        expected: { kind: 'figure', figures: ['2A', '2B'] },
      },
      {
        text: 'Dies ist in Figur 4 deutlich erkennbar.',
        expected: { kind: 'figure', figures: ['4'] },
      },
      {
        text: 'Siehe Figuren 1-4 der Zeichnungen.',
        expected: { kind: 'figure', figures: ['1', '2', '3', '4'] },
      },
    ];

    for (const sample of samples) {
      const citations = parsePatentCitations(sample.text);
      assertCitationSpanInvariants(sample.text, citations);
      expect(citations).toHaveLength(1);
      expect(citations[0]).toMatchObject(sample.expected);
    }
  });

  it('extracts multiple non-overlapping citations from realistic EPO office action prose', () => {
    const officeAction = [
      '2.1 The subject-matter of claim 1 is not novel over D1 (see D1, [0042] and D1, col. 4, l. 18-25; Fig. 3).',
      '2.2 Dependent claims 2-4 are further disclosed by D2, Abs. [0018]–[0021], D2, S. 5, Z. 12-15, and Figs. 2A and 2B.',
      '2.3 In addition, D3, paragraphs [0031] to [0034] and D5 (siehe Absätze [0026]-[0030]) show the lever (Figur 10).',
    ].join('\n');

    const citations = parsePatentCitations(officeAction);
    assertCitationSpanInvariants(officeAction, citations);

    expect(
      citations.map(({ raw: _raw, start: _start, end: _end, ...rest }) => rest)
    ).toEqual([
      { kind: 'paragraph', document: 'D1', paragraphStart: 42, paragraphEnd: 42 },
      { kind: 'column-line', document: 'D1', column: 4, lineStart: 18, lineEnd: 25 },
      { kind: 'figure', figures: ['3'] },
      { kind: 'paragraph', document: 'D2', paragraphStart: 18, paragraphEnd: 21 },
      { kind: 'page-line', document: 'D2', page: 5, lineStart: 12, lineEnd: 15 },
      { kind: 'figure', figures: ['2A', '2B'] },
      { kind: 'paragraph', document: 'D3', paragraphStart: 31, paragraphEnd: 34 },
      { kind: 'paragraph', document: 'D5', paragraphStart: 26, paragraphEnd: 30 },
      { kind: 'figure', figures: ['10'] },
    ]);
  });

  it('rejects reversed numeric ranges and empty input without guessing', () => {
    expect(parsePatentCitations('')).toEqual([]);
    expect(parsePatentCitations('D1, col. 4, l. 25-18 and D2, Abs. [0021]-[0018]')).toEqual([]);
    expect(parsePatentCitations('See Figs. 5-2 for details.')).toEqual([]);
  });
});

describe('@patbeam/craft reference numeral extractor & consistency checks', () => {
  it('extracts parenthesized and bare reference numerals across EN, DE, and FR with zero false warnings when consistent', () => {
    const cleanDescription = `
The housing (12) encloses a valve (14) and a spring 16.
In operation, the Valve 14 moves relative to the housing 12 while the spring (16) biases the valve seat (14a).
Le boîtier (50) comporte un ressort (52) et l'élément (54).
`;

    const result = extractReferenceNumerals(cleanDescription);

    expect(result.warnings).toEqual([]);
    expect(Object.keys(result.byNumeral).sort()).toEqual(['12', '14', '14a', '16', '50', '52', '54']);
    expect(result.byNumeral['12'].terms).toEqual(['housing']);
    expect(result.byNumeral['12'].occurrences).toHaveLength(2);
    expect(result.byNumeral['14'].terms).toEqual(['valve']);
    expect(result.byNumeral['14'].occurrences).toHaveLength(2);
    expect(result.byNumeral['14a'].terms).toEqual(['valve seat']);
    expect(result.byNumeral['16'].terms).toEqual(['spring']);
    expect(result.byNumeral['54'].terms).toEqual(['élément']);
  });

  it('flags both consistency warning kinds on real patent text (including the EP 24 166 597.5 Stromschienenbauteil conflict)', () => {
    // Excerpt adapted from public EP 24 166 597.5 annex (07.pdf, pages 2-7) where
    // Stromschienenbauteil is labeled (20) on page 2 and (30) on page 7, plus a
    // numeral reuse conflict where (14) is assigned to both "pad" and "valve".
    const conflictingDescription = `
Die Leiteranschlussklemme (110) hat ein Gehäuse (160), ein Stromschienenbauteil (20) und ein Federbauteil (60) mit einer Klemmfeder (72).
Die dritte Wand (22a, 62a) erstreckt sich zwischen der ersten Wand (26) und der zweiten Wand (72).
In Anspruch 7 ist die vierte Wand zum Teil aus dem Stromschienenbauteil (30) gebildet.
Furthermore, the pad (14) contacts the substrate (10), and the valve (14) seals the port (18).
`;

    const result = extractReferenceNumerals(conflictingDescription);

    // Term with two distinct numerals: Stromschienenbauteil -> 20, 30
    const termConflict = result.warnings.find(
      (w) => w.kind === 'term-multiple-numerals' && w.term === 'Stromschienenbauteil'
    );
    expect(termConflict).toBeDefined();
    if (termConflict && termConflict.kind === 'term-multiple-numerals') {
      expect(termConflict.numerals).toEqual(['20', '30']);
    }

    // Numeral with two distinct terms: 14 -> pad, valve
    const numeralConflict = result.warnings.find(
      (w) => w.kind === 'numeral-multiple-terms' && w.numeral === '14'
    );
    expect(numeralConflict).toBeDefined();
    if (numeralConflict && numeralConflict.kind === 'numeral-multiple-terms') {
      expect(numeralConflict.terms).toEqual(['pad', 'valve']);
    }

    // Also numeral 72 was used for both Klemmfeder and zweiten Wand in the excerpt
    expect(
      result.warnings.some((w) => w.kind === 'numeral-multiple-terms' && w.numeral === '72')
    ).toBe(true);
  });

  it('extracts multi-numeral parentheticals from EP 23 755 468.8 style descriptions', () => {
    const ep23755468Excerpt =
      'In figures 2 and 3, the second thermal displacement relief layer (208, 308) is located below the intermediate member (206, 306).';

    const result = extractReferenceNumerals(ep23755468Excerpt);

    expect(result.occurrences.map((o) => ({ numeral: o.numeral, term: o.term }))).toEqual([
      { numeral: '208', term: 'second thermal displacement relief layer' },
      { numeral: '308', term: 'second thermal displacement relief layer' },
      { numeral: '206', term: 'intermediate member' },
      { numeral: '306', term: 'intermediate member' },
    ]);
    // Both multi-embodiment pairs are honestly surfaced as multi-numeral warnings
    expect(result.warnings).toHaveLength(2);
    expect(result.warnings.every((w) => w.kind === 'term-multiple-numerals')).toBe(true);
  });

  it('never guesses: ignores measurements, legal citations, figure labels, years, brackets, and chemical formulas', () => {
    const noisyText = `
According to claim 1 and Art. 84 EPC (Rule 43(7) EPC), the alloy (FeNi) described in [0042]
and shown in Fig. 3 and Figur 10 was tested on 18 September 2026 (2025) at a pressure of 3.5 bar,
thickness 10 mm, width 25 cm, frequency 50 Hz, voltage 12 V, and temperature 100 °C (about 20 %).
Here the housing (12) and pad 14 are the only reference numerals.
`;

    const result = extractReferenceNumerals(noisyText);

    expect(result.occurrences.map((o) => ({ numeral: o.numeral, term: o.term }))).toEqual([
      { numeral: '12', term: 'housing' },
      { numeral: '14', term: 'pad' },
    ]);
    expect(result.warnings).toEqual([]);

    // Calibration: a naive extractor that matches every "<word> <number>" falsely pulls in
    // "claim 1", "thickness 10", "width 25", "frequency 50", "voltage 12", "temperature 100", "Figur 10"
    const naiveMatches = Array.from(noisyText.matchAll(/\b([A-Za-z]+)\s+(\d+)\b/g)).map(
      (m) => `${m[1]} ${m[2]}`
    );
    expect(naiveMatches.length).toBeGreaterThan(5);
    expect(result.occurrences).toHaveLength(2);
  });
});
