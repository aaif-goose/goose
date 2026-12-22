import { indexSource, type BasisPlace, type BasisSourceText } from './source.js';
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

/** Finds words in a document with the rules of the basis check, so the two never disagree. */
export function createWordFinder(source: BasisSourceText): WordFinder {
  const all = source.kind === 'pdf' ? source.pages.map((page) => page.text).join('\n') : source.paragraphs.join('\n');
  const index = indexSource(source, detectBasisLanguage(all));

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
      let best: Token[] = [];
      for (let start = 0; start + best.length < tokens.length; start += 1) {
        if (tokens[start].kind === 'mark') continue;
        let end = start + best.length + 1;
        while (end <= tokens.length && index.find(tokens.slice(start, end), 1).length > 0) {
          if (tokens[end - 1].kind !== 'mark') best = tokens.slice(start, end);
          end += 1;
        }
      }
      return best.length === 0 || wordsIn(best) < minWords ? undefined : sameWords(text, best);
    },
  };
}
