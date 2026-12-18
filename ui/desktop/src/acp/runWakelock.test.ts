import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetRunWakelockForTests, syncRunWakelock } from './runWakelock';
import { resetWakelockForTests } from '../utils/wakelock';

describe('syncRunWakelock', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetWakelockForTests();
    resetRunWakelockForTests();
  });

  afterEach(() => {
    resetRunWakelockForTests();
    resetWakelockForTests();
  });

  it('holds one lease while any session has an active run', () => {
    syncRunWakelock('session-1', true);
    syncRunWakelock('session-2', true);

    expect(window.electron.startPowerSaveBlocker).toHaveBeenCalledTimes(1);
    expect(window.electron.stopPowerSaveBlocker).not.toHaveBeenCalled();
  });

  it('releases only when the last active run clears', () => {
    syncRunWakelock('session-1', true);
    syncRunWakelock('session-2', true);

    syncRunWakelock('session-1', false);
    expect(window.electron.stopPowerSaveBlocker).not.toHaveBeenCalled();

    syncRunWakelock('session-2', false);
    expect(window.electron.stopPowerSaveBlocker).toHaveBeenCalledTimes(1);
  });

  it('ignores repeated updates for the same session', () => {
    syncRunWakelock('session-1', true);
    syncRunWakelock('session-1', true);
    syncRunWakelock('session-1', false);
    syncRunWakelock('session-1', false);

    expect(window.electron.startPowerSaveBlocker).toHaveBeenCalledTimes(1);
    expect(window.electron.stopPowerSaveBlocker).toHaveBeenCalledTimes(1);
  });

  it('releases every lease when the connection is lost', () => {
    syncRunWakelock('session-1', true);
    syncRunWakelock('session-2', true);

    resetRunWakelockForTests();

    expect(window.electron.stopPowerSaveBlocker).toHaveBeenCalledTimes(1);
  });
});
