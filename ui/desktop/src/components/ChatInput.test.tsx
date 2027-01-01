import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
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

function stubResizeObserver() {
  const callbacks = new Set<() => void>();
  vi.stubGlobal(
    'ResizeObserver',
    class {
      private notify: () => void;
      constructor(callback: (entries: []) => void) {
        this.notify = () => callback([]);
      }
      observe() {
        callbacks.add(this.notify);
      }
      unobserve() {}
      disconnect() {
        callbacks.delete(this.notify);
      }
    }
  );
  return () => callbacks.forEach((notify) => notify());
}

function renderComposer(
  externalBackend = false,
  hasActiveRun = false,
  sessionId: string | null = null
) {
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
          sessionId={sessionId}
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
    stubResizeObserver();
    window.electron.getPathForFile = vi.fn((file) => `/workspace/${file.name}`);
  });

  afterEach(() => vi.unstubAllGlobals());

  it('adds every file in a mixed selection and preserves the draft', async () => {
    const { user, picker, handleSubmit, draftRef } = renderComposer();

    expect(picker.multiple).toBe(true);
    await user.upload(picker, [report, image('chart.png'), notes, image('diagram.png')]);

    const expectedText = 'Compare these files /workspace/report.pdf /workspace/notes.txt';
    expect(screen.getByRole('textbox')).toHaveValue(expectedText);
    expect(draftRef.current).toBe(expectedText);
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

      const msg = 'Compare these files /workspace/report.pdf';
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

    expect(screen.getByRole('textbox')).toHaveValue('Compare these files /workspace/report.pdf');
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

    expect(screen.getByRole('textbox')).toHaveValue('Compare these files /workspace/notes.txt');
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
      msg: 'Compare these files /workspace/notes.txt',
      images: [],
    });
  });
});

describe('ChatInput expand toggle', () => {
  const lines = (count: number) => Array.from({ length: count }, (_, i) => `line ${i}`).join('\n');
  const setDraft = (value: string) =>
    fireEvent.change(screen.getByRole('textbox'), { target: { value } });
  const expandButton = () => screen.queryByRole('button', { name: 'Expand input' });
  const collapseButton = () => screen.queryByRole('button', { name: 'Collapse input' });
  let rowsPerLine: number;
  let notifyResize: () => void;

  beforeEach(() => {
    vi.clearAllMocks();
    notifyResize = stubResizeObserver();
    rowsPerLine = 1;
    // jsdom has no layout, so derive the content height from the line count.
    Object.defineProperty(HTMLTextAreaElement.prototype, 'scrollHeight', {
      configurable: true,
      get(this: HTMLTextAreaElement) {
        return this.value.split('\n').length * rowsPerLine * 24;
      },
    });
  });

  afterEach(() => {
    Reflect.deleteProperty(HTMLTextAreaElement.prototype, 'scrollHeight');
    vi.unstubAllGlobals();
  });

  it('appears only while the draft is taller than the 10-line cap', async () => {
    renderComposer();

    setDraft(lines(11));
    await waitFor(() => expect(expandButton()).toBeInTheDocument());

    setDraft(lines(10));
    await waitFor(() => expect(expandButton()).not.toBeInTheDocument());
  });

  it('appears when a narrower input wraps the draft past the cap', async () => {
    renderComposer();
    const input = screen.getByRole('textbox');
    setDraft(lines(6));
    await waitFor(() => expect(input.style.height).toBe('144px'));

    rowsPerLine = 2;
    act(() => notifyResize());

    await waitFor(() => expect(expandButton()).toBeInTheDocument());
    expect(input.style.height).toBe('240px');
  });

  it('makes the input taller and goes back to the cap on the second click', async () => {
    const { user } = renderComposer();
    const input = screen.getByRole('textbox');
    setDraft(lines(11));
    await waitFor(() => expect(expandButton()).toBeInTheDocument());

    await user.click(expandButton()!);
    expect(input.style.flexBasis).toBe('max(240px, 50vh)');
    expect(input.style.maxHeight).toBe('max(240px, 50vh)');
    // The minimum stays low so the input can shrink when a message queue needs the space.
    expect(input.style.minHeight).toBe('38px');

    await user.click(collapseButton()!);
    expect(input.style.flexBasis).toBe('auto');
    expect(input.style.maxHeight).toBe('240px');
    expect(expandButton()).toBeInTheDocument();
  });

  it.each([
    ['sent', (user: ReturnType<typeof userEvent.setup>) => user.keyboard('{Enter}')],
    [
      'cleared',
      (user: ReturnType<typeof userEvent.setup>) => user.clear(screen.getByRole('textbox')),
    ],
  ])('turns off when the draft is %s', async (_, empty) => {
    const { user } = renderComposer(false, false, 'session');
    const input = screen.getByRole('textbox');
    setDraft(lines(11));
    await waitFor(() => expect(expandButton()).toBeInTheDocument());
    await user.click(expandButton()!);

    await user.click(input);
    await empty(user);

    expect(input).toHaveValue('');
    expect(input).toHaveStyle({ minHeight: '38px', height: '38px' });
    await waitFor(() => expect(expandButton()).not.toBeInTheDocument());

    setDraft(lines(11));
    await waitFor(() => expect(expandButton()).toBeInTheDocument());
    expect(collapseButton()).not.toBeInTheDocument();
  });
});
