import type { Message } from '../../types/message';
import { getTextAndImageContent, getToolRequests } from '../../types/message';
import type { WorkspaceDocumentSummary } from '../../utils/workspaceDocuments';

const CRAFT_EXT_REGEX =
  /(?:`([^`\n]+\.(?:docx|pdf|md|markdown|txt|html|htm|png|jpg|jpeg|svg|webp))`|\b([A-Za-z0-9_./~-]+\.(?:docx|pdf|md|markdown|txt|html|htm|png|jpg|jpeg|svg|webp))\b)/gi;

function normalizeSlashes(value: string): string {
  return value.replace(/\\/g, '/').replace(/^\.\//, '').trim();
}

function collectCandidatePathsFromUnknown(value: unknown, out: Set<string>): void {
  if (!value) return;
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (/\.(docx|pdf|md|markdown|txt|html|htm|png|jpg|jpeg|svg|webp)$/i.test(trimmed)) {
      out.add(trimmed);
    }
    for (const match of trimmed.matchAll(CRAFT_EXT_REGEX)) {
      const candidate = match[1] ?? match[2];
      if (candidate) out.add(candidate);
    }
    return;
  }
  if (Array.isArray(value)) {
    for (const item of value) {
      collectCandidatePathsFromUnknown(item, out);
    }
    return;
  }
  if (typeof value === 'object') {
    for (const [key, val] of Object.entries(value as Record<string, unknown>)) {
      if (
        key === 'path' ||
        key === 'file_path' ||
        key === 'filePath' ||
        key === 'output_path' ||
        key === 'outputPath' ||
        key === 'filename' ||
        key === 'text'
      ) {
        collectCandidatePathsFromUnknown(val, out);
      }
    }
  }
}

export function extractMentionedWorkspaceDocuments(
  message: Message,
  workspaceFiles: readonly WorkspaceDocumentSummary[],
  workingDir?: string
): WorkspaceDocumentSummary[] {
  if (workspaceFiles.length === 0) return [];

  const candidates = new Set<string>();
  const { textContent } = getTextAndImageContent(message);
  if (textContent) {
    for (const match of textContent.matchAll(CRAFT_EXT_REGEX)) {
      const candidate = match[1] ?? match[2];
      if (candidate) candidates.add(candidate);
    }
  }

  const toolRequests = getToolRequests(message);
  for (const req of toolRequests) {
    if (req.toolCall.status === 'success' && req.toolCall.value && typeof req.toolCall.value === 'object') {
      const valueObj = req.toolCall.value as Record<string, unknown>;
      collectCandidatePathsFromUnknown(valueObj.arguments ?? valueObj, candidates);
    }
  }

  for (const content of message.content) {
    if (
      content.type === 'toolResponse' &&
      content.toolResult.status === 'success' &&
      content.toolResult.value &&
      typeof content.toolResult.value === 'object'
    ) {
      const valueObj = content.toolResult.value as Record<string, unknown>;
      collectCandidatePathsFromUnknown(valueObj.content ?? valueObj, candidates);
    }
  }

  if (candidates.size === 0) return [];

  const normalizedRoot = workingDir ? normalizeSlashes(workingDir).replace(/\/+$/, '') : '';
  const byFullPath = new Map<string, WorkspaceDocumentSummary>();
  const byRelPath = new Map<string, WorkspaceDocumentSummary>();
  const byName = new Map<string, WorkspaceDocumentSummary[]>();

  for (const file of workspaceFiles) {
    byFullPath.set(normalizeSlashes(file.path).toLowerCase(), file);
    byRelPath.set(normalizeSlashes(file.relativePath).toLowerCase(), file);
    const key = file.name.toLowerCase();
    const list = byName.get(key) ?? [];
    list.push(file);
    byName.set(key, list);
  }

  const matched = new Map<string, WorkspaceDocumentSummary>();

  for (const rawCandidate of candidates) {
    const cleaned = normalizeSlashes(rawCandidate).replace(/^['"]|['"]$/g, '');
    const lower = cleaned.toLowerCase();

    const exactFull = byFullPath.get(lower);
    if (exactFull) {
      matched.set(exactFull.path, exactFull);
      continue;
    }

    const exactRel = byRelPath.get(lower);
    if (exactRel) {
      matched.set(exactRel.path, exactRel);
      continue;
    }

    if (normalizedRoot && lower.startsWith(`${normalizedRoot.toLowerCase()}/`)) {
      const stripped = lower.slice(normalizedRoot.length + 1);
      const relHit = byRelPath.get(stripped);
      if (relHit) {
        matched.set(relHit.path, relHit);
        continue;
      }
    }

    const baseName = lower.split('/').pop();
    if (baseName) {
      const nameHits = byName.get(baseName);
      if (nameHits && nameHits.length > 0) {
        // workspaceFiles is sorted newest first, so pick the most recent match
        matched.set(nameHits[0].path, nameHits[0]);
      }
    }
  }

  return Array.from(matched.values());
}

export interface SourceChip {
  rawUrl: string;
  label: string;
  doc: string;
  sha?: string;
  page?: number;
  quote?: string;
  para?: string;
  anchor?: string;
}

const PATBEAM_OPEN_PREFIX_RE = /patbeam:\/\/open\?/gi;
const SAFE_ANCHOR_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;
const POSITIVE_INT_RE = /^[1-9]\d*$/;

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

function hasControlOrSpace(value: string): boolean {
  return /\s/.test(value) || hasControlChars(value);
}

function normalizeSafeChipDocPath(input: string): string | null {
  const trimmed = input.trim();
  if (!trimmed || trimmed.includes('\0')) {
    return null;
  }

  const slashNormalized = trimmed.replace(/\\/g, '/');
  if (slashNormalized.startsWith('/') || /^[a-zA-Z]:/.test(slashNormalized)) {
    return null;
  }

  const normalizedSegments: string[] = [];
  for (const segment of slashNormalized.split('/')) {
    if (!segment || segment === '.') {
      continue;
    }
    if (segment === '..') {
      return null;
    }
    normalizedSegments.push(segment);
  }

  if (normalizedSegments.length === 0) {
    return null;
  }

  if (normalizedSegments[0].toLowerCase() === '.patbeam') {
    return null;
  }

  return normalizedSegments.join('/');
}

interface ParsedPatbeamChipUrl {
  doc: string;
  sha?: string;
  page?: number;
  quote?: string;
  para?: string;
  anchor?: string;
}

function parsePatbeamChipUrl(rawUrl: string): ParsedPatbeamChipUrl | null {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }

  if (parsed.protocol !== 'patbeam:' || parsed.hostname !== 'open') {
    return null;
  }
  if (parsed.pathname !== '' && parsed.pathname !== '/') {
    return null;
  }

  const rawDoc = parsed.searchParams.get('doc');
  if (!rawDoc) {
    return null;
  }

  const doc = normalizeSafeChipDocPath(rawDoc);
  if (!doc) {
    return null;
  }

  const result: ParsedPatbeamChipUrl = { doc };

  const rawSha = parsed.searchParams.get('sha');
  if (rawSha !== null) {
    const sha = rawSha.trim();
    if (!sha || hasControlOrSpace(sha)) {
      return null;
    }
    result.sha = sha;
  }

  const rawPage = parsed.searchParams.get('page');
  if (rawPage !== null) {
    if (!POSITIVE_INT_RE.test(rawPage)) {
      return null;
    }
    const pageNum = Number(rawPage);
    if (!Number.isSafeInteger(pageNum) || pageNum < 1) {
      return null;
    }
    result.page = pageNum;
  }

  const rawQuote = parsed.searchParams.get('quote');
  if (rawQuote !== null) {
    const quote = rawQuote.trim();
    if (quote.length > 0) {
      result.quote = quote;
    }
  }

  const rawPara = parsed.searchParams.get('para');
  if (rawPara !== null) {
    const para = rawPara.trim();
    if (!para || hasControlChars(para)) {
      return null;
    }
    result.para = para;
  }

  const rawAnchor = parsed.searchParams.get('anchor');
  if (rawAnchor !== null) {
    const anchor = rawAnchor.trim();
    if (!SAFE_ANCHOR_ID_RE.test(anchor)) {
      return null;
    }
    result.anchor = anchor;
  }

  return result;
}

function isEscapedAt(source: string, index: number): boolean {
  let backslashes = 0;
  for (let i = index - 1; i >= 0 && source[i] === '\\'; i--) {
    backslashes += 1;
  }
  return backslashes % 2 === 1;
}

function findMatchingOpenBracket(source: string, closeBracketIndex: number): number {
  let depth = 1;
  for (let i = closeBracketIndex - 1; i >= 0; i--) {
    const ch = source[i];
    if (ch === '\n' && i > 0 && source[i - 1] === '\n') {
      return -1;
    }
    if (ch === ']' && !isEscapedAt(source, i)) {
      depth += 1;
    } else if (ch === '[' && !isEscapedAt(source, i)) {
      depth -= 1;
      if (depth === 0) {
        return i;
      }
    }
  }
  return -1;
}

function scanMarkdownLinkDestination(
  source: string,
  urlStart: number,
  angleBracketed: boolean
): { rawUrl: string; endIndex: number } | null {
  if (angleBracketed) {
    const closeAngle = source.indexOf('>', urlStart);
    if (closeAngle === -1) {
      return null;
    }
    const rawUrl = source.slice(urlStart, closeAngle).trim();
    if (!rawUrl || /[\r\n]/.test(rawUrl)) {
      return null;
    }
    let cursor = closeAngle + 1;
    while (cursor < source.length && (source[cursor] === ' ' || source[cursor] === '\t')) {
      cursor += 1;
    }
    return {
      rawUrl,
      endIndex: source[cursor] === ')' ? cursor + 1 : closeAngle + 1,
    };
  }

  let parenDepth = 1;
  let i = urlStart;
  while (i < source.length) {
    const ch = source[i];
    if (/\s/.test(ch)) {
      break;
    }
    if (ch === '(') {
      parenDepth += 1;
    } else if (ch === ')') {
      parenDepth -= 1;
      if (parenDepth === 0) {
        return { rawUrl: source.slice(urlStart, i), endIndex: i + 1 };
      }
    }
    i += 1;
  }

  const rawUrl = source.slice(urlStart, i);
  return rawUrl ? { rawUrl, endIndex: i } : null;
}

function countChar(value: string, target: string): number {
  let count = 0;
  for (let i = 0; i < value.length; i++) {
    if (value[i] === target) {
      count += 1;
    }
  }
  return count;
}

function trimBareUrlTrailingPunctuation(rawUrl: string): string {
  let candidate = rawUrl;
  while (candidate.length > 0) {
    const last = candidate[candidate.length - 1];
    if (last === '.' || last === ',' || last === ';' || last === ':' || last === '!' || last === '?') {
      candidate = candidate.slice(0, -1);
      continue;
    }
    if (last === ')' && countChar(candidate, ')') > countChar(candidate, '(')) {
      candidate = candidate.slice(0, -1);
      continue;
    }
    if (last === ']' && countChar(candidate, ']') > countChar(candidate, '[')) {
      candidate = candidate.slice(0, -1);
      continue;
    }
    if (last === '}' && countChar(candidate, '}') > countChar(candidate, '{')) {
      candidate = candidate.slice(0, -1);
      continue;
    }
    break;
  }
  return candidate;
}

function scanBareUrl(source: string, urlStart: number): { rawUrl: string; endIndex: number } {
  let i = urlStart;
  while (i < source.length) {
    const ch = source[i];
    if (/[\s<>"'`]/.test(ch)) {
      break;
    }
    i += 1;
  }
  const rawUrl = trimBareUrlTrailingPunctuation(source.slice(urlStart, i));
  return { rawUrl, endIndex: urlStart + rawUrl.length };
}

function deriveFallbackChipLabel(parsed: ParsedPatbeamChipUrl): string {
  const fileName = parsed.doc.split('/').pop() ?? parsed.doc;
  const parts = [fileName];
  if (parsed.para) {
    parts.push(parsed.para);
  } else if (parsed.page !== undefined) {
    parts.push(`p. ${parsed.page}`);
  }
  return parts.join(', ');
}

/**
 * Purely extracts and deduplicates validated `patbeam://open?...` source chips
 * from Markdown links `[label](patbeam://open?...)` (including nested brackets
 * like `[D1, [0042]](...)` and percent-encoded parentheses `%28`/`%29`) as well
 * as bare `patbeam://open?...` URLs.
 *
 * Strictly rejects traversal (`..`), absolute paths, `.patbeam` paths, and
 * malformed query parameters.
 */
export function extractSourceChips(markdown: string): SourceChip[] {
  if (!markdown) {
    return [];
  }

  const chips: SourceChip[] = [];
  const indexByKey = new Map<string, { index: number; hasExplicitLabel: boolean }>();

  let searchFrom = 0;
  PATBEAM_OPEN_PREFIX_RE.lastIndex = 0;

  while (searchFrom < markdown.length) {
    PATBEAM_OPEN_PREFIX_RE.lastIndex = searchFrom;
    const match = PATBEAM_OPEN_PREFIX_RE.exec(markdown);
    if (!match) {
      break;
    }

    const urlStart = match.index;
    let rawUrl: string | null = null;
    let explicitLabel: string | null = null;
    let nextSearchFrom = urlStart + match[0].length;

    const isAngleMarkdown = urlStart >= 3 && markdown.slice(urlStart - 3, urlStart) === '](<';
    const isPlainMarkdown = !isAngleMarkdown && urlStart >= 2 && markdown.slice(urlStart - 2, urlStart) === '](';

    if (isAngleMarkdown || isPlainMarkdown) {
      const closeBracketIdx = isAngleMarkdown ? urlStart - 3 : urlStart - 2;
      const openBracketIdx = findMatchingOpenBracket(markdown, closeBracketIdx);
      if (openBracketIdx !== -1) {
        const scanned = scanMarkdownLinkDestination(markdown, urlStart, isAngleMarkdown);
        if (scanned) {
          rawUrl = scanned.rawUrl;
          nextSearchFrom = Math.max(nextSearchFrom, scanned.endIndex);
          const cleanedLabel = markdown
            .slice(openBracketIdx + 1, closeBracketIdx)
            .replace(/\\([[\]])/g, '$1')
            .trim();
          if (cleanedLabel) {
            explicitLabel = cleanedLabel;
          }
        }
      }
    }

    if (rawUrl === null) {
      const scanned = scanBareUrl(markdown, urlStart);
      rawUrl = scanned.rawUrl;
      nextSearchFrom = Math.max(nextSearchFrom, scanned.endIndex);
    }

    searchFrom = nextSearchFrom;

    if (!rawUrl) {
      continue;
    }

    const parsed = parsePatbeamChipUrl(rawUrl);
    if (!parsed) {
      continue;
    }

    const dedupKey = JSON.stringify([
      parsed.doc,
      parsed.sha ?? '',
      parsed.page ?? null,
      parsed.quote ?? '',
      parsed.para ?? '',
      parsed.anchor ?? '',
    ]);

    const chip: SourceChip = {
      rawUrl,
      label: explicitLabel ?? deriveFallbackChipLabel(parsed),
      doc: parsed.doc,
      ...(parsed.sha !== undefined ? { sha: parsed.sha } : {}),
      ...(parsed.page !== undefined ? { page: parsed.page } : {}),
      ...(parsed.quote !== undefined ? { quote: parsed.quote } : {}),
      ...(parsed.para !== undefined ? { para: parsed.para } : {}),
      ...(parsed.anchor !== undefined ? { anchor: parsed.anchor } : {}),
    };

    const existing = indexByKey.get(dedupKey);
    if (!existing) {
      indexByKey.set(dedupKey, {
        index: chips.length,
        hasExplicitLabel: explicitLabel !== null,
      });
      chips.push(chip);
    } else if (!existing.hasExplicitLabel && explicitLabel !== null) {
      chips[existing.index] = chip;
      existing.hasExplicitLabel = true;
    }
  }

  return chips;
}
