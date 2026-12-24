import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { acquireWakelock, activeWakelockLeasesForTests, resetWakelockForTests } from './wakelock';

describe('acquireWakelock', () => {
  const start = vi.fn(() => Promise.resolve(true));
  const stop = vi.fn(() => Promise.resolve(true));

  beforeEach(() => {
    resetWakelockForTests();
    start.mockClear();
    stop.mockClear();
    Object.assign(window.electron, {
      startPowerSaveBlocker: start,
      stopPowerSaveBlocker: stop,
    });
  });

  afterEach(() => {
    resetWakelockForTests();
  });

  it('starts the blocker on the first lease and stops it on the last', () => {
    const releaseFirst = acquireWakelock();
    expect(start).toHaveBeenCalledTimes(1);
    expect(stop).not.toHaveBeenCalled();

    const releaseSecond = acquireWakelock();
    expect(start).toHaveBeenCalledTimes(1);

    releaseFirst();
    expect(stop).not.toHaveBeenCalled();

    releaseSecond();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it('ignores repeated releases', () => {
    const release = acquireWakelock();
    release();
    release();
    release();

    expect(stop).toHaveBeenCalledTimes(1);
    expect(activeWakelockLeasesForTests()).toBe(0);
  });

  it('starts a new blocker after all leases were released', () => {
    acquireWakelock()();
    acquireWakelock()();

    expect(start).toHaveBeenCalledTimes(2);
    expect(stop).toHaveBeenCalledTimes(2);
  });

  it('does not throw when the blocker API returns a bare value', () => {
    Object.assign(window.electron, {
      startPowerSaveBlocker: vi.fn(() => true),
      stopPowerSaveBlocker: vi.fn(() => true),
    });

    expect(() => {
      const release = acquireWakelock();
      release();
    }).not.toThrow();
  });
});
