import { describe, expect, it } from 'vitest';
import {
  ArrangementSchema,
  DEFAULT_ARRANGEMENT,
  JOB_STATES,
  JobSchema,
  MatterSchema,
  PersonJobStateSchema,
  generateUlid,
  isUlid,
  normalizeRelativePath,
} from '../index.js';

describe('@patbeam/craft matter & job schemas', () => {
  it('generates valid monotonic Crockford Base32 ULIDs', () => {
    const fixedMs = 1_766_142_000_000;
    const ids = Array.from({ length: 25 }, () => generateUlid(fixedMs));

    for (const id of ids) {
      expect(isUlid(id)).toBe(true);
      expect(id).toHaveLength(26);
    }

    for (let i = 1; i < ids.length; i++) {
      expect(ids[i] > ids[i - 1]).toBe(true);
    }
  });

  it('validates Matter with optional PatLeap workspace link and rejects invalid shapes', () => {
    const valid = MatterSchema.parse({
      id: generateUlid(),
      name: '  HAL-012-EP  ',
      createdAt: '2026-12-19T10:00:00.000Z',
      patleap: { workspaceId: 'ws_123' },
    });

    expect(valid.name).toBe('HAL-012-EP');
    expect(valid.patleap?.workspaceId).toBe('ws_123');

    expect(() =>
      MatterSchema.parse({
        id: 'not-a-ulid',
        name: 'HAL-012-EP',
        createdAt: '2026-12-19T10:00:00.000Z',
      })
    ).toThrow();

    expect(() =>
      MatterSchema.parse({
        id: generateUlid(),
        name: '   ',
        createdAt: '2026-12-19T10:00:00.000Z',
      })
    ).toThrow();

    expect(() =>
      MatterSchema.parse({
        id: generateUlid(),
        name: 'HAL-012-EP',
        createdAt: '2026-12-19T10:00:00.000Z',
        unexpectedField: true,
      })
    ).toThrow();
  });

  it('accepts all F19 job states and rejects non-F19 states', () => {
    expect(JOB_STATES).toEqual(['to_do', 'in_progress', 'done', 'cancelled']);

    for (const state of JOB_STATES) {
      const parsed = JobSchema.parse({
        id: generateUlid(),
        title: 'Reply to Art. 94(3) communication',
        state,
        documents: ['Communication.pdf', './claims\\Claims.docx'],
        createdAt: '2026-12-19T10:00:00.000Z',
      });
      expect(parsed.state).toBe(state);
      expect(parsed.documents).toEqual(['Communication.pdf', 'claims/Claims.docx']);
    }

    for (const invalidState of ['open', 'closed', 'archived', 'blocked', '']) {
      expect(() =>
        JobSchema.parse({
          id: generateUlid(),
          title: 'Reply',
          state: invalidState,
          documents: [],
          createdAt: '2026-12-19T10:00:00.000Z',
        })
      ).toThrow();
    }
  });

  it('enforces the F19 invariant that a Job carries strictly NO legal date field', () => {
    const schemaKeys = Object.keys(JobSchema.shape);
    expect(schemaKeys).not.toContain('date');
    expect(schemaKeys).not.toContain('dueDate');
    expect(schemaKeys).not.toContain('deadline');
    expect(schemaKeys).not.toContain('dueAt');
    expect(schemaKeys).not.toContain('officialDeadline');

    const baseJob = {
      id: generateUlid(),
      title: 'Reply to communication',
      state: 'in_progress' as const,
      documents: [],
      createdAt: '2026-12-19T10:00:00.000Z',
    };

    // Calibration: any legal date property attached to a job must be rejected
    for (const forbiddenKey of ['date', 'dueDate', 'deadline', 'dueAt', 'filingDate']) {
      expect(() =>
        JobSchema.parse({
          ...baseJob,
          [forbiddenKey]: '2027-02-12',
        })
      ).toThrow();
    }
  });

  it('normalizes safe relative paths and rejects traversal, absolute, and .patbeam paths', () => {
    expect(normalizeRelativePath('./docs\\D1.pdf')).toBe('docs/D1.pdf');
    expect(normalizeRelativePath('claims//set-1/Main.docx')).toBe('claims/set-1/Main.docx');

    const unsafePaths = [
      '',
      '   ',
      '.',
      '/',
      '/etc/passwd',
      'C:\\Windows\\system32',
      '../outside.pdf',
      'sub/../../escape.pdf',
      '.patbeam/matter.json',
      './.patbeam/jobs/abc.json',
      'file\0name.pdf',
    ];

    for (const unsafe of unsafePaths) {
      expect(() => normalizeRelativePath(unsafe)).toThrow();
      expect(() =>
        JobSchema.parse({
          id: generateUlid(),
          title: 'Check path',
          state: 'to_do',
          documents: [unsafe],
          createdAt: '2026-12-19T10:00:00.000Z',
        })
      ).toThrow();
    }
  });

  it('enforces Arrangement M1 invariants (max 2 panes, valid activeTabId) and PersonJobState', () => {
    expect(ArrangementSchema.parse(DEFAULT_ARRANGEMENT)).toEqual(DEFAULT_ARRANGEMENT);

    const twoPanes = ArrangementSchema.parse({
      layout: 'both',
      agentSide: 'right',
      agentHidden: false,
      panes: [
        {
          id: 'pane-1',
          tabs: [{ id: 't1', kind: 'pdf', title: 'D1.pdf', path: 'D1.pdf', page: 4 }],
          activeTabId: 't1',
        },
        {
          id: 'pane-2',
          tabs: [{ id: 't2', kind: 'docx', title: 'Claims.docx', path: 'Claims.docx' }],
          activeTabId: 't2',
        },
      ],
      split: 0.42,
    });
    expect(twoPanes.panes).toHaveLength(2);
    expect(twoPanes.split).toBe(0.42);

    // Boundary splits (0.2 and 0.8) are accepted; out-of-range splits are rejected
    expect(
      ArrangementSchema.parse({ ...DEFAULT_ARRANGEMENT, split: 0.2 }).split
    ).toBe(0.2);
    expect(
      ArrangementSchema.parse({ ...DEFAULT_ARRANGEMENT, split: 0.8 }).split
    ).toBe(0.8);
    for (const invalidSplit of [0.19, 0.81, -0.5, 1, Number.NaN]) {
      expect(() =>
        ArrangementSchema.parse({ ...DEFAULT_ARRANGEMENT, split: invalidSplit })
      ).toThrow();
    }

    // M1 allows at most 2 document panes beside the agent
    expect(() =>
      ArrangementSchema.parse({
        layout: 'documents',
        agentSide: 'left',
        agentHidden: true,
        panes: [
          { id: 'p1', tabs: [] },
          { id: 'p2', tabs: [] },
          { id: 'p3', tabs: [] },
        ],
      })
    ).toThrow();

    // activeTabId must exist in pane.tabs
    expect(() =>
      ArrangementSchema.parse({
        layout: 'both',
        agentSide: 'left',
        agentHidden: false,
        panes: [
          {
            id: 'p1',
            tabs: [{ id: 't1', kind: 'pdf', title: 'D1.pdf', path: 'D1.pdf' }],
            activeTabId: 'missing-tab',
          },
        ],
      })
    ).toThrow();

    const personState = PersonJobStateSchema.parse({
      chats: ['session-1', 'session-2'],
      activeChatId: 'session-1',
      arrangement: twoPanes,
    });
    expect(personState.chats).toEqual(['session-1', 'session-2']);
    expect(personState.activeChatId).toBe('session-1');
  });
});
