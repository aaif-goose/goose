/**
 * Ref-counted "keep the computer awake" lease.
 *
 * Agent runs can overlap (a run keeps going while the user navigates away, or
 * while another prompt is submitted in the same window), so the blocker is held
 * until the last lease is released.
 *
 * The main process decides whether the blocker is actually created: it checks
 * the "Prevent Sleep" setting itself, which means callers can acquire
 * unconditionally and the setting takes effect without any renderer bookkeeping.
 * Enabling the setting while a lease is already held starts the blocker too.
 *
 * There is deliberately no maximum hold time. Runs legitimately last hours
 * (recipes, subagents), so the old 15-minute cap would cut protection short.
 * The leak cases that cap guarded against are covered structurally in main:
 * the blocker is released on run end, window close, app quit, renderer crash
 * and reload. A run parked behind a permission prompt therefore keeps the
 * machine awake until it settles, which is what the setting promises.
 */

type ReleaseWakelock = () => void;

let activeLeases = 0;

function startBlocker(): void {
  // Promise.resolve keeps this from throwing if the API is missing or a test
  // double returns a bare value, so acquiring can never leave a caller half-way.
  Promise.resolve(window.electron?.startPowerSaveBlocker?.()).catch((error) => {
    console.error('Failed to start power save blocker:', error);
  });
}

function stopBlocker(): void {
  Promise.resolve(window.electron?.stopPowerSaveBlocker?.()).catch((error) => {
    console.error('Failed to stop power save blocker:', error);
  });
}

/**
 * Keep the computer awake until the returned release function is called.
 * Releasing more than once is a no-op.
 */
export function acquireWakelock(): ReleaseWakelock {
  activeLeases += 1;
  if (activeLeases === 1) {
    startBlocker();
  }

  let released = false;
  return () => {
    if (released) {
      return;
    }
    released = true;
    activeLeases = Math.max(0, activeLeases - 1);
    if (activeLeases === 0) {
      stopBlocker();
    }
  };
}

export function activeWakelockLeasesForTests(): number {
  return activeLeases;
}

export function resetWakelockForTests(): void {
  activeLeases = 0;
}
