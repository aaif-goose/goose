import type { CallToolResult } from '@modelcontextprotocol/sdk/types.js';
import type { McpAppToolInput } from '../../components/McpApps/types';
import type { GooseApp } from '../../types/apps';
import type {
  Message,
  ToolRequestMessageContent,
  ToolResponseMessageContent,
} from '../../types/message';

export interface AgentViewDescriptor {
  /** Tool call ID that produced this view (when created or returned by a tool call). */
  toolCallId?: string;
  /** MCP App resource URI (e.g. `ui://apps/claim-chart`). */
  resourceUri: string;
  /** Extension serving the view resource (e.g. `apps`, `autovisualiser`). */
  extensionName: string;
  /** Session ID used to read the resource and call MCP tools from the view. */
  sessionId?: string | null;
  /** Optional MCP tool name associated with this view. */
  toolName?: string;
  /** Optional tool arguments forwarded to the app bridge. */
  toolInput?: McpAppToolInput;
  /** Optional tool result forwarded to `McpAppRenderer` as `toolResult`. */
  toolOutput?: CallToolResult;
  /** Optional cached HTML for instant initial render. */
  cachedHtml?: string;
  /** Human-readable title displayed on the workbench tab and view utility bar. */
  title: string;
  /** Optional short description for the Views menu / Files menu. */
  description?: string;
  /** Full Goose App payload when fetched from `listMcpApps`, used to detach into a standalone window. */
  gooseApp?: GooseApp;
}

type UiMeta = {
  ui?: {
    resourceUri?: string;
  };
  extensionName?: string;
  toolName?: string;
  toolNameIsActual?: boolean;
};

type ToolResultValue = {
  content?: Array<{ type?: string; text?: string }>;
  structuredContent?: unknown;
  isError?: boolean;
  _meta?: UiMeta;
};

type ToolResultWithMeta = {
  status?: string;
  value?: ToolResultValue;
};

const APP_NAME_SAFE_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const CREATED_OR_UPDATED_APP_RE = /\b(?:Created|Updated)\s+app\s+['"]([^'"]+)['"]/i;

function titleCaseSlug(raw: string): string {
  const cleaned = raw
    .replace(/\.html?$/i, '')
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/[-_]+/g, ' ')
    .trim();

  if (!cleaned) {
    return 'Agent View';
  }

  return cleaned
    .split(/\s+/)
    .map((word) => (word.length > 0 ? word[0].toUpperCase() + word.slice(1) : ''))
    .join(' ');
}

/**
 * Derive a clean human-readable tab title from a view's `ui://` URI or fallback name.
 */
export function deriveViewTitle(resourceUri: string, fallbackName?: string): string {
  const trimmedUri = resourceUri.trim();
  if (trimmedUri) {
    try {
      const parsed = new URL(trimmedUri);
      const segments = parsed.pathname.split('/').filter(Boolean);
      const lastSegment = segments[segments.length - 1];
      if (lastSegment) {
        const decoded = decodeURIComponent(lastSegment);
        const formatted = titleCaseSlug(decoded);
        if (formatted && formatted !== 'Agent View') {
          return formatted;
        }
      }
      if (parsed.hostname && parsed.hostname !== 'apps') {
        const hostFormatted = titleCaseSlug(parsed.hostname);
        if (hostFormatted && hostFormatted !== 'Agent View') {
          return hostFormatted;
        }
      }
    } catch {
      // Fall through to fallbackName
    }
  }

  if (fallbackName && fallbackName.trim()) {
    return titleCaseSlug(fallbackName);
  }

  return 'Agent View';
}

/**
 * Infer the extension name from a `ui://<extension>/...` resource URI (defaults to `'apps'`).
 */
export function inferExtensionFromResourceUri(resourceUri: string): string {
  try {
    const parsed = new URL(resourceUri.trim());
    if (parsed.protocol === 'ui:' && parsed.hostname) {
      return parsed.hostname;
    }
  } catch {
    // Fall back to default Goose apps extension
  }
  return 'apps';
}

function unwrapToolCall(
  toolRequest: ToolRequestMessageContent
): { name: string; arguments?: Record<string, unknown> } | null {
  const raw = toolRequest.toolCall as unknown as Record<string, unknown> | undefined;
  if (!raw || typeof raw !== 'object') {
    return null;
  }
  if (raw.status === 'success' && raw.value && typeof raw.value === 'object') {
    const val = raw.value as { name?: unknown; arguments?: unknown };
    if (typeof val.name !== 'string' || !val.name) return null;
    return {
      name: val.name,
      arguments:
        val.arguments && typeof val.arguments === 'object'
          ? (val.arguments as Record<string, unknown>)
          : undefined,
    };
  }
  if (typeof raw.name === 'string' && raw.name) {
    return {
      name: raw.name,
      arguments:
        raw.arguments && typeof raw.arguments === 'object'
          ? (raw.arguments as Record<string, unknown>)
          : undefined,
    };
  }
  return null;
}

function splitToolCallName(fullName: string): { extensionName?: string; baseName: string } {
  const idx = fullName.lastIndexOf('__');
  if (idx === -1) {
    return { baseName: fullName };
  }
  return {
    extensionName: fullName.slice(0, idx) || undefined,
    baseName: fullName.slice(idx + 2),
  };
}

function extractGooseAppNameFromResult(
  value: ToolResultValue,
  toolArgs?: Record<string, unknown>
): string | null {
  if (Array.isArray(value.content)) {
    for (const block of value.content) {
      if (block?.type === 'text' && typeof block.text === 'string') {
        const match = block.text.match(CREATED_OR_UPDATED_APP_RE);
        const candidate = match?.[1]?.trim();
        if (candidate && APP_NAME_SAFE_RE.test(candidate)) {
          return candidate;
        }
      }
    }
  }

  const argName = typeof toolArgs?.name === 'string' ? toolArgs.name.trim() : '';
  if (argName && APP_NAME_SAFE_RE.test(argName)) {
    return argName;
  }

  return null;
}

/**
 * Extract an `AgentViewDescriptor` from a completed tool request + response pair,
 * supporting both standard MCP App responses (`_meta.ui.resourceUri`) and Goose's
 * built-in `apps` extension (`create_app` / `iterate_app`).
 */
export function extractAgentViewFromToolCall(
  toolRequest: ToolRequestMessageContent,
  toolResponse: ToolResponseMessageContent | undefined,
  sessionId?: string | null
): AgentViewDescriptor | null {
  const toolCall = unwrapToolCall(toolRequest);
  if (!toolCall) {
    return null;
  }

  const result = toolResponse?.toolResult as ToolResultWithMeta | undefined;
  if (result?.status !== 'success' || !result.value || result.value.isError) {
    return null;
  }

  const value = result.value;
  const responseMeta = value._meta;
  const toolInput: McpAppToolInput = { arguments: toolCall.arguments || {} };
  const toolOutput = value as unknown as CallToolResult;
  const { extensionName: callExt, baseName: callBaseName } = splitToolCallName(toolCall.name);

  // 1. Standard MCP App tool result carrying `_meta.ui.resourceUri`
  const resourceUri = responseMeta?.ui?.resourceUri?.trim();
  if (resourceUri) {
    const extensionName =
      responseMeta?.extensionName || callExt || inferExtensionFromResourceUri(resourceUri);
    const rawToolName = responseMeta?.toolName || callBaseName;
    const legacyPrefix = `${extensionName}__`;
    const actualToolName = responseMeta?.toolNameIsActual
      ? rawToolName
      : rawToolName.startsWith(legacyPrefix)
        ? rawToolName.slice(legacyPrefix.length)
        : rawToolName;

    if (extensionName && actualToolName) {
      return {
        toolCallId: toolRequest.id,
        resourceUri,
        extensionName,
        sessionId: sessionId ?? null,
        toolName: actualToolName,
        toolInput,
        toolOutput,
        title: deriveViewTitle(resourceUri, actualToolName),
      };
    }
  }

  // 2. Goose's built-in `apps` extension (`create_app` / `iterate_app`)
  const isGooseAppsExtension = !callExt || callExt === 'apps';
  if (isGooseAppsExtension && (callBaseName === 'create_app' || callBaseName === 'iterate_app')) {
    const appName = extractGooseAppNameFromResult(value, toolCall.arguments);
    if (appName) {
      const appUri = `ui://apps/${appName}`;
      return {
        toolCallId: toolRequest.id,
        resourceUri: appUri,
        extensionName: 'apps',
        sessionId: sessionId ?? null,
        toolName: callBaseName,
        toolInput,
        toolOutput,
        title: deriveViewTitle(appUri, appName),
      };
    }
  }

  return null;
}

/**
 * Scan a chat session's message list and return all completed agent views in chronological order.
 */
export function extractAgentViewsFromMessages(
  messages: readonly Message[],
  sessionId?: string | null
): AgentViewDescriptor[] {
  const responsesById = new Map<string, ToolResponseMessageContent>();
  for (const message of messages) {
    for (const block of message.content) {
      if (block.type === 'toolResponse' && block.id) {
        responsesById.set(block.id, block);
      }
    }
  }

  const views: AgentViewDescriptor[] = [];
  for (const message of messages) {
    for (const block of message.content) {
      if (block.type !== 'toolRequest' || !block.id) continue;
      const response = responsesById.get(block.id);
      if (!response) continue;
      const view = extractAgentViewFromToolCall(block, response, sessionId);
      if (view) {
        views.push(view);
      }
    }
  }

  return views;
}

/**
 * Convert a Goose App record from `listMcpApps` into a workbench `AgentViewDescriptor`.
 */
export function viewDescriptorFromGooseApp(
  app: GooseApp,
  sessionId?: string | null
): AgentViewDescriptor {
  const extensionName = app.mcpServers?.[0] || inferExtensionFromResourceUri(app.uri);
  return {
    resourceUri: app.uri,
    extensionName,
    sessionId: sessionId ?? null,
    cachedHtml: app.text ?? undefined,
    title: deriveViewTitle(app.uri, app.name),
    description: app.description ?? undefined,
    gooseApp: app,
  };
}
