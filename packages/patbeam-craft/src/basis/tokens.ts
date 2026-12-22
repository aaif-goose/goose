import { NON_PART_KEYWORDS } from '../citations/parseCitations.js';

/**
 * The words of a text as the basis check compares them.
 *
 * A comparison can fail in two ways. A missed match costs the attorney a look. A false "Same words"
 * can cost the patent. So each unclear case here keeps the difference: the texts then do not match.
 */

export type BasisLanguage = 'en' | 'de' | 'fr' | 'unknown';

export interface Token {
  kind: 'word' | 'number' | 'mark';
  /** The spellings that are equal. A word with a line-end hyphen has two: with and without the hyphen. */
  forms: string[];
  /** `[start, end)` in the text. */
  start: number;
  end: number;
  /** A bare reference sign or a line number in the source. A match can go past it. */
  skippable?: boolean;
}

/** The token that no match goes past. */
export const BARRIER = '\u0000';

const DASH = '\\-\\u2010-\\u2015\\u2212';
const LETTER = '\\p{L}\\p{M}\\p{Nd}\\u2080-\\u2089';
const SOFT = '\\u00ad\\s*';
const CONJUNCTION = '(?:and|or|und|oder|bzw|et|ou)(?![\\p{L}])';
const WORD = `[${LETTER}]+(?:(?:${SOFT}|['’ʼ]|[${DASH}]|[${DASH}][ \\t]*\\r?\\n[ \\t]*(?!${CONJUNCTION}))[${LETTER}]+)*`;

const TOKEN_RE = new RegExp(
  [
    `(?<barrier>\\n[ \\t]*\\n\\s*)`,
    `(?<paragraph>\\[\\d{3,5}\\])`,
    `(?<superscript>[\\u2070-\\u207b\\u00b2\\u00b3\\u00b9]+)`,
    `(?<measure>\\d+(?:[.,]\\d+)*(?=(?:mm|cm|km|[µμ]m|nm|kg|mg|ml|ms|min|[kMG]?Hz|k?V|m?A|kW|k?N|[kMGh]?Pa|m?bar)(?![\\p{L}\\p{M}\\d])))`,
    `(?<number>\\d+(?:[.,]\\d+)*)(?![.,]?\\d|[\\p{L}\\p{M}\\u2080-\\u2089])`,
    `(?<word>${WORD})`,
    `(?<mark>[^\\s\\u00ad])`,
  ].join('|'),
  'gu',
);

const LIGATURES: Record<string, string> = { ﬀ: 'ff', ﬁ: 'fi', ﬂ: 'fl', ﬃ: 'ffi', ﬄ: 'ffl', ﬅ: 'st', ﬆ: 'st' };
const SUPERSCRIPTS = '⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻';
const SUPERSCRIPT_PLAIN = '0123456789+-';

const ARTICLES: Record<BasisLanguage, ReadonlySet<string>> = {
  en: new Set(['a', 'an', 'the']),
  de: new Set(['der', 'die', 'das', 'den', 'dem', 'des', 'ein', 'eine', 'einen', 'einem', 'einer', 'eines']),
  fr: new Set(['le', 'la', 'les', 'un', 'une']),
  unknown: new Set(),
};

const FRENCH_ELISION_RE = /^(l|d|qu|s|n|c|j|m|t|jusqu|lorsqu|puisqu)(['’ʼ])(.+)$/isu;

/** With a space before the letter, only letters that are no unit: "(11 a)" is a sign, "(5 m)" is a length. */
const SIGN = String.raw`\d{1,4}(?:[a-zA-Z]|\s[abcef])?['’′]*`;

/** `(14)`, `(14a, 16')`: only signs in the parentheses, after a word that can name a part. */
const SIGNS_IN_PARENTHESES_RE = new RegExp(
  String.raw`(?<before>[\p{L}\p{M}]+)(?<gap>\s*)\(\s*${SIGN}(?:\s*[,;]\s*${SIGN})*\s*\)(?!\s*(?:%|°))`,
  'gu',
);

/** "Formula (1)" and "formula (2)" are different things, so these numbers are not reference signs. */
const NUMBERED_THINGS = new Set(['formel', 'formeln', 'formulae', 'formulas', 'formule', 'formules', 'equations', 'gleichung', 'gleichungen', 'équation', 'équations', 'verbindung', 'compound', 'compounds', 'composé', 'variant', 'variante', 'stufe']);

/** The same number of UTF-16 units, so that each offset stays correct. */
export function toSuperscript(text: string): string {
  return text.replace(/[0-9+\-−]/g, (char) => SUPERSCRIPTS[SUPERSCRIPT_PLAIN.indexOf(char === '−' ? '-' : char)]);
}

function plainSpelling(raw: string): string {
  return raw
    .replace(/\u00ad\s*/g, '')
    .replace(/[ﬀ-ﬆ]/g, (char) => LIGATURES[char])
    .replace(/[₀-₉]/g, (char) => String(char.charCodeAt(0) - 0x2080))
    .replace(/['’ʼ]/g, "'")
    .replace(/µ/g, 'μ')
    .normalize('NFC');
}

function wordForms(raw: string, keepCase: boolean): string[] {
  const parts = plainSpelling(raw).split(new RegExp(`[${DASH}][ \\t]*\\r?\\n[ \\t]*`, 'u'));
  let forms = [parts[0]];
  for (const part of parts.slice(1)) {
    forms = parts.length > 4 ? [`${forms[0]}-${part}`] : forms.flatMap((form) => [`${form}-${part}`, `${form}${part}`]);
  }
  return forms.map((form) => {
    const dashed = form.replace(new RegExp(`[${DASH}]`, 'gu'), '-');
    return keepCase ? dashed : dashed.toLowerCase();
  });
}

/**
 * The spellings of a word that a line end divides, each with its forms: "semi-conducteur" and
 * "semiconducteur". Empty for a word on one line.
 */
export function joinedSpellings(raw: string): { text: string; forms: string[] }[] {
  const parts = raw.split(new RegExp(`([${DASH}])[ \\t]*\\r?\\n[ \\t]*`, 'u'));
  if (parts.length === 1 || parts.length > 7) return [];
  let texts = [parts[0]];
  for (let at = 1; at < parts.length; at += 2) texts = texts.flatMap((text) => [`${text}${parts[at]}${parts[at + 1]}`, `${text}${parts[at + 1]}`]);
  return texts.map((text) => ({ text, forms: wordForms(text, false) }));
}

function markForm(raw: string): string {
  if (/["“”„‟«»]/.test(raw)) return '"';
  if (/['‘’‚‛‹›′]/.test(raw)) return "'";
  if (new RegExp(`[${DASH}]`, 'u').test(raw)) return '-';
  return raw;
}

function signRanges(text: string): [number, number][] {
  const ranges: [number, number][] = [];
  for (const match of text.matchAll(SIGNS_IN_PARENTHESES_RE)) {
    const { before, gap } = match.groups as { before: string; gap: string };
    const word = before.toLowerCase();
    if (NON_PART_KEYWORDS.has(word) || NUMBERED_THINGS.has(word)) continue;
    ranges.push([match.index + before.length + gap.length, match.index + match[0].length]);
  }
  return ranges;
}

function splitElision(token: Token, raw: string): Token[] {
  const match = FRENCH_ELISION_RE.exec(raw);
  if (!match) return [token];
  const at = token.start + match[1].length + match[2].length;
  return [
    { kind: 'word', forms: [`${match[1].toLowerCase()}'`], start: token.start, end: at },
    { kind: 'word', forms: wordForms(match[3], false), start: at, end: token.end },
  ];
}

/** "Vitamin A" and "step a)" hold no article. An article stands before a word. */
function isArticle(tokens: Token[], index: number, text: string, language: BasisLanguage): boolean {
  const token = tokens[index];
  if (token.kind !== 'word') return false;
  if (language === 'fr' && token.forms[0] === "l'") return true;
  const word = text.slice(token.start, token.end);
  if (!ARTICLES[language].has(word.toLowerCase())) return false;
  const next = tokens[index + 1];
  if (!next || next.kind === 'mark') return false;
  if (language !== 'en' || word.toLowerCase() !== 'a') return true;
  const previous = tokens[index - 1];
  if (word === 'A') return !previous || ['.', ':', ';', BARRIER].includes(previous.forms[0]) || previous.forms[0].startsWith('[');
  return !previous || !NON_PART_KEYWORDS.has(previous.forms[0]);
}

/** The tokens of a text with no articles and no reference signs in parentheses. */
export function tokenize(text: string, language: BasisLanguage): Token[] {
  const signs = signRanges(text);
  let sign = 0;
  const all: Token[] = [];
  for (const match of text.matchAll(TOKEN_RE)) {
    const start = match.index;
    const end = start + match[0].length;
    while (sign < signs.length && signs[sign][1] <= start) sign += 1;
    if (sign < signs.length && start >= signs[sign][0]) continue;
    const groups = match.groups as Record<string, string | undefined>;
    const raw = match[0];
    if (groups.barrier !== undefined) all.push({ kind: 'mark', forms: [BARRIER], start, end });
    else if (groups.word !== undefined) {
      // "MPa" and "mPa", or the variables "T" and "t", differ only in the letter case.
      const isUnit = all.at(-1)?.kind === 'number' && raw.length <= 4;
      const token: Token = { kind: 'word', forms: wordForms(raw, isUnit || raw.length === 1), start, end };
      all.push(...(language === 'fr' ? splitElision(token, raw) : [token]));
    } else if (groups.number !== undefined || groups.measure !== undefined) {
      all.push({ kind: 'number', forms: [raw], start, end });
    } else if (groups.superscript !== undefined) {
      const plain = [...raw].map((char) => SUPERSCRIPT_PLAIN[SUPERSCRIPTS.indexOf(char)] ?? char).join('');
      all.push({ kind: 'mark', forms: [`^${plain}`], start, end });
    } else all.push({ kind: 'mark', forms: [groups.paragraph ?? markForm(raw)], start, end });
  }
  return all.filter((_token, index) => !isArticle(all, index, text, language));
}

const LANGUAGE_WORDS: Record<Exclude<BasisLanguage, 'unknown'>, ReadonlySet<string>> = {
  en: new Set(['the', 'of', 'and', 'with', 'is', 'are', 'by', 'to', 'wherein', 'which', 'comprising', 'claim']),
  de: new Set(['der', 'das', 'und', 'mit', 'ist', 'sind', 'nach', 'wobei', 'ein', 'eine', 'einem', 'einer', 'anspruch', 'dadurch']),
  fr: new Set(['le', 'la', 'les', 'et', 'avec', 'est', 'sont', 'selon', 'dans', 'une', 'du', 'lequel', 'laquelle', 'revendication']),
};

/** The language with clearly the most function words, else `unknown`. */
export function detectBasisLanguage(text: string): BasisLanguage {
  const scores = { en: 0, de: 0, fr: 0 };
  for (const [word] of text.toLowerCase().matchAll(/\p{L}+/gu)) {
    for (const language of ['en', 'de', 'fr'] as const) if (LANGUAGE_WORDS[language].has(word)) scores[language] += 1;
  }
  const [first, second] = (['en', 'de', 'fr'] as const).map((language) => ({ language, score: scores[language] })).sort((a, b) => b.score - a.score);
  return first.score >= 3 && first.score >= second.score * 2 ? first.language : 'unknown';
}
