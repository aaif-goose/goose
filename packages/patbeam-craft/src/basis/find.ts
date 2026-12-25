import { indexSource, type BasisPlace, type BasisSourceText, type SourceIndex } from './source.js';
import { detectBasisLanguage, tokenize, type Token } from './tokens.js';

export interface SameWords {
  /** The words of the given text that the source has, as the given text writes them. */
  words: string;
  /** The places of these words in the source, in the order of the source. */
  places: BasisPlace[];
}

export interface WordFinder {
  /** The places of the full text, or `undefined` when the source does not have it. */
  find(text: string): SameWords | undefined;
  /** The longest part of the text that the source has. `undefined` when it has fewer words than `minWords`. */
  findLongest(text: string, minWords: number): SameWords | undefined;
}

const LIST_NUMBER_RE = /^\s*\d{1,3}\s*[.)]\s+/;

export function countWords(text: string): number {
  return tokenize(text, 'unknown').filter((token) => token.kind === 'word').length;
}

/** The longest part of the tokens that the source has, with no mark at its ends. */
export function longestFound(index: SourceIndex, tokens: readonly Token[]): { start: number; end: number } {
  let best = { start: 0, end: 0 };
  for (let start = 0; start + best.end - best.start < tokens.length; start += 1) {
    if (tokens[start].kind === 'mark') continue;
    for (let end = start + best.end - best.start + 1; end <= tokens.length; end += 1) {
      if (index.find(tokens.slice(start, end), 1).length > 0) {
        if (tokens[end - 1].kind !== 'mark') best = { start, end };
        // A value is compared as a whole: "of 20" and "of 20 to" are not in "of 20 to 40", but the longer part is.
      } else if (!tokens.slice(Math.max(start, end - 2), end).some((token) => token.kind === 'number')) break;
    }
  }
  return best;
}

/** Finds words in a document with the rules of the basis check, so the two never disagree. */
export function createWordFinder(source: BasisSourceText): WordFinder {
  const all = source.kind === 'pdf' ? source.pages.map((page) => page.text).join('\n') : source.paragraphs.join('\n');
  return wordFinderIn(indexSource(source, detectBasisLanguage(all)));
}

export function wordFinderIn(index: SourceIndex): WordFinder {
  const phraseOf = (text: string): Token[] => {
    const tokens = tokenize(text, index.language);
    const isText = tokens.map((token) => token.kind !== 'mark');
    return tokens.slice(isText.indexOf(true), isText.lastIndexOf(true) + 1);
  };
  const wordsIn = (phrase: readonly Token[]) => phrase.filter((token) => token.kind === 'word').length;
  const sameWords = (text: string, phrase: readonly Token[]): SameWords | undefined => {
    const places = index.find(phrase).map((match) => index.placeOf(match, phrase));
    if (places.length === 0) return undefined;
    return { words: text.slice(phrase[0].start, phrase[phrase.length - 1].end).replace(/\s+/gu, ' '), places };
  };

  return {
    find(given) {
      const text = given.replace(LIST_NUMBER_RE, '');
      const phrase = phraseOf(text);
      return wordsIn(phrase) === 0 ? undefined : sameWords(text, phrase);
    },
    findLongest(given, minWords) {
      const text = given.replace(LIST_NUMBER_RE, '');
      const tokens = phraseOf(text);
      const { start, end } = longestFound(index, tokens);
      const best = tokens.slice(start, end);
      return best.length === 0 || wordsIn(best) < minWords ? undefined : sameWords(text, best);
    },
  };
}
