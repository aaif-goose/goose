import { ipcMain } from 'electron';
import { probeAllUsageLimits } from './limitsProbe';
import { readPatbeamUsageSummary } from './sessionUsageReader';
import type { UsageSummaryInput } from './types';

function assertSummaryInput(value: unknown): UsageSummaryInput {
  if (!value || typeof value !== 'object') {
    throw new Error('Invalid usage summary request.');
  }
  const input = value as Partial<UsageSummaryInput>;
  if (
    typeof input.sinceDay !== 'string' ||
    typeof input.untilDay !== 'string' ||
    typeof input.timeZone !== 'string' ||
    (input.resolution !== 'day' && input.resolution !== 'hour')
  ) {
    throw new Error('Missing required usage summary window parameters.');
  }
  return {
    sinceDay: input.sinceDay,
    untilDay: input.untilDay,
    timeZone: input.timeZone,
    resolution: input.resolution,
    ...(typeof input.sinceTime === 'string' ? { sinceTime: input.sinceTime } : {}),
    ...(typeof input.untilTime === 'string' ? { untilTime: input.untilTime } : {}),
  };
}

let registered = false;

export function registerUsageIpcHandlers(): void {
  if (registered) return;
  registered = true;

  ipcMain.handle('usage:get-summary', async (_event, rawInput: unknown) =>
    readPatbeamUsageSummary(assertSummaryInput(rawInput))
  );

  ipcMain.handle('usage:get-limits', async (_event, options?: { fresh?: boolean }) =>
    probeAllUsageLimits({ fresh: options?.fresh === true })
  );
}
