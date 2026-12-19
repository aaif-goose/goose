import { z } from 'zod';
import { ULID_REGEX, isSafeRelativePath, normalizeRelativePath } from './ulid.js';

export const JOB_STATES = ['to_do', 'in_progress', 'done', 'cancelled'] as const;
export type JobState = (typeof JOB_STATES)[number];

export const JobStateSchema = z.enum(JOB_STATES);

export const UlidSchema = z
  .string()
  .regex(ULID_REGEX, 'Expected a 26-character Crockford Base32 ULID');

export const IsoTimestampSchema = z
  .string()
  .refine((value) => !Number.isNaN(Date.parse(value)) && value.includes('T'), {
    message: 'Expected a valid ISO-8601 timestamp',
  });

export const RelativePathSchema = z
  .string()
  .refine((value) => isSafeRelativePath(value), {
    message: 'Expected a safe relative path inside the matter folder',
  })
  .transform((value) => normalizeRelativePath(value));

export const MatterPatLeapLinkSchema = z
  .object({
    workspaceId: z.string().trim().min(1),
  })
  .strict();

export const MatterSchema = z
  .object({
    id: UlidSchema,
    name: z.string().trim().min(1),
    createdAt: IsoTimestampSchema,
    patleap: MatterPatLeapLinkSchema.optional(),
  })
  .strict();

export type Matter = z.infer<typeof MatterSchema>;

export const JobPatLeapLinkSchema = z
  .object({
    jobId: z.string().trim().min(1),
  })
  .strict();

/**
 * A Job represents one piece of work inside a Matter.
 * By ADR 0002 & F19 invariant: a Job carries strictly NO legal date field.
 */
export const JobSchema = z
  .object({
    id: UlidSchema,
    title: z.string().trim().min(1),
    state: JobStateSchema,
    documents: z.array(RelativePathSchema),
    createdAt: IsoTimestampSchema,
    patleap: JobPatLeapLinkSchema.optional(),
  })
  .strict();

export type Job = z.infer<typeof JobSchema>;

export const WORKBENCH_LAYOUTS = ['agent', 'both', 'documents'] as const;
export type WorkbenchLayout = (typeof WORKBENCH_LAYOUTS)[number];
export const WorkbenchLayoutSchema = z.enum(WORKBENCH_LAYOUTS);

export const AGENT_SIDES = ['left', 'right'] as const;
export type AgentSide = (typeof AGENT_SIDES)[number];
export const AgentSideSchema = z.enum(AGENT_SIDES);

export const PANE_TAB_KINDS = ['pdf', 'docx', 'markdown', 'image', 'view', 'web'] as const;
export type PaneTabKind = (typeof PANE_TAB_KINDS)[number];
export const PaneTabKindSchema = z.enum(PANE_TAB_KINDS);

export const PaneTabSchema = z
  .object({
    id: z.string().min(1),
    kind: PaneTabKindSchema,
    title: z.string().trim().min(1),
    path: RelativePathSchema.optional(),
    url: z.string().min(1).optional(),
    page: z.number().int().positive().optional(),
  })
  .strict();

export type PaneTab = z.infer<typeof PaneTabSchema>;

export const DocumentPaneSchema = z
  .object({
    id: z.string().min(1),
    tabs: z.array(PaneTabSchema),
    activeTabId: z.string().min(1).optional(),
  })
  .strict()
  .refine(
    (pane) =>
      pane.activeTabId === undefined || pane.tabs.some((tab) => tab.id === pane.activeTabId),
    {
      message: 'activeTabId must reference one of the pane tabs',
      path: ['activeTabId'],
    }
  );

export type DocumentPane = z.infer<typeof DocumentPaneSchema>;

/**
 * Saved desk arrangement for one person and one job.
 * M1 supports up to 2 document panes beside the agent panel.
 */
export const MAX_DOCUMENT_PANES_M1 = 2;

export const ArrangementSchema = z
  .object({
    layout: WorkbenchLayoutSchema,
    agentSide: AgentSideSchema,
    agentHidden: z.boolean(),
    panes: z.array(DocumentPaneSchema).max(MAX_DOCUMENT_PANES_M1),
    split: z.number().min(0.2).max(0.8).optional(),
  })
  .strict();

export type Arrangement = z.infer<typeof ArrangementSchema>;

export const DEFAULT_ARRANGEMENT: Arrangement = {
  layout: 'agent',
  agentSide: 'left',
  agentHidden: false,
  panes: [],
};

/**
 * Private per-person state for a job, stored in Electron userData
 * and never written into the shared matter folder.
 */
export const PersonJobStateSchema = z
  .object({
    chats: z.array(z.string().min(1)),
    activeChatId: z.string().min(1).optional(),
    arrangement: ArrangementSchema.optional(),
  })
  .strict();

export type PersonJobState = z.infer<typeof PersonJobStateSchema>;

export const RecentMatterEntrySchema = z
  .object({
    matterId: UlidSchema,
    name: z.string().trim().min(1),
    folderPath: z.string().min(1),
    lastJobId: UlidSchema.optional(),
    lastOpenedAt: IsoTimestampSchema,
  })
  .strict();

export type RecentMatterEntry = z.infer<typeof RecentMatterEntrySchema>;

export const RecentMattersFileSchema = z
  .object({
    matters: z.array(RecentMatterEntrySchema),
    lastMatterPath: z.string().min(1).optional(),
  })
  .strict();

export type RecentMattersFile = z.infer<typeof RecentMattersFileSchema>;
