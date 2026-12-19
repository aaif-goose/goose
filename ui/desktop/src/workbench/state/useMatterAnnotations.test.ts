import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  MatterAnnotation,
  MatterAnnotationsChangedEvent,
  MatterElectronAPI,
} from '../../matter/types';
import { useMatterAnnotations } from './useMatterAnnotations';

function makeAnnotation(overrides: Partial<MatterAnnotation> = {}): MatterAnnotation {
  return {
    id: 'a_01JFM2Z3K4N5P6Q7R8S9T0V1W2',
    document: 'D1.pdf',
    sha256: 'aa'.repeat(32),
    anchor: {
      kind: 'passage',
      document: 'D1.pdf',
      sha256: 'aa'.repeat(32),
      page: 4,
      quads: [[72, 100, 120, 12]],
      quote: 'pressure sensor 8',
    },
    thread: [
      {
        id: 'e_1',
        author: 'You',
        role: 'attorney',
        body: 'Check normal vs shear force',
        createdAt: '2026-12-19T09:00:00.000Z',
      },
    ],
    state: 'open',
    createdAt: '2026-12-19T09:00:00.000Z',
    updatedAt: '2026-12-19T09:00:00.000Z',
    ...overrides,
  };
}

describe('useMatterAnnotations', () => {
  let changeListener: ((event: MatterAnnotationsChangedEvent) => void) | null = null;
  let mockMatter: Partial<MatterElectronAPI>;
  let originalElectron: typeof window.electron;

  beforeEach(() => {
    changeListener = null;
    originalElectron = window.electron;
    mockMatter = {
      listAnnotations: vi.fn().mockResolvedValue([]),
      createAnnotation: vi.fn(),
      replyAnnotation: vi.fn(),
      resolveAnnotation: vi.fn(),
      reopenAnnotation: vi.fn(),
      getFileSha256: vi.fn().mockResolvedValue('ab'.repeat(32)),
      onMatterAnnotationsChanged: vi.fn((cb) => {
        changeListener = cb;
        return () => {
          changeListener = null;
        };
      }),
    };
    window.electron = {
      ...originalElectron,
      matter: mockMatter as MatterElectronAPI,
    };
  });

  afterEach(() => {
    window.electron = originalElectron;
  });

  it('loads annotations for the active matter and ignores watcher events for other folders', async () => {
    const initial = makeAnnotation();
    vi.mocked(mockMatter.listAnnotations!).mockResolvedValueOnce([initial]);

    const { result } = renderHook(() =>
      useMatterAnnotations({
        folderPath: '/matters/case-a',
        openPdfPaths: [],
        fileRevisions: {},
      })
    );

    await waitFor(() => {
      expect(result.current.annotations).toHaveLength(1);
    });
    expect(result.current.annotations[0].id).toBe(initial.id);

    const otherFolderItem = makeAnnotation({ id: 'a_other', document: 'Other.pdf' });
    act(() => {
      changeListener?.({ folderPath: '/matters/case-b', annotations: [otherFolderItem] });
    });
    expect(result.current.annotations).toHaveLength(1);

    const externalReply = makeAnnotation({
      thread: [
        ...initial.thread,
        {
          id: 'e_2',
          author: 'PatBeam agent',
          role: 'agent',
          body: 'It measures normal force.',
          createdAt: '2026-12-19T09:01:00.000Z',
        },
      ],
      updatedAt: '2026-12-19T09:01:00.000Z',
    });
    act(() => {
      changeListener?.({ folderPath: '/matters/case-a', annotations: [externalReply] });
    });

    expect(result.current.annotations).toHaveLength(1);
    expect(result.current.annotations[0].thread).toHaveLength(2);
    expect(result.current.annotations[0].thread[1].role).toBe('agent');
  });

  it('lazily caches SHA-256 per open PDF and recomputes when fileRevisions changes', async () => {
    const getSha = vi
      .mocked(mockMatter.getFileSha256!)
      .mockResolvedValueOnce('11'.repeat(32))
      .mockResolvedValueOnce('22'.repeat(32));

    const { result, rerender } = renderHook(
      ({ openPdfPaths, fileRevisions }) =>
        useMatterAnnotations({
          folderPath: '/matters/case-a',
          openPdfPaths,
          fileRevisions,
        }),
      {
        initialProps: {
          openPdfPaths: ['D1.pdf'],
          fileRevisions: { 'D1.pdf': 100 } as Record<string, number>,
        },
      }
    );

    await waitFor(() => {
      expect(result.current.sha256ByPath['D1.pdf']).toBe('11'.repeat(32));
    });
    expect(getSha).toHaveBeenCalledTimes(1);

    // Same revision -> uses cached hash without another IPC call
    rerender({ openPdfPaths: ['D1.pdf'], fileRevisions: { 'D1.pdf': 100 } });
    expect(getSha).toHaveBeenCalledTimes(1);

    // File saved on disk (new revision) -> recomputes SHA-256
    rerender({ openPdfPaths: ['D1.pdf'], fileRevisions: { 'D1.pdf': 200 } });
    await waitFor(() => {
      expect(result.current.sha256ByPath['D1.pdf']).toBe('22'.repeat(32));
    });
    expect(getSha).toHaveBeenCalledTimes(2);
  });

  it('wires create, reply, resolve, and reopen through matter IPC and keeps local state in sync', async () => {
    const created = makeAnnotation({
      id: 'a_created',
      sha256: 'ab'.repeat(32),
      anchor: {
        kind: 'figure',
        document: 'D1.pdf',
        sha256: 'ab'.repeat(32),
        page: 9,
        quads: [[10, 20, 100, 80]],
      },
      thread: [],
    });
    const replied = makeAnnotation({
      ...created,
      thread: [
        {
          id: 'e_reply',
          author: 'You',
          role: 'attorney',
          body: 'Check Fig. 3',
          createdAt: '2026-12-19T09:05:00.000Z',
        },
      ],
      updatedAt: '2026-12-19T09:05:00.000Z',
    });
    const resolved = makeAnnotation({
      ...replied,
      state: 'resolved',
      resolvedBy: 'You',
      resolvedAt: '2026-12-19T09:06:00.000Z',
      updatedAt: '2026-12-19T09:06:00.000Z',
    });
    const reopened = makeAnnotation({
      ...replied,
      state: 'open',
      updatedAt: '2026-12-19T09:07:00.000Z',
    });

    vi.mocked(mockMatter.createAnnotation!).mockResolvedValueOnce(created);
    vi.mocked(mockMatter.replyAnnotation!).mockResolvedValueOnce(replied);
    vi.mocked(mockMatter.resolveAnnotation!).mockResolvedValueOnce(resolved);
    vi.mocked(mockMatter.reopenAnnotation!).mockResolvedValueOnce(reopened);

    const { result } = renderHook(() =>
      useMatterAnnotations({
        folderPath: '/matters/case-a',
        openPdfPaths: ['D1.pdf'],
        fileRevisions: { 'D1.pdf': 100 },
      })
    );

    await waitFor(() => {
      expect(result.current.sha256ByPath['D1.pdf']).toBe('ab'.repeat(32));
    });

    await act(async () => {
      await result.current.createAnnotation({
        document: 'D1.pdf',
        anchor: { kind: 'figure', page: 9, quads: [[10, 20, 100, 80]] },
        jobId: 'job_1',
      });
    });
    expect(mockMatter.createAnnotation).toHaveBeenCalledWith('/matters/case-a', {
      document: 'D1.pdf',
      sha256: 'ab'.repeat(32),
      anchor: {
        kind: 'figure',
        document: 'D1.pdf',
        sha256: 'ab'.repeat(32),
        page: 9,
        quads: [[10, 20, 100, 80]],
      },
      jobId: 'job_1',
    });
    expect(result.current.annotations).toHaveLength(1);

    await act(async () => {
      await result.current.replyAnnotation('a_created', 'Check Fig. 3');
    });
    expect(result.current.annotations[0].thread).toHaveLength(1);

    await act(async () => {
      await result.current.resolveAnnotation('a_created');
    });
    expect(result.current.annotations[0].state).toBe('resolved');

    await act(async () => {
      await result.current.reopenAnnotation('a_created');
    });
    expect(result.current.annotations[0].state).toBe('open');
    expect(result.current.annotations[0].thread).toHaveLength(1);
  });
});
