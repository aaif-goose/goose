export type ClaimLanguage = 'en' | 'de' | 'fr' | 'unknown';
export type ClaimDependencyStatus = 'parsed' | 'unparsed';

export interface ParsedClaim {
  number: number;
  text: string;
  isIndependent: boolean;
  parents: number[];
  dependencyStatus: ClaimDependencyStatus;
  language: ClaimLanguage;
  charStart: number;
  charEnd: number;
}

interface RawClaimSegment {
  number: number;
  text: string;
  charStart: number;
  charEnd: number;
}

interface ClaimStartCandidate {
  lineIndex: number;
  charOffset: number;
  indent: number;
  hasKeyword: boolean;
  number: number;
  punct: string;
  bodyStartOffset: number;
}

const CLAIM_START_LINE_RE =
  /^([ \t]*)(?:(Claim|Anspruch|Revendication)[ \t]+)?(\d{1,3})[ \t]*([.):])(?:[ \t]+(.*))?$/i;

const MAX_EXPANDED_RANGE = 500;
const MAX_NON_KEYWORD_NUMBER_JUMP = 50;

function splitRawClaims(input: string): RawClaimSegment[] {
  const normalized = input.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  if (!normalized.trim()) {
    return [];
  }

  const lines = normalized.split('\n');
  const lineOffsets: number[] = [];
  let offset = 0;
  for (const line of lines) {
    lineOffsets.push(offset);
    offset += line.length + 1;
  }

  const candidates: ClaimStartCandidate[] = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const match = CLAIM_START_LINE_RE.exec(line);
    if (!match) {
      continue;
    }

    const indent = match[1].length;
    const hasKeyword = Boolean(match[2]);
    const number = Number.parseInt(match[3], 10);
    const punct = match[4];
    const rest = match[5] ?? '';

    // Reject `:` unless an explicit Claim/Anspruch/Revendication keyword precedes the number
    if (punct === ':' && !hasKeyword) {
      continue;
    }

    if (!Number.isInteger(number) || number < 1) {
      continue;
    }

    // Reject heading lines like "1.1 ..." (already rejected by regex because no space after `.`)
    // and reject lines that look like standalone section numbers without body if next line is also a header.
    const prefixLength = line.length - rest.length;
    candidates.push({
      lineIndex: i,
      charOffset: lineOffsets[i],
      indent,
      hasKeyword,
      number,
      punct,
      bodyStartOffset: lineOffsets[i] + prefixLength,
    });
  }

  if (candidates.length === 0) {
    return [];
  }

  // Pick the first plausible claim start (prefer claim 1 if present, else first candidate)
  const firstOneIndex = candidates.findIndex((c) => c.number === 1);
  const startIdx = firstOneIndex !== -1 ? firstOneIndex : 0;
  const baseIndent = candidates[startIdx].indent;
  const basePunct = candidates[startIdx].punct;

  const selected: ClaimStartCandidate[] = [candidates[startIdx]];

  for (let i = startIdx + 1; i < candidates.length; i++) {
    const cand = candidates[i];
    const prev = selected[selected.length - 1];

    // Claim numbers must strictly increase
    if (cand.number <= prev.number) {
      continue;
    }

    // Guard against huge unkeyworded jumps (e.g. a wrapped number "250." in text)
    if (!cand.hasKeyword && cand.number - prev.number > MAX_NON_KEYWORD_NUMBER_JUMP) {
      continue;
    }

    // Guard against indented sub-items (e.g. "   2) cooling;" inside Claim 1 when claims use "1.")
    if (cand.indent > baseIndent + 1 && !cand.hasKeyword && cand.punct !== basePunct) {
      continue;
    }

    // If an indented candidate without keyword has a later sibling with the same number at baseIndent,
    // treat this one as an indented sub-list item rather than a claim start.
    if (cand.indent > baseIndent && !cand.hasKeyword) {
      const hasLaterTopLevelSameNumber = candidates
        .slice(i + 1)
        .some((later) => later.number === cand.number && later.indent <= baseIndent);
      if (hasLaterTopLevelSameNumber) {
        continue;
      }
    }

    selected.push(cand);
  }

  const segments: RawClaimSegment[] = [];

  for (let i = 0; i < selected.length; i++) {
    const current = selected[i];
    const nextOffset = i + 1 < selected.length ? selected[i + 1].charOffset : normalized.length;
    const rawSlice = normalized.slice(current.bodyStartOffset, nextOffset);
    const trimmed = rawSlice.trim();

    segments.push({
      number: current.number,
      text: trimmed,
      charStart: current.charOffset,
      charEnd: current.bodyStartOffset + rawSlice.trimEnd().length,
    });
  }

  return segments;
}

interface MatchedSpan {
  start: number;
  end: number;
  parents: number[];
  valid: boolean;
  language: ClaimLanguage;
}

type RangeLanguage = 'en' | 'de' | 'fr';

const NUMBER_ITEM_PATTERNS: Record<RangeLanguage, string> = {
  en: String.raw`\d+(?:\s*(?:to|through|thru|[-–—])\s*\d+)?`,
  de: String.raw`\d+(?:\s*(?:bis|[-–—])\s*\d+)?`,
  fr: String.raw`\d+(?:\s*(?:[àa]|[-–—])\s*\d+)?`,
};

const LIST_SEPARATOR_PATTERNS: Record<RangeLanguage, string> = {
  en: String.raw`(?:\s*,\s*(?:(?:or|and\/or|and)\s+)?|\s+(?:or|and\/or|and)\s+)(?:claims?\s+)?`,
  de: String.raw`(?:\s*,\s*(?:(?:oder|und\/oder|und|bzw\.?)\s+)?|\s+(?:oder|und\/oder|und|bzw\.?)\s+)(?:Anspr(?:uch|üche|üchen|uchs)\s+)?`,
  fr: String.raw`(?:\s*,\s*(?:(?:ou|et\/ou|et)\s+)?|\s+(?:ou|et\/ou|et)\s+)(?:(?:la\s+revendication|les\s+revendications|revendications?)\s+)?`,
};

function buildNumberListPattern(lang: RangeLanguage): string {
  const item = NUMBER_ITEM_PATTERNS[lang];
  const sep = LIST_SEPARATOR_PATTERNS[lang];
  return `(${item}(?:${sep}${item})*)`;
}

const EN_NUMBERED_RE = new RegExp(
  String.raw`\b(?:according\s+to|as\s+claimed\s+in|as\s+defined\s+in|as\s+set\s+forth\s+in|as\s+recited\s+in|in\s+accordance\s+with|dependent\s+(?:on|upon)|of)\s+(?:(?:any\s+(?:one\s+)?of\s+|one\s+of\s+)?(?:the\s+)?claims?)\s+${buildNumberListPattern('en')}\b`,
  'gi'
);

const EN_ALL_PRECEDING_RE =
  /\b(?:according\s+to|as\s+claimed\s+in|as\s+defined\s+in|as\s+set\s+forth\s+in|as\s+recited\s+in|in\s+accordance\s+with|dependent\s+(?:on|upon)|of)\s+(?:any\s+(?:one\s+)?(?:of\s+the\s+)?(?:preceding|previous)\s+claims?|(?:one\s+of\s+)?the\s+(?:preceding|previous)\s+claims)\b/gi;

const EN_SINGLE_PRECEDING_RE =
  /\b(?:according\s+to|as\s+claimed\s+in|as\s+defined\s+in|as\s+set\s+forth\s+in|as\s+recited\s+in|in\s+accordance\s+with|dependent\s+(?:on|upon)|of)\s+the\s+(?:preceding|previous)\s+claim\b/gi;

const DE_NUMBERED_RE = new RegExp(
  String.raw`\b(?:(?:nach|gemäß|gemaess|entsprechend|laut|abhängig\s+von)\s+(?:(?:einem|einer|eines)\s+der\s+Anspr(?:üche|üchen)|(?:den|der)\s+Anspr(?:üchen|üche)|(?:dem|des)\s+Anspr(?:uch|uchs|uche)|Anspr(?:uch|üche|üchen))|(?:des\s+Anspr(?:uchs|uches)|der\s+Anspr(?:üche|üchen)))\s+${buildNumberListPattern('de')}\b`,
  'gi'
);

const DE_ALL_PRECEDING_RE =
  /\b(?:nach|gemäß|gemaess|entsprechend|laut)\s+(?:(?:einem|einer|eines)\s+der\s+(?:vorhergehenden|vorangehenden|vorstehenden)\s+Anspr(?:üche|üchen)|den\s+(?:vorhergehenden|vorangehenden|vorstehenden)\s+Anspr(?:üchen|üche))\b/gi;

const DE_SINGLE_PRECEDING_RE =
  /\b(?:nach|gemäß|gemaess|entsprechend|laut)\s+(?:dem\s+)?(?:vorhergehenden|vorangehenden|vorstehenden)\s+Anspruch\b/gi;

const FR_NUMBERED_RE = new RegExp(
  String.raw`\b(?:(?:selon|suivant|conform[ée]ment\s+[àa]|tel(?:le)?s?\s+que\s+revendiqu[ée](?:e)?s?\s+dans|d['’]apr[èe]s)\s+(?:l['’]une\s+(?:quelconque\s+)?des\s+revendications|une\s+(?:quelconque\s+)?des\s+revendications|les\s+revendications|la\s+revendication|revendications?)|de\s+la\s+revendication|des\s+revendications)\s+${buildNumberListPattern('fr')}\b`,
  'gi'
);

const FR_ALL_PRECEDING_RE =
  /\b(?:(?:selon|suivant|conform[ée]ment\s+[àa]|d['’]apr[èe]s)\s+(?:l['’]une\s+(?:quelconque\s+)?des\s+revendications\s+pr[ée]c[ée]dentes|une\s+(?:quelconque\s+)?des\s+revendications\s+pr[ée]c[ée]dentes|les\s+revendications\s+pr[ée]c[ée]dentes|une\s+revendication\s+pr[ée]c[ée]dente)|des\s+revendications\s+pr[ée]c[ée]dentes)\b/gi;

const FR_SINGLE_PRECEDING_RE =
  /\b(?:(?:selon|suivant|conform[ée]ment\s+[àa]|d['’]apr[èe]s)\s+la|de\s+la)\s+revendication\s+pr[ée]c[ée]dente\b/gi;

const RANGE_SPLIT_RE: Record<RangeLanguage, RegExp> = {
  en: /\s*(?:to|through|thru|[-–—])\s*/i,
  de: /\s*(?:bis|[-–—])\s*/i,
  fr: /\s*(?:[àa]|[-–—])\s*/i,
};

const LIST_SPLIT_RE: Record<RangeLanguage, RegExp> = {
  en: /(?:\s*,\s*(?:(?:or|and\/or|and)\s+)?|\s+(?:or|and\/or|and)\s+)(?:claims?\s+)?/i,
  de: /(?:\s*,\s*(?:(?:oder|und\/oder|und|bzw\.?)\s+)?|\s+(?:oder|und\/oder|und|bzw\.?)\s+)(?:Anspr(?:uch|üche|üchen|uchs)\s+)?/i,
  fr: /(?:\s*,\s*(?:(?:ou|et\/ou|et)\s+)?|\s+(?:ou|et\/ou|et)\s+)(?:(?:la\s+revendication|les\s+revendications|revendications?)\s+)?/i,
};

function expandNumberList(rawList: string, lang: RangeLanguage): number[] | null {
  const parts = rawList
    .trim()
    .split(LIST_SPLIT_RE[lang])
    .map((p) => p.trim())
    .filter((p) => p.length > 0);

  if (parts.length === 0) {
    return null;
  }

  const expanded: number[] = [];

  for (const part of parts) {
    if (/^\d+$/.test(part)) {
      const value = Number.parseInt(part, 10);
      if (value < 1) {
        return null;
      }
      expanded.push(value);
      continue;
    }

    const rangeParts = part.split(RANGE_SPLIT_RE[lang]);
    if (rangeParts.length === 2 && /^\d+$/.test(rangeParts[0]) && /^\d+$/.test(rangeParts[1])) {
      const start = Number.parseInt(rangeParts[0], 10);
      const end = Number.parseInt(rangeParts[1], 10);
      if (start < 1 || end < start || end - start > MAX_EXPANDED_RANGE) {
        return null;
      }
      for (let n = start; n <= end; n++) {
        expanded.push(n);
      }
      continue;
    }

    return null;
  }

  return expanded;
}

const CANCELLED_CLAIM_RE =
  /^\(?(\s*claim\s+)?(cancel(?:led|ed)|deleted|omitted|gestrichen|entfällt|supprim[ée]e?s?|annul[ée]e?s?)\s*\)?\.?$/i;

const GERMAN_IDIOM_IN_ANSPRUCH_RE = /\bin\s+Anspruch\s+(?:nehmen|nimmt|genommen|nahm|nehmend)\b/gi;

const UNPARSED_DEPENDENCY_SIGNALS: RegExp[] = [
  // English claim-reference signals
  /\bclaims?\b/i,
  /\bclaimed\s+in\b/i,
  /\bdependent\s+(?:on|upon)\b/i,
  /\b(?:according\s+to|as\s+defined\s+in|as\s+recited\s+in|as\s+set\s+forth\s+in|in\s+accordance\s+with)\s+(?:the\s+)?(?:preceding|previous|foregoing|above)\b/i,
  // German claim-reference signals (including compound nouns like Verfahrensansprüche)
  /[A-Za-zÄÖÜäöüß]*anspr(?:uch|üche|üchen|uchs)\b/i,
  /\b(?:nach|gemäß|gemaess)\s+(?:einem\s+der\s+)?(?:vorhergehenden|vorangehenden|vorstehenden|obigen|vorigen)\b/i,
  /\babhängig\s+von\b/i,
  // French claim-reference signals
  /\brevendications?\b/i,
  /\bd[ée]pendant(?:e|es|s)?\s+(?:de|des|du)\b/i,
  /\b(?:selon|suivant|conform[ée]ment\s+[àa])\s+(?:l['’]une\s+(?:quelconque\s+)?des\s+)?(?:pr[ée]c[ée]dentes?|ci-dessus)\b/i,
];

// Detects broken trailing continuations immediately after a parsed reference,
// e.g. "according to claim 1 or the foregoing", "nach Anspruch 1 oder obigen".
const TRAILING_BROKEN_CONTINUATION_RE =
  /^\s*(?:,\s*)?(?:or|and|and\/or|oder|und|ou|et)\s+(?:(?:any|one|all|the|einem|den|dem|l['’]une|la|les)\s+)*(?:preceding|previous|foregoing|above|other|vorhergehenden|vorangehenden|vorstehenden|obigen|vorigen|pr[ée]c[ée]dentes?|ci-dessus|claim|anspruch|revendication)/i;

function hasUnparsedDependencySignal(residualText: string): boolean {
  const sanitized = residualText.replace(GERMAN_IDIOM_IN_ANSPRUCH_RE, ' ');
  return UNPARSED_DEPENDENCY_SIGNALS.some((re) => re.test(sanitized));
}

function detectFallbackLanguage(text: string): ClaimLanguage {
  if (
    /\b(?:umfassend|dadurch\s+gekennzeichnet|wobei|einem\s+[A-ZÄÖÜ]|aufweist|Anspruch|Ansprüche)\b/.test(
      text
    )
  ) {
    return 'de';
  }
  if (
    /\b(?:comprenant|caract[ée]ris[ée]|proc[ée]d[ée]|dispositif|revendication|selon\s+l['’])\b/i.test(
      text
    )
  ) {
    return 'fr';
  }
  if (/\b(?:comprising|wherein|configured\s+to|further\s+comprising|a\s+method|claim)\b/i.test(text)) {
    return 'en';
  }
  return 'unknown';
}

function collectNumberedSpans(
  text: string,
  regex: RegExp,
  lang: RangeLanguage,
  out: MatchedSpan[]
): void {
  regex.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(text)) !== null) {
    const rawList = match[1];
    const expanded = expandNumberList(rawList, lang);
    out.push({
      start: match.index,
      end: match.index + match[0].length,
      parents: expanded ?? [],
      valid: expanded !== null && expanded.length > 0,
      language: lang,
    });
  }
}

function collectPrecedingSpans(
  text: string,
  regex: RegExp,
  lang: RangeLanguage,
  mode: 'all' | 'single',
  claimNumber: number,
  allClaimNumbers: readonly number[],
  knownClaimNumbers: ReadonlySet<number>,
  out: MatchedSpan[]
): void {
  regex.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(text)) !== null) {
    if (mode === 'all') {
      const prior = allClaimNumbers.filter((n) => n < claimNumber);
      out.push({
        start: match.index,
        end: match.index + match[0].length,
        parents: prior,
        valid: prior.length > 0,
        language: lang,
      });
    } else {
      const prevNumber = claimNumber - 1;
      const exists = prevNumber >= 1 && knownClaimNumbers.has(prevNumber);
      out.push({
        start: match.index,
        end: match.index + match[0].length,
        parents: exists ? [prevNumber] : [],
        valid: exists,
        language: lang,
      });
    }
  }
}

function selectNonOverlappingSpans(spans: MatchedSpan[]): MatchedSpan[] {
  const sorted = [...spans].sort((a, b) => {
    if (a.start !== b.start) {
      return a.start - b.start;
    }
    return b.end - b.start - (a.end - a.start);
  });

  const accepted: MatchedSpan[] = [];
  let cursor = -1;

  for (const span of sorted) {
    if (span.start < cursor) {
      continue;
    }
    accepted.push(span);
    cursor = span.end;
  }

  return accepted;
}

/**
 * Splits patent claim text into numbered claims and extracts EN/DE/FR claim dependencies.
 *
 * Invariant (ADR 0002, Ticket 6):
 * Never guesses a dependency parent. If a claim contains dependency keywords or references
 * that cannot be cleanly parsed or validated (unknown phrasing, qualified preceding-claim
 * filters, non-existent claim numbers, self-references, or reversed ranges), the claim is
 * returned with `isIndependent: false`, `parents: []`, and `dependencyStatus: 'unparsed'`.
 */
export function parseClaims(claimsText: string): ParsedClaim[] {
  const rawSegments = splitRawClaims(claimsText);
  if (rawSegments.length === 0) {
    return [];
  }

  const allClaimNumbers = rawSegments.map((c) => c.number).sort((a, b) => a - b);
  const knownClaimNumbers = new Set<number>(allClaimNumbers);

  return rawSegments.map((segment) => {
    if (CANCELLED_CLAIM_RE.test(segment.text)) {
      return {
        number: segment.number,
        text: segment.text,
        isIndependent: true,
        parents: [],
        dependencyStatus: 'parsed',
        language: detectFallbackLanguage(segment.text),
        charStart: segment.charStart,
        charEnd: segment.charEnd,
      };
    }

    const candidates: MatchedSpan[] = [];

    // Collect explicit numbered references
    collectNumberedSpans(segment.text, EN_NUMBERED_RE, 'en', candidates);
    collectNumberedSpans(segment.text, DE_NUMBERED_RE, 'de', candidates);
    collectNumberedSpans(segment.text, FR_NUMBERED_RE, 'fr', candidates);

    // Collect preceding-claim references (all preceding before single preceding)
    collectPrecedingSpans(
      segment.text,
      EN_ALL_PRECEDING_RE,
      'en',
      'all',
      segment.number,
      allClaimNumbers,
      knownClaimNumbers,
      candidates
    );
    collectPrecedingSpans(
      segment.text,
      EN_SINGLE_PRECEDING_RE,
      'en',
      'single',
      segment.number,
      allClaimNumbers,
      knownClaimNumbers,
      candidates
    );
    collectPrecedingSpans(
      segment.text,
      DE_ALL_PRECEDING_RE,
      'de',
      'all',
      segment.number,
      allClaimNumbers,
      knownClaimNumbers,
      candidates
    );
    collectPrecedingSpans(
      segment.text,
      DE_SINGLE_PRECEDING_RE,
      'de',
      'single',
      segment.number,
      allClaimNumbers,
      knownClaimNumbers,
      candidates
    );
    collectPrecedingSpans(
      segment.text,
      FR_ALL_PRECEDING_RE,
      'fr',
      'all',
      segment.number,
      allClaimNumbers,
      knownClaimNumbers,
      candidates
    );
    collectPrecedingSpans(
      segment.text,
      FR_SINGLE_PRECEDING_RE,
      'fr',
      'single',
      segment.number,
      allClaimNumbers,
      knownClaimNumbers,
      candidates
    );

    const matchedSpans = selectNonOverlappingSpans(candidates);

    // Build residual text by masking out matched reference spans
    let residual = '';
    let lastPos = 0;
    for (const span of matchedSpans) {
      residual += segment.text.slice(lastPos, span.start);
      residual += ' ';
      lastPos = span.end;
    }
    residual += segment.text.slice(lastPos);

    // Check for trailing broken continuations immediately after any matched span
    const hasTrailingBrokenContinuation = matchedSpans.some((span) =>
      TRAILING_BROKEN_CONTINUATION_RE.test(segment.text.slice(span.end))
    );

    const hasResidualSignal = hasUnparsedDependencySignal(residual);

    const detectedLanguage: ClaimLanguage =
      matchedSpans.length > 0 ? matchedSpans[0].language : detectFallbackLanguage(segment.text);

    // No matched reference spans
    if (matchedSpans.length === 0) {
      if (hasResidualSignal) {
        return {
          number: segment.number,
          text: segment.text,
          isIndependent: false,
          parents: [],
          dependencyStatus: 'unparsed',
          language: detectedLanguage,
          charStart: segment.charStart,
          charEnd: segment.charEnd,
        };
      }

      return {
        number: segment.number,
        text: segment.text,
        isIndependent: true,
        parents: [],
        dependencyStatus: 'parsed',
        language: detectedLanguage,
        charStart: segment.charStart,
        charEnd: segment.charEnd,
      };
    }

    // Validate all matched spans and all referenced parent claim numbers
    const parentSet = new Set<number>();
    let allValid = !hasResidualSignal && !hasTrailingBrokenContinuation;

    for (const span of matchedSpans) {
      if (!span.valid || span.parents.length === 0) {
        allValid = false;
        break;
      }
      for (const parent of span.parents) {
        if (parent === segment.number || !knownClaimNumbers.has(parent)) {
          allValid = false;
          break;
        }
        parentSet.add(parent);
      }
      if (!allValid) {
        break;
      }
    }

    if (!allValid) {
      return {
        number: segment.number,
        text: segment.text,
        isIndependent: false,
        parents: [],
        dependencyStatus: 'unparsed',
        language: detectedLanguage,
        charStart: segment.charStart,
        charEnd: segment.charEnd,
      };
    }

    const parents = Array.from(parentSet).sort((a, b) => a - b);

    return {
      number: segment.number,
      text: segment.text,
      isIndependent: false,
      parents,
      dependencyStatus: 'parsed',
      language: detectedLanguage,
      charStart: segment.charStart,
      charEnd: segment.charEnd,
    };
  });
}
