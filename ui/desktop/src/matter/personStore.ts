import path from 'node:path';
import {
  ArrangementSchema,
  PersonJobStateSchema,
  RecentMatterEntrySchema,
  RecentMattersFileSchema,
  type Arrangement,
  type PersonJobState,
  type RecentMatterEntry,
  type RecentMattersFile,
} from '@patbeam/craft';
import { readJsonFile, writeJsonAtomic } from './atomicFile';

const MAX_RECENT_MATTERS = 25;
const MATTERS_INDEX_FILENAME = 'matters.json';
const PERSON_JOBS_DIR_NAME = 'jobs';

const SAFE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;

function assertSafeId(label: string, value: string): string {
  const trimmed = value.trim();
  if (!SAFE_ID_RE.test(trimmed)) {
    throw new Error(`Invalid ${label}: ${value}`);
  }
  return trimmed;
}

function emptyPersonJobState(): PersonJobState {
  return { chats: [] };
}

/**
 * Manages per-person private workbench data under Electron's `userData` directory:
 * - `<userData>/jobs/<matterId>/<jobId>.json` (private chat links + saved arrangement)
 * - `<userData>/matters.json` (recent matter folders + last active matter/job)
 *
 * Never writes anything into a matter folder.
 */
export class PersonStore {
  public readonly userDataDir: string;

  constructor(userDataDir: string) {
    if (!userDataDir?.trim()) {
      throw new Error('userDataDir is required');
    }
    this.userDataDir = path.resolve(userDataDir);
  }

  getJobStatePath(matterId: string, jobId: string): string {
    return path.join(
      this.userDataDir,
      PERSON_JOBS_DIR_NAME,
      assertSafeId('matterId', matterId),
      `${assertSafeId('jobId', jobId)}.json`
    );
  }

  getRecentMattersPath(): string {
    return path.join(this.userDataDir, MATTERS_INDEX_FILENAME);
  }

  async getJobState(matterId: string, jobId: string): Promise<PersonJobState> {
    if (!matterId?.trim() || !jobId?.trim()) {
      return emptyPersonJobState();
    }
    const existing = await readJsonFile(this.getJobStatePath(matterId, jobId), PersonJobStateSchema);
    return existing ?? emptyPersonJobState();
  }

  async saveJobState(
    matterId: string,
    jobId: string,
    state: PersonJobState
  ): Promise<PersonJobState> {
    const validated = PersonJobStateSchema.parse(state);
    await writeJsonAtomic(this.getJobStatePath(matterId, jobId), validated);
    return validated;
  }

  async addChatToJob(
    matterId: string,
    jobId: string,
    chatId: string,
    setActive = true
  ): Promise<PersonJobState> {
    const trimmedChatId = chatId.trim();
    if (!trimmedChatId) {
      throw new Error('chatId must not be empty');
    }

    const current = await this.getJobState(matterId, jobId);
    const chats = current.chats.includes(trimmedChatId)
      ? current.chats
      : [trimmedChatId, ...current.chats];

    const next: PersonJobState = {
      ...current,
      chats,
      ...(setActive ? { activeChatId: trimmedChatId } : {}),
    };

    return this.saveJobState(matterId, jobId, next);
  }

  async setActiveChat(
    matterId: string,
    jobId: string,
    chatId: string | undefined
  ): Promise<PersonJobState> {
    const current = await this.getJobState(matterId, jobId);
    const trimmed = chatId?.trim();

    if (!trimmed) {
      const next: PersonJobState = {
        chats: current.chats,
        ...(current.arrangement ? { arrangement: current.arrangement } : {}),
      };
      return this.saveJobState(matterId, jobId, next);
    }

    const chats = current.chats.includes(trimmed) ? current.chats : [trimmed, ...current.chats];
    const next: PersonJobState = {
      ...current,
      chats,
      activeChatId: trimmed,
    };
    return this.saveJobState(matterId, jobId, next);
  }

  async removeChatFromJob(
    matterId: string,
    jobId: string,
    chatId: string
  ): Promise<PersonJobState> {
    const current = await this.getJobState(matterId, jobId);
    const chats = current.chats.filter((id) => id !== chatId);
    const activeChatId = current.activeChatId === chatId ? chats[0] : current.activeChatId;

    const next: PersonJobState = {
      chats,
      ...(activeChatId ? { activeChatId } : {}),
      ...(current.arrangement ? { arrangement: current.arrangement } : {}),
    };
    return this.saveJobState(matterId, jobId, next);
  }

  async saveArrangement(
    matterId: string,
    jobId: string,
    arrangement: Arrangement
  ): Promise<PersonJobState> {
    const validArrangement = ArrangementSchema.parse(arrangement);
    const current = await this.getJobState(matterId, jobId);
    return this.saveJobState(matterId, jobId, {
      ...current,
      arrangement: validArrangement,
    });
  }

  async getRecentMattersFile(): Promise<RecentMattersFile> {
    const existing = await readJsonFile(this.getRecentMattersPath(), RecentMattersFileSchema);
    return existing ?? { matters: [] };
  }

  async listRecentMatters(): Promise<RecentMatterEntry[]> {
    const file = await this.getRecentMattersFile();
    return file.matters;
  }

  async getLastOpenedMatter(): Promise<RecentMatterEntry | null> {
    const file = await this.getRecentMattersFile();
    if (file.lastMatterPath) {
      const matched = file.matters.find((m) => m.folderPath === file.lastMatterPath);
      if (matched) {
        return matched;
      }
    }
    return file.matters[0] ?? null;
  }

  async recordOpenedMatter(entry: {
    matterId: string;
    name: string;
    folderPath: string;
    lastJobId?: string;
  }): Promise<RecentMattersFile> {
    const resolvedFolder = path.resolve(entry.folderPath);
    const file = await this.getRecentMattersFile();
    const previous = file.matters.find(
      (item) => item.folderPath === resolvedFolder || item.matterId === entry.matterId
    );

    const updatedEntry = RecentMatterEntrySchema.parse({
      matterId: entry.matterId,
      name: entry.name.trim(),
      folderPath: resolvedFolder,
      lastOpenedAt: new Date().toISOString(),
      ...(entry.lastJobId ?? previous?.lastJobId
        ? { lastJobId: entry.lastJobId ?? previous?.lastJobId }
        : {}),
    });

    const filtered = file.matters.filter(
      (item) => item.folderPath !== resolvedFolder && item.matterId !== entry.matterId
    );

    const nextFile: RecentMattersFile = RecentMattersFileSchema.parse({
      matters: [updatedEntry, ...filtered].slice(0, MAX_RECENT_MATTERS),
      lastMatterPath: resolvedFolder,
    });

    await writeJsonAtomic(this.getRecentMattersPath(), nextFile);
    return nextFile;
  }

  async setLastJobForMatter(folderPath: string, jobId: string): Promise<void> {
    const resolvedFolder = path.resolve(folderPath);
    const file = await this.getRecentMattersFile();
    const index = file.matters.findIndex((item) => item.folderPath === resolvedFolder);
    if (index === -1) {
      return;
    }

    const updatedMatters = file.matters.map((item, idx) =>
      idx === index
        ? RecentMatterEntrySchema.parse({
            ...item,
            lastJobId: jobId,
            lastOpenedAt: new Date().toISOString(),
          })
        : item
    );

    const nextFile: RecentMattersFile = RecentMattersFileSchema.parse({
      matters: updatedMatters,
      lastMatterPath: resolvedFolder,
    });
    await writeJsonAtomic(this.getRecentMattersPath(), nextFile);
  }

  async removeRecentMatter(folderPath: string): Promise<void> {
    const resolvedFolder = path.resolve(folderPath);
    const file = await this.getRecentMattersFile();
    const remaining = file.matters.filter((item) => item.folderPath !== resolvedFolder);
    const nextLastPath =
      file.lastMatterPath === resolvedFolder ? remaining[0]?.folderPath : file.lastMatterPath;

    const nextFile: RecentMattersFile = RecentMattersFileSchema.parse({
      matters: remaining,
      ...(nextLastPath ? { lastMatterPath: nextLastPath } : {}),
    });
    await writeJsonAtomic(this.getRecentMattersPath(), nextFile);
  }
}
