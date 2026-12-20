import { describe, expect, it } from 'vitest';
import { countChangedWords, diffWords, type WordDiffPart } from './wordDiff';

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const VOCABULARY = [
  'claim',
  'housing',
  '(12)',
  'light',
  'source',
  'detector',
  'wherein',
  'the',
  'a',
  'Anspruch',
  'émetteur',
  '1,',
];
const SPACES = [' ', ' ', ' ', '\n', '  ', '\t'];

function randomText(random: () => number, words: number): string {
  let text = '';
  for (let i = 0; i < words; i++) {
    text += VOCABULARY[Math.floor(random() * VOCABULARY.length)];
    text += SPACES[Math.floor(random() * SPACES.length)];
  }
  return text;
}

function edit(random: () => number, text: string): string {
  const tokens = text.split(/(\s+)/);
  const edits = 1 + Math.floor(random() * 6);
  for (let i = 0; i < edits; i++) {
    const at = Math.floor(random() * (tokens.length + 1));
    const roll = random();
    if (roll < 0.4) tokens.splice(at, 1);
    else if (roll < 0.8)
      tokens.splice(at, 0, VOCABULARY[Math.floor(random() * VOCABULARY.length)], ' ');
    else tokens[at] = 'changed';
  }
  return tokens.join('');
}

function rebuild(parts: readonly WordDiffPart[], side: 'before' | 'after'): string {
  const skip = side === 'before' ? 'added' : 'removed';
  return parts
    .filter((part) => part.kind !== skip)
    .map((part) => part.text)
    .join('');
}

describe('diffWords', () => {
  it('gives back both versions exactly, spaces and line breaks included, over generated edits', () => {
    const random = mulberry32(19);
    for (let round = 0; round < 400; round++) {
      const before = randomText(random, Math.floor(random() * 60));
      const after = random() < 0.1 ? randomText(random, 30) : edit(random, before);
      const parts = diffWords(before, after);
      expect(rebuild(parts, 'before')).toBe(before);
      expect(rebuild(parts, 'after')).toBe(after);
    }
  });

  it('also gives back both versions when the change is above the edit limit', () => {
    const random = mulberry32(5);
    const before = randomText(random, 300);
    const after = randomText(random, 300);
    const parts = diffWords(before, after, 10);
    expect(rebuild(parts, 'before')).toBe(before);
    expect(rebuild(parts, 'after')).toBe(after);
  });

  it('marks only the changed word of a claim', () => {
    const before =
      'The sensor assembly according to claim 1, wherein the light source (14) is a laser diode.';
    const after =
      'The sensor assembly according to claim 2, wherein the light source (14) is a laser diode.';
    const parts = diffWords(before, after);
    expect(parts.filter((part) => part.kind !== 'same')).toEqual([
      { kind: 'removed', text: '1,' },
      { kind: 'added', text: '2,' },
    ]);
    expect(countChangedWords(parts)).toEqual({ added: 1, removed: 1 });
  });

  it('calibration: a compare that drops the spaces does not give the versions back', () => {
    const before = 'a housing (12)\nand a detector (16)';
    const after = 'a sealed housing (12)\nand a detector (16)';
    const dropsSpaces = diffWords(before, after).map((part) => ({
      ...part,
      text: part.text.replace(/\s+/g, ' '),
    }));
    expect(rebuild(dropsSpaces, 'before')).not.toBe(before);
  });
});
