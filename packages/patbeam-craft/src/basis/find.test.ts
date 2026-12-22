import { describe, expect, it } from 'vitest';
import { createWordFinder } from '../index.js';

const finder = createWordFinder({
  kind: 'pdf',
  pages: [
    { sheet: 1, text: 'The housing 10 is made of a semi-\nconductor and the seal is soft.' },
    { sheet: 2, text: 'The seal is soft and the housing (10) is round.' },
    { sheet: 3, text: 'Amended claims in accordance with Rule 137(2) EPC.\n1. A hollow housing with the lid.' },
  ],
});

describe('createWordFinder', () => {
  it('finds words with the rules of the basis check', () => {
    expect(finder.find('a housing (12) is made of the semiconductor')?.places[0].parts[0].sheet).toBe(1);
    expect(finder.find('3. The seal is soft.')?.places.map(({ parts }) => parts[0].sheet)).toEqual([1, 2]);
    expect(finder.find('the seal is hard')).toBeUndefined();
    expect(finder.find(' (10), ')).toBeUndefined();
  });

  it('does not find claims from after the filing', () => {
    expect(finder.find('hollow housing')).toBeUndefined();
  });

  it('finds the longest part, and nothing below the limit', () => {
    expect(finder.findLongest('wherein the new seal is soft and the housing is square', 5)).toMatchObject({
      words: 'seal is soft and the housing is',
      places: [{ parts: [{ sheet: 2 }] }],
    });
    expect(finder.findLongest('wherein the new seal is hard', 3)).toBeUndefined();
  });
});
