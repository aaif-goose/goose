import fsSync from 'node:fs';
import fs from 'node:fs/promises';
import path from 'node:path';
import {
  JobSchema,
  JobStateSchema,
  MatterSchema,
  generateUlid,
  normalizeRelativePath,
  type Job,
  type JobState,
  type Matter,
} from '@patbeam/craft';
import { readJsonFile, writeJsonAtomic } from './atomicFile';

export const PATBEAM_DIR_NAME = '.patbeam';
export const MATTER_FILENAME = 'matter.json';
export const JOBS_DIR_NAME = 'jobs';
export const DEFAULT_JOB_TITLE = 'General';

export interface InitMatterOptions {
  name?: string;
  defaultJobTitle?: string;
  patleapWorkspaceId?: string;
}

export interface CreateJobInput {
  title: string;
  state?: JobState;
  documents?: string[];
  patleapJobId?: string;
}

export interface MatterSnapshot {
  folderPath: string;
  matter: Matter | null;
  jobs: Job[];
}

export function getPatbeamDir(folderPath: string): string {
  return path.join(folderPath, PATBEAM_DIR_NAME);
}

export function getMatterFilePath(folderPath: string): string {
  return path.join(folderPath, PATBEAM_DIR_NAME, MATTER_FILENAME);
}

export function getJobsDir(folderPath: string): string {
  return path.join(folderPath, PATBEAM_DIR_NAME, JOBS_DIR_NAME);
}

const SAFE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;

function assertSafeJobId(jobId: string): string {
  const trimmed = jobId.trim();
  if (!SAFE_ID_RE.test(trimmed)) {
    throw new Error(`Invalid job ID: ${jobId}`);
  }
  return trimmed;
}

export function getJobFilePath(folderPath: string, jobId: string): string {
  return path.join(getJobsDir(folderPath), `${assertSafeJobId(jobId)}.json`);
}

export async function readMatterFile(folderPath: string): Promise<Matter | null> {
  return readJsonFile(getMatterFilePath(folderPath), MatterSchema);
}

export async function isMatterFolder(folderPath: string): Promise<boolean> {
  if (!folderPath?.trim()) {
    return false;
  }
  const matter = await readMatterFile(folderPath);
  return matter !== null;
}

function deriveMatterName(folderPath: string, override?: string): string {
  const trimmed = override?.trim();
  if (trimmed) {
    return trimmed;
  }
  const base = path.basename(path.resolve(folderPath)).trim();
  return base || 'Untitled matter';
}

function normalizeDocumentList(documents: string[] | undefined): string[] {
  if (!documents || documents.length === 0) {
    return [];
  }
  const seen = new Set<string>();
  const normalized: string[] = [];
  for (const doc of documents) {
    const clean = normalizeRelativePath(doc);
    if (!seen.has(clean)) {
      seen.add(clean);
      normalized.push(clean);
    }
  }
  return normalized;
}

/**
 * Manages `<matterFolder>/.patbeam/matter.json` and `<matterFolder>/.patbeam/jobs/<jobId>.json`.
 * Never writes, moves, or renames anything outside `<matterFolder>/.patbeam/`.
 */
export class MatterStore {
  public readonly folderPath: string;
  private readonly disposers = new Set<() => void>();

  constructor(folderPath: string) {
    if (!folderPath?.trim()) {
      throw new Error('Matter folder path is required');
    }
    this.folderPath = path.resolve(folderPath);
  }

  async isMatterFolder(): Promise<boolean> {
    return isMatterFolder(this.folderPath);
  }

  async getMatter(): Promise<Matter | null> {
    return readMatterFile(this.folderPath);
  }

  /**
   * Initializes `.patbeam/matter.json` and auto-creates a zero-friction default job
   * so the attorney can chat immediately. Idempotent if the folder is already a matter.
   */
  async initMatter(options?: InitMatterOptions): Promise<{ matter: Matter; defaultJob: Job }> {
    const existing = await this.getMatter();
    if (existing) {
      const existingJobs = await this.listJobs();
      if (existingJobs.length > 0) {
        return { matter: existing, defaultJob: existingJobs[0] };
      }
      const defaultJob = await this.createJob({
        title: options?.defaultJobTitle ?? DEFAULT_JOB_TITLE,
        state: 'in_progress',
      });
      return { matter: existing, defaultJob };
    }

    const now = new Date().toISOString();
    const matter: Matter = MatterSchema.parse({
      id: generateUlid(),
      name: deriveMatterName(this.folderPath, options?.name),
      createdAt: now,
      ...(options?.patleapWorkspaceId
        ? { patleap: { workspaceId: options.patleapWorkspaceId } }
        : {}),
    });

    await writeJsonAtomic(getMatterFilePath(this.folderPath), matter);
    await fs.mkdir(getJobsDir(this.folderPath), { recursive: true });

    const defaultJob = await this.createJob({
      title: options?.defaultJobTitle ?? DEFAULT_JOB_TITLE,
      state: 'in_progress',
    });

    return { matter, defaultJob };
  }

  async listJobs(): Promise<Job[]> {
    const jobsDir = getJobsDir(this.folderPath);
    let entries: string[];
    try {
      entries = await fs.readdir(jobsDir);
    } catch (error) {
      if ((error as { code?: string })?.code === 'ENOENT') {
        return [];
      }
      throw error;
    }

    const jsonFiles = entries.filter((name) => name.endsWith('.json') && !name.endsWith('.tmp'));
    const loaded = await Promise.all(
      jsonFiles.map((fileName) => readJsonFile(path.join(jobsDir, fileName), JobSchema))
    );

    return loaded
      .filter((job): job is Job => job !== null)
      .sort((a, b) => a.createdAt.localeCompare(b.createdAt) || a.id.localeCompare(b.id));
  }

  async getJob(jobId: string): Promise<Job | null> {
    if (!jobId?.trim()) {
      return null;
    }
    return readJsonFile(getJobFilePath(this.folderPath, jobId), JobSchema);
  }

  async createJob(input: CreateJobInput): Promise<Job> {
    const title = input.title.trim();
    if (!title) {
      throw new Error('Job title must not be empty');
    }

    const job: Job = JobSchema.parse({
      id: generateUlid(),
      title,
      state: input.state ?? 'to_do',
      documents: normalizeDocumentList(input.documents),
      createdAt: new Date().toISOString(),
      ...(input.patleapJobId ? { patleap: { jobId: input.patleapJobId } } : {}),
    });

    await writeJsonAtomic(getJobFilePath(this.folderPath, job.id), job);
    return job;
  }

  async renameJob(jobId: string, newTitle: string): Promise<Job> {
    const existing = await this.requireJob(jobId);
    const trimmed = newTitle.trim();
    if (!trimmed) {
      throw new Error('Job title must not be empty');
    }

    const updated: Job = JobSchema.parse({
      ...existing,
      title: trimmed,
    });
    await writeJsonAtomic(getJobFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  async updateJobState(jobId: string, state: JobState): Promise<Job> {
    const existing = await this.requireJob(jobId);
    const validState = JobStateSchema.parse(state);

    const updated: Job = JobSchema.parse({
      ...existing,
      state: validState,
    });
    await writeJsonAtomic(getJobFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  async addJobDocument(jobId: string, relativePath: string): Promise<Job> {
    const existing = await this.requireJob(jobId);
    const cleanPath = normalizeRelativePath(relativePath);

    if (existing.documents.includes(cleanPath)) {
      return existing;
    }

    const updated: Job = JobSchema.parse({
      ...existing,
      documents: [...existing.documents, cleanPath],
    });
    await writeJsonAtomic(getJobFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  async removeJobDocument(jobId: string, relativePath: string): Promise<Job> {
    const existing = await this.requireJob(jobId);
    const cleanPath = normalizeRelativePath(relativePath);

    const nextDocuments = existing.documents.filter((doc) => doc !== cleanPath);
    if (nextDocuments.length === existing.documents.length) {
      return existing;
    }

    const updated: Job = JobSchema.parse({
      ...existing,
      documents: nextDocuments,
    });
    await writeJsonAtomic(getJobFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  /**
   * Watches `.patbeam/` and `.patbeam/jobs/` for external changes (such as a colleague
   * creating or renaming a job on a shared folder) and emits reloaded snapshots.
   */
  watch(onChange: (snapshot: MatterSnapshot) => void, debounceMs = 60): () => void {
    let closed = false;
    let debounceTimer: ReturnType<typeof setTimeout> | null = null;
    let patbeamWatcher: fsSync.FSWatcher | null = null;
    let jobsWatcher: fsSync.FSWatcher | null = null;

    const emitReload = async () => {
      if (closed) {
        return;
      }
      try {
        const [matter, jobs] = await Promise.all([this.getMatter(), this.listJobs()]);
        if (!closed) {
          onChange({ folderPath: this.folderPath, matter, jobs });
        }
      } catch {
        // Ignore transient read errors during concurrent atomic renames
      }
    };

    const scheduleReload = () => {
      if (closed) {
        return;
      }
      if (debounceTimer) {
        clearTimeout(debounceTimer);
      }
      debounceTimer = setTimeout(() => {
        debounceTimer = null;
        void emitReload();
      }, debounceMs);
    };

    const ensureJobsWatcher = () => {
      if (closed || jobsWatcher) {
        return;
      }
      const jobsDir = getJobsDir(this.folderPath);
      if (!fsSync.existsSync(jobsDir)) {
        return;
      }
      try {
        jobsWatcher = fsSync.watch(jobsDir, (_eventType, filename) => {
          if (typeof filename === 'string' && filename.endsWith('.tmp')) {
            return;
          }
          scheduleReload();
        });
        jobsWatcher.on('error', () => {
          jobsWatcher?.close();
          jobsWatcher = null;
        });
      } catch {
        jobsWatcher = null;
      }
    };

    const patbeamDir = getPatbeamDir(this.folderPath);
    if (fsSync.existsSync(patbeamDir)) {
      try {
        patbeamWatcher = fsSync.watch(patbeamDir, (_eventType, filename) => {
          if (typeof filename === 'string' && filename.endsWith('.tmp')) {
            return;
          }
          ensureJobsWatcher();
          scheduleReload();
        });
        patbeamWatcher.on('error', () => {
          patbeamWatcher?.close();
          patbeamWatcher = null;
        });
      } catch {
        patbeamWatcher = null;
      }
    }

    ensureJobsWatcher();

    const dispose = () => {
      if (closed) {
        return;
      }
      closed = true;
      if (debounceTimer) {
        clearTimeout(debounceTimer);
        debounceTimer = null;
      }
      patbeamWatcher?.close();
      patbeamWatcher = null;
      jobsWatcher?.close();
      jobsWatcher = null;
      this.disposers.delete(dispose);
    };

    this.disposers.add(dispose);
    return dispose;
  }

  dispose(): void {
    for (const dispose of [...this.disposers]) {
      dispose();
    }
    this.disposers.clear();
  }

  private async requireJob(jobId: string): Promise<Job> {
    const job = await this.getJob(jobId);
    if (!job) {
      throw new Error(`Job not found: ${jobId}`);
    }
    return job;
  }
}
