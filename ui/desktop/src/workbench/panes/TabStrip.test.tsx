import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { PaneTab } from './paneReducer';
import { TabStrip } from './TabStrip';

const LONG_FILENAME = 'epa_sample_letter_sent_to_commissioners_dated_february_29_2015.pdf';

function makePdfTab(overrides: Partial<PaneTab> & { id: string; title: string }): PaneTab {
  return {
    kind: 'pdf',
    path: `Exhibits/${overrides.title}`,
    ...overrides,
  };
}

describe('TabStrip', () => {
  it('bounds long PDF filenames alongside sibling tabs, truncates labels, exposes full path on hover, and hides native scrollbars', () => {
    const longTab = makePdfTab({ id: 'tab-long', title: LONG_FILENAME });
    const siblingTab = makePdfTab({ id: 'tab-sibling', title: 'Dental_Claim_Draft.pdf' });

    render(
      <TabStrip
        tabs={[longTab, siblingTab]}
        activeTabId={longTab.id}
        isActivePane={true}
        onSelectTab={vi.fn()}
        onCloseTab={vi.fn()}
        onOpenFilesMenu={vi.fn()}
        onOpenBeside={vi.fn()}
      />
    );

    const tablist = screen.getByRole('tablist', { name: 'Open documents' });
    expect(tablist).toHaveClass('pb-no-scrollbar', 'overflow-x-auto', 'min-w-0');

    const activeButton = screen.getByRole('tab', { name: LONG_FILENAME });
    const siblingButton = screen.getByRole('tab', { name: 'Dental_Claim_Draft.pdf' });

    expect(activeButton).toHaveAttribute('title', `Exhibits/${LONG_FILENAME}`);
    expect(siblingButton).toHaveAttribute('title', 'Exhibits/Dental_Claim_Draft.pdf');

    expect(activeButton).toHaveClass('min-w-0', 'overflow-hidden');
    expect(siblingButton).toHaveClass('min-w-0', 'overflow-hidden');

    expect(screen.getByText(LONG_FILENAME)).toHaveClass('truncate');
    expect(screen.getByText('Dental_Claim_Draft.pdf')).toHaveClass('truncate');

    const activePill = activeButton.parentElement!;
    const siblingPill = siblingButton.parentElement!;

    expect(activePill).toHaveClass(
      'overflow-hidden',
      'max-w-[min(200px,46cqw)]',
      'min-w-[96px]',
      'flex-initial'
    );
    expect(siblingPill).toHaveClass(
      'overflow-hidden',
      'max-w-[160px]',
      'min-w-[84px]',
      'flex-initial'
    );
  });

  it('gives a single open tab a wider readable cap while keeping overflow contained', () => {
    const soloTab = makePdfTab({ id: 'tab-solo', title: LONG_FILENAME });

    render(
      <TabStrip
        tabs={[soloTab]}
        activeTabId={soloTab.id}
        isActivePane={true}
        onSelectTab={vi.fn()}
        onCloseTab={vi.fn()}
      />
    );

    const activeButton = screen.getByRole('tab', { name: LONG_FILENAME });
    expect(activeButton.parentElement).toHaveClass(
      'overflow-hidden',
      'max-w-[min(280px,70cqw)]',
      'flex-initial'
    );
    expect(screen.getByText(LONG_FILENAME)).toHaveClass('truncate');
  });
});
