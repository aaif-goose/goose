import { createRef } from 'react';
import { act, fireEvent, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { ScrollAreaHandle } from '../components/ui/scroll-area';
import { useTranscriptKeyboardScroll } from './useTranscriptKeyboardScroll';

function Harness({
  scrollRef,
  composerRef,
  enabled = true,
}: {
  scrollRef: React.RefObject<ScrollAreaHandle | null>;
  composerRef: React.RefObject<HTMLTextAreaElement | null>;
  enabled?: boolean;
}) {
  useTranscriptKeyboardScroll(scrollRef, composerRef, enabled);
  return (
    <textarea
      ref={composerRef}
      data-testid="composer"
      defaultValue=""
      aria-label="composer"
    />
  );
}

function createScrollHandle(): ScrollAreaHandle {
  const viewport = document.createElement('div');
  return {
    scrollToBottom: vi.fn(),
    scrollToPosition: vi.fn(),
    scrollByPage: vi.fn(),
    isAtBottom: () => false,
    isFollowing: false,
    viewportRef: { current: viewport },
  };
}

describe('useTranscriptKeyboardScroll', () => {
  it('pages the transcript while the composer is focused', () => {
    const scrollRef = createRef<ScrollAreaHandle | null>();
    const composerRef = createRef<HTMLTextAreaElement | null>();
    scrollRef.current = createScrollHandle();

    render(<Harness scrollRef={scrollRef} composerRef={composerRef} />);
    composerRef.current!.focus();

    fireEvent.keyDown(window, { key: 'PageUp' });
    fireEvent.keyDown(window, { key: 'PageDown' });

    expect(scrollRef.current!.scrollByPage).toHaveBeenCalledWith(-1);
    expect(scrollRef.current!.scrollByPage).toHaveBeenCalledWith(1);
  });

  it('maps Home/End to transcript edges for single-line composer text', () => {
    const scrollRef = createRef<ScrollAreaHandle | null>();
    const composerRef = createRef<HTMLTextAreaElement | null>();
    scrollRef.current = createScrollHandle();

    render(<Harness scrollRef={scrollRef} composerRef={composerRef} />);
    act(() => {
      composerRef.current!.value = 'hello';
      composerRef.current!.focus();
    });

    fireEvent.keyDown(window, { key: 'Home' });
    fireEvent.keyDown(window, { key: 'End' });

    expect(scrollRef.current!.scrollToPosition).toHaveBeenCalledWith({
      top: 0,
      behavior: 'auto',
    });
    expect(scrollRef.current!.scrollToBottom).toHaveBeenCalled();
  });

  it('leaves Home/End alone while editing multi-line composer text', () => {
    const scrollRef = createRef<ScrollAreaHandle | null>();
    const composerRef = createRef<HTMLTextAreaElement | null>();
    scrollRef.current = createScrollHandle();

    render(<Harness scrollRef={scrollRef} composerRef={composerRef} />);
    act(() => {
      composerRef.current!.value = 'line1\nline2';
      composerRef.current!.focus();
    });

    fireEvent.keyDown(window, { key: 'Home' });
    fireEvent.keyDown(window, { key: 'End' });

    expect(scrollRef.current!.scrollToPosition).not.toHaveBeenCalled();
    expect(scrollRef.current!.scrollToBottom).not.toHaveBeenCalled();
  });

  it('does not steal keys from other editable fields', () => {
    const scrollRef = createRef<ScrollAreaHandle | null>();
    const composerRef = createRef<HTMLTextAreaElement | null>();
    scrollRef.current = createScrollHandle();

    render(
      <>
        <Harness scrollRef={scrollRef} composerRef={composerRef} />
        <input data-testid="other" defaultValue="x" />
      </>
    );

    const other = document.querySelector('[data-testid="other"]') as HTMLInputElement;
    other.focus();
    fireEvent.keyDown(window, { key: 'PageDown' });

    expect(scrollRef.current!.scrollByPage).not.toHaveBeenCalled();
  });

  it('is inactive when disabled', () => {
    const scrollRef = createRef<ScrollAreaHandle | null>();
    const composerRef = createRef<HTMLTextAreaElement | null>();
    scrollRef.current = createScrollHandle();

    render(<Harness scrollRef={scrollRef} composerRef={composerRef} enabled={false} />);
    composerRef.current!.focus();
    fireEvent.keyDown(window, { key: 'PageDown' });

    expect(scrollRef.current!.scrollByPage).not.toHaveBeenCalled();
  });
});
