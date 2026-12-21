import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { JOB_STATES, type Arrangement, type JobState } from '@patbeam/craft';
import { MatterStore, isMatterFolder } from './matterStore';
import { PersonStore } from './personStore';

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function listAllRelativePaths(rootDir: string, baseDir = rootDir): Promise<string[]> {
  const entries = await fs.readdir(baseDir, { withFileTypes: true });
  const results: string[] = [];

  for (const entry of entries) {
    const full = path.join(baseDir, entry.name);
    const rel = path.relative(rootDir, full).replace(/\\/g, '/');
    if (entry.isDirectory()) {
      results.push(...(await listAllRelativePaths(rootDir, full)));
    } else {
      results.push(rel);
    }
  }

  return results.sort();
}

function assertMatterFolderCleanliness(
  allFiles: string[],
  expectedAttorneyFiles: string[]
): void {
  const outsidePatbeam = allFiles.filter((file) => !file.startsWith('.patbeam/'));
  expect(outsidePatbeam).toEqual([...expectedAttorneyFiles].sort());

  const strayTempFiles = allFiles.filter((file) => file.endsWith('.tmp'));
  expect(strayTempFiles).toEqual([]);
}

function createSeededRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0;
    return state / 0x100000000;
  };
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('MatterStore & PersonStore invariants', () => {
  it('preserves matter folder cleanliness across randomized operation sequences (with calibration)', async () => {
    const matterDir = await makeTempDir('patbeam-matter-clean-');
    const attorneyFixtures: Record<string, string> = {
      'Communication_Art94_3.pdf': '%PDF-1.7 attorney communication bytes',
      'D1_WO2016041573A1.pdf': '%PDF-1.7 cited prior art bytes',
      'claims/ClaimSet_v1.docx': 'PK\x03\x04claims-document-content',
    };

    for (const [relPath, content] of Object.entries(attorneyFixtures)) {
      const fullPath = path.join(matterDir, relPath);
      await fs.mkdir(path.dirname(fullPath), { recursive: true });
      await fs.writeFile(fullPath, content, 'utf8');
    }

    const expectedAttorneyFiles = Object.keys(attorneyFixtures).sort();
    expect(await isMatterFolder(matterDir)).toBe(false);

    const store = new MatterStore(matterDir);
    const { matter, defaultJob } = await store.initMatter({ name: 'HAL-012-EP' });
    expect(matter.name).toBe('HAL-012-EP');
    expect(await isMatterFolder(matterDir)).toBe(true);

    const jobIds = [defaultJob.id];
    const rng = createSeededRng(20261219);
    const docPool = expectedAttorneyFiles;

    // Run 60 deterministic randomized operations across jobs
    for (let step = 0; step < 60; step++) {
      const action = Math.floor(rng() * 5);
      const targetJobId = jobIds[Math.floor(rng() * jobIds.length)];

      if (action === 0) {
        const created = await store.createJob({
          title: `Workstream ${step}`,
          state: JOB_STATES[Math.floor(rng() * JOB_STATES.length)] as JobState,
        });
        jobIds.push(created.id);
      } else if (action === 1) {
        await store.renameJob(targetJobId, `Renamed job ${step}`);
      } else if (action === 2) {
        const nextState = JOB_STATES[Math.floor(rng() * JOB_STATES.length)] as JobState;
        await store.updateJobState(targetJobId, nextState);
      } else if (action === 3) {
        const doc = docPool[Math.floor(rng() * docPool.length)];
        await store.addJobDocument(targetJobId, doc);
      } else {
        const doc = docPool[Math.floor(rng() * docPool.length)];
        await store.removeJobDocument(targetJobId, doc);
      }
    }

    const allFilesAfter = await listAllRelativePaths(matterDir);
    assertMatterFolderCleanliness(allFilesAfter, expectedAttorneyFiles);

    // Attorney files must remain byte-for-byte untouched
    for (const [relPath, content] of Object.entries(attorneyFixtures)) {
      const diskContent = await fs.readFile(path.join(matterDir, relPath), 'utf8');
      expect(diskContent).toBe(content);
    }

    // Calibration: a broken store writing `jobs.json` at the matter root MUST fail the check
    await fs.writeFile(path.join(matterDir, 'jobs.json'), '[]', 'utf8');
    const pollutedFiles = await listAllRelativePaths(matterDir);
    expect(() => assertMatterFolderCleanliness(pollutedFiles, expectedAttorneyFiles)).toThrow();
  });

  it('syncs shared-folder jobs across two attorneys while keeping chats strictly private', async () => {
    const sharedMatterDir = await makeTempDir('patbeam-shared-matter-');
    const userDataA = await makeTempDir('patbeam-user-a-');
    const userDataB = await makeTempDir('patbeam-user-b-');

    const matterStoreA = new MatterStore(sharedMatterDir);
    const matterStoreB = new MatterStore(sharedMatterDir);
    const personA = new PersonStore(userDataA);
    const personB = new PersonStore(userDataB);

    try {
      const { matter, defaultJob } = await matterStoreA.initMatter({ name: 'Shared EP Matter' });

      // Attorney B watches the shared matter folder
      let latestWatchedJobs = await matterStoreB.listJobs();
      let resolveCreated!: () => void;
      let resolveRenamed!: () => void;
      const sawCreated = new Promise<void>((resolve) => {
        resolveCreated = resolve;
      });
      const sawRenamed = new Promise<void>((resolve) => {
        resolveRenamed = resolve;
      });

      const stopWatching = matterStoreB.watch((snapshot) => {
        latestWatchedJobs = snapshot.jobs;
        if (snapshot.jobs.some((job) => job.title === 'Oral proceedings prep')) {
          resolveCreated();
        }
        if (snapshot.jobs.some((job) => job.title === 'Oral proceedings prep (final)')) {
          resolveRenamed();
        }
      }, 25);

      // Give fs.watch a tick to attach before external mutations
      await new Promise((resolve) => setTimeout(resolve, 40));

      // Attorney A creates and renames a job, and links private chats
      const newJob = await matterStoreA.createJob({
        title: 'Oral proceedings prep',
        state: 'in_progress',
      });
      await personA.addChatToJob(matter.id, defaultJob.id, 'chat-attorney-a-secret-1');
      await personA.addChatToJob(matter.id, newJob.id, 'chat-attorney-a-secret-2');

      await personB.addChatToJob(matter.id, defaultJob.id, 'chat-attorney-b-private-1');

      await Promise.race([
        sawCreated,
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error('Watcher B did not observe new job')), 4000)
        ),
      ]);

      await matterStoreA.renameJob(newJob.id, 'Oral proceedings prep (final)');

      await Promise.race([
        sawRenamed,
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error('Watcher B did not observe renamed job')), 4000)
        ),
      ]);

      stopWatching();

      expect(latestWatchedJobs.map((j) => j.title)).toContain('Oral proceedings prep (final)');

      // Privacy invariant: neither attorney ever sees the other's chats
      const stateA = await personA.getJobState(matter.id, defaultJob.id);
      const stateB = await personB.getJobState(matter.id, defaultJob.id);
      expect(stateA.chats).toEqual(['chat-attorney-a-secret-1']);
      expect(stateB.chats).toEqual(['chat-attorney-b-private-1']);
      expect(stateB.chats).not.toContain('chat-attorney-a-secret-1');
      expect((await personB.getJobState(matter.id, newJob.id)).chats).toEqual([]);

      // Privacy invariant: no chat ID is ever written inside the shared matter folder
      const sharedFiles = await listAllRelativePaths(sharedMatterDir);
      for (const rel of sharedFiles) {
        const contents = await fs.readFile(path.join(sharedMatterDir, rel), 'utf8');
        expect(contents).not.toContain('chat-attorney-a-secret');
        expect(contents).not.toContain('chat-attorney-b-private');
      }
    } finally {
      matterStoreA.dispose();
      matterStoreB.dispose();
    }
  });

  it('restores jobs, independent active chats, and arrangements after restart', async () => {
    const matterDir = await makeTempDir('patbeam-restart-matter-');
    const userDataDir = await makeTempDir('patbeam-restart-userdata-');

    const arrangementJob1: Arrangement = {
      layout: 'both',
      agentSide: 'right',
      agentHidden: false,
      panes: [],
    };
    const arrangementJob2: Arrangement = {
      layout: 'documents',
      agentSide: 'left',
      agentHidden: true,
      panes: [],
    };

    // Session 1: initialize matter, create second job, record distinct chats & arrangements
    let matterId: string;
    let job1Id: string;
    let job2Id: string;
    {
      const matterStore = new MatterStore(matterDir);
      const personStore = new PersonStore(userDataDir);

      const { matter, defaultJob } = await matterStore.initMatter({
        name: 'EP22734518',
        defaultJobTitle: 'Art. 94(3) reply',
      });
      const secondJob = await matterStore.createJob({
        title: 'Auxiliary request claims',
        state: 'to_do',
        documents: ['claims/Aux1.docx'],
      });

      matterId = matter.id;
      job1Id = defaultJob.id;
      job2Id = secondJob.id;

      await personStore.addChatToJob(matterId, job1Id, 'sess-job1-first');
      await personStore.addChatToJob(matterId, job1Id, 'sess-job1-active');
      await personStore.saveArrangement(matterId, job1Id, arrangementJob1);

      await personStore.addChatToJob(matterId, job2Id, 'sess-job2-only');
      await personStore.saveArrangement(matterId, job2Id, arrangementJob2);

      await personStore.recordOpenedMatter({
        matterId,
        name: matter.name,
        folderPath: matterDir,
        lastJobId: job2Id,
      });

      matterStore.dispose();
    }

    // Session 2: brand-new store instances simulating app quit + reopen
    {
      const reopenedPerson = new PersonStore(userDataDir);
      const lastMatter = await reopenedPerson.getLastOpenedMatter();
      expect(lastMatter).not.toBeNull();
      expect(lastMatter?.matterId).toBe(matterId);
      expect(lastMatter?.folderPath).toBe(path.resolve(matterDir));
      expect(lastMatter?.lastJobId).toBe(job2Id);

      const reopenedMatter = new MatterStore(lastMatter!.folderPath);
      const matter = await reopenedMatter.getMatter();
      const jobs = await reopenedMatter.listJobs();

      expect(matter?.id).toBe(matterId);
      expect(matter?.name).toBe('EP22734518');
      expect(jobs.map((j) => ({ id: j.id, title: j.title, state: j.state, documents: j.documents }))).toEqual([
        { id: job1Id, title: 'Art. 94(3) reply', state: 'in_progress', documents: [] },
        {
          id: job2Id,
          title: 'Auxiliary request claims',
          state: 'to_do',
          documents: ['claims/Aux1.docx'],
        },
      ]);

      const restoredJob1 = await reopenedPerson.getJobState(matterId, job1Id);
      const restoredJob2 = await reopenedPerson.getJobState(matterId, job2Id);

      expect(restoredJob1.activeChatId).toBe('sess-job1-active');
      expect(restoredJob1.chats).toEqual(['sess-job1-active', 'sess-job1-first']);
      expect(restoredJob1.arrangement).toEqual(arrangementJob1);

      expect(restoredJob2.activeChatId).toBe('sess-job2-only');
      expect(restoredJob2.chats).toEqual(['sess-job2-only']);
      expect(restoredJob2.arrangement).toEqual(arrangementJob2);

      reopenedMatter.dispose();
    }
  });
});
