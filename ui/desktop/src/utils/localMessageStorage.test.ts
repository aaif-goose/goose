import { afterEach, expect, it, vi } from 'vitest';
import { LocalMessageStorage } from './localMessageStorage';

afterEach(() => {
  vi.restoreAllMocks();
});

it('reads and expires the local history snapshot without calling the main process', () => {
  const now = Date.now();
  const clock = vi.spyOn(Date, 'now').mockReturnValue(now);
  const subscribe = vi.fn<(callback: (history: string | null) => void) => void>();
  const readStorage = vi.fn();
  window.electron.subscribeMessageHistory = subscribe;
  window.electron.getRendererStorage = readStorage;

  LocalMessageStorage.initialize();
  LocalMessageStorage.initialize();
  expect(subscribe).toHaveBeenCalledTimes(1);
  const updateHistory = subscribe.mock.calls[0][0];
  updateHistory(
    JSON.stringify([
      { content: 'older prompt', timestamp: now - 1 },
      { content: 'latest prompt', timestamp: now },
    ])
  );

  expect(LocalMessageStorage.getRecentMessages()).toEqual(['latest prompt', 'older prompt']);
  clock.mockReturnValue(now + 30 * 24 * 60 * 60 * 1000 - 1);
  expect(LocalMessageStorage.getRecentMessages()).toEqual(['latest prompt']);
  updateHistory('[]');
  expect(LocalMessageStorage.getRecentMessages()).toEqual([]);
  expect(readStorage).not.toHaveBeenCalled();
  expect(subscribe).toHaveBeenCalledTimes(1);
});
