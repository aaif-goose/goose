import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  buildRedlineModel,
  generateUlid,
  proposeDocxChanges,
  readDocxParagraphs,
  readZip,
  zipEntryData,
  type RedlineBlock,
  type RedlineChange,
} from '@patbeam/craft';
import { describeDocxSaveOnDisk } from '../history/docxStagedChanges';
import { HistoryEngine } from '../history/historyEngine';
import { HistoryWatcher } from '../history/historyWatcher';
import { readDocxRedline, resolveDocxChanges } from './docxReview';

const here = path.dirname(fileURLToPath(import.meta.url));
/** Real claims with numbering, a table, a tracked change of the attorney and her comment. */
const CLAIMS_FIXTURE = path.resolve(
  here,
  '../../../../packages/patbeam-craft/fixtures/claims-with-comments.docx'
);
const DOCUMENT = 'Claims.docx';
const AGENT = 'PatBeam';
const ATTORNEY = 'Mara Keller';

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

async function readBytes(file: string): Promise<Uint8Array> {
  return new Uint8Array(await fsp.readFile(file));
}

/**
 * What the agent's tool does: three tracked changes by "Claude" on the claims. A replacement
 * with a reason, an insertion with no reason, and a deletion with a reason.
 */
function stageAgentChanges(docx: Uint8Array): Uint8Array {
  const paragraphs = readDocxParagraphs(docx);
  const byText = (start: string) => {
    const found = paragraphs.find((paragraph) => paragraph.baseText.startsWith(start));
    if (!found) throw new Error(`The fixture has no paragraph "${start}"`);
    return found;
  };
  const transmitter = byText('a wireless transmitter');
  const temperature = byText('a temperature sensor');
  const housing = byText('The sensor assembly (10) according to claim 1, wherein the housing');
  const staged = proposeDocxChanges(
    docx,
    [
      {
        paraId: transmitter.paraId,
        baseTextHash: transmitter.baseTextHash,
        operations: [
          {
            kind: 'replace',
            targetText: 'wireless',
            newText: 'wired',
            comment: 'D1 shows a wireless link.',
          },
        ],
      },
      {
        paraId: temperature.paraId,
        baseTextHash: temperature.baseTextHash,
        operations: [
          {
            kind: 'insert',
            targetText: 'a temperature sensor (18)',
            newText: ' arranged in the housing (12)',
          },
        ],
      },
      {
        paraId: housing.paraId,
        baseTextHash: housing.baseTextHash,
        operations: [
          {
            kind: 'delete',
            targetText: 'The alloy resists corrosion.',
            comment: 'No basis as filed.',
          },
        ],
      },
    ],
    AGENT,
    '2026-12-20T10:00:00Z'
  );
  if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
  return staged.docx;
}

async function makeMatter(options: { staged: boolean }) {
  const matterFolder = await makeTempDir('patbeam-review-matter-');
  const userDataDir = await makeTempDir('patbeam-review-data-');
  const file = path.join(matterFolder, DOCUMENT);
  const original = await readBytes(CLAIMS_FIXTURE);
  await fsp.writeFile(file, original);
  const engine = new HistoryEngine({ matterId: generateUlid(), matterFolder, userDataDir });
  await engine.ensureInitialized();
  const staged = stageAgentChanges(original);
  if (options.staged) await fsp.writeFile(file, staged);
  const labels = async () =>
    (await engine.listFileHistory(DOCUMENT)).map((version) => version.label);
  const review = (
    mode: 'accept' | 'reject',
    revisionIds: readonly string[] | 'all',
    reviewOptions?: { removeAttachedComments?: boolean }
  ) =>
    resolveDocxChanges({
      matterFolder,
      relativePath: DOCUMENT,
      mode,
      revisionIds,
      options: reviewOptions,
      history: engine,
    });
  return { matterFolder, file, engine, original, staged, labels, review };
}

function paragraphBlocks(
  blocks: readonly RedlineBlock[]
): Extract<RedlineBlock, { kind: 'paragraph' }>[] {
  return blocks.flatMap((block) =>
    block.kind === 'paragraph'
      ? [block]
      : block.rows.flatMap((row) => row.cells.flatMap((cell) => paragraphBlocks(cell.blocks)))
  );
}

/** The text of the paragraph that holds `text`, as `[text, state]` for each stretch of one state. */
function textOfParagraphWith(docx: Uint8Array, text: string): Array<[string, string]> {
  const found = paragraphBlocks(buildRedlineModel(docx).blocks).find((block) =>
    block.runs
      .map((run) => run.text)
      .join('')
      .includes(text)
  );
  if (!found) throw new Error(`No paragraph holds "${text}"`);
  const stretches: Array<[string, string]> = [];
  for (const run of found.runs) {
    const last = stretches[stretches.length - 1];
    if (last && last[1] === run.state) last[0] += run.text;
    else stretches.push([run.text, run.state]);
  }
  return stretches;
}

function changeOf(changes: readonly RedlineChange[], text: string): RedlineChange {
  const found = changes.find(
    (change) => change.insertedText.includes(text) || change.deletedText.includes(text)
  );
  if (!found) throw new Error(`No change holds "${text}"`);
  return found;
}

function documentXmlOf(docx: Uint8Array): string {
  const entry = readZip(docx).entries.find((candidate) => candidate.name === 'word/document.xml');
  if (!entry) throw new Error('The file has no main document part');
  return new TextDecoder().decode(zipEntryData(entry));
}

/** The XML of each paragraph by its id, as it is in the file. */
function paragraphXmlById(docx: Uint8Array): Map<string, string> {
  const xml = documentXmlOf(docx);
  return new Map(
    readDocxParagraphs(docx).map((paragraph) => [
      paragraph.paraId,
      xml.slice(paragraph.span.start, paragraph.span.end),
    ])
  );
}

function otherZipEntries(docx: Uint8Array, changedParts: readonly string[]): Map<string, string> {
  return new Map(
    readZip(docx)
      .entries.filter((entry) => !changedParts.includes(entry.name))
      .map((entry) => [entry.name, Buffer.from(entry.localRecord).toString('base64')])
  );
}

async function waitFor(condition: () => Promise<boolean>, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await condition()) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Condition not met within ${timeoutMs} ms`);
}

describe('review of a Word file with staged changes', () => {
  it('shows each staged change of the agent once, beside the changes of the attorney', async () => {
    const { matterFolder } = await makeMatter({ staged: true });
    const redline = await readDocxRedline(matterFolder, DOCUMENT);

    expect(redline.pendingCount).toBe(4);
    expect(redline.authorCounts).toEqual({ [AGENT]: 3, [ATTORNEY]: 1 });
    const replacement = changeOf(redline.model.changes, 'wired');
    expect(replacement).toMatchObject({
      kind: 'replace',
      author: AGENT,
      deletedText: 'wireless',
      insertedText: 'wired',
    });
    expect(replacement.revisionIds).toHaveLength(2);
    expect(
      redline.model.comments.filter((comment) => replacement.commentIds.includes(comment.id))
    ).toEqual([expect.objectContaining({ author: AGENT, text: 'D1 shows a wireless link.' })]);
  });

  it('accepts one change and rejects another on disk, and touches nothing else', async () => {
    const { file, engine, staged, labels, review } = await makeMatter({ staged: true });
    const changes = buildRedlineModel(staged).changes;
    const replacement = changeOf(changes, 'wired');
    const insertion = changeOf(changes, 'arranged in the housing');
    const deletion = changeOf(changes, 'resists corrosion');

    const accepted = await review('accept', replacement.revisionIds);
    expect(accepted).toMatchObject({ ok: true, resolvedCount: 1 });
    const rejected = await review('reject', insertion.revisionIds);
    expect(rejected).toMatchObject({ ok: true, resolvedCount: 1 });
    if (!rejected.ok) throw new Error(rejected.message);

    const onDisk = await readBytes(file);
    expect(textOfParagraphWith(staged, 'transmitter (20)')).toEqual([
      ['a ', 'normal'],
      ['wireless', 'del'],
      ['wired', 'ins'],
      [' transmitter (20) coupled to the controller (16).', 'normal'],
    ]);
    expect(textOfParagraphWith(onDisk, 'transmitter (20)')).toEqual([
      ['a wired transmitter (20) coupled to the controller (16).', 'normal'],
    ]);
    expect(textOfParagraphWith(onDisk, 'a temperature sensor')).toEqual([
      ['a temperature sensor (18); and', 'normal'],
    ]);

    // The pane gets the same state as the file: the deletion of the agent and the change of the
    // attorney still wait.
    expect(rejected.redline).toEqual(await readDocxRedline(path.dirname(file), DOCUMENT));
    expect(rejected.redline.authorCounts).toEqual({ [AGENT]: 1, [ATTORNEY]: 1 });
    expect(rejected.redline.model.changes.map((change) => change.revisionIds)).toEqual([
      deletion.revisionIds,
      changeOf(changes, 'configured').revisionIds,
    ]);

    // The reason of the accepted change goes with it. The reason of the change that still waits
    // and the comment of the attorney stay.
    expect(
      rejected.redline.model.comments.map((comment) => [comment.author, comment.text])
    ).toEqual([
      [ATTORNEY, 'Is "wind power plant" the better term here?'],
      [AGENT, 'No basis as filed.'],
    ]);

    const before = paragraphXmlById(staged);
    const after = paragraphXmlById(onDisk);
    const touched = [replacement.paraId, insertion.paraId];
    expect([...after.keys()]).toEqual([...before.keys()]);
    for (const [paraId, xml] of before) {
      if (touched.includes(paraId)) {
        expect(after.get(paraId), `paragraph ${paraId} must change`).not.toBe(xml);
      } else {
        expect(after.get(paraId), `paragraph ${paraId} must keep its bytes`).toBe(xml);
      }
    }
    const changedParts = ['word/document.xml', 'word/comments.xml'];
    expect(otherZipEntries(onDisk, changedParts)).toEqual(otherZipEntries(staged, changedParts));

    expect(await labels()).toEqual([
      'You rejected 1 change',
      'You accepted 1 change',
      'PatBeam staged 3 changes',
      'First version in PatBeam',
    ]);
    // The staged state is a version of its own, also when the accept came before the watcher.
    const versions = await engine.listFileHistory(DOCUMENT);
    const stagedVersion = await engine.readFileVersion(versions[2].id, DOCUMENT);
    expect(Buffer.from(stagedVersion).equals(Buffer.from(staged))).toBe(true);
    expect(Buffer.from(await engine.readFileVersion(versions[0].id, DOCUMENT))).toEqual(
      Buffer.from(onDisk)
    );
  });

  it('counts the changes as the attorney sees them when all are accepted', async () => {
    const { file, staged, labels, review } = await makeMatter({ staged: true });
    const outcome = await review('accept', 'all');

    expect(outcome).toMatchObject({ ok: true, resolvedCount: 4 });
    const onDisk = await readBytes(file);
    expect(buildRedlineModel(onDisk).changes).toEqual([]);
    expect(readDocxParagraphs(onDisk).map((paragraph) => paragraph.baseText)).toEqual(
      readDocxParagraphs(staged).map((paragraph) => paragraph.baseText)
    );
    expect((await labels())[0]).toBe('You accepted 4 changes');
  });

  it('keeps the reason of a change when asked to', async () => {
    const { staged, review } = await makeMatter({ staged: true });
    const replacement = changeOf(buildRedlineModel(staged).changes, 'wired');
    const outcome = await review('accept', replacement.revisionIds, {
      removeAttachedComments: false,
    });
    if (!outcome.ok) throw new Error(outcome.message);
    expect(outcome.redline.model.comments.map((comment) => comment.text)).toContain(
      'D1 shows a wireless link.'
    );
  });

  it('refuses while Word has the document open, and changes no file and no history', async () => {
    const { matterFolder, file, staged, labels, review } = await makeMatter({ staged: true });
    const replacement = changeOf(buildRedlineModel(staged).changes, 'wired');
    const lock = path.join(matterFolder, '~$aims.docx');
    await fsp.writeFile(lock, 'owner');
    const filesBefore = (await fsp.readdir(matterFolder)).sort();

    for (const mode of ['accept', 'reject'] as const) {
      expect(await review(mode, replacement.revisionIds)).toEqual({
        ok: false,
        message: 'Close the document in Word, then accept or reject again.',
      });
    }
    expect(Buffer.from(await readBytes(file)).equals(Buffer.from(staged))).toBe(true);
    expect((await fsp.readdir(matterFolder)).sort()).toEqual(filesBefore);
    expect(await labels()).toEqual(['First version in PatBeam']);

    // Calibration: the lock alone made the refusal. Without it the same call goes through.
    await fsp.unlink(lock);
    expect(await review('accept', replacement.revisionIds)).toMatchObject({ ok: true });
    expect((await labels())[0]).toBe('You accepted 1 change');
  });

  it('refuses a change that is no longer in the file, with a plain message', async () => {
    const { matterFolder, file, staged, labels, review } = await makeMatter({ staged: true });
    const outcome = await review('accept', ['987654']);

    expect(outcome).toEqual({
      ok: false,
      message: 'This document changed on disk. Look at the changes again, then accept or reject.',
    });
    expect(Buffer.from(await readBytes(file)).equals(Buffer.from(staged))).toBe(true);
    expect(await fsp.readdir(matterFolder)).toEqual([DOCUMENT]);
    expect(await labels()).toEqual(['First version in PatBeam']);
  });

  it('never writes over a file that changed, or that Word opened, while the act ran', async () => {
    const cases = [
      {
        // The agent's tool wrote the file again between the read and the write of the accept.
        during: async (matterFolder: string, original: Uint8Array) =>
          fsp.writeFile(path.join(matterFolder, DOCUMENT), original),
        message: 'This document changed on disk. Look at the changes again, then accept or reject.',
        files: [DOCUMENT],
        keeps: 'original' as const,
      },
      {
        during: async (matterFolder: string) =>
          fsp.writeFile(path.join(matterFolder, '~$aims.docx'), 'owner'),
        message: 'Close the document in Word, then accept or reject again.',
        files: [DOCUMENT, '~$aims.docx'],
        keeps: 'staged' as const,
      },
    ];
    for (const testCase of cases) {
      const matter = await makeMatter({ staged: true });
      let interrupted = false;
      const outcome = await resolveDocxChanges({
        matterFolder: matter.matterFolder,
        relativePath: DOCUMENT,
        mode: 'accept',
        revisionIds: 'all',
        history: {
          readLatestKeptFile: (relativePath) => matter.engine.readLatestKeptFile(relativePath),
          takeSnapshot: async (input) => {
            const result = await matter.engine.takeSnapshot(input);
            if (!interrupted) {
              interrupted = true;
              await testCase.during(matter.matterFolder, matter.original);
            }
            return result;
          },
        },
      });

      expect(outcome).toEqual({ ok: false, message: testCase.message });
      expect(Buffer.from(await readBytes(matter.file))).toEqual(
        Buffer.from(testCase.keeps === 'original' ? matter.original : matter.staged)
      );
      expect((await fsp.readdir(matter.matterFolder)).sort()).toEqual(testCase.files);
      expect((await matter.labels())[0]).toBe('PatBeam staged 3 changes');
    }
  });

  it('works only on a Word file inside the matter folder', async () => {
    const { matterFolder, engine, staged } = await makeMatter({ staged: true });
    const outside = path.join(await makeTempDir('patbeam-review-outside-'), 'Other.docx');
    await fsp.writeFile(outside, staged);
    const link = path.join(matterFolder, 'Linked.docx');
    await fsp.symlink(outside, link);

    for (const relativePath of [
      path.relative(matterFolder, outside),
      outside,
      'Linked.docx',
      '.patbeam/x.docx',
    ]) {
      await expect(readDocxRedline(matterFolder, relativePath)).rejects.toThrow();
      await expect(
        resolveDocxChanges({
          matterFolder,
          relativePath,
          mode: 'accept',
          revisionIds: 'all',
          history: engine,
        })
      ).rejects.toThrow();
    }
    expect(Buffer.from(await readBytes(outside)).equals(Buffer.from(staged))).toBe(true);
  });
});

describe('the history of a Word file that the agent changed', () => {
  const STABLE_MS = 60;

  async function watched() {
    const matter = await makeMatter({ staged: false });
    const watcher = new HistoryWatcher({
      folderPath: matter.matterFolder,
      engine: matter.engine,
      stableMs: STABLE_MS,
      describeDocxSave: (relativePath) => describeDocxSaveOnDisk(matter.engine, relativePath),
    });
    cleanups.push(() => watcher.stop());
    return { ...matter, watcher };
  }

  it('names the version "PatBeam staged N changes" when the agent staged changes', async () => {
    const { file, staged, labels, watcher, review } = await watched();
    await fsp.writeFile(file, staged);
    watcher.notifyPathChanged(DOCUMENT);
    await waitFor(async () => (await labels()).length === 2, 5000);
    expect(await labels()).toEqual(['PatBeam staged 3 changes', 'First version in PatBeam']);

    // The accept of the person is the act that names its own version: the watcher adds no row.
    const replacement = changeOf(buildRedlineModel(staged).changes, 'wired');
    await review('accept', replacement.revisionIds);
    watcher.notifyPathChanged(DOCUMENT);
    await new Promise((resolve) => setTimeout(resolve, STABLE_MS * 6));
    expect(await labels()).toEqual([
      'You accepted 1 change',
      'PatBeam staged 3 changes',
      'First version in PatBeam',
    ]);

    // One more change of the agent, beside the two that still wait: the row counts the new one.
    const afterAccept = await readBytes(file);
    const title = readDocxParagraphs(afterAccept)[0];
    const more = proposeDocxChanges(
      afterAccept,
      [
        {
          paraId: title.paraId,
          baseTextHash: title.baseTextHash,
          operations: [{ kind: 'insert', newText: ' as amended' }],
        },
      ],
      AGENT
    );
    if (!more.ok) throw new Error(JSON.stringify(more.refusals));
    await fsp.writeFile(file, more.docx);
    watcher.notifyPathChanged(DOCUMENT);
    await waitFor(async () => (await labels()).length === 4, 5000);
    expect((await labels())[0]).toBe('PatBeam staged 1 change');
  });

  it('names a save with no new change of the agent "Saved"', async () => {
    const { file, original, labels, watcher } = await watched();
    // The attorney resolved her own tracked change in another app: no change of the agent.
    const paragraphs = readDocxParagraphs(original);
    const title = paragraphs[0];
    const own = proposeDocxChanges(
      original,
      [
        {
          paraId: title.paraId,
          baseTextHash: title.baseTextHash,
          operations: [{ kind: 'insert', newText: ' as amended' }],
        },
      ],
      ATTORNEY
    );
    if (!own.ok) throw new Error(JSON.stringify(own.refusals));
    await fsp.writeFile(file, own.docx);
    watcher.notifyPathChanged(DOCUMENT);
    await waitFor(async () => (await labels()).length === 2, 5000);
    expect(await labels()).toEqual(['Saved', 'First version in PatBeam']);
  });

  it('names a save that Word made "Saved in Word", also with staged changes in the file', async () => {
    const { matterFolder, file, staged, labels, watcher } = await watched();
    const lock = path.join(matterFolder, '~$aims.docx');
    await fsp.writeFile(lock, 'owner');
    await fsp.writeFile(file, staged);
    watcher.notifyPathChanged(DOCUMENT);
    await new Promise((resolve) => setTimeout(resolve, STABLE_MS * 3));
    await fsp.unlink(lock);
    watcher.notifyPathChanged('~$aims.docx');
    await waitFor(async () => (await labels()).length === 2, 5000);
    expect(await labels()).toEqual(['Saved in Word', 'First version in PatBeam']);
  });
});
