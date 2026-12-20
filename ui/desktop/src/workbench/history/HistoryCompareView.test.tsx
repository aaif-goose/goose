import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { HistoryVersion } from '../../history/historyTypes';
import { HistoryCompareView } from './HistoryCompareView';

const VERSION: HistoryVersion = {
  id: 'a'.repeat(40),
  timestamp: Date.UTC(2026, 11, 16, 9, 2),
  label: 'Saved',
  kind: 'saved',
  actor: 'person',
  sizeBytes: 120,
};

const encode = (text: string) => new TextEncoder().encode(text);

describe('HistoryCompareView', () => {
  it('marks the words added and removed since the earlier version of a Markdown file', async () => {
    const before = '# Claims\n\n1. A sensor assembly comprising a housing and a detector.\n';
    const now =
      '# Claims\n\n1. A sensor assembly comprising a sealed housing and an optical detector.\n';
    render(
      <HistoryCompareView
        documentLabel="claims.md"
        kind="text"
        version={VERSION}
        loadVersion={async () => encode(before)}
        loadCurrent={async () => encode(now)}
        onClose={() => undefined}
      />
    );

    expect(await screen.findByText('3 words added since then')).toBeInTheDocument();
    expect(screen.getByText('1 word removed')).toBeInTheDocument();
    expect(screen.getAllByRole('insertion').map((node) => node.textContent)).toEqual([
      'sealed ',
      'an optical',
    ]);
    expect(screen.getAllByRole('deletion').map((node) => node.textContent)).toEqual(['a']);
  });

  it('says so when the text did not change', async () => {
    const text = '# Notes\n\nThe light source (14) is a laser diode.\n';
    render(
      <HistoryCompareView
        documentLabel="notes.md"
        kind="text"
        version={VERSION}
        loadVersion={async () => encode(text)}
        loadCurrent={async () => encode(text)}
        onClose={() => undefined}
      />
    );
    expect(await screen.findByText('The text is the same as now.')).toBeInTheDocument();
    expect(screen.queryAllByRole('insertion')).toHaveLength(0);
  });
});
