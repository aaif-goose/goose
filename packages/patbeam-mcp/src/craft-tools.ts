import { lstat, mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import {
  AlignmentType,
  BorderStyle,
  Document,
  HeadingLevel,
  Packer,
  Paragraph,
  ShadingType,
  Table,
  TableCell,
  TableRow,
  TextRun,
  WidthType,
} from 'docx';
import {
  FILING_PLANS_TOOL,
  FilingOfferSchema,
  DEFENCE_PACKAGES_TOOL,
  DefenceOfferSchema,
  GRANT_PACKAGES_TOOL,
  GrantOfferSchema,
  RESPONSE_PACKAGES_TOOL,
  ResponseOfferSchema,
} from '@patbeam/craft';
import mammoth from 'mammoth';
import { PDFParse } from 'pdf-parse';
import { z } from 'zod';
import { BasisReadError, checkBasisInMatter } from './basis-check.js';
import {
  DocxStageError,
  proposeDocxChangesInMatter,
  summarizeDocxParagraphs,
} from './docx-staged.js';
import { hasProviderKeys, type Env } from './host.js';
import type { McpToolEntry } from './office-bridge.js';
import {
  AnnotationReadError,
  findPassageInPdf,
  readAnnotationWithContext,
} from './pdf-passages.js';
import { offerPackages } from './response-packages.js';

function textResult(data: unknown, isError = false) {
  return {
    ...(isError ? { isError: true } : {}),
    content: [{ type: 'text' as const, text: typeof data === 'string' ? data : JSON.stringify(data, null, 2) }],
  };
}

function parseInlineRuns(text: string): TextRun[] {
  const runs: TextRun[] = [];
  const tokenRe = /(\*\*[^*]+\*\*|\*[^*]+\*|`[^`]+`)/g;
  let lastIndex = 0;
  for (const match of text.matchAll(tokenRe)) {
    const idx = match.index ?? 0;
    if (idx > lastIndex) {
      runs.push(new TextRun({ text: text.slice(lastIndex, idx) }));
    }
    const token = match[0];
    if (token.startsWith('**') && token.endsWith('**')) {
      runs.push(new TextRun({ text: token.slice(2, -2), bold: true }));
    } else if (token.startsWith('*') && token.endsWith('*')) {
      runs.push(new TextRun({ text: token.slice(1, -1), italics: true }));
    } else if (token.startsWith('`') && token.endsWith('`')) {
      runs.push(new TextRun({ text: token.slice(1, -1), font: 'Courier New' }));
    }
    lastIndex = idx + token.length;
  }
  if (lastIndex < text.length) {
    runs.push(new TextRun({ text: text.slice(lastIndex) }));
  }
  return runs.length > 0 ? runs : [new TextRun({ text })];
}

function isTableSeparator(line: string): boolean {
  const trimmed = line.trim();
  return /^\|?(\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?$/.test(trimmed);
}

function splitTableRow(line: string): string[] {
  return line
    .trim()
    .replace(/^\|/, '')
    .replace(/\|$/, '')
    .split('|')
    .map((cell) => cell.trim());
}

/**
 * Converts attorney-oriented Markdown (headings, paragraphs, bold/italic,
 * numbered claim lists, bullets, and pipe tables) into clean `docx` blocks.
 */
export function markdownToDocxChildren(markdown: string): (Paragraph | Table)[] {
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const children: (Paragraph | Table)[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i++;
      continue;
    }

    // Markdown pipe table (claim charts, comparison tables, search statements)
    if (trimmed.includes('|') && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
      const headerCells = splitTableRow(line);
      i += 2;
      const bodyRows: string[][] = [];
      while (i < lines.length && lines[i].trim().includes('|') && !isTableSeparator(lines[i])) {
        bodyRows.push(splitTableRow(lines[i]));
        i++;
      }

      const colCount = Math.max(headerCells.length, ...bodyRows.map((r) => r.length), 1);
      const makeRow = (cells: string[], isHeader: boolean) =>
        new TableRow({
          tableHeader: isHeader,
          children: Array.from({ length: colCount }, (_, colIdx) => {
            const cellText = cells[colIdx] ?? '';
            return new TableCell({
              shading: isHeader
                ? { type: ShadingType.CLEAR, fill: 'ECEFF4' }
                : undefined,
              margins: { top: 80, bottom: 80, left: 120, right: 120 },
              children: [
                new Paragraph({
                  children: isHeader
                    ? [new TextRun({ text: cellText.replace(/\*\*/g, ''), bold: true })]
                    : parseInlineRuns(cellText),
                }),
              ],
            });
          }),
        });

      children.push(
        new Table({
          width: { size: 100, type: WidthType.PERCENTAGE },
          borders: {
            top: { style: BorderStyle.SINGLE, size: 4, color: 'CBD5E1' },
            bottom: { style: BorderStyle.SINGLE, size: 4, color: 'CBD5E1' },
            left: { style: BorderStyle.SINGLE, size: 4, color: 'CBD5E1' },
            right: { style: BorderStyle.SINGLE, size: 4, color: 'CBD5E1' },
            insideHorizontal: { style: BorderStyle.SINGLE, size: 4, color: 'E2E8F0' },
            insideVertical: { style: BorderStyle.SINGLE, size: 4, color: 'E2E8F0' },
          },
          rows: [makeRow(headerCells, true), ...bodyRows.map((r) => makeRow(r, false))],
        })
      );
      children.push(new Paragraph({ text: '', spacing: { after: 120 } }));
      continue;
    }

    // Headings
    const headingMatch = /^(#{1,4})\s+(.+)$/.exec(trimmed);
    if (headingMatch) {
      const levelMap = [
        HeadingLevel.HEADING_1,
        HeadingLevel.HEADING_2,
        HeadingLevel.HEADING_3,
        HeadingLevel.HEADING_4,
      ];
      const level = levelMap[headingMatch[1].length - 1] ?? HeadingLevel.HEADING_4;
      children.push(
        new Paragraph({
          heading: level,
          spacing: { before: 200, after: 100 },
          children: parseInlineRuns(headingMatch[2]),
        })
      );
      i++;
      continue;
    }

    // Blockquote
    if (trimmed.startsWith('> ')) {
      children.push(
        new Paragraph({
          indent: { left: 480 },
          spacing: { before: 80, after: 80 },
          children: parseInlineRuns(trimmed.slice(2)),
        })
      );
      i++;
      continue;
    }

    // Bullet list
    const bulletMatch = /^[-*•]\s+(.+)$/.exec(trimmed);
    if (bulletMatch) {
      children.push(
        new Paragraph({
          bullet: { level: 0 },
          spacing: { after: 60 },
          children: parseInlineRuns(bulletMatch[1]),
        })
      );
      i++;
      continue;
    }

    // Numbered paragraph / claim item (preserve exact claim numbering verbatim)
    const numberedMatch = /^(\d+[.)])\s+(.+)$/.exec(trimmed);
    if (numberedMatch) {
      children.push(
        new Paragraph({
          indent: { left: 360, hanging: 360 },
          spacing: { after: 80 },
          children: [
            new TextRun({ text: `${numberedMatch[1]} `, bold: true }),
            ...parseInlineRuns(numberedMatch[2]),
          ],
        })
      );
      i++;
      continue;
    }

    // Regular paragraph
    children.push(
      new Paragraph({
        spacing: { after: 120 },
        children: parseInlineRuns(trimmed),
      })
    );
    i++;
  }

  return children;
}

const MATTER_TEMPLATES: Record<string, string[]> = {
  'prior-art': ['Invention & Critical Date', 'Search Scope & Queries', 'Key References', 'Open Questions / Gaps', 'Outputs'],
  'office-action': ['Matter & Statutory Deadline', 'Examiner Rejections', 'Cited Prior Art (D1, D2, ...)', 'Amendment Basis & Arguments', 'Outputs'],
  invalidity: ['Target Patent & Claims', 'Priority / Critical Date', 'Fallback Ladder & Search Rounds', 'Candidate References', 'Outputs'],
  fto: ['Product / Feature Scope', 'Target Jurisdictions', 'Blocking & Watchlist Patents', 'Design-Around Notes', 'Outputs'],
  drafting: ['Invention Disclosure Summary', 'Closest Prior Art', 'Claim Strategy', 'Figures & Reference Numerals', 'Outputs'],
  general: ['Matter Scope', 'Key Documents', 'Notes & Leads', 'Open Questions', 'Outputs'],
};

const readDocxInput = z.object({
  file_path: z.string().min(1).describe('Absolute or working-directory-relative path to a local .docx file.'),
  max_chars: z.number().int().min(1000).max(200_000).default(80_000).describe('Maximum characters returned (default 80,000).'),
  include_paragraphs: z
    .boolean()
    .default(true)
    .describe('When true (default), also returns structured paragraphs with paraId and baseTextHash needed for propose_docx_changes.'),
});

const readPdfInput = z.object({
  file_path: z.string().min(1).describe('Absolute or working-directory-relative path to a local .pdf file.'),
  start_page: z.number().int().min(1).optional().describe('Optional 1-based start page.'),
  end_page: z.number().int().min(1).optional().describe('Optional 1-based end page (inclusive).'),
  max_chars: z.number().int().min(1000).max(200_000).default(80_000).describe('Maximum characters returned (default 80,000).'),
});

const writeDocxInput = z.object({
  file_path: z.string().min(1).describe('Destination path for the generated .docx file (e.g. outputs/OA_Response_v1.docx).'),
  title: z.string().optional().describe('Optional document title placed at the top of the Word document.'),
  subtitle: z.string().optional().describe('Optional subtitle / docket reference line below the title.'),
  markdown: z.string().min(1).describe('Structured Markdown body (headings, paragraphs, numbered claims, bullets, and Markdown tables).'),
  disclaimer: z
    .boolean()
    .default(false)
    .describe('When true, appends a concise "Analytical support — not legal advice" footer note.'),
});

const initMatterInput = z.object({
  directory: z.string().min(1).describe('Path to the local matter folder to initialize.'),
  matter_name: z.string().min(1).describe('Human-readable matter or docket name (e.g. EP-2026-0142 Solid-State Battery).'),
  kind: z
    .enum(['prior-art', 'office-action', 'invalidity', 'fto', 'drafting', 'general'])
    .default('general')
    .describe('Matter workflow template for notes.md headings.'),
});

const statusInput = z.object({});

const findPassageInput = z.object({
  file: z
    .string()
    .min(1)
    .describe('Relative path to a PDF inside the matter folder (e.g. "D1.pdf" or "prior-art/D1.pdf"). Path traversal outside the matter root is rejected.'),
  quote: z
    .string()
    .min(1)
    .describe('Exact passage or sentence to verify in the PDF text (whitespace/line-break normalized if needed; never guessed).'),
  page: z
    .number()
    .int()
    .min(1)
    .optional()
    .describe('Optional 1-based page number to check first before scanning other pages.'),
  root: z
    .string()
    .min(1)
    .optional()
    .describe('Optional matter folder root directory. Defaults to PATBEAM_MATTER_ROOT or current working directory.'),
});

const readAnnotationInput = z.object({
  id: z
    .string()
    .min(1)
    .describe('Annotation ID from `<matterRoot>/.patbeam/annotations/<id>.json` (for example from `[annotation <id> in <file>, p. <n>]`).'),
  root: z
    .string()
    .min(1)
    .optional()
    .describe('Optional matter folder root directory. Defaults to PATBEAM_MATTER_ROOT or current working directory.'),
});

const docxChangeOperationInput = z.object({
  kind: z
    .enum(['replace', 'insert', 'delete'])
    .describe('Operation kind: "replace" diffs words against targetText (or whole paragraph), "insert" inserts newText before/after targetText (or start/end), "delete" deletes targetText (or whole paragraph).'),
  targetText: z
    .string()
    .optional()
    .describe('Exact substring in the paragraph base text (must occur exactly once in that paragraph). Omit to target the whole paragraph (replace/delete) or paragraph start/end (insert).'),
  newText: z
    .string()
    .optional()
    .describe('Replacement or inserted text (required for replace and insert; omit for delete).'),
  position: z
    .enum(['before', 'after'])
    .optional()
    .describe('For insert: whether to insert before or after targetText (or start/end when targetText is omitted). Defaults to "after".'),
  comment: z
    .string()
    .optional()
    .describe('Optional attorney-facing rationale attached as a native Word comment on this change.'),
});

const proposedParagraphChangeInput = z.object({
  paraId: z.string().min(1).describe('Paragraph ID returned by read_docx (e.g. w14:paraId or pos-N).'),
  baseTextHash: z
    .string()
    .min(1)
    .describe('SHA-256 baseTextHash returned by read_docx for staleness detection.'),
  operations: z
    .array(docxChangeOperationInput)
    .min(1)
    .describe('One or more non-overlapping operations to apply to this paragraph.'),
});

/** Fixed tracked-change author for all agent-staged `.docx` edits (model-agnostic and prevents bypassing the Ticket 8 filing gate by spoofing an attorney's name). */
const AGENT_DOCX_AUTHOR = 'PatBeam';

const proposeDocxChangesInput = z.object({
  file: z
    .string()
    .min(1)
    .describe('Path to an existing .docx file inside the matter folder (relative to root, or absolute within root). Path traversal outside the matter root is rejected.'),
  root: z
    .string()
    .min(1)
    .optional()
    .describe('Optional matter folder root directory. Defaults to PATBEAM_MATTER_ROOT or current working directory.'),
  changes: z
    .array(proposedParagraphChangeInput)
    .min(1)
    .describe('Non-empty list of paragraph changes to stage atomically as native Word tracked changes.'),
});

const checkBasisInput = z.object({
  file: z
    .string()
    .min(1)
    .describe('The .docx with the amended claims as native Word tracked changes, inside the matter folder.'),
  root: z
    .string()
    .min(1)
    .optional()
    .describe('Optional matter folder root directory. Defaults to PATBEAM_MATTER_ROOT or current working directory.'),
});

const offerRoot = {
  root: z
    .string()
    .min(1)
    .optional()
    .describe('Optional matter folder root directory. Defaults to PATBEAM_MATTER_ROOT or current working directory.'),
};
const offerResponsePackagesInput = ResponseOfferSchema.safeExtend(offerRoot);
const offerFilingPlansInput = FilingOfferSchema.safeExtend(offerRoot);
const offerGrantPackagesInput = GrantOfferSchema.safeExtend(offerRoot);
const offerDefencePackagesInput = DefenceOfferSchema.safeExtend(offerRoot);

const matterRootInput = z.object({ root: z.string().min(1).optional().catch(undefined) });

function resolveMatterRoot(explicitRoot: string | undefined, env: Env): string {
  const candidate = explicitRoot?.trim() || env.PATBEAM_MATTER_ROOT?.trim() || process.cwd();
  return path.resolve(candidate);
}

function toSchema(schema: z.ZodType): Record<string, unknown> {
  const { $schema: _unused, ...rest } = z.toJSONSchema(schema, { io: 'input' }) as Record<string, unknown>;
  return rest;
}

export function createCraftMcpTools(env: Env = process.env): McpToolEntry[] {
  return [
    {
      name: 'patent_office_status',
      description:
        'Check which local patent office credentials are configured (presence booleans only, never key values) and which keyless sources are live. Use to verify setup or guide the user to free office API keys.',
      inputSchema: toSchema(statusInput),
      annotations: {
        title: 'Patent Office Key Status',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call() {
        return textResult({
          epo_ops: {
            configured: hasProviderKeys(env, 'epoOps'),
            free_signup: 'https://developers.epo.org/',
            env_vars: ['EPO_CLIENT_ID', 'EPO_CLIENT_SECRET'],
          },
          uspto_odp: {
            configured: hasProviderKeys(env, 'usptoOdp'),
            free_signup: 'https://data.uspto.gov/',
            env_vars: ['USPTO_ODP_API_KEY'],
          },
          mistral_ocr: {
            configured: hasProviderKeys(env, 'mistral'),
            optional: true,
            env_vars: ['MISTRAL_API_KEY'],
          },
          dpma_connect_plus: {
            configured: hasProviderKeys(env, 'dpma'),
            optional: true,
            env_vars: ['DPMA_CONNECT_PLUS_USERNAME', 'DPMA_CONNECT_PLUS_PASSWORD'],
          },
          keyless_always_live: ['search_npl (OpenAlex)', 'get_npl_work (OpenAlex)', 'search_academic (arXiv/Semantic Scholar)', 'get_search_syntax'],
        });
      },
    },
    {
      name: 'read_docx',
      description:
        'Read a local Microsoft Word (.docx) file and extract its text cleanly (claims, descriptions, office-action drafts, client instructions) along with structured paragraphs (paraId and baseTextHash) for staging tracked changes via propose_docx_changes. Read-only.',
      inputSchema: toSchema(readDocxInput),
      annotations: {
        title: 'Read Word Document (.docx)',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = readDocxInput.parse(args ?? {});
          const resolved = path.resolve(parsed.file_path);
          const buffer = await readFile(resolved);
          const result = await mammoth.extractRawText({ buffer });
          const raw = result.value ?? '';
          const truncated = raw.length > parsed.max_chars;
          const text = truncated ? raw.slice(0, parsed.max_chars) : raw;
          const warnings = result.messages.map((m) => m.message);

          const payload: Record<string, unknown> = {
            file_path: resolved,
            char_count: raw.length,
            truncated,
            warnings,
            text,
          };

          if (parsed.include_paragraphs) {
            try {
              const bytes = new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
              const summary = summarizeDocxParagraphs(bytes, parsed.max_chars);
              payload.paragraph_count = summary.totalParagraphs;
              payload.paragraphs = summary.paragraphs;
              if (summary.truncated) {
                payload.paragraphs_truncated = true;
              }
            } catch (paraErr) {
              warnings.push(
                `Could not extract OOXML paragraph metadata: ${paraErr instanceof Error ? paraErr.message : String(paraErr)}`
              );
            }
          }

          return textResult(payload);
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'read_pdf',
      description:
        'Read a local PDF file (EPO/USPTO office actions, cited prior art, invention disclosures) and extract page-numbered text. Flags scanned/image-only pages so you know when OCR is needed.',
      inputSchema: toSchema(readPdfInput),
      annotations: {
        title: 'Read PDF Document',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = readPdfInput.parse(args ?? {});
          const resolved = path.resolve(parsed.file_path);
          const buffer = await readFile(resolved);
          const parser = new PDFParse({ data: buffer });
          try {
            const pageSpec: { partial?: number[] } = {};
            if (parsed.start_page !== undefined || parsed.end_page !== undefined) {
              const info = await parser.getInfo();
              const start = parsed.start_page ?? 1;
              const end = Math.min(parsed.end_page ?? info.total, info.total);
              const pages: number[] = [];
              for (let p = start; p <= end; p++) pages.push(p);
              pageSpec.partial = pages;
            }
            const extracted = await parser.getText(pageSpec);
            const fullText = extracted.pages
              .map((p) => `--- Page ${p.num} ---\n${p.text.trim()}`)
              .join('\n\n');
            const emptyPages = extracted.pages
              .filter((p) => p.text.trim().length < 20)
              .map((p) => p.num);
            const truncated = fullText.length > parsed.max_chars;
            return textResult({
              file_path: resolved,
              total_pages: extracted.total,
              returned_pages: extracted.pages.map((p) => p.num),
              likely_scanned_pages: emptyPages,
              truncated,
              text: truncated ? fullText.slice(0, parsed.max_chars) : fullText,
            });
          } finally {
            await parser.destroy();
          }
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'write_docx',
      description:
        'Create a brand-new, attorney-ready Microsoft Word (.docx) file from structured Markdown (headings, numbered claims, paragraphs, bullets, and element-by-element claim tables). Refuses to overwrite an existing file — use propose_docx_changes to stage tracked changes in an existing Word document.',
      inputSchema: toSchema(writeDocxInput),
      annotations: {
        title: 'Write New Word Document (.docx)',
        readOnlyHint: false,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = writeDocxInput.parse(args ?? {});
          const resolved = path.resolve(parsed.file_path);
          const existsError = () =>
            `File already exists at ${resolved}. Never overwrite an existing Word document — use propose_docx_changes to stage native tracked changes instead.`;

          // Pre-check before mkdir or building the docx so existing files (and symlinks) fail fast.
          try {
            await lstat(resolved);
            return textResult({ error: existsError(), code: 'file-exists', file_path: resolved }, true);
          } catch (err) {
            const code = (err as NodeJS.ErrnoException | undefined)?.code;
            if (code !== 'ENOENT') {
              throw err;
            }
          }

          await mkdir(path.dirname(resolved), { recursive: true });

          const docChildren: (Paragraph | Table)[] = [];
          if (parsed.title) {
            docChildren.push(
              new Paragraph({
                heading: HeadingLevel.TITLE,
                spacing: { after: 100 },
                children: [new TextRun({ text: parsed.title, bold: true })],
              })
            );
          }
          if (parsed.subtitle) {
            docChildren.push(
              new Paragraph({
                spacing: { after: 220 },
                children: [new TextRun({ text: parsed.subtitle, italics: true, color: '475569' })],
              })
            );
          }
          docChildren.push(...markdownToDocxChildren(parsed.markdown));
          if (parsed.disclaimer) {
            docChildren.push(
              new Paragraph({
                alignment: AlignmentType.LEFT,
                spacing: { before: 280 },
                children: [
                  new TextRun({
                    text: 'Note: This document is analytical support prepared with PatBeam and does not constitute legal advice. Review by qualified patent counsel is required before filing or relying on it.',
                    italics: true,
                    size: 18,
                    color: '64748B',
                  }),
                ],
              })
            );
          }

          const doc = new Document({
            sections: [{ children: docChildren }],
          });
          const bytes = await Packer.toBuffer(doc);
          try {
            await writeFile(resolved, bytes, { flag: 'wx' });
          } catch (err) {
            const code = (err as NodeJS.ErrnoException | undefined)?.code;
            if (code === 'EEXIST') {
              return textResult({ error: existsError(), code: 'file-exists', file_path: resolved }, true);
            }
            throw err;
          }
          return textResult({
            file_path: resolved,
            bytes: bytes.length,
            note: 'Saved .docx cleanly. Ready to inspect or open in Microsoft Word for Track Changes.',
          });
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'propose_docx_changes',
      description:
        'Stage native Microsoft Word tracked changes (<w:ins>, <w:del>, and optional comments) inside an existing .docx file in the matter folder without rewriting untouched paragraphs or XML parts. Requires paraId and baseTextHash from read_docx; refuses stale bases, unsupported paragraphs, path traversal, or documents currently open in Word. Only the attorney can accept or reject staged changes.',
      inputSchema: toSchema(proposeDocxChangesInput),
      annotations: {
        title: 'Propose Tracked Changes in Word (.docx)',
        readOnlyHint: false,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = proposeDocxChangesInput.parse(args ?? {});
          const root = resolveMatterRoot(parsed.root, env);
          const result = await proposeDocxChangesInMatter({
            root,
            file: parsed.file,
            author: AGENT_DOCX_AUTHOR,
            changes: parsed.changes,
          });
          if (!result.ok) {
            return textResult(
              {
                error: result.error,
                file: result.file,
                refusals: result.refusals,
              },
              true
            );
          }
          return textResult({
            file: result.file,
            file_path: result.file_path,
            staged_count: result.staged_count,
            staged: result.staged,
            author: result.author,
            note: result.note,
          });
        } catch (err) {
          if (err instanceof DocxStageError) {
            return textResult({ error: err.message, code: err.code }, true);
          }
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'init_matter_workspace',
      description:
        'Initialize a local patent matter folder with an outputs/ directory and a structured notes.md brief (non-destructive: never overwrites an existing notes.md).',
      inputSchema: toSchema(initMatterInput),
      annotations: {
        title: 'Initialize Matter Workspace',
        readOnlyHint: false,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = initMatterInput.parse(args ?? {});
          const dir = path.resolve(parsed.directory);
          const outputsDir = path.join(dir, 'outputs');
          const notesPath = path.join(dir, 'notes.md');

          await mkdir(outputsDir, { recursive: true });
          let createdNotes = false;
          try {
            await stat(notesPath);
          } catch {
            const sections = MATTER_TEMPLATES[parsed.kind] ?? MATTER_TEMPLATES.general;
            const body = [
              `# ${parsed.matter_name}`,
              '',
              `_Kind: ${parsed.kind} · Created: ${new Date().toISOString().slice(0, 10)}_`,
              '',
              ...sections.flatMap((heading) => [`## ${heading}`, '', '']),
            ].join('\n');
            await writeFile(notesPath, body, 'utf8');
            createdNotes = true;
          }

          return textResult({
            directory: dir,
            outputs_dir: outputsDir,
            notes_path: notesPath,
            created_notes: createdNotes,
          });
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'find_passage',
      description:
        'Find an exact passage in a matter PDF using pdf.js text (matching the renderer) and return its verified page, SHA-256, surrounding prefix/suffix context, and a clickable `patbeam://open?...` source-chip link. Returns `{ found: false, reason }` without guessing if not present. Read-only and strictly confined to the matter folder.',
      inputSchema: toSchema(findPassageInput),
      annotations: {
        title: 'Find Verified PDF Passage',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = findPassageInput.parse(args ?? {});
          const root = resolveMatterRoot(parsed.root, env);
          const result = await findPassageInPdf({
            root,
            file: parsed.file,
            quote: parsed.quote,
            page: parsed.page,
          });
          return textResult(result);
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'check_basis',
      description:
        'Compare each tracked change of a claims .docx, word for word and with its context, with the application that the attorney marked as filed in the workbench. Returns one row for each addition (same-words, different-context, not-found, or chosen by the attorney) and each deletion, with the exact place and a clickable `patbeam://open?...` link. New claim numbers, and references that follow them, have no row: see `renumbered_claims_note`. It compares words only: `same-words` is NOT a legal finding under Art. 123(2) EPC. Fails when no file is marked as filed or when that file changed. Read-only.',
      inputSchema: toSchema(checkBasisInput),
      annotations: {
        title: 'Check Basis of Amendments',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = checkBasisInput.parse(args ?? {});
          const root = resolveMatterRoot(parsed.root, env);
          return textResult(await checkBasisInMatter({ root, file: parsed.file }));
        } catch (err) {
          if (err instanceof BasisReadError) {
            return textResult({ error: err.message, code: err.code }, true);
          }
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: RESPONSE_PACKAGES_TOOL,
      description:
        'Show the attorney 2 to 4 complete response packages for one office action as a chooser: how each package answers every objection, the alternatives inside it (which feature, which wording, which fallback order), the basis, the risks and your recommendation. Call it after you checked the objections and before you draft anything. Refuses a package that leaves an objection out, and a linked basis quote that is not word for word in the PDF. Read-only.',
      inputSchema: toSchema(offerResponsePackagesInput),
      annotations: {
        title: 'Offer Response Packages',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const { root } = matterRootInput.parse(args ?? {});
          return textResult(await offerPackages(resolveMatterRoot(root, env), RESPONSE_PACKAGES_TOOL, args ?? {}));
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: FILING_PLANS_TOOL,
      description:
        'Show the attorney 2 to 4 filing plans for one invention disclosure as a chooser: how each plan deals with every open question (publication, closest prior art, eligibility, detectability), broad to narrow claim wording inside it, the passages of the disclosure behind that wording, the risks and your recommendation. Call it after you read the disclosure and before you draft anything. Refuses a plan that leaves a question out, and a linked quote that is not word for word in the PDF. Read-only, and sends nothing to any office.',
      inputSchema: toSchema(offerFilingPlansInput),
      annotations: {
        title: 'Offer Filing Plans',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const { root } = matterRootInput.parse(args ?? {});
          return textResult(await offerPackages(resolveMatterRoot(root, env), FILING_PLANS_TOOL, args ?? {}));
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: GRANT_PACKAGES_TOOL,
      description:
        'Show the attorney 2 to 4 packages for a case that the office wants to grant (EPO Rule 71(3), US notice of allowance, DPMA grant) as a chooser: approve, correct, or also file a divisional or continuation. Says whether the office text was compared with the last filed text, how each package deals with every point, the claim of a further application with its basis, the risks and your recommendation. Call it after the comparison and before you draft anything. Refuses a package that leaves a point out, and a linked basis quote that is not word for word in the PDF. Read-only: it approves, pays and files nothing.',
      inputSchema: toSchema(offerGrantPackagesInput),
      annotations: {
        title: 'Offer Grant Packages',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const { root } = matterRootInput.parse(args ?? {});
          return textResult(await offerPackages(resolveMatterRoot(root, env), GRANT_PACKAGES_TOOL, args ?? {}));
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: DEFENCE_PACKAGES_TOOL,
      description:
        'Show the attorney of the patent owner 2 to 4 packages to defend an opposed patent (EPO or DPMA opposition) as a chooser: how each package answers every attack, its requests in order with the scope against the granted claims, fallback wording with its basis in the application as filed, the risks and your recommendation. Call it after you checked the attacks and before you draft anything. Refuses a package that leaves an attack out, an amended request that answers no attack, and a linked basis quote that is not word for word in the PDF. Read-only: it files nothing.',
      inputSchema: toSchema(offerDefencePackagesInput),
      annotations: {
        title: 'Offer Defence Packages',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const { root } = matterRootInput.parse(args ?? {});
          return textResult(await offerPackages(resolveMatterRoot(root, env), DEFENCE_PACKAGES_TOOL, args ?? {}));
        } catch (err) {
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
    {
      name: 'read_annotation',
      description:
        'Read a persisted workbench annotation from `<matterRoot>/.patbeam/annotations/<id>.json`, returning its validated anchor, discussion thread, `patbeam://open?...` link, and surrounding text from the referenced PDF page. Read-only and strictly confined to the matter folder.',
      inputSchema: toSchema(readAnnotationInput),
      annotations: {
        title: 'Read Document Annotation',
        readOnlyHint: true,
        destructiveHint: false,
      },
      async call(args) {
        try {
          const parsed = readAnnotationInput.parse(args ?? {});
          const root = resolveMatterRoot(parsed.root, env);
          const result = await readAnnotationWithContext({
            root,
            id: parsed.id,
          });
          return textResult(result);
        } catch (err) {
          if (err instanceof AnnotationReadError) {
            return textResult({ error: err.message, code: err.code }, true);
          }
          return textResult({ error: err instanceof Error ? err.message : String(err) }, true);
        }
      },
    },
  ];
}
