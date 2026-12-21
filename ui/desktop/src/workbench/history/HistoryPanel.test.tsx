import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import {
  formatHistorySubject,
  getHistorySnapshotActor,
  type HistorySnapshotKind,
} from '@patbeam/craft';
import type { HistoryVersion } from '../../history/historyTypes';
import { HistoryPanel, type HistoryApi } from './HistoryPanel';

const GIT_WORDS =
  /\b(commits?|branch(es)?|diffs?|repositor(y|ies)|stag(e|ing)|merges?|checkouts?|reset|HEAD|git)\b/i;

function version(
  n: number,
  kind: HistorySnapshotKind,
  extra: { restoredDateLabel?: string } = {}
): HistoryVersion {
  return {
    id: n.toString(16).padStart(40, 'a'),
    timestamp: Date.UTC(2026, 11, 16, 9, n),
    label: formatHistorySubject({ kind, ...extra }),
    kind,
    actor: getHistorySnapshotActor(kind),
    sizeBytes: 2048,
  };
}

const VERSIONS: HistoryVersion[] = [
  version(6, 'restored', { restoredDateLabel: '16 Dec, 09:01' }),
  version(5, 'before-restore'),
  version(4, 'agent-created'),
  version(3, 'saved-in-word'),
  version(2, 'saved'),
  version(1, 'first'),
];

function makeApi(overrides: Partial<HistoryApi> = {}): HistoryApi {
  return {
    listFileHistory: vi.fn(async () => VERSIONS),
    getHistoryStats: vi.fn(async () => ({ bytesOnDisk: 4.2 * 1024 * 1024, notKept: [] })),
    restoreFileVersion: vi.fn(async () => ({
      versionId: 'f'.repeat(40),
      label: 'Restored the version of 16 Dec, 09:03',
    })),
    onHistoryChanged: vi.fn(() => () => undefined),
    ...overrides,
  };
}

function everyVisibleText(): string {
  const attributes = Array.from(document.body.querySelectorAll('[title],[aria-label]')).flatMap(
    (element) => [element.getAttribute('title') ?? '', element.getAttribute('aria-label') ?? '']
  );
  return [document.body.textContent ?? '', ...attributes].join('\n');
}

describe('HistoryPanel', () => {
  it('shows each version with a plain label, when and who, and no Git word or version id', async () => {
    render(
      <HistoryPanel
        document="Claims.docx"
        api={makeApi()}
        canCompare={false}
        onCompare={() => undefined}
        onClose={() => undefined}
      />
    );
    await screen.findByText('Saved in Word');

    const rows = screen.getAllByRole('listitem');
    expect(rows).toHaveLength(VERSIONS.length);
    expect(within(rows[0]).getByText('Restored the version of 16 Dec, 09:01')).toBeInTheDocument();
    expect(within(rows[2]).getByText('PatBeam made this file')).toBeInTheDocument();
    expect(within(rows[2]).getByText(/^· PatBeam$/)).toBeInTheDocument();
    expect(within(rows[3]).getByText(/^· You$/)).toBeInTheDocument();
    expect(within(rows[5]).getByText('First version in PatBeam')).toBeInTheDocument();
    expect(within(rows[5]).getByText(/^· PatBeam$/)).toBeInTheDocument();
    expect(screen.getByText('Kept on this computer')).toBeInTheDocument();
    expect(screen.getByText('4.2 MB for this matter')).toBeInTheDocument();
    expect(screen.queryByText('Compare with now')).toBeNull();

    // Calibration: a panel that shows the version id (a hash) or a Git word fails here.
    const text = everyVisibleText();
    expect(text).not.toMatch(GIT_WORDS);
    expect(text).not.toMatch(/[0-9a-f]{7,}/);
  });

  it('keeps "Kept on this computer" on one line and lets the disk size go to the next line', async () => {
    render(
      <HistoryPanel
        document="Claims.docx"
        api={makeApi({
          getHistoryStats: vi.fn(async () => ({ bytesOnDisk: 98765.4 * 1024 * 1024, notKept: [] })),
        })}
        canCompare
        onCompare={() => undefined}
        onClose={() => undefined}
      />
    );

    const size = await screen.findByText('98765 MB for this matter');
    const pill = screen.getByText('Kept on this computer');
    // The pill has a fixed height, so its text must not wrap and the pill must not get narrower.
    expect(pill).toHaveClass('h-[22px]', 'whitespace-nowrap', 'shrink-0');
    expect(size).toHaveClass('whitespace-nowrap');
    // In a narrow drawer the row wraps: the disk size goes below the pill.
    const row = pill.parentElement;
    expect(row).toBe(size.parentElement);
    expect(row).toHaveClass('flex-wrap', 'gap-y-1');
  });

  it('restores only after one confirmation, with the version that the row shows', async () => {
    const api = makeApi();
    const onRestored = vi.fn();
    render(
      <HistoryPanel
        document="Claims.docx"
        api={api}
        canCompare
        onCompare={() => undefined}
        onRestored={onRestored}
      />
    );
    await screen.findByText('Saved in Word');
    const user = userEvent.setup();

    const savedInWordRow = screen.getAllByRole('listitem')[3];
    await user.click(
      within(savedInWordRow).getByRole('button', { name: /^Restore the version of/ })
    );
    expect(api.restoreFileVersion).not.toHaveBeenCalled();
    expect(
      within(savedInWordRow).getByText(/The file as it is now stays in History/)
    ).toBeInTheDocument();

    await user.click(within(savedInWordRow).getByRole('button', { name: 'Restore' }));
    await waitFor(() =>
      expect(onRestored).toHaveBeenCalledWith('Restored the version of 16 Dec, 09:03')
    );
    expect(api.restoreFileVersion).toHaveBeenCalledTimes(1);
    expect(api.restoreFileVersion).toHaveBeenCalledWith(VERSIONS[3].id, 'Claims.docx');
  });

  it('shows the reason of a refused restore in plain words', async () => {
    const api = makeApi({
      restoreFileVersion: vi.fn(async () => {
        throw new Error(
          "Error invoking remote method 'history:restore': HistoryError: Close the document in Word, then restore again."
        );
      }),
    });
    render(
      <HistoryPanel document="Claims.docx" api={api} canCompare onCompare={() => undefined} />
    );
    await screen.findByText('Saved in Word');
    const user = userEvent.setup();
    const row = screen.getAllByRole('listitem')[4];
    await user.click(within(row).getByRole('button', { name: /^Restore the version of/ }));
    await user.click(within(row).getByRole('button', { name: 'Restore' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      /^Close the document in Word, then restore again\.$/
    );
    expect(everyVisibleText()).not.toMatch(GIT_WORDS);
  });
});
