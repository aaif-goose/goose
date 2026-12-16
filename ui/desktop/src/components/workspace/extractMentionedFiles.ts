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
