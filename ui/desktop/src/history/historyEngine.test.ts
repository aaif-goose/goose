import fs from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as git from 'isomorphic-git';
import { afterEach, describe, expect, it } from 'vitest';
import { MAX_HISTORY_FILE_SIZE_BYTES, generateUlid } from '@patbeam/craft';
import { HistoryEngine, formatRestoredDateLabel, type RestoreResult } from './historyEngine';
import { HistoryWatcher } from './historyWatcher';

const here = path.dirname(fileURLToPath(import.meta.url));
const PDF_FIXTURE = path.resolve(here, '../../../../packages/patbeam-mcp/fixtures/ep-sample.pdf');
const DOCX_FIXTURE = path.resolve(here, 'fixtures/claims.docx');

const tempDirs: string[] = [];
const cleanups: Array<() => void> = [];

afterEach(async () => {
  for (const cleanup of cleanups.splice(0)) cleanup();
  for (const dir of tempDirs.splice(0)) {
    await fsp.rm(dir, { recursive: true, force: true });
  }
});

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fsp.realpath(await fsp.mkdtemp(path.join(os.tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}

/** Every entry under `root`, hidden ones included, as sorted relative paths. */
async function listEverything(root: string, relDir = ''): Promise<string[]> {
  const result: string[] = [];
  for (const entry of await fsp.readdir(path.join(root, relDir), { withFileTypes: true })) {
    const rel = relDir ? `${relDir}/${entry.name}` : entry.name;
    result.push(entry.isDirectory() ? `${rel}/` : rel);
    if (entry.isDirectory()) result.push(...(await listEverything(root, rel)));
  }
  return result.sort();
}

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** The real claims `.docx` with a different zip comment: a valid Word file with new bytes. */
function docxVariant(base: Buffer, label: string): Buffer {
  const eocd = base.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  if (eocd < 0) throw new Error('The fixture is not a zip file');
  const comment = Buffer.from(label, 'utf8');
  const head = Buffer.from(base.subarray(0, eocd + 22));
  head.writeUInt16LE(comment.length, eocd + 20);
  return Buffer.concat([head, comment]);
}

/** The real EP PDF with a comment line after `%%EOF`: readers ignore it, the bytes differ. */
function pdfVariant(base: Buffer, label: string): Buffer {
  return Buffer.concat([base, Buffer.from(`\n% ${label}\n`, 'latin1')]);
}

interface Harness {
  matterFolder: string;
  userDataDir: string;
  matterId: string;
  engine: HistoryEngine;
}

async function makeHarness(
  Engine: typeof HistoryEngine = HistoryEngine,
  setup?: (matterFolder: string) => Promise<void>
): Promise<Harness> {
  const matterFolder = await makeTempDir('patbeam-matter-');
  const userDataDir = await makeTempDir('patbeam-userdata-');
  await setup?.(matterFolder);
  const matterId = generateUlid();
  let clock = Date.UTC(2026, 11, 16, 9, 0, 0);
  const engine = new Engine({
    matterId,
    matterFolder,
    userDataDir,
    now: () => new Date((clock += 60_000)),
  });
  return { matterFolder, userDataDir, matterId, engine };
}

async function waitFor(condition: () => Promise<boolean>, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await condition()) return;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error(`Condition not met within ${timeoutMs} ms`);
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * Calibration engine: restores by moving the one ref back to the old version (a checkout or
 * reset of the old state) and writing its bytes. The round-trip invariant must reject it.
 */
class CheckoutRestoreEngine extends HistoryEngine {
  override async restoreFileVersion(
    versionId: string,
    relativePath: string
  ): Promise<RestoreResult> {
    const bytes = await this.readFileVersion(versionId, relativePath);
    await fsp.writeFile(path.join(this.matterFolder, relativePath), bytes);
    await git.writeRef({
      fs,
      gitdir: this.gitdir,
      ref: 'refs/heads/main',
      value: versionId,
      force: true,
    });
    return { versionId, label: 'Restored' };
  }
}

/**
 * Runs a generated sequence of saves and restores on a real `.docx`, a real EP PDF and a Markdown
 * file. After each step: every version ever kept reads back byte-identical, is still in the
 * file's History, and the History of a file never gets shorter (a restore adds exactly two rows).
 */
async function runRoundTripSequence(Engine: typeof HistoryEngine, seed: number, steps: number) {
  const docxBase = await fsp.readFile(DOCX_FIXTURE);
  const pdfBase = await fsp.readFile(PDF_FIXTURE);
  const files = ['Claims.docx', 'Prior art/EP-sample.pdf', 'notes.md'] as const;
  const makeBytes = (file: (typeof files)[number], label: string): Buffer =>
    file.endsWith('.docx')
      ? docxVariant(docxBase, label)
      : file.endsWith('.pdf')
        ? pdfVariant(pdfBase, label)
        : Buffer.from(`# Notes\n\n${label}: the light source (14) is a laser diode.\n`, 'utf8');

  const harness = await makeHarness(Engine, async (folder) => {
    await fsp.mkdir(path.join(folder, 'Prior art'));
    for (const file of files) await fsp.writeFile(path.join(folder, file), makeBytes(file, 'v0'));
  });
  const { engine, matterFolder } = harness;
  const random = mulberry32(seed);
  const kept = new Map<string, Map<string, Buffer>>(files.map((file) => [file, new Map()]));
  const historyLength = new Map<string, number>();

  await engine.ensureInitialized();
  for (const file of files) {
    const [first] = await engine.listFileHistory(file);
    kept.get(file)!.set(first.id, await fsp.readFile(path.join(matterFolder, file)));
    historyLength.set(file, 1);
  }

  for (let step = 1; step <= steps; step++) {
    const file = files[Math.floor(random() * files.length)];
    const versions = await engine.listFileHistory(file);
    const restore = step > 2 && random() < 0.35 && versions.length > 1;

    if (restore) {
      const target = versions[1 + Math.floor(random() * (versions.length - 1))];
      const before = await fsp.readFile(path.join(matterFolder, file));
      await engine.restoreFileVersion(target.id, file);
      const after = await engine.listFileHistory(file);
      expect(after.length).toBe(versions.length + 2);
      expect(after[1].label).toBe('Before restore');
      expect(after[0].label).toMatch(/^Restored the version of /);
      kept.get(file)!.set(after[1].id, before);
      kept.get(file)!.set(after[0].id, kept.get(file)!.get(target.id)!);
      expect(
        Buffer.compare(
          await fsp.readFile(path.join(matterFolder, file)),
          kept.get(file)!.get(target.id)!
        )
      ).toBe(0);
    } else {
      const bytes = makeBytes(file, `seed ${seed} step ${step}`);
      await fsp.writeFile(path.join(matterFolder, file), bytes);
      const result =
        random() < 0.5
          ? await engine.takeSnapshot({ kind: 'saved', files: [file] })
          : await engine.takeSnapshot({ kind: 'saved' });
      expect(result.id).not.toBeNull();
      kept.get(file)!.set(result.id!, bytes);
    }

    for (const tracked of files) {
      const list = await engine.listFileHistory(tracked);
      expect(list.length).toBeGreaterThanOrEqual(historyLength.get(tracked)!);
      historyLength.set(tracked, list.length);
      const listedIds = new Set(list.map((version) => version.id));
      for (const [versionId, bytes] of kept.get(tracked)!) {
        expect(listedIds.has(versionId)).toBe(true);
        const read = await engine.readFileVersion(versionId, tracked);
        expect(Buffer.compare(Buffer.from(read), bytes)).toBe(0);
      }
    }
  }
}

describe('HistoryEngine', () => {
  it('reads every version ever kept back byte-identical, and restore never shortens History', async () => {
    for (const seed of [7, 42, 2026]) {
      await runRoundTripSequence(HistoryEngine, seed, 24);
    }
  }, 60_000);

  it('calibration: a restore that checks out the old version (moves the ref back) fails the round trip', async () => {
    await expect(runRoundTripSequence(CheckoutRestoreEngine, 42, 24)).rejects.toThrow();
  }, 60_000);

  it('three saves, then restore of the first: the file has the first content and History has five rows', async () => {
    const { engine, matterFolder } = await makeHarness();
    await engine.ensureInitialized();
    const docxBase = await fsp.readFile(DOCX_FIXTURE);
    const file = path.join(matterFolder, 'Claims.docx');
    const saves = [1, 2, 3].map((n) => docxVariant(docxBase, `save ${n}`));
    for (const bytes of saves) {
      await fsp.writeFile(file, bytes);
      await engine.takeSnapshot({ kind: 'saved-in-word', files: ['Claims.docx'] });
    }
    const three = await engine.listFileHistory('Claims.docx');
    expect(three.map((version) => version.label)).toEqual([
      'Saved in Word',
      'Saved in Word',
      'Saved in Word',
    ]);
    expect(three.every((version) => version.actor === 'person')).toBe(true);

    const restored = await engine.restoreFileVersion(three[2].id, 'Claims.docx');
    expect(Buffer.compare(await fsp.readFile(file), saves[0])).toBe(0);
    const five = await engine.listFileHistory('Claims.docx');
    expect(five).toHaveLength(5);
    expect(five[0].id).toBe(restored.versionId);
    const restoredDate = formatRestoredDateLabel(new Date(three[2].timestamp));
    expect(restoredDate).toMatch(/^16 Dec, \d{2}:02$/);
    expect(five[0].label).toBe(`Restored the version of ${restoredDate}`);
    expect(five[1].label).toBe('Before restore');
    expect(five.slice(2).map((version) => version.id)).toEqual(three.map((version) => version.id));
    expect(five[0].sizeBytes).toBe(saves[0].byteLength);
  });

  it('leaves the matter folder with exactly the same entries after 50 versions (no .git, no temporary file)', async () => {
    const docxBase = await fsp.readFile(DOCX_FIXTURE);
    const pdfBase = await fsp.readFile(PDF_FIXTURE);
    const { engine, matterFolder, userDataDir, matterId } = await makeHarness(
      HistoryEngine,
      async (folder) => {
        await fsp.mkdir(path.join(folder, 'Drafts'));
        await fsp.writeFile(
          path.join(folder, 'Drafts', 'Claims.docx'),
          docxVariant(docxBase, 'v0')
        );
        await fsp.writeFile(path.join(folder, 'EP-sample.pdf'), pdfBase);
        await fsp.writeFile(path.join(folder, 'notes.md'), '# Notes\n');
      }
    );
    const before = await listEverything(matterFolder);

    let versions = 0;
    const first = await engine.ensureInitialized();
    if (first.created) versions++;
    for (let n = 1; versions < 50; n++) {
      if (n % 7 === 0) {
        const list = await engine.listFileHistory('Drafts/Claims.docx');
        await engine.restoreFileVersion(list[list.length - 1].id, 'Drafts/Claims.docx');
        versions += 2;
        continue;
      }
      await fsp.writeFile(
        path.join(matterFolder, 'Drafts', 'Claims.docx'),
        docxVariant(docxBase, `v${n}`)
      );
      await fsp.writeFile(path.join(matterFolder, 'notes.md'), `# Notes\n\nVersion ${n}\n`);
      const result = await engine.takeSnapshot(
        n % 2 === 0
          ? { kind: 'saved' }
          : { kind: 'saved', files: ['Drafts/Claims.docx', 'notes.md'] }
      );
      if (result.id) versions++;
    }

    expect(versions).toBeGreaterThanOrEqual(50);
    expect(await listEverything(matterFolder)).toEqual(before);
    expect(fs.existsSync(path.join(userDataDir, 'history', `${matterId}.git`, 'HEAD'))).toBe(true);
  }, 60_000);

  it('calibration: the folder check sees the .git folder of a store kept inside the matter folder', async () => {
    const folder = await makeTempDir('patbeam-matter-');
    await fsp.writeFile(path.join(folder, 'notes.md'), '# Notes\n');
    const before = await listEverything(folder);
    await git.init({ fs, dir: folder });
    expect(await listEverything(folder)).not.toEqual(before);
  });

  it('refuses a history store inside the matter folder', async () => {
    const matterFolder = await makeTempDir('patbeam-matter-');
    const engine = new HistoryEngine({
      matterId: generateUlid(),
      matterFolder,
      userDataDir: matterFolder,
    });
    await expect(engine.ensureInitialized()).rejects.toThrow('outside the matter folder');
    expect(await listEverything(matterFolder)).toEqual([]);
  });

  it('lists a file of 200 MB as "not kept" and still keeps the other saved files', async () => {
    const docxBase = await fsp.readFile(DOCX_FIXTURE);
    const { engine, matterFolder } = await makeHarness(HistoryEngine, async (folder) => {
      await fsp.writeFile(path.join(folder, 'Claims.docx'), docxVariant(docxBase, 'v0'));
    });
    await engine.ensureInitialized();

    const bigPath = path.join(matterFolder, 'Scanned file wrapper.pdf');
    const handle = await fsp.open(bigPath, 'w');
    await handle.truncate(MAX_HISTORY_FILE_SIZE_BYTES);
    await handle.close();
    const changed = docxVariant(docxBase, 'v1');
    await fsp.writeFile(path.join(matterFolder, 'Claims.docx'), changed);

    const full = await engine.takeSnapshot({ kind: 'saved' });
    expect(full.notKept).toEqual([
      { path: 'Scanned file wrapper.pdf', sizeBytes: MAX_HISTORY_FILE_SIZE_BYTES },
    ]);
    expect(full.files).toEqual(['Claims.docx']);
    expect(
      Buffer.compare(Buffer.from(await engine.readFileVersion(full.id!, 'Claims.docx')), changed)
    ).toBe(0);

    const named = await engine.takeSnapshot({ kind: 'saved', files: ['Scanned file wrapper.pdf'] });
    expect(named).toEqual({
      id: null,
      files: [],
      notKept: [{ path: 'Scanned file wrapper.pdf', sizeBytes: MAX_HISTORY_FILE_SIZE_BYTES }],
    });
    expect(await engine.listFileHistory('Scanned file wrapper.pdf')).toEqual([]);

    const stats = await engine.getHistoryStats();
    expect(stats.notKept.map((file) => file.path)).toEqual(['Scanned file wrapper.pdf']);
    expect(stats.bytesOnDisk).toBeGreaterThan(0);
    expect(stats.bytesOnDisk).toBeLessThan(MAX_HISTORY_FILE_SIZE_BYTES / 100);
  });

  it.skipIf(process.platform === 'win32' || process.getuid?.() === 0)(
    'keeps every version when the history cannot be read during a save',
    async () => {
      const { engine, matterFolder } = await makeHarness();
      const file = path.join(matterFolder, 'notes.md');
      for (const text of ['one', 'two', 'three']) {
        await fsp.writeFile(file, text);
        await engine.takeSnapshot({ kind: 'saved' });
      }
      const before = await engine.listFileHistory('notes.md');
      expect(before).toHaveLength(3);

      const ref = path.join(engine.gitdir, 'refs/heads/main');
      await fsp.writeFile(file, 'four');
      const other = new HistoryEngine({
        matterId: generateUlid(),
        matterFolder,
        userDataDir: await makeTempDir('patbeam-userdata-'),
      });
      await fsp.cp(engine.gitdir, other.gitdir, { recursive: true });
      for (const [reader, blocked] of [
        [engine, ref],
        [engine, engine.gitdir],
        [other, path.join(other.gitdir, 'refs/heads/main')],
      ] as const) {
        const { mode } = await fsp.stat(blocked);
        await fsp.chmod(blocked, 0o000);
        try {
          await expect(reader.listFileHistory('notes.md')).rejects.toThrow('cannot be read');
          await expect(reader.takeSnapshot({ kind: 'saved' })).rejects.toThrow('cannot be read');
        } finally {
          await fsp.chmod(blocked, mode);
        }
      }

      for (const reader of [engine, other]) {
        await reader.takeSnapshot({ kind: 'saved' });
        const after = await reader.listFileHistory('notes.md');
        expect(after.slice(1)).toEqual(before);
        expect(after).toHaveLength(4);
      }
    }
  );

  it('does not start again over a damaged history, and leaves no temporary file', async () => {
    const { engine, matterFolder } = await makeHarness();
    await fsp.writeFile(path.join(matterFolder, 'notes.md'), 'one');
    await engine.takeSnapshot({ kind: 'saved' });
    expect((await fsp.readdir(engine.gitdir)).filter((name) => name.endsWith('.tmp'))).toEqual([]);

    const ref = path.join(engine.gitdir, 'refs/heads/main');
    await fsp.writeFile(ref, '');
    await fsp.writeFile(path.join(matterFolder, 'notes.md'), 'two');
    await expect(engine.takeSnapshot({ kind: 'saved' })).rejects.toThrow('cannot be read');
    expect(await fsp.readFile(ref, 'utf8')).toBe('');
  });

  it('adds no version when nothing changed', async () => {
    const { engine } = await makeHarness(HistoryEngine, async (folder) => {
      await fsp.writeFile(path.join(folder, 'notes.md'), '# Notes\n');
    });
    await engine.ensureInitialized();
    expect((await engine.takeSnapshot({ kind: 'saved' })).id).toBeNull();
    expect((await engine.takeSnapshot({ kind: 'saved', files: ['notes.md'] })).id).toBeNull();
    expect(await engine.listFileHistory('notes.md')).toHaveLength(1);
  });
});

describe('HistoryWatcher', () => {
  const STABLE_MS = 300;

  async function startWatched(setup: (folder: string) => Promise<void>) {
    const harness = await makeHarness(HistoryEngine, setup);
    await harness.engine.ensureInitialized();
    const watcher = new HistoryWatcher({
      folderPath: harness.matterFolder,
      engine: harness.engine,
      stableMs: STABLE_MS,
    });
    watcher.start();
    cleanups.push(() => watcher.stop());
    await sleep(200);
    return harness;
  }

  it('keeps one "Saved in Word" version after the Word lock goes, not one per save', async () => {
    const docxBase = await fsp.readFile(DOCX_FIXTURE);
    const { engine, matterFolder } = await startWatched(async (folder) => {
      await fsp.writeFile(path.join(folder, 'Claims.docx'), docxVariant(docxBase, 'v0'));
    });
    const lock = path.join(matterFolder, '~$Claims.docx');
    await fsp.writeFile(lock, 'owner');

    let last: Buffer = Buffer.alloc(0);
    for (const n of [1, 2, 3]) {
      last = docxVariant(docxBase, `save ${n}`);
      await fsp.writeFile(path.join(matterFolder, 'Claims.docx'), last);
      await sleep(STABLE_MS * 2.5);
    }
    await sleep(STABLE_MS * 2);
    expect(await engine.listFileHistory('Claims.docx')).toHaveLength(1);

    await fsp.unlink(lock);
    await waitFor(async () => (await engine.listFileHistory('Claims.docx')).length === 2, 5000);
    await sleep(STABLE_MS * 4);
    const history = await engine.listFileHistory('Claims.docx');
    expect(history.map((version) => version.label)).toEqual([
      'Saved in Word',
      'First version in PatBeam',
    ]);
    expect(
      Buffer.compare(Buffer.from(await engine.readFileVersion(history[0].id, 'Claims.docx')), last)
    ).toBe(0);
  }, 20_000);

  it('calibration: the same three spaced saves with no Word lock keep three "Saved" versions', async () => {
    const docxBase = await fsp.readFile(DOCX_FIXTURE);
    const { engine, matterFolder } = await startWatched(async (folder) => {
      await fsp.writeFile(path.join(folder, 'Claims.docx'), docxVariant(docxBase, 'v0'));
    });
    for (const n of [1, 2, 3]) {
      await fsp.writeFile(
        path.join(matterFolder, 'Claims.docx'),
        docxVariant(docxBase, `save ${n}`)
      );
      await waitFor(
        async () => (await engine.listFileHistory('Claims.docx')).length === n + 1,
        5000
      );
    }
    const labels = (await engine.listFileHistory('Claims.docx')).map((version) => version.label);
    expect(labels).toEqual(['Saved', 'Saved', 'Saved', 'First version in PatBeam']);
  }, 20_000);

  it('a file of 200 MB never blocks the version of a file saved beside it', async () => {
    const { engine, matterFolder } = await startWatched(async (folder) => {
      await fsp.writeFile(path.join(folder, 'notes.md'), '# Notes\n');
    });
    const handle = await fsp.open(path.join(matterFolder, 'Scan.pdf'), 'w');
    await handle.truncate(MAX_HISTORY_FILE_SIZE_BYTES);
    await handle.close();
    await fsp.writeFile(path.join(matterFolder, 'notes.md'), '# Notes\n\nThe detector (16).\n');
    await waitFor(async () => (await engine.listFileHistory('notes.md')).length === 2, 5000);
    expect(await engine.listFileHistory('Scan.pdf')).toEqual([]);
  }, 20_000);

  it('keeps one "Saved" version for a file written in several parts within 3 s', async () => {
    const { engine, matterFolder } = await startWatched(async (folder) => {
      await fsp.writeFile(path.join(folder, 'notes.md'), '# Notes\n');
    });
    let text = '# Notes\n';
    for (let part = 1; part <= 6; part++) {
      text += `Part ${part}: the detector (16) receives the reflected light.\n`;
      await fsp.writeFile(path.join(matterFolder, 'notes.md'), text);
      await sleep(STABLE_MS / 3);
    }
    await waitFor(async () => (await engine.listFileHistory('notes.md')).length >= 2, 5000);
    await sleep(STABLE_MS * 3);
    const history = await engine.listFileHistory('notes.md');
    expect(history.map((version) => version.label)).toEqual(['Saved', 'First version in PatBeam']);
    expect(
      Buffer.from(await engine.readFileVersion(history[0].id, 'notes.md')).toString('utf8')
    ).toBe(text);
  }, 20_000);

  it('waits until a file stops changing: one version after many writes, also when change events are missed', async () => {
    const harness = await makeHarness(HistoryEngine, async (folder) => {
      await fsp.writeFile(path.join(folder, 'notes.md'), '# Notes\n');
    });
    const { engine, matterFolder } = harness;
    await engine.ensureInitialized();
    // Not started: no file events at all. Only the first change is told to the watcher.
    const watcher = new HistoryWatcher({ folderPath: matterFolder, engine, stableMs: STABLE_MS });
    cleanups.push(() => watcher.stop());

    const file = path.join(matterFolder, 'notes.md');
    let text = '# Notes\n';
    watcher.notifyPathChanged('notes.md');
    for (let part = 1; part <= 8; part++) {
      text += `Part ${part} of the reply to the Art. 94(3) communication.\n`;
      await fsp.writeFile(file, text);
      await sleep(STABLE_MS / 3);
    }
    expect(await engine.listFileHistory('notes.md')).toHaveLength(1);

    await waitFor(async () => (await engine.listFileHistory('notes.md')).length === 2, 5000);
    await sleep(STABLE_MS * 3);
    const history = await engine.listFileHistory('notes.md');
    expect(history.map((version) => version.label)).toEqual(['Saved', 'First version in PatBeam']);
    expect(
      Buffer.from(await engine.readFileVersion(history[0].id, 'notes.md')).toString('utf8')
    ).toBe(text);
  }, 20_000);
});
