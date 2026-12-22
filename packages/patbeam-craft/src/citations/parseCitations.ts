export type PatentCitation =
  | {
      kind: 'paragraph';
      document: string;
      paragraphStart: number;
      paragraphEnd: number;
      raw: string;
      start: number;
      end: number;
    }
  | {
      kind: 'column-line';
      document: string;
      column: number;
      lineStart: number;
      lineEnd: number;
      raw: string;
      start: number;
      end: number;
    }
  | {
      kind: 'page-line';
      document: string;
      page: number;
      lineStart: number;
      lineEnd: number;
      raw: string;
      start: number;
      end: number;
    }
  | {
      kind: 'figure';
      document?: string;
      figures: string[];
      raw: string;
      start: number;
      end: number;
    };

export interface ReferenceNumeralOccurrence {
  numeral: string;
  term: string;
  normalizedTerm: string;
  style: 'parenthesized' | 'bare';
  raw: string;
  start: number;
  end: number;
}

export interface ReferenceNumeralEntry {
  numeral: string;
  terms: string[];
  occurrences: ReferenceNumeralOccurrence[];
}

export type ReferenceNumeralWarning =
  | {
      kind: 'numeral-multiple-terms';
      numeral: string;
      terms: string[];
      message: string;
    }
  | {
      kind: 'term-multiple-numerals';
      term: string;
      numerals: string[];
      message: string;
    };

export interface ReferenceNumeralExtractionResult {
  occurrences: ReferenceNumeralOccurrence[];
  byNumeral: Record<string, ReferenceNumeralEntry>;
  warnings: ReferenceNumeralWarning[];
}

const DOC_ID = String.raw`([DE]\d+[a-z]?)`;
const DOC_CONNECTOR = String.raw`(?:[ \t]*[,:;][ \t]*|[ \t]+\(?)(?:(?:see|cf\.?|siehe|vgl\.?|voir)[ \t]+)?`;
const RANGE_SEP = String.raw`(?:\s*[-–—]\s*|\s+(?:to|through|thru|bis|[àa])\s+)`;
const PARA_NUM = String.raw`(?:\[(\d{1,5})\]|(\d{1,5})(?!\d))`;
const PARA_KEYWORD = String.raw`(?:(?:paragraphs?|paras?|absätze|absatz|paragraphes?)[ \t]+|(?:paras?|abs|par)\.[ \t]*|§{1,2}[ \t]*)`;

// Matches:
// - D1, [0042]
// - D1, [0018]-[0021]
// - D1, para. 42
// - D2, Abs. [0018]-[0021]
// - D1, paragraphs [0031] to [0034]
const DOC_BRACKET_PARA_RE = new RegExp(
  String.raw`\b${DOC_ID}${DOC_CONNECTOR}\[(\d{1,5})\](?:${RANGE_SEP}\[(\d{1,5})\])?`,
  'gi'
);

const DOC_KEYWORD_PARA_RE = new RegExp(
  String.raw`\b${DOC_ID}${DOC_CONNECTOR}${PARA_KEYWORD}${PARA_NUM}(?:${RANGE_SEP}${PARA_NUM})?`,
  'gi'
);

// Matches:
// - D1, col. 4, l. 18-25
// - D1, column 4, lines 18 to 25
// - D1, Sp. 4, Z. 18-25 / D1, Spalte 4, Zeilen 18 bis 25
// - D1, colonne 4, lignes 18 à 25
const COL_KEYWORD = String.raw`(?:(?:columns?|colonnes?|spalten?)[ \t]+|(?:col|sp)\.[ \t]*|(?:col|sp)[ \t]+)`;
const LINE_KEYWORD = String.raw`(?:(?:lines?|zeilen?|lignes?)[ \t]+|(?:ll?|z)\.[ \t]*|(?:ll?|z)[ \t]+)`;

const DOC_COL_LINE_RE = new RegExp(
  String.raw`\b${DOC_ID}${DOC_CONNECTOR}${COL_KEYWORD}(\d{1,4})[ \t]*,?[ \t]*${LINE_KEYWORD}(\d{1,4})(?:${RANGE_SEP}(\d{1,4}))?(?!\d)`,
  'gi'
);

// Matches:
// - D1, p. 5, l. 12-15
// - D1, page 5, lines 12 to 15
// - D2, S. 5, Z. 12-15 / D2, Seite 5, Zeilen 12 bis 15
const PAGE_KEYWORD = String.raw`(?:(?:pages?|seiten?)[ \t]+|(?:pp?|s)\.[ \t]*|(?:pp?|s)[ \t]+)`;

const DOC_PAGE_LINE_RE = new RegExp(
  String.raw`\b${DOC_ID}${DOC_CONNECTOR}${PAGE_KEYWORD}(\d{1,5})[ \t]*,?[ \t]*${LINE_KEYWORD}(\d{1,4})(?:${RANGE_SEP}(\d{1,4}))?(?!\d)`,
  'gi'
);

const FIG_TOKEN = String.raw`\d{1,3}[a-zA-Z]?`;
const FIG_ITEM = String.raw`${FIG_TOKEN}(?:(?:\s*[-–—]\s*|\s+(?:to|bis|[àa])\s+)${FIG_TOKEN})?`;
const FIG_LIST_SEP = String.raw`(?:\s*,\s*(?:(?:and|und|et|or|oder|ou)\s+)?|\s+(?:and|und|et|or|oder|ou)\s+)`;
const FIG_KEYWORD = String.raw`(?:(?:figures?|figuren|figur)[ \t]+|figs?\.[ \t]*|figs?[ \t]+)`;

// Matches:
// - D1, Fig. 3
// - D2, Figur 4
// - D1, Figs. 2A and 2B
const DOC_FIGURE_RE = new RegExp(
  String.raw`\b${DOC_ID}${DOC_CONNECTOR}${FIG_KEYWORD}(${FIG_ITEM}(?:${FIG_LIST_SEP}${FIG_ITEM})*)\b`,
  'gi'
);

// Matches standalone figures:
// - Fig. 3
// - Figs. 2A and 2B
// - Figur 4
// - Figuren 1-11
const STANDALONE_FIGURE_RE = new RegExp(
  String.raw`\b${FIG_KEYWORD}(${FIG_ITEM}(?:${FIG_LIST_SEP}${FIG_ITEM})*)\b`,
  'gi'
);

const MAX_FIGURE_RANGE = 100;

function normalizeDocId(rawDoc: string): string {
  return rawDoc.slice(0, 1).toUpperCase() + rawDoc.slice(1);
}

function expandFigureList(rawList: string): string[] | null {
  const parts = rawList
    .trim()
    .split(new RegExp(FIG_LIST_SEP, 'i'))
    .map((p) => p.trim())
    .filter((p) => p.length > 0);

  if (parts.length === 0) {
    return null;
  }

  const results: string[] = [];
  const seen = new Set<string>();

  const pushUnique = (fig: string) => {
    if (!seen.has(fig)) {
      seen.add(fig);
      results.push(fig);
    }
  };

  for (const part of parts) {
    const rangeParts = part.split(/\s*[-–—]\s*|\s+(?:to|bis|[àa])\s+/i);
    if (rangeParts.length === 1) {
      if (!/^\d{1,3}[a-zA-Z]?$/.test(part)) {
        return null;
      }
      pushUnique(part);
      continue;
    }

    if (rangeParts.length === 2) {
      const [left, right] = rangeParts;
      if (/^\d{1,3}$/.test(left) && /^\d{1,3}$/.test(right)) {
        const start = Number.parseInt(left, 10);
        const end = Number.parseInt(right, 10);
        if (start < 1 || end < start || end - start > MAX_FIGURE_RANGE) {
          return null;
        }
        for (let n = start; n <= end; n++) {
          pushUnique(String(n));
        }
        continue;
      }

      const leftAlpha = /^(\d{1,3})([a-zA-Z])$/.exec(left);
      const rightAlpha = /^(\d{1,3})([a-zA-Z])$/.exec(right);
      if (leftAlpha && rightAlpha && leftAlpha[1] === rightAlpha[1]) {
        const startCode = leftAlpha[2].charCodeAt(0);
        const endCode = rightAlpha[2].charCodeAt(0);
        const sameCase =
          (startCode >= 65 && startCode <= 90 && endCode >= 65 && endCode <= 90) ||
          (startCode >= 97 && startCode <= 122 && endCode >= 97 && endCode <= 122);
        if (!sameCase || endCode < startCode || endCode - startCode > 26) {
          return null;
        }
        for (let code = startCode; code <= endCode; code++) {
          pushUnique(`${leftAlpha[1]}${String.fromCharCode(code)}`);
        }
        continue;
      }

      return null;
    }

    return null;
  }

  return results;
}

function finalizeSpan(
  text: string,
  start: number,
  rawMatch: string
): { raw: string; start: number; end: number } {
  let end = start + rawMatch.length;
  let raw = rawMatch;

  // Balance a trailing `)` only if the match itself opened a `(` without closing it
  const opens = (raw.match(/\(/g) ?? []).length;
  const closes = (raw.match(/\)/g) ?? []).length;
  if (opens > closes && text[end] === ')') {
    raw += ')';
    end += 1;
  }

  return { raw, start, end };
}

/**
 * Extracts structured patent citations (paragraphs, column/line, page/line, figures)
 * from office action or attorney reply text across EN, DE, and FR conventions.
 */
export function parsePatentCitations(text: string): PatentCitation[] {
  if (!text) {
    return [];
  }

  const candidates: PatentCitation[] = [];

  // 1. Document + column/line
  DOC_COL_LINE_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = DOC_COL_LINE_RE.exec(text)) !== null) {
    const column = Number.parseInt(match[2], 10);
    const lineStart = Number.parseInt(match[3], 10);
    const lineEnd = match[4] ? Number.parseInt(match[4], 10) : lineStart;
    if (column < 1 || lineStart < 1 || lineEnd < lineStart) {
      continue;
    }
    const span = finalizeSpan(text, match.index, match[0]);
    candidates.push({
      kind: 'column-line',
      document: normalizeDocId(match[1]),
      column,
      lineStart,
      lineEnd,
      ...span,
    });
  }

  // 2. Document + page/line
  DOC_PAGE_LINE_RE.lastIndex = 0;
  while ((match = DOC_PAGE_LINE_RE.exec(text)) !== null) {
    const page = Number.parseInt(match[2], 10);
    const lineStart = Number.parseInt(match[3], 10);
    const lineEnd = match[4] ? Number.parseInt(match[4], 10) : lineStart;
    if (page < 1 || lineStart < 1 || lineEnd < lineStart) {
      continue;
    }
    const span = finalizeSpan(text, match.index, match[0]);
    candidates.push({
      kind: 'page-line',
      document: normalizeDocId(match[1]),
      page,
      lineStart,
      lineEnd,
      ...span,
    });
  }

  // 3. Document + keyword paragraph
  DOC_KEYWORD_PARA_RE.lastIndex = 0;
  while ((match = DOC_KEYWORD_PARA_RE.exec(text)) !== null) {
    const startRaw = match[2] ?? match[3];
    const endRaw = match[4] ?? match[5];
    const paragraphStart = Number.parseInt(startRaw, 10);
    const paragraphEnd = endRaw ? Number.parseInt(endRaw, 10) : paragraphStart;
    if (paragraphStart < 1 || paragraphEnd < paragraphStart) {
      continue;
    }
    const span = finalizeSpan(text, match.index, match[0]);
    candidates.push({
      kind: 'paragraph',
      document: normalizeDocId(match[1]),
      paragraphStart,
      paragraphEnd,
      ...span,
    });
  }

  // 4. Document + bracketed paragraph (e.g. D1, [0042])
  DOC_BRACKET_PARA_RE.lastIndex = 0;
  while ((match = DOC_BRACKET_PARA_RE.exec(text)) !== null) {
    const paragraphStart = Number.parseInt(match[2], 10);
    const paragraphEnd = match[3] ? Number.parseInt(match[3], 10) : paragraphStart;
    if (paragraphStart < 1 || paragraphEnd < paragraphStart) {
      continue;
    }
    const span = finalizeSpan(text, match.index, match[0]);
    candidates.push({
      kind: 'paragraph',
      document: normalizeDocId(match[1]),
      paragraphStart,
      paragraphEnd,
      ...span,
    });
  }

  // 5. Document + figure (e.g. D1, Fig. 3)
  DOC_FIGURE_RE.lastIndex = 0;
  while ((match = DOC_FIGURE_RE.exec(text)) !== null) {
    const figures = expandFigureList(match[2]);
    if (!figures || figures.length === 0) {
      continue;
    }
    const span = finalizeSpan(text, match.index, match[0]);
    candidates.push({
      kind: 'figure',
      document: normalizeDocId(match[1]),
      figures,
      ...span,
    });
  }

  // 6. Standalone figure (e.g. Fig. 3, Figs. 2A and 2B, Figur 4)
  STANDALONE_FIGURE_RE.lastIndex = 0;
  while ((match = STANDALONE_FIGURE_RE.exec(text)) !== null) {
    const figures = expandFigureList(match[1]);
    if (!figures || figures.length === 0) {
      continue;
    }
    candidates.push({
      kind: 'figure',
      figures,
      raw: match[0],
      start: match.index,
      end: match.index + match[0].length,
    });
  }

  // Sort by start offset ascending, preferring longer (more specific) spans on overlap
  candidates.sort((a, b) => {
    if (a.start !== b.start) {
      return a.start - b.start;
    }
    return b.end - b.start - (a.end - a.start);
  });

  const resolved: PatentCitation[] = [];
  let cursor = -1;
  for (const citation of candidates) {
    if (citation.start < cursor) {
      continue;
    }
    resolved.push(citation);
    cursor = citation.end;
  }

  return resolved;
}

// ============================================================================
// Reference Numeral Extraction & Consistency Checks
// ============================================================================

const STOPWORDS = new Set<string>([
  // English
  'the',
  'a',
  'an',
  'said',
  'such',
  'this',
  'that',
  'these',
  'those',
  'each',
  'every',
  'any',
  'some',
  'its',
  'their',
  'our',
  'of',
  'in',
  'on',
  'at',
  'to',
  'for',
  'with',
  'by',
  'from',
  'into',
  'onto',
  'upon',
  'over',
  'under',
  'below',
  'above',
  'between',
  'through',
  'across',
  'around',
  'against',
  'within',
  'without',
  'as',
  'and',
  'or',
  'but',
  'is',
  'are',
  'was',
  'were',
  'be',
  'been',
  'being',
  'has',
  'have',
  'had',
  'having',
  'comprising',
  'comprises',
  'comprise',
  'including',
  'includes',
  'include',
  'containing',
  'contains',
  'contain',
  'enclosing',
  'encloses',
  'enclose',
  'mounted',
  'located',
  'disposed',
  'arranged',
  'connected',
  'coupled',
  'attached',
  'formed',
  'defined',
  'configured',
  'adapted',
  'provided',
  'positioned',
  'supported',
  'secured',
  'engaged',
  'contacts',
  'contacting',
  'adjacent',
  'wherein',
  'whereby',
  'which',
  'who',
  'whose',
  'than',
  'about',
  'approximately',
  'least',
  'most',
  'more',
  'less',
  'greater',
  'fewer',
  'equal',
  'equals',
  'nearly',
  'roughly',
  'only',
  'also',
  'then',
  'while',
  'when',
  'where',
  'if',
  'not',
  'no',
  'see',
  'cf',
  'shows',
  'show',
  'shown',
  'illustrates',
  'illustrated',
  // German
  'der',
  'die',
  'das',
  'den',
  'dem',
  'des',
  'ein',
  'eine',
  'einer',
  'eines',
  'einem',
  'einen',
  'dieser',
  'diese',
  'dieses',
  'diesem',
  'diesen',
  'solche',
  'solcher',
  'solches',
  'solchem',
  'solchen',
  'jeder',
  'jede',
  'jedes',
  'jedem',
  'jeden',
  'mit',
  'von',
  'vom',
  'zu',
  'zum',
  'zur',
  'an',
  'am',
  'auf',
  'aus',
  'bei',
  'beim',
  'durch',
  'für',
  'gegen',
  'hinter',
  'im',
  'neben',
  'ohne',
  'über',
  'um',
  'unter',
  'vor',
  'zwischen',
  'und',
  'oder',
  'aber',
  'sowie',
  'als',
  'wie',
  'ist',
  'sind',
  'war',
  'waren',
  'wird',
  'werden',
  'hat',
  'haben',
  'aufweist',
  'aufweisen',
  'umfasst',
  'umfassen',
  'umfassend',
  'gebildet',
  'angeordnet',
  'angeordneten',
  'angeordnete',
  'verbunden',
  'befestigt',
  'ausgebildet',
  'vorgesehen',
  'eingerichtet',
  'zugeordneten',
  'zugeordnete',
  'zugeordneter',
  'verschwenkbaren',
  'verschwenkbare',
  'wobei',
  'welche',
  'welcher',
  'welches',
  'dass',
  'daß',
  'jeweils',
  'zumindest',
  'wenigstens',
  'etwa',
  'ungefähr',
  'mehr',
  'weniger',
  'nicht',
  'kein',
  'keine',
  'keinen',
  'keinem',
  'keiner',
  'siehe',
  'vgl',
  'zeigt',
  'offenbart',
  'mittels',
  'sich',
  // French
  'le',
  'la',
  'les',
  'un',
  'une',
  'des',
  'du',
  'au',
  'aux',
  'ce',
  'cet',
  'cette',
  'ces',
  'ledit',
  'ladite',
  'lesdits',
  'lesdites',
  'dudit',
  'audit',
  'chaque',
  'son',
  'sa',
  'ses',
  'de',
  'à',
  'en',
  'dans',
  'sur',
  'sous',
  'par',
  'pour',
  'avec',
  'sans',
  'entre',
  'vers',
  'contre',
  'et',
  'ou',
  'mais',
  'est',
  'sont',
  'comporte',
  'comportant',
  'comprend',
  'comprenant',
  'muni',
  'munie',
  'pourvu',
  'pourvue',
  'monté',
  'montée',
  'disposé',
  'disposée',
  'relié',
  'reliée',
  'fixé',
  'fixée',
  'formé',
  'formée',
  'où',
  'qui',
  'que',
  'dont',
  'auquel',
  'laquelle',
  'environ',
  'moins',
  'plus',
  'non',
  'pas',
  'voir',
  'selon',
]);

export const NON_PART_KEYWORDS = new Set<string>([
  'claim',
  'claims',
  'anspruch',
  'ansprüche',
  'ansprüchen',
  'anspruchs',
  'revendication',
  'revendications',
  'fig',
  'figs',
  'figure',
  'figures',
  'figur',
  'figuren',
  'table',
  'tables',
  'tabelle',
  'tabellen',
  'tableau',
  'example',
  'examples',
  'beispiel',
  'beispiele',
  'exemple',
  'exemples',
  'step',
  'steps',
  'schritt',
  'schritte',
  'étape',
  'étapes',
  'equation',
  'formula',
  'page',
  'pages',
  'seite',
  'seiten',
  'line',
  'lines',
  'zeile',
  'zeilen',
  'ligne',
  'lignes',
  'col',
  'column',
  'columns',
  'spalte',
  'spalten',
  'colonne',
  'colonnes',
  'para',
  'paras',
  'paragraph',
  'paragraphs',
  'abs',
  'absatz',
  'absätze',
  'paragraphe',
  'paragraphes',
  'art',
  'article',
  'artikel',
  'rule',
  'regel',
  'règle',
  'section',
  'abschnitt',
  'point',
  'item',
  'embodiment',
  'ausführungsform',
  'mode',
  'document',
  'dokument',
  'nr',
  'no',
  'number',
  'nummer',
  'numéro',
  'version',
  'level',
  'stage',
  'phase',
  'type',
  'class',
  'group',
  'grade',
  'series',
  'model',
  'ep',
  'wo',
  'us',
  'de',
  'fr',
  'gb',
  'jp',
  'cn',
  'kr',
  'pct',
  'january',
  'february',
  'march',
  'april',
  'may',
  'june',
  'july',
  'august',
  'september',
  'october',
  'november',
  'december',
  'januar',
  'februar',
  'märz',
  'mai',
  'juni',
  'juli',
  'oktober',
  'dezember',
  'janvier',
  'février',
  'mars',
  'avril',
  'juin',
  'juillet',
  'août',
  'septembre',
  'octobre',
  'novembre',
  'décembre',
]);

const MEASUREMENT_UNITS = new Set<string>([
  'mm',
  'cm',
  'm',
  'µm',
  'um',
  'nm',
  'km',
  'in',
  'ft',
  'kg',
  'g',
  'mg',
  's',
  'ms',
  'µs',
  'us',
  'ns',
  'min',
  'h',
  'hr',
  'hrs',
  'hz',
  'khz',
  'mhz',
  'ghz',
  'v',
  'mv',
  'kv',
  'a',
  'ma',
  'w',
  'mw',
  'kw',
  'n',
  'kn',
  'pa',
  'kpa',
  'mpa',
  'gpa',
  'bar',
  'mbar',
  'psi',
  'k',
  'deg',
  'degrees',
  'grad',
  'prozent',
  'percent',
  'rpm',
  'ohm',
  'db',
  'px',
  'pt',
  'dpi',
  'kb',
  'mb',
  'gb',
  'tb',
]);

const FRENCH_ELISION_RE = /^(?:l|d|qu|s|n|c|j|m|t)['’](.+)$/i;
const MAX_TERM_WORDS = 5;

const PAREN_NUMERAL_RE = /\((\s*\d{1,3}[a-zA-Z]?'?(?:\s*,\s*\d{1,3}[a-zA-Z]?'?)*\s*)\)/g;
const BARE_NUMERAL_RE = /(?<![\p{L}\d./\-[(\u2013\u2014])(\d{1,3}[a-zA-Z]?'?)(?![\p{L}\d])/gu;

function normalizeTermForComparison(term: string): string {
  return term.trim().toLowerCase().replace(/\s+/g, ' ');
}

function stripFrenchElision(word: string): { core: string; hadElision: boolean } {
  const match = FRENCH_ELISION_RE.exec(word);
  if (match) {
    return { core: match[1], hadElision: true };
  }
  return { core: word, hadElision: false };
}

function extractPrecedingTerm(
  text: string,
  numeralStart: number
): { term: string; termStart: number } | null {
  // Walk backward past whitespace right before the numeral / parenthetical
  let end = numeralStart;
  while (end > 0 && (text[end - 1] === ' ' || text[end - 1] === '\t')) {
    end--;
  }

  if (end === 0) {
    return null;
  }

  // Must end on a letter (reject numbers like "Rule 43(7)", punctuation like ". (14)", etc.)
  const lastChar = text[end - 1];
  if (!/\p{L}/u.test(lastChar)) {
    return null;
  }

  // Find the start of the current clause segment (stop at punctuation / line breaks)
  let clauseStart = end;
  while (clauseStart > 0) {
    const ch = text[clauseStart - 1];
    if (/[.,;:!?()[\]{}"„“”\n\r/—–]/.test(ch)) {
      break;
    }
    clauseStart--;
  }

  const clause = text.slice(clauseStart, end);

  // Extract word tokens with their offsets inside `clause`
  const tokenRe = /[\p{L}\d]+(?:[-'’][\p{L}\d]+)*/gu;
  const tokens: Array<{ raw: string; start: number; end: number }> = [];
  let tokMatch: RegExpExecArray | null;
  while ((tokMatch = tokenRe.exec(clause)) !== null) {
    tokens.push({
      raw: tokMatch[0],
      start: clauseStart + tokMatch.index,
      end: clauseStart + tokMatch.index + tokMatch[0].length,
    });
  }

  if (tokens.length === 0) {
    return null;
  }

  const collected: Array<{ text: string; start: number }> = [];

  for (let i = tokens.length - 1; i >= 0 && collected.length < MAX_TERM_WORDS; i--) {
    const token = tokens[i];
    const { core, hadElision } = stripFrenchElision(token.raw);
    const lower = core.toLowerCase();

    // Stop if token contains digits or is a stopword or structural non-part keyword
    if (/\d/.test(core) || STOPWORDS.has(lower) || NON_PART_KEYWORDS.has(lower)) {
      break;
    }

    // Single-letter token immediately before numeral (e.g. "x 14") is not a valid term head
    if (collected.length === 0 && core.length < 2) {
      return null;
    }

    const tokenStart = hadElision ? token.end - core.length : token.start;
    collected.push({ text: core, start: tokenStart });

    // French elision ("l'élément", "d'un") marks a determiner boundary; stop going further left
    if (hadElision) {
      break;
    }
  }

  if (collected.length === 0) {
    return null;
  }

  collected.reverse();
  const term = collected.map((c) => c.text).join(' ').trim();

  // Require at least 2 letters total
  const letterCount = (term.match(/\p{L}/gu) ?? []).length;
  if (letterCount < 2) {
    return null;
  }

  return {
    term,
    termStart: collected[0].start,
  };
}

function isFollowedByUnitOrDateOrDecimal(text: string, afterEnd: number): boolean {
  const rest = text.slice(afterEnd);
  if (!rest) {
    return false;
  }

  // Decimal, fraction, percentage, degree sign, or numeric range right after numeral
  if (/^(?:[.,]\d|\/\d|[-–—]\d|\s*%|\s*°)/.test(rest)) {
    return true;
  }

  // Space + measurement unit or month name
  const nextWordMatch = /^[ \t]+([\p{L}µ]+)/u.exec(rest);
  if (nextWordMatch) {
    const nextLower = nextWordMatch[1].toLowerCase();
    if (MEASUREMENT_UNITS.has(nextLower) || NON_PART_KEYWORDS.has(nextLower)) {
      return true;
    }
  }

  return false;
}

function isInsideBracketsOrParens(text: string, index: number): boolean {
  // Scan backward to nearest unmatched `(`, `)`, `[`, `]` on the same line
  for (let i = index - 1; i >= 0; i--) {
    const ch = text[i];
    if (ch === '\n' || ch === '\r') {
      return false;
    }
    if (ch === ')' || ch === ']') {
      return false;
    }
    if (ch === '(' || ch === '[') {
      return true;
    }
  }
  return false;
}

/**
 * Extracts `"term (14)"` and `"term 14"` reference numeral pairs from patent description text
 * and flags consistency warnings without guessing:
 * - `numeral-multiple-terms`: one numeral assigned to two or more distinct terms
 * - `term-multiple-numerals`: one term assigned to two or more distinct numerals
 */
export function extractReferenceNumerals(
  descriptionText: string
): ReferenceNumeralExtractionResult {
  if (!descriptionText) {
    return {
      occurrences: [],
      byNumeral: {},
      warnings: [],
    };
  }

  const occurrences: ReferenceNumeralOccurrence[] = [];
  const consumedRanges: Array<{ start: number; end: number }> = [];

  // 1. Extract parenthesized pairs: `term (14)` or `term (22a, 62a)`
  PAREN_NUMERAL_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = PAREN_NUMERAL_RE.exec(descriptionText)) !== null) {
    const parenStart = match.index;
    const parenEnd = match.index + match[0].length;
    const extracted = extractPrecedingTerm(descriptionText, parenStart);
    if (!extracted) {
      continue;
    }

    const numerals = match[1]
      .split(',')
      .map((s) => s.trim())
      .filter((s) => s.length > 0);

    const normalizedTerm = normalizeTermForComparison(extracted.term);
    const raw = descriptionText.slice(extracted.termStart, parenEnd);

    for (const numeral of numerals) {
      occurrences.push({
        numeral,
        term: extracted.term,
        normalizedTerm,
        style: 'parenthesized',
        raw,
        start: extracted.termStart,
        end: parenEnd,
      });
    }

    consumedRanges.push({ start: parenStart, end: parenEnd });
  }

  // 2. Extract bare pairs: `term 14`, `valve seat 16a`
  BARE_NUMERAL_RE.lastIndex = 0;
  while ((match = BARE_NUMERAL_RE.exec(descriptionText)) !== null) {
    const numStart = match.index;
    const numEnd = match.index + match[0].length;

    // Skip anything inside parentheticals/brackets or already consumed
    if (
      consumedRanges.some((r) => numStart >= r.start && numStart < r.end) ||
      isInsideBracketsOrParens(descriptionText, numStart)
    ) {
      continue;
    }

    // Must be preceded by at least one space/tab (not directly attached to punctuation)
    if (numStart === 0 || (descriptionText[numStart - 1] !== ' ' && descriptionText[numStart - 1] !== '\t')) {
      continue;
    }

    if (isFollowedByUnitOrDateOrDecimal(descriptionText, numEnd)) {
      continue;
    }

    const extracted = extractPrecedingTerm(descriptionText, numStart);
    if (!extracted) {
      continue;
    }

    const numeral = match[1];
    const normalizedTerm = normalizeTermForComparison(extracted.term);
    const raw = descriptionText.slice(extracted.termStart, numEnd);

    occurrences.push({
      numeral,
      term: extracted.term,
      normalizedTerm,
      style: 'bare',
      raw,
      start: extracted.termStart,
      end: numEnd,
    });
  }

  occurrences.sort((a, b) => {
    if (a.start !== b.start) {
      return a.start - b.start;
    }
    return a.numeral.localeCompare(b.numeral);
  });

  // Group by numeral and by normalized term to compute deterministic consistency warnings
  const byNumeral: Record<string, ReferenceNumeralEntry> = {};
  const numeralToNormalizedTerms = new Map<string, Map<string, string>>();
  const termToNumerals = new Map<string, { displayTerm: string; numerals: Set<string> }>();

  for (const occ of occurrences) {
    let entry = byNumeral[occ.numeral];
    if (!entry) {
      entry = {
        numeral: occ.numeral,
        terms: [],
        occurrences: [],
      };
      byNumeral[occ.numeral] = entry;
    }
    entry.occurrences.push(occ);

    let termMap = numeralToNormalizedTerms.get(occ.numeral);
    if (!termMap) {
      termMap = new Map<string, string>();
      numeralToNormalizedTerms.set(occ.numeral, termMap);
    }
    if (!termMap.has(occ.normalizedTerm)) {
      termMap.set(occ.normalizedTerm, occ.term);
      entry.terms.push(occ.term);
    }

    let termRecord = termToNumerals.get(occ.normalizedTerm);
    if (!termRecord) {
      termRecord = { displayTerm: occ.term, numerals: new Set<string>() };
      termToNumerals.set(occ.normalizedTerm, termRecord);
    }
    termRecord.numerals.add(occ.numeral);
  }

  const warnings: ReferenceNumeralWarning[] = [];

  for (const [numeral, termMap] of numeralToNormalizedTerms.entries()) {
    if (termMap.size > 1) {
      const terms = Array.from(termMap.values());
      warnings.push({
        kind: 'numeral-multiple-terms',
        numeral,
        terms,
        message: `Reference numeral ${numeral} is used for multiple distinct terms: ${terms
          .map((t) => `"${t}"`)
          .join(', ')}`,
      });
    }
  }

  for (const { displayTerm, numerals } of termToNumerals.values()) {
    if (numerals.size > 1) {
      const numeralList = Array.from(numerals);
      warnings.push({
        kind: 'term-multiple-numerals',
        term: displayTerm,
        numerals: numeralList,
        message: `Term "${displayTerm}" is assigned to multiple distinct reference numerals: ${numeralList.join(
          ', '
        )}`,
      });
    }
  }

  return {
    occurrences,
    byNumeral,
    warnings,
  };
}
