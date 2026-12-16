import {
  OFFICE_CONNECTOR_HELP,
  ToolError,
  createConnectors,
  dpmaTools,
  officeTools,
  toolInputJsonSchema,
  type Connectors,
  type ToolAccess,
  type ToolDefinition,
} from '@flowleap/connectors';
import type { CallToolResult } from '@modelcontextprotocol/sdk/types.js';
import { createPatBeamHost, hasProviderKeys, type Env, type PatBeamHostOptions } from './host.js';

export interface McpToolEntry {
  readonly name: string;
  readonly description: string;
  readonly inputSchema: Record<string, unknown>;
  readonly annotations?: {
    readonly title?: string;
    readonly readOnlyHint?: boolean;
    readonly destructiveHint?: boolean;
  };
  call(args: Record<string, unknown>, signal?: AbortSignal): Promise<CallToolResult>;
}

interface FigureLike {
  readonly page?: number;
  readonly format?: string;
  readonly mimeType?: string;
  readonly data?: string;
  readonly [key: string]: unknown;
}

/**
 * Formats tool outputs for MCP. For `get_patent_image` results containing base64
 * PNG figures, emits native MCP `image` content blocks alongside stripped JSON
 * metadata so vision models inspect drawings directly without bloating text tokens.
 */
export function formatOfficeToolResult(toolName: string, output: unknown): CallToolResult {
  if (
    toolName === 'get_patent_image' &&
    output !== null &&
    typeof output === 'object' &&
    Array.isArray((output as { figures?: unknown }).figures)
  ) {
    const obj = output as Record<string, unknown> & { figures: FigureLike[] };
    const content: CallToolResult['content'] = [];
    const strippedFigures: Record<string, unknown>[] = [];

    for (const fig of obj.figures) {
      const mime =
        typeof fig.mimeType === 'string'
          ? fig.mimeType
          : fig.format === 'png'
            ? 'image/png'
            : undefined;
      if (typeof fig.data === 'string' && fig.data.length > 0 && mime?.startsWith('image/')) {
        const { data: _omitted, ...meta } = fig;
        strippedFigures.push({ ...meta, imageAttached: true });
        content.push({
          type: 'image',
          data: fig.data,
          mimeType: mime,
        });
      } else {
        strippedFigures.push({ ...fig });
      }
    }

    const metadataText = JSON.stringify({ ...obj, figures: strippedFigures });
    content.unshift({ type: 'text', text: metadataText });
    return { content };
  }

  return {
    content: [
      {
        type: 'text',
        text: typeof output === 'string' ? output : JSON.stringify(output),
      },
    ],
  };
}

function helpForAccess(access?: ToolAccess): Record<string, unknown> | undefined {
  if (!access || access === 'none') return undefined;
  const entry = (OFFICE_CONNECTOR_HELP as Record<string, unknown>)[access];
  if (entry && typeof entry === 'object') {
    return entry as Record<string, unknown>;
  }
  if (access === 'dpma') {
    return {
      provider: 'dpma',
      envVars: ['DPMA_CONNECT_PLUS_USERNAME', 'DPMA_CONNECT_PLUS_PASSWORD'],
      note: 'Configure your firm DPMAconnectPlus credentials in PatBeam Settings -> Extensions -> PatBeam Patent Data.',
    };
  }
  return undefined;
}

export function formatOfficeToolError(toolName: string, err: unknown, access?: ToolAccess): CallToolResult {
  if (err instanceof ToolError) {
    const payload: Record<string, unknown> = {
      tool: toolName,
      code: err.code,
      message: err.message,
      status: err.status,
    };
    if (err.details) payload.details = err.details;
    const isKeyError =
      err.code.includes('key') ||
      err.code.includes('credentials') ||
      err.code.includes('auth') ||
      err.status === 401 ||
      err.status === 403;
    if (isKeyError) {
      const help = helpForAccess(access);
      if (help) payload.setupGuide = help;
      payload.hint =
        'Configure free direct-to-office API keys in PatBeam Settings -> Extensions -> PatBeam Patent Data (stored in OS keyring). Do not paste keys in chat.';
    }
    return {
      isError: true,
      content: [{ type: 'text', text: JSON.stringify(payload) }],
    };
  }

  const message = err instanceof Error ? err.message : String(err);
  return {
    isError: true,
    content: [{ type: 'text', text: JSON.stringify({ tool: toolName, error: message }) }],
  };
}

function wrapDefinition(def: ToolDefinition, connectors: Connectors): McpToolEntry {
  const rawSchema = toolInputJsonSchema(def) as Record<string, unknown>;
  // Remove top-level $schema for cleaner MCP client compatibility.
  const { $schema: _unused, ...inputSchema } = rawSchema;
  return {
    name: def.name,
    description: def.description,
    inputSchema: inputSchema.type === 'object' ? inputSchema : { type: 'object', ...inputSchema },
    annotations: def.annotations
      ? {
          title: def.annotations.title,
          readOnlyHint: def.annotations.readOnlyHint,
          destructiveHint: def.annotations.destructiveHint,
        }
      : undefined,
    async call(args, signal) {
      try {
        const parsed = def.input.parse(args ?? {});
        const output = await def.handler(parsed, { connectors, signal });
        return formatOfficeToolResult(def.name, output);
      } catch (err) {
        return formatOfficeToolError(def.name, err, def.access);
      }
    },
  };
}

export function createOfficeMcpTools(options: PatBeamHostOptions = {}): McpToolEntry[] {
  const env: Env = options.env ?? process.env;
  const host = createPatBeamHost({ ...options, env });
  const connectors = createConnectors(host);
  const defs: ToolDefinition[] = [...officeTools()];

  // Include DPMAconnectPlus tools when DPMA credentials are configured locally.
  if (hasProviderKeys(env, 'dpma')) {
    defs.push(...(dpmaTools() as unknown as ToolDefinition[]));
  }

  return defs.map((def) => wrapDefinition(def, connectors));
}
