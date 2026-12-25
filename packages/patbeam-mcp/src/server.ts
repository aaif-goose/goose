import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import {
  CallToolRequestSchema,
  ListResourcesRequestSchema,
  ListToolsRequestSchema,
} from '@modelcontextprotocol/sdk/types.js';
import { createCraftMcpTools } from './craft-tools.js';
import type { PatBeamHostOptions } from './host.js';
import { createOfficeMcpTools, type McpToolEntry } from './office-bridge.js';

export const PATBEAM_MCP_NAME = 'patbeam-mcp';
export const PATBEAM_MCP_VERSION = '0.1.0';

export const PATBEAM_MCP_INSTRUCTIONS =
  'PatBeam local zero-login patent tools: direct-to-office EPO OPS, USPTO ODP, optional DPMAconnectPlus, keyless OpenAlex NPL and arXiv/Semantic Scholar, patent figures, examiner baseline, local Word (.docx) / PDF reading and new-file generation (never overwrite an existing .docx — use propose_docx_changes to stage native Word tracked changes), verified PDF passage citation links (find_passage), the word-for-word basis check of tracked claim amendments against the application as filed (check_basis), a chooser with complete response packages for an office action (offer_response_packages), filing plans for an invention disclosure (offer_filing_plans) or packages for an intended grant (offer_grant_packages), and workbench annotation reading (read_annotation). Call patent_office_status if unsure which free office API keys are set.';

export interface PatBeamMcpInstance {
  readonly server: Server;
  readonly tools: readonly McpToolEntry[];
}

export function createPatBeamMcpServer(options: PatBeamHostOptions = {}): PatBeamMcpInstance {
  const env = options.env ?? process.env;
  const tools: McpToolEntry[] = [
    ...createOfficeMcpTools({ ...options, env }),
    ...createCraftMcpTools(env),
  ];
  const toolMap = new Map<string, McpToolEntry>(tools.map((tool) => [tool.name, tool]));

  const server = new Server(
    {
      name: PATBEAM_MCP_NAME,
      version: PATBEAM_MCP_VERSION,
    },
    {
      capabilities: {
        tools: {},
        resources: {},
      },
      instructions: PATBEAM_MCP_INSTRUCTIONS,
    }
  );

  server.setRequestHandler(ListResourcesRequestSchema, async () => ({
    resources: [],
  }));

  server.setRequestHandler(ListToolsRequestSchema, async () => ({
    tools: tools.map((tool) => ({
      name: tool.name,
      description: tool.description,
      inputSchema: tool.inputSchema,
      ...(tool.annotations ? { annotations: tool.annotations } : {}),
    })),
  }));

  server.setRequestHandler(CallToolRequestSchema, async (request, extra) => {
    const entry = toolMap.get(request.params.name);
    if (!entry) {
      return {
        isError: true,
        content: [
          {
            type: 'text',
            text: JSON.stringify({ error: `Unknown tool: ${request.params.name}` }),
          },
        ],
      };
    }
    return entry.call((request.params.arguments ?? {}) as Record<string, unknown>, extra.signal);
  });

  return { server, tools };
}

export {
  buildPatbeamOpenLink,
  parsePatbeamOpenLink,
  normalizeSafeRelativePath,
  isSafeRelativePath,
  validateAnnotationId,
  isSafeAnnotationId,
  resolveConfinedPath,
  resolveConfinedExistingFile,
  type PatbeamOpenLinkParams,
} from './passage-links.js';
export {
  findPassageInPdf,
  readAnnotationWithContext,
  AnnotationFileSchema,
  AnnotationAnchorSchema,
  AnnotationThreadEntrySchema,
  AnnotationReadError,
  PdfTextLruCache,
  type FindPassageResult,
  type ReadAnnotationResult,
  type AnnotationFile,
} from './pdf-passages.js';
export {
  PackageOfferError,
  offerPackages,
  type OfferPackagesResult,
} from './response-packages.js';
export {
  WORD_LOCK_ERROR_MESSAGE,
  DocxStageError,
  wordLockCandidates,
  findWordLockFile,
  writeFileAtomically,
  summarizeDocxParagraphs,
  proposeDocxChangesInMatter,
  type DocxStageErrorCode,
  type DocxParagraphSummary,
  type SummarizedDocxParagraphs,
  type ProposeDocxChangesInMatterInput,
  type ProposeDocxChangesInMatterResult,
} from './docx-staged.js';
