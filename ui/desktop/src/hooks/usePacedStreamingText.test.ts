import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MAX_REVEAL_LAG_MS } from './streamingPacer';
import { STREAMING_RENDER_COOLDOWN_MS, usePacedStreamingText } from './usePacedStreamingText';

const BURST = ' and a burst of text that arrived in a single chunk from the provider';

describe('usePacedStreamingText', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('reveals a burst gradually instead of all at once', () => {
    const { result, rerender } = renderHook(({ content }) => usePacedStreamingText(content, true), {
      initialProps: { content: 'first' },
    });

    rerender({ content: `first${BURST}` });
    expect(result.current).toBe('first');

    act(() => vi.advanceTimersByTime(STREAMING_RENDER_COOLDOWN_MS));
    const afterOneTick = result.current;
    expect(afterOneTick.length).toBeGreaterThan('first'.length);
    expect(afterOneTick.length).toBeLessThan(`first${BURST}`.length);
    expect(`first${BURST}`.startsWith(afterOneTick)).toBe(true);

    act(() => vi.advanceTimersByTime(5 * MAX_REVEAL_LAG_MS));
    expect(result.current).toBe(`first${BURST}`);
  });

  it('renders no more often than the cooldown', () => {
    const longerCooldownMs = 250;
    const { result, rerender } = renderHook(
      ({ content }) => usePacedStreamingText(content, true, longerCooldownMs),
      { initialProps: { content: 'first' } }
    );

    rerender({ content: `first${BURST}` });
    act(() => vi.advanceTimersByTime(longerCooldownMs - 1));
    expect(result.current).toBe('first');

    act(() => vi.advanceTimersByTime(1));
    expect(result.current.length).toBeGreaterThan('first'.length);
  });

  it('shows replaced content immediately', () => {
    const { result, rerender } = renderHook(({ content }) => usePacedStreamingText(content, true), {
      initialProps: { content: 'first draft' },
    });

    rerender({ content: 'something else entirely' });

    expect(result.current).toBe('something else entirely');
  });

  it('returns the latest content immediately when pacing is disabled', () => {
    const { result, rerender } = renderHook(
      ({ content, enabled }) => usePacedStreamingText(content, enabled),
      { initialProps: { content: 'first', enabled: true } }
    );

    rerender({ content: `first${BURST}`, enabled: true });
    expect(result.current).toBe('first');

    rerender({ content: `first${BURST}`, enabled: false });
    expect(result.current).toBe(`first${BURST}`);
    expect(vi.getTimerCount()).toBe(0);
  });

  it('stops its timer on unmount', () => {
    const { unmount } = renderHook(() => usePacedStreamingText('first', true));

    expect(vi.getTimerCount()).toBe(1);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});
