import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import { toastError } from '../toasts';
import { ChatState } from '../types/chatState';
import { compressImageDataUrl } from '../utils/conversionUtils';
import ChatInput from './ChatInput';
import { TooltipProvider } from './ui/Tooltip';

vi.mock('./ModelAndProviderContext', () => ({
  useModelAndProvider: () => ({ getCurrentModelAndProvider: async () => ({}) }),
}));
vi.mock('../hooks/useAudioRecorder', () => ({
  useAudioRecorder: () => ({ isRecording: false, isTranscribing: false }),
}));
vi.mock('./settings/models/bottom_bar/ModelsBottomBar', () => ({ default: () => null }));
vi.mock('./bottom_menu/DirSwitcher', () => ({ DirSwitcher: () => null }));
vi.mock('./GitBranchIndicator', () => ({ GitBranchIndicator: () => null }));
vi.mock('./bottom_menu/BottomMenuExtensionSelection', () => ({
  BottomMenuExtensionSelection: () => null,
}));
vi.mock('../toasts', () => ({ toastError: vi.fn() }));
vi.mock('../utils/conversionUtils', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../utils/conversionUtils')>()),
  compressImageDataUrl: vi.fn(async (dataUrl: string) => dataUrl),
}));

const report = new File(['report'], 'report.pdf', { type: 'application/pdf' });
const notes = new File(['notes'], 'notes.txt', { type: 'text/plain' });
const image = (name: string) => new File([name], name, { type: 'image/png' });

function renderComposer(externalBackend = false, hasActiveRun = false) {
  vi.stubGlobal('appConfig', {
    get: (key: string) => (key === 'GOOSE_EXTERNAL_BACKEND' ? externalBackend : undefined),
  });
  const handleSubmit = vi.fn();
  const draftRef = { current: 'Compare these files' };
  const user = userEvent.setup();
  const composer = (active: boolean) => (
    <IntlTestWrapper>
      <TooltipProvider>
        <ChatInput
          sessionId={null}
          chatState={ChatState.Idle}
          hasActiveRun={active}
          handleSubmit={handleSubmit}
          draftRef={draftRef}
          setView={vi.fn()}
          workingDir="/workspace"
          onWorkingDirChange={vi.fn()}
        />
      </TooltipProvider>
    </IntlTestWrapper>
  );
  const { container, rerender } = render(composer(hasActiveRun));
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]')!;
  return { user, picker, handleSubmit, draftRef, finishRun: () => rerender(composer(false)) };
}

describe('ChatInput attachment picker', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      }
    );
    window.electron.getPathForFile = vi.fn((file) => `/workspace/${file.name}`);
  });

  afterEach(() => vi.unstubAllGlobals());

  it('adds every file in a mixed selection and preserves the draft', async () => {
    const { user, picker, handleSubmit, draftRef } = renderComposer();

    expect(picker.multiple).toBe(true);
    await user.upload(picker, [report, image('chart.png'), notes, image('diagram.png')]);

    const expectedText = 'Compare these files';
    expect(screen.getByRole('textbox')).toHaveValue(expectedText);
    expect(draftRef.current).toBe(expectedText);
    expect(screen.getByText('report.pdf')).toBeInTheDocument();
    expect(screen.getByText('notes.txt')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getAllByRole('img', { name: /^Pasted image/ })).toHaveLength(2);
    });
    expect(picker).toHaveValue('');
    await user.click(screen.getByRole('button', { name: 'Send' }));
    expect(handleSubmit).toHaveBeenCalledWith({
      msg: expectedText,
      images: [
        { mimeType: 'image/png', data: window.btoa('chart.png') },
        { mimeType: 'image/png', data: window.btoa('diagram.png') },
      ],
      attachments: [
        { path: '/workspace/report.pdf', name: 'report.pdf', mimeType: 'application/pdf' },
        { path: '/workspace/notes.txt', name: 'notes.txt', mimeType: 'text/plain' },
      ],
    });
  });

  it.each([false, true])(
    'keeps a mixed selection intact on Enter during compression (active run: %s)',
    async (active) => {
      let finishCompression!: () => void;
      vi.mocked(compressImageDataUrl).mockImplementationOnce(
        (url) =>
          new Promise((resolve) => {
            finishCompression = () => resolve(url);
          })
      );
      const { user, picker, handleSubmit, finishRun } = renderComposer(false, active);
      await user.upload(picker, [report, image('chart.png')]);
      await waitFor(() => expect(compressImageDataUrl).toHaveBeenCalledOnce());
      const input = screen.getByRole('textbox');
      await user.click(input);
      await user.keyboard('{Enter}');

      const msg = 'Compare these files';
      expect(handleSubmit).not.toHaveBeenCalled();
      expect(input).toHaveValue(msg);

      finishCompression();
      await screen.findByRole('img', { name: /^Pasted image/ });
      await user.keyboard('{Enter}');
      if (active) {
        expect(handleSubmit).not.toHaveBeenCalled();
        finishRun();
      }
      await waitFor(() =>
        expect(handleSubmit).toHaveBeenCalledWith({
          msg,
          images: [{ mimeType: 'image/png', data: window.btoa('chart.png') }],
          attachments: [
            { path: '/workspace/report.pdf', name: 'report.pdf', mimeType: 'application/pdf' },
          ],
        })
      );
      expect(handleSubmit).toHaveBeenCalledOnce();
    }
  );

  it('fills only the remaining image slots and keeps documents in an oversized selection', async () => {
    const { user, picker } = renderComposer();
    await user.upload(
      picker,
      Array.from({ length: 9 }, (_, index) => image(`existing-${index}.png`))
    );
    await user.upload(picker, [
      image('accepted.png'),
      image('extra.png'),
      report,
      image('last.png'),
    ]);

    expect(screen.getByRole('textbox')).toHaveValue('Compare these files');
    expect(screen.getByText('report.pdf')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getAllByRole('img', { name: /^Pasted image/ })).toHaveLength(10);
    });
    expect(compressImageDataUrl).toHaveBeenCalledTimes(10);
    expect(toastError).toHaveBeenCalledOnce();
    expect(toastError).toHaveBeenCalledWith({
      title: 'Maximum 10 images per message',
      msg: 'extra.png, last.png',
    });
  });

  it('keeps images and reports every rejected document with an external backend', async () => {
    const { user, picker } = renderComposer(true);

    await user.upload(picker, [report, image('chart.png'), notes]);

    expect(screen.getByRole('textbox')).toHaveValue('Compare these files');
    expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();
    expect(await screen.findByRole('img', { name: /^Pasted image/ })).toBeInTheDocument();
    expect(window.electron.getPathForFile).not.toHaveBeenCalled();
    expect(toastError).toHaveBeenCalledOnce();
    expect(toastError).toHaveBeenCalledWith({
      title: 'Only images can be attached when connected to an external backend',
      msg: 'report.pdf, notes.txt',
    });
  });

  it('keeps usable files when another attachment fails', async () => {
    vi.mocked(window.electron.getPathForFile).mockReturnValueOnce('');
    vi.mocked(compressImageDataUrl).mockRejectedValueOnce(new Error('Invalid image'));
    const { user, picker, handleSubmit } = renderComposer();

    await user.upload(picker, [report, image('broken.png'), notes]);

    expect(screen.getByRole('textbox')).toHaveValue('Compare these files');
    expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();
    expect(screen.getByText('notes.txt')).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled());
    expect(toastError).toHaveBeenCalledWith({
      title: 'Could not get the local path for these files',
      msg: 'report.pdf',
    });
    expect(toastError).toHaveBeenCalledWith({
      title: 'Failed to read image file',
      msg: 'broken.png',
    });
    await user.click(screen.getByRole('button', { name: 'Send' }));
    expect(handleSubmit).toHaveBeenCalledWith({
      msg: 'Compare these files',
      images: [],
      attachments: [{ path: '/workspace/notes.txt', name: 'notes.txt', mimeType: 'text/plain' }],
    });
  });

  it('sends a document attachment even with an empty prompt', async () => {
    const { user, picker, handleSubmit } = renderComposer();
    const input = screen.getByRole('textbox');
    await user.clear(input);
    await user.upload(picker, [notes]);

    await waitFor(() => expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled());
    await user.click(screen.getByRole('button', { name: 'Send' }));

    expect(handleSubmit).toHaveBeenCalledWith({
      msg: '',
      images: [],
      attachments: [{ path: '/workspace/notes.txt', name: 'notes.txt', mimeType: 'text/plain' }],
    });
  });

  it('keeps typed paths as plain text and does not attach them', async () => {
    const { user, handleSubmit } = renderComposer();
    const input = screen.getByRole('textbox');
    await user.clear(input);
    await user.type(input, '/workspace/secret.txt');

    await user.click(screen.getByRole('button', { name: 'Send' }));

    expect(handleSubmit).toHaveBeenCalledWith({
      msg: '/workspace/secret.txt',
      images: [],
    });
  });
});
