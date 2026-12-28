import { act, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useAudioRecorder } from '../hooks/useAudioRecorder';
import { IntlTestWrapper } from '../i18n/test-utils';
import { ChatState } from '../types/chatState';
import ChatInput from './ChatInput';
import { TooltipProvider } from './ui/Tooltip';

vi.mock('../hooks/useAudioRecorder', () => ({
  useAudioRecorder: vi.fn(() => ({
    isEnabled: true,
    dictationProvider: 'local',
    isRecording: true,
    isTranscribing: false,
    startRecording: vi.fn(),
    stopRecording: vi.fn(),
  })),
}));
vi.mock('./ModelAndProviderContext', () => ({ useModelAndProvider: () => ({}) }));
vi.mock('./settings/models/bottom_bar/ModelsBottomBar', () => ({ default: () => null }));
vi.mock('./bottom_menu/DirSwitcher', () => ({ DirSwitcher: () => null }));
vi.mock('./GitBranchIndicator', () => ({ GitBranchIndicator: () => null }));
vi.mock('./bottom_menu/BottomMenuExtensionSelection', () => ({
  BottomMenuExtensionSelection: () => null,
}));

function renderComposer(draft: string) {
  const handleSubmit = vi.fn();
  render(
    <IntlTestWrapper>
      <TooltipProvider>
        <ChatInput
          sessionId="test-session"
          handleSubmit={handleSubmit}
          chatState={ChatState.Idle}
          hasActiveRun={false}
          initialValue={draft}
          setView={vi.fn()}
          workingDir="/tmp"
          onWorkingDirChange={vi.fn()}
        />
      </TooltipProvider>
    </IntlTestWrapper>
  );

  const transcribe = (text: string) => {
    const [options] = vi.mocked(useAudioRecorder).mock.lastCall!;
    act(() => options.onTranscription(text));
  };

  return { handleSubmit, transcribe, input: screen.getByRole('textbox') };
}

describe('ChatInput dictation', () => {
  beforeEach(() => {
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        disconnect() {}
      }
    );
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it.each(['submit', 'submit.', ' \nSuBmIt.\t '])('sends the current draft for %j', (text) => {
    const { handleSubmit, transcribe, input } = renderComposer('existing draft');
    transcribe(text);

    expect(handleSubmit).toHaveBeenCalledExactlyOnceWith({ msg: 'existing draft', images: [] });
    expect(input).toHaveValue('');
  });

  it.each([
    'do not submit',
    'should I submit?',
    'submit?',
    'submit!',
    '"submit"',
    '(do not) submit',
    'please submit',
    'submit once ready',
    'ordinary dictation',
  ])('leaves %j in the draft', (text) => {
    const { handleSubmit, transcribe, input } = renderComposer('existing draft');
    transcribe(text);

    expect(input).toHaveValue(`existing draft ${text}`);
    expect(handleSubmit).not.toHaveBeenCalled();
  });

  it('leaves an empty draft empty when asked to submit', () => {
    const { handleSubmit, transcribe, input } = renderComposer('');
    transcribe('submit');

    expect(input).toHaveValue('');
    expect(handleSubmit).not.toHaveBeenCalled();
  });
});
