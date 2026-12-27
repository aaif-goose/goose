import { snakeToTitleCase } from '../../utils';
import type { ToolRequestMessageContent, ToolResponseMessageContent } from '../../types/message';

export type ToolActionKind =
  | 'read'
  | 'edit'
  | 'command'
  | 'search'
  | 'web'
  | 'code'
  | 'subagent'
  | 'thinking'
  | 'mcp'
  | 'other';

export type ToolExecutionStatus = 'loading' | 'success' | 'error';

export interface ToolCallInfo {
  rawName: string;
  toolName: string;
  extensionName?: string;
  title?: string;
  kind?: string;
  locations: string[];
  arguments: Record<string, unknown>;
}

export interface FormattedToolLabel {
  action: ToolActionKind;
  verb?: string;
  subject: string;
  filePath?: string;
  secondary?: string;
  fullText: string;
  serverName?: string;
  tooltip?: string;
}

const CODE_MODE_TOOLS = new Set([
  'execute_javascript',
  'code_execution__execute_javascript',
  'execute_typescript',
  'code_execution__execute_typescript',
]);

const READ_TOOL_NAMES = new Set([
  'read',
  'read_file',
  'view_file',
  'view',
  'open_file',
  'cat',
  'load',
  'list_dir',
  'list_directory',
  'pdf_tool',
  'docx_tool',
  'xlsx_tool',
]);

const EDIT_TOOL_NAMES = new Set([
  'write',
  'write_file',
  'write_to_file',
  'edit',
  'edit_file',
  'create_file',
  'update_file',
  'replace_file_content',
  'multi_replace_file_content',
  'apply_patch',
  'delete_file',
]);

const COMMAND_TOOL_NAMES = new Set([
  'shell',
  'bash',
  'run_command',
  'execute_command',
  'terminal',
  'exec',
]);

const SEARCH_TOOL_NAMES = new Set([
  'search',
  'grep',
  'grep_search',
  'find_by_name',
  'glob',
  'ripgrep',
  'code_search',
  'file_search',
]);

const WEB_TOOL_NAMES = new Set([
  'web_search',
  'search_web',
  'fetch',
  'web_fetch',
  'read_url_content',
  'browse',
]);

const SUBAGENT_TOOL_NAMES = new Set([
  'delegate',
  'subagent',
  'invoke_subagent',
  'delegate_task',
  'task',
]);

const PATH_ARG_KEYS = ['path', 'file_path', 'filePath', 'target_file', 'targetFile', 'filename'];
const COMMAND_ARG_KEYS = ['command', 'commandLine', 'cmd'];
const QUERY_ARG_KEYS = ['query', 'pattern', 'search_term', 'searchTerm', 'regex', 'url'];
const SERVER_ARG_KEYS = ['serverName', 'server_name', 'server'];

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function getStringCaseInsensitive(
  args: Record<string, unknown>,
  candidateKeys: readonly string[]
): string | undefined {
  const lowerCandidates = new Set(candidateKeys.map((k) => k.toLowerCase()));
  for (const [key, value] of Object.entries(args)) {
    if (lowerCandidates.has(key.toLowerCase()) && typeof value === 'string' && value.trim()) {
      return value.trim();
    }
  }
  return undefined;
}

export function extractBaseToolName(rawName: string): string {
  const lastIndex = rawName.lastIndexOf('__');
  return lastIndex === -1 ? rawName : rawName.substring(lastIndex + 2);
}

export function extractExtensionFromName(rawName: string): string | undefined {
  const lastIndex = rawName.lastIndexOf('__');
  if (lastIndex <= 0) return undefined;
  return rawName.substring(0, lastIndex);
}

export function extractToolCallInfo(toolRequest: ToolRequestMessageContent): ToolCallInfo | null {
  const toolCallData = asRecord(toolRequest.toolCall);
  const resolved =
    toolCallData?.status === 'success' ? asRecord(toolCallData.value) : toolCallData;
  const rawName = typeof resolved?.name === 'string' ? resolved.name : '';
  if (!rawName) return null;

  const args = asRecord(resolved?.arguments) ?? {};
  const meta = asRecord(toolRequest.metadata);
  const title = typeof meta?.title === 'string' && meta.title.trim() ? meta.title.trim() : undefined;
  const kind = typeof meta?.kind === 'string' && meta.kind.trim() ? meta.kind.trim() : undefined;
  const extensionName =
    (typeof meta?.extensionName === 'string' && meta.extensionName.trim()
      ? meta.extensionName.trim()
      : undefined) ?? extractExtensionFromName(rawName);

  const locations: string[] = [];
  if (Array.isArray(meta?.locations)) {
    for (const loc of meta.locations) {
      const record = asRecord(loc);
      if (typeof record?.path === 'string' && record.path.trim()) {
        locations.push(record.path.trim());
      }
    }
  }

  return {
    rawName,
    toolName: extractBaseToolName(rawName),
    extensionName,
    title,
    kind,
    locations,
    arguments: args,
  };
}

export function isToolResponseError(toolResponse?: ToolResponseMessageContent): boolean {
  if (!toolResponse) return false;
  const toolResult = asRecord(toolResponse.toolResult);
  if (!toolResult) return false;
  if (toolResult.status === 'error') return true;
  const value = asRecord(toolResult.value);
  return value?.isError === true;
}

export function resolveToolStatus(
  toolResponse: ToolResponseMessageContent | undefined,
  isStreamingMessage: boolean
): ToolExecutionStatus {
  if (!toolResponse) {
    return isStreamingMessage ? 'loading' : 'success';
  }
  return isToolResponseError(toolResponse) ? 'error' : 'success';
}

export function classifyToolAction(info: ToolCallInfo): ToolActionKind {
  const lowerTool = info.toolName.toLowerCase();
  const lowerRaw = info.rawName.toLowerCase();

  if (CODE_MODE_TOOLS.has(info.rawName) || CODE_MODE_TOOLS.has(info.toolName)) {
    return 'code';
  }
  if (SUBAGENT_TOOL_NAMES.has(lowerTool)) {
    return 'subagent';
  }

  if (info.kind) {
    switch (info.kind.toLowerCase()) {
      case 'read':
        return 'read';
      case 'edit':
      case 'delete':
      case 'move':
        return 'edit';
      case 'execute':
        return 'command';
      case 'search':
        return 'search';
      case 'fetch':
        return 'web';
      case 'think':
        return 'thinking';
    }
  }

  if (lowerTool === 'text_editor') {
    const command = typeof info.arguments.command === 'string' ? info.arguments.command : '';
    return command === 'view' ? 'read' : 'edit';
  }

  if (READ_TOOL_NAMES.has(lowerTool) || lowerRaw.startsWith('file ') || lowerRaw.startsWith('read ')) {
    return 'read';
  }
  if (EDIT_TOOL_NAMES.has(lowerTool)) {
    return 'edit';
  }
  if (COMMAND_TOOL_NAMES.has(lowerTool)) {
    return 'command';
  }
  if (SEARCH_TOOL_NAMES.has(lowerTool) || lowerTool.includes('search')) {
    return lowerTool.includes('web') ? 'web' : 'search';
  }
  if (WEB_TOOL_NAMES.has(lowerTool)) {
    return 'web';
  }

  const serverArg = getStringCaseInsensitive(info.arguments, SERVER_ARG_KEYS);
  if (serverArg || (info.extensionName && info.extensionName !== 'developer')) {
    return 'mcp';
  }

  if (
    getStringCaseInsensitive(info.arguments, PATH_ARG_KEYS) &&
    !getStringCaseInsensitive(info.arguments, COMMAND_ARG_KEYS)
  ) {
    return 'read';
  }

  return 'other';
}

export function formatWorkspacePath(rawPath: string, workingDir?: string): string {
  const normalized = rawPath.trim().replaceAll('\\', '/');
  if (!normalized) return '';

  if (workingDir) {
    const normalizedRoot = workingDir.trim().replaceAll('\\', '/').replace(/\/+$/, '');
    if (normalizedRoot && normalized === normalizedRoot) {
      return '.';
    }
    if (normalizedRoot && normalized.startsWith(`${normalizedRoot}/`)) {
      return normalized.slice(normalizedRoot.length + 1);
    }
  }

  const homeMatch = /^\/(?:Users|home)\/[^/]+\/(.+)$/.exec(normalized);
  if (homeMatch) {
    return `~/${homeMatch[1]}`;
  }

  return normalized.replace(/^\.\//, '');
}

function extractFilePath(info: ToolCallInfo): string | undefined {
  const fromArgs = getStringCaseInsensitive(info.arguments, PATH_ARG_KEYS);
  if (fromArgs) return fromArgs;

  if (info.locations[0]) return info.locations[0];

  const titleOrName = info.title ?? info.rawName;
  const prefixed = /^(?:File|Read|View|Edit|Write|Open)\s+(.+)$/i.exec(titleOrName);
  if (prefixed && (prefixed[1].includes('/') || prefixed[1].includes('.'))) {
    return prefixed[1].trim();
  }

  return undefined;
}

function cleanActionTitle(raw: string): string {
  let cleaned = raw.trim();
  // Strip redundant leading "Run " before another action verb (e.g. "Run list Resources")
  cleaned = cleaned.replace(/^Run\s+(?=(?:list|read|get|fetch|search|find|check|open|create|update|delete)\b)/i, '');
  // Convert snake_case or camelCase identifiers into readable words
  if (/^[a-z0-9_-]+$/i.test(cleaned) && (cleaned.includes('_') || /[a-z][A-Z]/.test(cleaned))) {
    cleaned = cleaned
      .replace(/([a-z])([A-Z])/g, '$1 $2')
      .replace(/[_-]+/g, ' ')
      .trim();
  }
  if (!cleaned) return raw;
  return cleaned.charAt(0).toUpperCase() + cleaned.slice(1).toLowerCase();
}

function firstLinePreview(value: string, maxLength = 72): string {
  const first = value.trim().split(/\r?\n/)[0]?.trim() ?? '';
  if (first.length <= maxLength) return first;
  return `${first.slice(0, maxLength - 1)}…`;
}

function statusVerb(
  action: ToolActionKind,
  status: ToolExecutionStatus,
  toolName: string
): string | undefined {
  switch (action) {
    case 'read':
      if (status === 'loading') return 'Reading';
      if (status === 'error') return 'Failed to read';
      return 'Read';
    case 'edit': {
      const isCreate = /create|write/i.test(toolName);
      if (status === 'loading') return isCreate ? 'Writing' : 'Editing';
      if (status === 'error') return isCreate ? 'Failed to write' : 'Failed to edit';
      return isCreate ? 'Wrote' : 'Edited';
    }
    case 'command':
      if (status === 'loading') return 'Running';
      if (status === 'error') return 'Failed';
      return 'Ran';
    case 'search':
      if (status === 'loading') return 'Searching';
      if (status === 'error') return 'Search failed';
      return 'Searched';
    case 'web':
      if (status === 'loading') return /fetch|url|browse/i.test(toolName) ? 'Fetching' : 'Searching web';
      if (status === 'error') return 'Web lookup failed';
      return /fetch|url|browse/i.test(toolName) ? 'Fetched' : 'Searched web';
    case 'code':
      if (status === 'loading') return 'Running script';
      if (status === 'error') return 'Script failed';
      return 'Ran script';
    case 'subagent':
      if (status === 'loading') return 'Delegating';
      if (status === 'error') return 'Delegation failed';
      return 'Delegated';
    default:
      return undefined;
  }
}

export function formatToolCallLabel(
  info: ToolCallInfo,
  status: ToolExecutionStatus,
  workingDir?: string
): FormattedToolLabel {
  const action = classifyToolAction(info);
  const serverName =
    getStringCaseInsensitive(info.arguments, SERVER_ARG_KEYS) ??
    (info.extensionName && info.extensionName !== 'developer' ? info.extensionName : undefined);
  const tooltip = info.extensionName ? `${info.extensionName} extension` : undefined;

  if (action === 'read' || action === 'edit') {
    const rawPath = extractFilePath(info);
    const verb = statusVerb(action, status, info.toolName);
    if (rawPath) {
      const filePath = formatWorkspacePath(rawPath, workingDir);
      return {
        action,
        verb,
        subject: filePath,
        filePath,
        fullText: `${verb} ${filePath}`,
        serverName,
        tooltip: rawPath,
      };
    }
  }

  if (action === 'command') {
    const command = getStringCaseInsensitive(info.arguments, COMMAND_ARG_KEYS);
    const verb = statusVerb(action, status, info.toolName);
    if (command) {
      const preview = firstLinePreview(command);
      return {
        action,
        verb,
        subject: preview,
        fullText: `${verb} ${preview}`,
        serverName,
        tooltip: command,
      };
    }
    const fallback = status === 'loading' ? 'Running command' : status === 'error' ? 'Command failed' : 'Ran command';
    return { action, subject: fallback, fullText: fallback, serverName, tooltip };
  }

  if (action === 'search' || action === 'web') {
    const query = getStringCaseInsensitive(info.arguments, QUERY_ARG_KEYS);
    const verb = statusVerb(action, status, info.toolName);
    if (query) {
      const preview = firstLinePreview(query, 64);
      return {
        action,
        verb,
        subject: preview,
        fullText: `${verb} ${preview}`,
        serverName,
        tooltip,
      };
    }
  }

  if (action === 'code') {
    const verb = statusVerb(action, status, info.toolName)!;
    const graph = Array.isArray(info.arguments.tool_graph) ? info.arguments.tool_graph : undefined;
    if (graph && graph.length > 0) {
      const suffix = graph.length === 1 ? '1 tool' : `${graph.length} tools`;
      return {
        action,
        verb,
        subject: `(${suffix})`,
        fullText: `${verb} (${suffix})`,
        serverName,
        tooltip,
      };
    }
    return { action, subject: verb, fullText: verb, serverName, tooltip };
  }

  const baseLabel = info.title
    ? cleanActionTitle(info.title)
    : cleanActionTitle(snakeToTitleCase(info.toolName));

  if (serverName) {
    return {
      action,
      subject: baseLabel,
      secondary: serverName,
      fullText: `${baseLabel} · ${serverName}`,
      serverName,
      tooltip: tooltip ?? `${serverName} MCP server`,
    };
  }

  // Fallback for generic tools: attach a concise value from the first non-empty arg if not already in the label
  const entries = Object.entries(info.arguments).filter(
    ([, value]) => value !== undefined && value !== null && value !== ''
  );
  if (entries.length > 0) {
    const [, firstValue] = entries[0];
    const valueText =
      typeof firstValue === 'string' ? firstValue : JSON.stringify(firstValue);
    if (valueText && !baseLabel.toLowerCase().includes(valueText.toLowerCase())) {
      const preview = firstLinePreview(valueText, 56);
      return {
        action,
        subject: baseLabel,
        secondary: preview,
        fullText: `${baseLabel} · ${preview}`,
        tooltip,
      };
    }
  }

  return {
    action,
    subject: baseLabel,
    fullText: baseLabel,
    tooltip,
  };
}

export interface WorkGroupSummaryEntry {
  kind: 'thinking' | 'tool';
  action: ToolActionKind;
  status: ToolExecutionStatus;
  filePath?: string;
  serverName?: string;
}

export interface WorkGroupSummary {
  summary: string;
  primaryAction: ToolActionKind;
  hasFailure: boolean;
  isRunning: boolean;
}

function joinClauses(clauses: string[]): string {
  if (clauses.length === 0) return '';
  if (clauses.length === 1) return clauses[0];
  if (clauses.length === 2) return `${clauses[0]} and ${clauses[1]}`;
  return `${clauses.slice(0, -1).join(', ')}, and ${clauses[clauses.length - 1]}`;
}

function lowercaseFirst(text: string): string {
  return text.length > 0 ? text.charAt(0).toLowerCase() + text.slice(1) : text;
}

function pluralize(count: number, singular: string, plural: string): string {
  return count === 1 ? `1 ${singular}` : `${count} ${plural}`;
}

export function summarizeWorkGroup(entries: readonly WorkGroupSummaryEntry[]): WorkGroupSummary {
  const hasFailure = entries.some((entry) => entry.status === 'error');
  const isRunning = entries.some((entry) => entry.status === 'loading');
  const toolEntries = entries.filter((entry) => entry.kind === 'tool');
  const thinkingCount = entries.length - toolEntries.length;

  if (toolEntries.length === 0) {
    return {
      summary: thinkingCount <= 1 ? 'Thought' : `Thought (${thinkingCount}×)`,
      primaryAction: 'thinking',
      hasFailure,
      isRunning,
    };
  }

  const readFiles = new Set<string>();
  let readWithoutPath = 0;
  const editedFiles = new Set<string>();
  let editWithoutPath = 0;
  let commandCount = 0;
  let searchCount = 0;
  let webCount = 0;
  let codeCount = 0;
  let subagentCount = 0;
  const mcpServers = new Set<string>();
  let otherCount = 0;

  for (const entry of toolEntries) {
    switch (entry.action) {
      case 'read':
        if (entry.filePath) readFiles.add(entry.filePath);
        else readWithoutPath += 1;
        break;
      case 'edit':
        if (entry.filePath) editedFiles.add(entry.filePath);
        else editWithoutPath += 1;
        break;
      case 'command':
        commandCount += 1;
        break;
      case 'search':
        searchCount += 1;
        break;
      case 'web':
        webCount += 1;
        break;
      case 'code':
        codeCount += 1;
        break;
      case 'subagent':
        subagentCount += 1;
        break;
      case 'mcp':
        if (entry.serverName) mcpServers.add(entry.serverName);
        else otherCount += 1;
        break;
      default:
        if (entry.serverName) mcpServers.add(entry.serverName);
        else otherCount += 1;
        break;
    }
  }

  const clauses: Array<{ action: ToolActionKind; text: string }> = [];

  const readCount = readFiles.size + readWithoutPath;
  if (readCount > 0) {
    clauses.push({ action: 'read', text: `Read ${pluralize(readCount, 'file', 'files')}` });
  }
  const editCount = editedFiles.size + editWithoutPath;
  if (editCount > 0) {
    clauses.push({ action: 'edit', text: `Edited ${pluralize(editCount, 'file', 'files')}` });
  }
  if (commandCount > 0) {
    clauses.push({
      action: 'command',
      text: `Ran ${pluralize(commandCount, 'command', 'commands')}`,
    });
  }
  if (codeCount > 0) {
    clauses.push({
      action: 'code',
      text: `Ran ${pluralize(codeCount, 'script', 'scripts')}`,
    });
  }
  if (searchCount > 0) {
    clauses.push({
      action: 'search',
      text: searchCount === 1 ? 'Searched files' : `Searched ${searchCount} times`,
    });
  }
  if (webCount > 0) {
    clauses.push({
      action: 'web',
      text: webCount === 1 ? 'Searched the web' : `Searched the web ${webCount} times`,
    });
  }
  if (subagentCount > 0) {
    clauses.push({
      action: 'subagent',
      text: `Delegated ${pluralize(subagentCount, 'task', 'tasks')}`,
    });
  }
  if (mcpServers.size > 0) {
    const serverNames = joinClauses([...mcpServers]);
    clauses.push({ action: 'mcp', text: `Used ${serverNames}` });
  }
  if (otherCount > 0) {
    clauses.push({
      action: 'other',
      text: `Used ${pluralize(otherCount, 'tool', 'tools')}`,
    });
  }

  const primaryAction: ToolActionKind =
    clauses.length === 1 ? clauses[0].action : 'other';

  const visibleClauses = clauses.slice(0, 3).map((clause, index) =>
    index === 0 ? clause.text : lowercaseFirst(clause.text)
  );
  if (clauses.length > 3) {
    const extraCount = clauses.length - 3;
    visibleClauses.push(
      `${pluralize(extraCount, 'other action', 'other actions')}`
    );
  }

  return {
    summary: joinClauses(visibleClauses),
    primaryAction,
    hasFailure,
    isRunning,
  };
}

export function formatThoughtPreview(markdown: string, maxLength = 120): string {
  const cleaned = markdown
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/\*([^*]+)\*/g, '$1')
    .replace(/^#+\s+/gm, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return 'Thinking';
  if (cleaned.length <= maxLength) return cleaned;
  return `${cleaned.slice(0, maxLength - 1)}…`;
}

export function prettyPrintToolText(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  if ((trimmed.startsWith('{') && trimmed.endsWith('}')) || (trimmed.startsWith('[') && trimmed.endsWith(']'))) {
    try {
      return JSON.stringify(JSON.parse(trimmed), null, 2);
    } catch {
      return trimmed;
    }
  }
  return trimmed;
}
