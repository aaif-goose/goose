import type React from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../toasts', () => ({
  toastError: vi.fn(),
}));

import { toastError } from '../toasts';
import { IntlTestWrapper } from '../i18n/test-utils';
import { useFileDrop } from './useFileDrop';

const setExternalBackend = (external: boolean) => {
  (window as unknown as { appConfig: unknown }).appConfig = {
    get: (key: string) => (key === 'GOOSE_EXTERNAL_BACKEND' ? external : undefined),
  };
};

const dropEvent = (files: File[]) =>
  ({
    preventDefault: vi.fn(),
    dataTransfer: { files },
  }) as unknown as React.DragEvent<HTMLDivElement>;

const pdf = new File(['%PDF'], 'report.pdf', { type: 'application/pdf' });
const png = new File(['png'], 'chart.png', { type: 'image/png' });

describe('useFileDrop', () => {
  beforeEach(() => {
    vi.mocked(toastError).mockClear();
    (window.electron as unknown as { getPathForFile: unknown }).getPathForFile = vi.fn(
      (file: File) => `/client/${file.name}`
    );
  });

  afterEach(() => {
    delete (window as unknown as { appConfig?: unknown }).appConfig;
  });

  it('keeps the local path of a dropped non-image file with a local backend', async () => {
    setExternalBackend(false);
    const { result } = renderHook(() => useFileDrop(), { wrapper: IntlTestWrapper });

    await act(() => result.current.handleDrop(dropEvent([pdf])));

    expect(result.current.droppedFiles.map((f) => f.path)).toEqual(['/client/report.pdf']);
    expect(toastError).not.toHaveBeenCalled();
  });

  it('reads one external document without consulting a local path', async () => {
    setExternalBackend(true);
    const { result } = renderHook(() => useFileDrop(), { wrapper: IntlTestWrapper });
    await act(() => result.current.handleDrop(dropEvent([pdf, png])));
    await waitFor(() =>
      expect(result.current.droppedFiles[0]).toMatchObject({
        name: 'report.pdf',
        path: '',
        blob: window.btoa('%PDF'),
        isLoading: false,
      })
    );
    expect(result.current.droppedFiles[1].isImage).toBe(true);
    expect(window.electron.getPathForFile).not.toHaveBeenCalled();
    expect(result.current.rejectUnsupportedFiles([pdf])).toEqual([]);
    expect(toastError).toHaveBeenCalledOnce();
  });

  it('limits the selected document by raw size and keeps images', () => {
    setExternalBackend(true);
    const { result } = renderHook(() => useFileDrop(), { wrapper: IntlTestWrapper });
    const limit = 30 * 1024 * 1024;
    const atLimit = new File([], 'notes');
    const tooBig = new File([], 'large');
    Object.defineProperty(atLimit, 'size', { value: limit });
    Object.defineProperty(tooBig, 'size', { value: limit + 1 });
    expect(result.current.rejectUnsupportedFiles([tooBig, atLimit, pdf, png])).toEqual([
      atLimit,
      png,
    ]);
    expect(toastError).toHaveBeenCalledWith(expect.objectContaining({ msg: 'large, report.pdf' }));
  });
});
