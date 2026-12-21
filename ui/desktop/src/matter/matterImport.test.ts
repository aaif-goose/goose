import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { listMatterFiles } from './matterFiles';
import { importFilesIntoMatter, numberedFileName } from './matterImport';
import { MatterStore } from './matterStore';

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}

async function makeMatter(): Promise<{ matterDir: string; jobId: string; store: MatterStore }> {
  const matterDir = await makeTempDir('patbeam-import-matter-');
  const store = new MatterStore(matterDir);
  const { defaultJob } = await store.initMatter({ name: 'EP 3 456 789' });
  return { matterDir, jobId: defaultJob.id, store };
}

async function writeFile(dir: string, name: string, content: string | Buffer): Promise<string> {
  const filePath = path.join(dir, name);
  await fs.mkdir(path.dirname(filePath), { recursive: true });
  await fs.writeFile(filePath, content);
  return filePath;
}

async function attorneyFiles(matterDir: string): Promise<string[]> {
  return (await fs.readdir(matterDir)).filter((name) => name !== '.patbeam').sort();
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      await fs.rm(dir, { recursive: true, force: true });
    }
  }
});

describe('numberedFileName', () => {
  it('puts the number before the extension', () => {
    expect(numberedFileName('D1.pdf', 1)).toBe('D1.pdf');
    expect(numberedFileName('D1.pdf', 2)).toBe('D1 (2).pdf');
    expect(numberedFileName('notes', 3)).toBe('notes (3)');
    expect(numberedFileName('claims.v2.docx', 2)).toBe('claims.v2 (2).docx');
  });
});

describe('importFilesIntoMatter', () => {
  it('copies a file intact into the matter and points the job to it', async () => {
    const { matterDir, jobId, store } = await makeMatter();
    const outside = await makeTempDir('patbeam-import-src-');
    const bytes = Buffer.from([0x25, 0x50, 0x44, 0x46, 0x2d, 0x00, 0xff, 0x10, 0x0a]);
    const source = await writeFile(outside, 'D1.pdf', bytes);

    const result = await importFilesIntoMatter(matterDir, [source], { jobId });

    expect(result.skipped).toEqual([]);
    expect(result.jobLinkError).toBeUndefined();
    expect(result.added).toEqual([{ path: 'D1.pdf', name: 'D1.pdf', copied: true }]);
    expect(await fs.readFile(path.join(matterDir, 'D1.pdf'))).toEqual(bytes);
    // The source stays where it was.
    expect(await fs.readFile(source)).toEqual(bytes);

    const job = await store.getJob(jobId);
    expect(job?.documents).toEqual(['D1.pdf']);

    // The new file shows in the matter file list that the workbench reads.
    const listed = await listMatterFiles(matterDir);
    expect(listed.map((file) => file.path)).toEqual(['D1.pdf']);
    store.dispose();
  });

  it('never overwrites a file of the attorney: D1.pdf becomes D1 (2).pdf, then D1 (3).pdf', async () => {
    const { matterDir, jobId, store } = await makeMatter();
    await writeFile(matterDir, 'D1.pdf', 'original of the attorney');
    const firstSource = await writeFile(await makeTempDir('patbeam-import-a-'), 'D1.pdf', 'second');
    const secondSource = await writeFile(await makeTempDir('patbeam-import-b-'), 'D1.pdf', 'third');

    const first = await importFilesIntoMatter(matterDir, [firstSource], { jobId });
    const second = await importFilesIntoMatter(matterDir, [secondSource], { jobId });

    expect(first.added).toEqual([{ path: 'D1 (2).pdf', name: 'D1 (2).pdf', copied: true }]);
    expect(second.added).toEqual([{ path: 'D1 (3).pdf', name: 'D1 (3).pdf', copied: true }]);
    expect(await fs.readFile(path.join(matterDir, 'D1.pdf'), 'utf8')).toBe(
      'original of the attorney'
    );
    expect(await fs.readFile(path.join(matterDir, 'D1 (2).pdf'), 'utf8')).toBe('second');
    expect(await fs.readFile(path.join(matterDir, 'D1 (3).pdf'), 'utf8')).toBe('third');
    expect(await attorneyFiles(matterDir)).toEqual(['D1 (2).pdf', 'D1 (3).pdf', 'D1.pdf']);
    expect((await store.getJob(jobId))?.documents).toEqual(['D1 (2).pdf', 'D1 (3).pdf']);
    store.dispose();
  });

  it('does not write through a dangling symlink that takes the name', async () => {
    const { matterDir } = await makeMatter();
    const elsewhere = await makeTempDir('patbeam-import-elsewhere-');
    const trap = path.join(elsewhere, 'trap.pdf');
    await fs.symlink(trap, path.join(matterDir, 'D1.pdf'));
    const source = await writeFile(await makeTempDir('patbeam-import-src-'), 'D1.pdf', 'new');

    const result = await importFilesIntoMatter(matterDir, [source]);

    expect(result.added).toEqual([{ path: 'D1 (2).pdf', name: 'D1 (2).pdf', copied: true }]);
    await expect(fs.access(trap)).rejects.toThrow();
  });

  it('links a file that is already inside the matter without a second copy', async () => {
    const { matterDir, jobId, store } = await makeMatter();
    await writeFile(matterDir, 'Prior art/D2.pdf', 'already here');
    const before = await attorneyFiles(matterDir);

    const result = await importFilesIntoMatter(
      matterDir,
      [path.join(matterDir, 'Prior art', 'D2.pdf')],
      { jobId }
    );

    expect(result.added).toEqual([{ path: 'Prior art/D2.pdf', name: 'D2.pdf', copied: false }]);
    expect(await attorneyFiles(matterDir)).toEqual(before);
    expect(await fs.readdir(path.join(matterDir, 'Prior art'))).toEqual(['D2.pdf']);
    expect((await store.getJob(jobId))?.documents).toEqual(['Prior art/D2.pdf']);

    // A second import of the same file adds no second pointer.
    await importFilesIntoMatter(matterDir, [path.join(matterDir, 'Prior art', 'D2.pdf')], {
      jobId,
    });
    expect((await store.getJob(jobId))?.documents).toEqual(['Prior art/D2.pdf']);
    store.dispose();
  });

  it('refuses folders, files inside .patbeam, hidden files and paths that do not exist', async () => {
    const { matterDir, jobId, store } = await makeMatter();
    const outside = await makeTempDir('patbeam-import-src-');
    const folder = path.join(outside, 'A folder');
    await fs.mkdir(folder);
    const hidden = await writeFile(outside, '.env', 'SECRET=1');
    const lockFile = await writeFile(outside, '~$Draft.docx', 'lock');
    const jobFile = path.join(matterDir, '.patbeam', 'jobs', `${jobId}.json`);
    const matterFile = path.join(matterDir, '.patbeam', 'matter.json');
    const missing = path.join(outside, 'missing.pdf');

    const result = await importFilesIntoMatter(
      matterDir,
      [folder, jobFile, matterFile, hidden, lockFile, missing, 'relative/D1.pdf', matterDir],
      { jobId }
    );

    expect(result.added).toEqual([]);
    expect(result.skipped.map((item) => [path.basename(item.sourcePath), item.reason])).toEqual([
      ['A folder', 'directory'],
      [`${jobId}.json`, 'inside-patbeam'],
      ['matter.json', 'inside-patbeam'],
      ['.env', 'hidden-file'],
      ['~$Draft.docx', 'hidden-file'],
      ['missing.pdf', 'not-found'],
      ['D1.pdf', 'invalid-path'],
      [path.basename(matterDir), 'directory'],
    ]);
    expect(await attorneyFiles(matterDir)).toEqual([]);
    expect((await store.getJob(jobId))?.documents).toEqual([]);
    store.dispose();
  });

  it('refuses a symlink in the matter that points into .patbeam', async () => {
    const { matterDir, jobId } = await makeMatter();
    const link = path.join(matterDir, 'looks-normal.json');
    await fs.symlink(path.join(matterDir, '.patbeam', 'jobs', `${jobId}.json`), link);

    const result = await importFilesIntoMatter(matterDir, [link], { jobId });

    expect(result.added).toEqual([]);
    expect(result.skipped).toEqual([{ sourcePath: link, reason: 'inside-patbeam' }]);
  });

  it('copies the content of a symlinked source under the name the attorney chose', async () => {
    const { matterDir } = await makeMatter();
    const outside = await makeTempDir('patbeam-import-src-');
    const target = await writeFile(outside, 'real-name.pdf', 'content');
    const link = path.join(outside, 'D3.pdf');
    await fs.symlink(target, link);

    const result = await importFilesIntoMatter(matterDir, [link]);

    expect(result.added).toEqual([{ path: 'D3.pdf', name: 'D3.pdf', copied: true }]);
    const stat = await fs.lstat(path.join(matterDir, 'D3.pdf'));
    expect(stat.isSymbolicLink()).toBe(false);
    expect(await fs.readFile(path.join(matterDir, 'D3.pdf'), 'utf8')).toBe('content');
  });

  it('copies the same source one time when it is chosen twice', async () => {
    const { matterDir } = await makeMatter();
    const source = await writeFile(await makeTempDir('patbeam-import-src-'), 'D4.pdf', 'once');

    const result = await importFilesIntoMatter(matterDir, [source, source]);

    expect(result.added).toEqual([{ path: 'D4.pdf', name: 'D4.pdf', copied: true }]);
    expect(result.skipped).toEqual([{ sourcePath: source, reason: 'duplicate' }]);
    expect(await attorneyFiles(matterDir)).toEqual(['D4.pdf']);
  });

  it('keeps the copied files and reports the job error when the job does not exist', async () => {
    const { matterDir } = await makeMatter();
    const source = await writeFile(await makeTempDir('patbeam-import-src-'), 'D5.pdf', 'kept');

    const result = await importFilesIntoMatter(matterDir, [source], { jobId: 'no-such-job' });

    expect(result.added).toEqual([{ path: 'D5.pdf', name: 'D5.pdf', copied: true }]);
    expect(result.jobLinkError).toMatch(/no-such-job|not found/i);
    expect(await attorneyFiles(matterDir)).toEqual(['D5.pdf']);
  });

  it('refuses a matter folder that is a file', async () => {
    const outside = await makeTempDir('patbeam-import-src-');
    const notAFolder = await writeFile(outside, 'file.txt', 'x');

    await expect(importFilesIntoMatter(notAFolder, [notAFolder])).rejects.toThrow(/not a folder/);
  });
});
