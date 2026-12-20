import type { HistorySnapshotActor } from '@patbeam/craft';

export function actorLabel(actor: HistorySnapshotActor): string {
  switch (actor) {
    case 'person':
      return 'You';
    case 'agent':
      return 'PatBeam';
    case 'app':
      return 'PatBeam';
  }
}

const timeOfDay = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit' });
const dayAndMonth = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short' });
const dayMonthYear = new Intl.DateTimeFormat('en-GB', {
  day: 'numeric',
  month: 'short',
  year: 'numeric',
});

function startOfDay(date: Date): number {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/** "Today, 14:32", "Yesterday, 09:10", "16 Dec, 14:32" or "16 Dec 2025, 14:32". */
export function formatHistoryTime(timestamp: number, now = new Date()): string {
  const date = new Date(timestamp);
  const days = Math.round((startOfDay(now) - startOfDay(date)) / 86_400_000);
  const time = timeOfDay.format(date);
  if (days === 0) return `Today, ${time}`;
  if (days === 1) return `Yesterday, ${time}`;
  const day =
    date.getFullYear() === now.getFullYear() ? dayAndMonth.format(date) : dayMonthYear.format(date);
  return `${day}, ${time}`;
}

export function formatMegabytes(bytes: number): string {
  const megabytes = bytes / (1024 * 1024);
  if (megabytes < 0.1) return 'Less than 0.1 MB';
  return `${megabytes < 10 ? megabytes.toFixed(1) : Math.round(megabytes)} MB`;
}

/** The message of an error from the main process, without the IPC prefix of Electron. */
export function plainErrorMessage(error: unknown): string {
  const raw = error instanceof Error ? error.message : String(error ?? '');
  const message = raw
    .replace(/^Error invoking remote method '[^']*':\s*/, '')
    .replace(/^(?:[A-Za-z]*Error:\s*)+/, '')
    .trim();
  return message || 'History is not available right now. Your files are not changed.';
}
