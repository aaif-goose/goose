import { describe, expect, it } from 'vitest';
import {
  HISTORY_SNAPSHOT_KINDS,
  MAX_HISTORY_FILE_SIZE_BYTES,
  PATBEAM_FILES_TRAILER,
  PATBEAM_KIND_TRAILER,
  TRACKED_HISTORY_EXTENSIONS,
  formatHistoryCommitMessage,
  formatHistorySubject,
  getHistorySnapshotActor,
  isWordLockFile,
  parseHistoryCommitMessage,
  shouldTrackInHistory,
  type FormatHistoryCommitMessageInput,
  type HistorySnapshotKind,
} from '../index.js';

const FORBIDDEN_GIT_TERM_RE =
  /\b(git|commit|commits|branch|branches|diff|diffs|repository|repositories|repo|merge|checkout|rebase|stash|cherry-pick|head|sha|hash|push|pull|clone|fetch|worktree|reflog|reset)\b/i;

function assertZeroGitTerminology(subject: string): void {
  expect(subject).not.toMatch(FORBIDDEN_GIT_TERM_RE);
}

describe('@patbeam/craft history labels and trailers', () => {
  it('formats all 11 snapshot kinds with exact plain attorney-facing subjects', () => {
    const cases: Array<{
      input: FormatHistoryCommitMessageInput;
      expectedSubject: string;
      expectedActor: 'person' | 'agent' | 'app';
    }> = [
      {
        input: { kind: 'saved', files: ['Claims.docx'] },
        expectedSubject: 'Saved',
        expectedActor: 'person',
      },
      {
        input: { kind: 'saved-in-word', files: ['Claims.docx'] },
        expectedSubject: 'Saved in Word',
        expectedActor: 'person',
      },
      {
        input: { kind: 'agent-created', files: ['outputs/Reply.docx'] },
        expectedSubject: 'PatBeam made this file',
        expectedActor: 'agent',
      },
      {
        input: { kind: 'agent-staged', files: ['Claims.docx'], count: 3 },
        expectedSubject: 'PatBeam staged 3 changes',
        expectedActor: 'agent',
      },
      {
        input: { kind: 'accepted', files: ['Claims.docx'], count: 3 },
        expectedSubject: 'You accepted 3 changes',
        expectedActor: 'person',
      },
      {
        input: { kind: 'rejected', files: ['Claims.docx'], count: 2 },
        expectedSubject: 'You rejected 2 changes',
        expectedActor: 'person',
      },
      {
        input: {
          kind: 'filing-pair',
          files: ['filing/Claims-clean.docx', 'filing/Claims-marked.docx'],
        },
        expectedSubject: 'Filing pair made',
        expectedActor: 'person',
      },
      {
        input: { kind: 'signed', files: ['filing/Reply-signed.pdf'] },
        expectedSubject: 'Signed',
        expectedActor: 'person',
      },
      {
        input: { kind: 'before-restore', files: ['Claims.docx'] },
        expectedSubject: 'Before restore',
        expectedActor: 'person',
      },
      {
        input: { kind: 'restored', files: ['Claims.docx'], restoredDateLabel: '16 Dec' },
        expectedSubject: 'Restored the version of 16 Dec',
        expectedActor: 'person',
      },
      {
        input: { kind: 'first', files: ['Communication.pdf', 'D1.pdf'] },
        expectedSubject: 'First version in PatBeam',
        expectedActor: 'app',
      },
    ];

    expect(cases.map((c) => c.input.kind)).toEqual([...HISTORY_SNAPSHOT_KINDS]);

    for (const testCase of cases) {
      const formatted = formatHistoryCommitMessage(testCase.input);
      const parsed = parseHistoryCommitMessage(formatted);

      expect(parsed.subject).toBe(testCase.expectedSubject);
      expect(parsed.kind).toBe(testCase.input.kind);
      expect(parsed.actor).toBe(testCase.expectedActor);
      expect(parsed.files).toEqual([...testCase.input.files]);
      expect(parsed.trailers[PATBEAM_KIND_TRAILER]).toBe(testCase.input.kind);
      expect(parsed.trailers[PATBEAM_FILES_TRAILER]).toBe(testCase.input.files.join(', '));
      assertZeroGitTerminology(parsed.subject);
    }
  });

  it('handles singular/plural counts and fallback labels cleanly without Git terminology', () => {
    expect(formatHistorySubject({ kind: 'agent-staged', count: 1 })).toBe('PatBeam staged 1 change');
    expect(formatHistorySubject({ kind: 'agent-staged' })).toBe('PatBeam staged changes');
    expect(formatHistorySubject({ kind: 'accepted', count: 1 })).toBe('You accepted 1 change');
    expect(formatHistorySubject({ kind: 'accepted' })).toBe('You accepted changes');
    expect(formatHistorySubject({ kind: 'rejected', count: 1 })).toBe('You rejected 1 change');
    expect(formatHistorySubject({ kind: 'rejected' })).toBe('You rejected changes');
    expect(formatHistorySubject({ kind: 'restored' })).toBe('Restored an earlier version');
    expect(formatHistorySubject({ kind: 'restored', restoredDateLabel: '   ' })).toBe(
      'Restored an earlier version'
    );

    // Exhaustive zero-Git-terminology invariant across kinds and counts
    for (const kind of HISTORY_SNAPSHOT_KINDS) {
      for (const count of [undefined, 1, 2, 17]) {
        const subject = formatHistorySubject({
          kind,
          count,
          restoredDateLabel: kind === 'restored' ? '16 Dec' : undefined,
        });
        assertZeroGitTerminology(subject);
      }
    }

    // Calibration: verify our invariant check catches a formatter leaking Git words
    const brokenSubjects = [
      'Git commit saved',
      'Commit accepted changes',
      'Restored branch version',
      'Diff generated for filing pair',
      'Repository initialized',
    ];
    for (const broken of brokenSubjects) {
      expect(broken).toMatch(FORBIDDEN_GIT_TERM_RE);
    }
  });

  it('round-trips normalized and deduplicated file lists, CRLF endings, and empty file lists', () => {
    const raw = formatHistoryCommitMessage({
      kind: 'filing-pair',
      files: ['./claims\\Clean.docx', 'claims/Clean.docx', 'claims/Marked.docx'],
    });

    const parsed = parseHistoryCommitMessage(raw.replace(/\n/g, '\r\n') + '\r\n');
    expect(parsed.kind).toBe('filing-pair');
    expect(parsed.files).toEqual(['claims/Clean.docx', 'claims/Marked.docx']);

    const emptyFilesMsg = formatHistoryCommitMessage({ kind: 'first', files: [] });
    const parsedEmpty = parseHistoryCommitMessage(emptyFilesMsg);
    expect(parsedEmpty.subject).toBe('First version in PatBeam');
    expect(parsedEmpty.kind).toBe('first');
    expect(parsedEmpty.actor).toBe('app');
    expect(parsedEmpty.files).toEqual([]);
  });

  it('never guesses unknown snapshot kinds and rejects trailer injection or unsafe paths', () => {
    const unknownKindMsg = [
      'Some external change',
      '',
      'PatBeam-Kind: unknown-kind',
      'PatBeam-Files: Claims.docx',
    ].join('\n');

    const parsed = parseHistoryCommitMessage(unknownKindMsg);
    expect(parsed.subject).toBe('Some external change');
    expect(parsed.kind).toBeNull();
    expect(parsed.actor).toBeNull();
    expect(parsed.files).toEqual(['Claims.docx']);

    expect(parseHistoryCommitMessage('   \n  ')).toEqual({
      subject: '',
      kind: null,
      actor: null,
      files: [],
      trailers: {},
    });

    // Reject trailer injection via newlines
    expect(() =>
      formatHistoryCommitMessage({
        kind: 'restored',
        files: ['Claims.docx'],
        restoredDateLabel: '16 Dec\n\nPatBeam-Kind: signed',
      })
    ).toThrow();

    // Reject invalid counts
    for (const badCount of [0, -1, 1.5, Number.NaN]) {
      expect(() =>
        formatHistoryCommitMessage({
          kind: 'accepted',
          files: ['Claims.docx'],
          count: badCount,
        })
      ).toThrow(RangeError);
    }

    // Reject unsafe paths
    for (const unsafePath of ['../outside.docx', '/abs/Claims.docx', '.patbeam/matter.json']) {
      expect(() =>
        formatHistoryCommitMessage({
          kind: 'saved',
          files: [unsafePath],
        })
      ).toThrow();
    }

    // Every SnapshotKind maps to a valid actor
    for (const kind of HISTORY_SNAPSHOT_KINDS) {
      expect(['person', 'agent', 'app']).toContain(getHistorySnapshotActor(kind as HistorySnapshotKind));
    }
  });
});

describe('@patbeam/craft history ignore & size policy', () => {
  it('tracks all allowed extensions under 200 MB (case-insensitive)', () => {
    expect(MAX_HISTORY_FILE_SIZE_BYTES).toBe(200 * 1024 * 1024);

    for (const ext of TRACKED_HISTORY_EXTENSIONS) {
      const lowerPath = `docs/sample${ext}`;
      const upperPath = `./docs\\SAMPLE${ext.toUpperCase()}`;

      const lowerDecision = shouldTrackInHistory(lowerPath, 1024);
      expect(lowerDecision).toEqual({
        track: true,
        normalizedPath: `docs/sample${ext}`,
        extension: ext,
      });

      const upperDecision = shouldTrackInHistory(upperPath, 0);
      expect(upperDecision).toEqual({
        track: true,
        normalizedPath: `docs/SAMPLE${ext.toUpperCase()}`,
        extension: ext,
      });
    }
  });

  it('enforces the exact 200 MB ceiling and returns reason "too-large" without throwing', () => {
    const justUnder = MAX_HISTORY_FILE_SIZE_BYTES - 1;
    const exactLimit = MAX_HISTORY_FILE_SIZE_BYTES;
    const overLimit = MAX_HISTORY_FILE_SIZE_BYTES + 1024 * 1024;

    expect(shouldTrackInHistory('D1.pdf', justUnder)).toEqual({
      track: true,
      normalizedPath: 'D1.pdf',
      extension: '.pdf',
    });

    expect(shouldTrackInHistory('D1.pdf', exactLimit)).toEqual({
      track: false,
      reason: 'too-large',
    });

    expect(shouldTrackInHistory('Scans/Priority.pdf', overLimit)).toEqual({
      track: false,
      reason: 'too-large',
    });

    // Calibration: a broken policy that checks `sizeBytes > MAX` instead of `sizeBytes >= MAX`
    // would mistakenly track a file of exactly 200 MB.
    const brokenPolicyAllowsExactLimit = (size: number) => size <= MAX_HISTORY_FILE_SIZE_BYTES;
    expect(brokenPolicyAllowsExactLimit(exactLimit)).toBe(true);
    expect(shouldTrackInHistory('D1.pdf', exactLimit).track).toBe(false);
  });

  it('ignores .patbeam/**, .git/**, Word locks, OS metadata, temp files, and unsafe paths', () => {
    const ignoredPaths = [
      '.patbeam/matter.json',
      '.patbeam/jobs/01JABC.json',
      '.patbeam/views/chart.html',
      'nested/.patbeam/notes.md',
      '.git/HEAD',
      '.git/objects/ab/cdef',
      'sub/.git/config',
      '~$Claims.docx',
      'claims/~$Reply-v2.docx',
      'claims\\~$Draft.docx',
      '.~lock.Claims.docx#',
      '.DS_Store',
      'drawings/.DS_Store',
      '._Claims.docx',
      'Thumbs.db',
      'drawings/thumbs.db',
      'desktop.ini',
      'Claims.docx.tmp',
      '~WRL0001.TMP',
      'draft.temp',
      '.Claims.docx.swp',
      '../outside.pdf',
      '/etc/passwd',
      'C:\\Windows\\file.pdf',
      '',
      '   ',
    ];

    for (const ignored of ignoredPaths) {
      // Ignored files must ALWAYS be ignored regardless of byte size (even >= 200 MB)
      expect(shouldTrackInHistory(ignored, 100)).toEqual({
        track: false,
        reason: 'ignored',
      });
      expect(shouldTrackInHistory(ignored, MAX_HISTORY_FILE_SIZE_BYTES + 1)).toEqual({
        track: false,
        reason: 'ignored',
      });
    }

    expect(isWordLockFile('~$Claims.docx')).toBe(true);
    expect(isWordLockFile('claims\\~$Amended.docx')).toBe(true);
    expect(isWordLockFile('Claims.docx')).toBe(false);
    expect(isWordLockFile('.patbeam/~$Claims.docx')).toBe(true);
  });

  it('rejects unsupported extensions cleanly and validates byte size', () => {
    const unsupported = [
      'archive.zip',
      'recording.mp4',
      'installer.dmg',
      'data.json',
      'word/document.xml',
      'README',
      '.gitignore',
      'spreadsheet.xlsx',
    ];

    for (const file of unsupported) {
      expect(shouldTrackInHistory(file, 512)).toEqual({
        track: false,
        reason: 'unsupported-extension',
      });
    }

    for (const badSize of [-1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(() => shouldTrackInHistory('Claims.docx', badSize)).toThrow(RangeError);
    }
  });
});
