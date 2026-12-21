import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import {
  MakeFilingPair,
  selectDefaultBaselineId,
  type FilingBaselineVersion,
  type FilingPdfVerifyOutcome,
  type MakeFilingPairOutcome,
  type SigningGateBlocker,
} from './MakeFilingPair';

const GIT_WORDS =
  /\b(commits?|branch(es)?|diffs?|SHAs?|hash(es)?|HEAD|repositor(y|ies)|repos?|staging|merges?|checkouts?|reset|git)\b/i;

const CLAUDE_BLOCKER: SigningGateBlocker = {
  path: 'drafts/Claims.docx',
  changeId: 'chg-101',
  paraId: '1A2B3C4D',
  author: 'Claude',
  kind: 'ins',
  text: 'comprising a resilient sealing ring',
};

const SECOND_BLOCKER: SigningGateBlocker = {
  path: 'drafts/Claims.docx',
  changeId: 'chg-102',
  paraId: '9F8E7D6C',
  author: 'Claude',
  kind: 'del',
  text: 'rigid metal washer',
};

const VERSIONS_WITH_FILED: FilingBaselineVersion[] = [
  {
    id: 'v4-latest-word',
    label: 'Saved in Word',
    timestamp: Date.UTC(2026, 11, 19, 15, 30),
  },
  {
    id: 'v3-claude-accepted',
    label: 'You accepted 2 changes',
    timestamp: Date.UTC(2026, 11, 18, 11, 0),
  },
  {
    id: 'v2-filed-ep',
    label: 'Saved in Word',
    timestamp: Date.UTC(2026, 11, 15, 9, 45),
    isFiled: true,
  },
  {
    id: 'v1-first',
    label: 'First version in PatBeam',
    timestamp: Date.UTC(2026, 11, 10, 8, 0),
  },
];

const VERSIONS_NONE_FILED: FilingBaselineVersion[] = [
  {
    id: 'v3-latest',
    label: 'Saved in Word',
    timestamp: Date.UTC(2026, 11, 19, 15, 30),
  },
  {
    id: 'v2-mid',
    label: 'Saved',
    timestamp: Date.UTC(2026, 11, 14, 12, 15),
  },
  {
    id: 'v1-earliest',
    label: 'First version in PatBeam',
    timestamp: Date.UTC(2026, 11, 10, 8, 0),
  },
];

function everyVisibleText(): string {
  const attributes = Array.from(document.body.querySelectorAll('[title],[aria-label]')).flatMap(
    (element) => [element.getAttribute('title') ?? '', element.getAttribute('aria-label') ?? '']
  );
  return [document.body.textContent ?? '', ...attributes].join('\n');
}

describe('MakeFilingPair (ADR 0002 Ticket 8)', () => {
  it('enforces the staged-change gate, links to exact blockers, and enables once cleared', async () => {
    const onMakePair = vi.fn<(_baselineId: string) => Promise<MakeFilingPairOutcome>>();
    const onJumpToBlocker = vi.fn();
    const user = userEvent.setup();

    const { rerender } = render(
      <MakeFilingPair
        documentPath="drafts/Claims.docx"
        versions={VERSIONS_WITH_FILED}
        gate={{ allowed: false, blockers: [CLAUDE_BLOCKER] }}
        onJumpToBlocker={onJumpToBlocker}
        onMakePair={onMakePair}
      />
    );

    expect(
      screen.getByText(
        '1 staged change from Claude must be accepted or rejected before making the filing pair.'
      )
    ).toBeInTheDocument();

    const makeButton = screen.getByRole('button', { name: 'Make filing pair' });
    expect(makeButton).toBeDisabled();

    // Calibration: a button that ignores the byte-level gate must fail here.
    await user.click(makeButton);
    expect(onMakePair).not.toHaveBeenCalled();

    const blockerButton = screen.getByRole('button', {
      name: /Claims\.docx.*comprising a resilient sealing ring/i,
    });
    await user.click(blockerButton);
    expect(onJumpToBlocker).toHaveBeenCalledTimes(1);
    expect(onJumpToBlocker).toHaveBeenCalledWith(CLAUDE_BLOCKER);

    // Defensive invariant: non-empty blockers still disable the action even if allowed were true.
    rerender(
      <MakeFilingPair
        documentPath="drafts/Claims.docx"
        versions={VERSIONS_WITH_FILED}
        gate={{ allowed: true, blockers: [CLAUDE_BLOCKER, SECOND_BLOCKER] }}
        onJumpToBlocker={onJumpToBlocker}
        onMakePair={onMakePair}
      />
    );
    expect(screen.getByRole('button', { name: 'Make filing pair' })).toBeDisabled();
    expect(
      screen.getByText(
        '2 staged changes from Claude must be accepted or rejected before making the filing pair.'
      )
    ).toBeInTheDocument();
    expect(everyVisibleText()).not.toMatch(GIT_WORDS);

    // Once the attorney resolves all staged changes on disk, the gate passes and the button turns on.
    rerender(
      <MakeFilingPair
        documentPath="drafts/Claims.docx"
        versions={VERSIONS_WITH_FILED}
        gate={{ allowed: true, blockers: [] }}
        onJumpToBlocker={onJumpToBlocker}
        onMakePair={onMakePair}
      />
    );

    expect(
      screen.queryByLabelText('Staged changes blocking filing pair')
    ).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Make filing pair' })).toBeEnabled();
  });

  it('defaults the baseline to the latest filed version, or the earliest version when none is filed', () => {
    const onMakePair = vi.fn<(_baselineId: string) => Promise<MakeFilingPairOutcome>>();

    const { rerender } = render(
      <MakeFilingPair
        documentPath="Claims.docx"
        versions={VERSIONS_WITH_FILED}
        gate={{ allowed: true, blockers: [] }}
        onMakePair={onMakePair}
      />
    );

    const select = screen.getByLabelText('Compare against') as HTMLSelectElement;
    // Calibration: defaulting to versions[0] (latest unfiled save) must fail.
    expect(select.value).toBe('v2-filed-ep');
    expect(screen.getByText('Selected from your last filed version.')).toBeInTheDocument();

    // When switching to a document with no filed version yet, fall back to the earliest version.
    rerender(
      <MakeFilingPair
        documentPath="Description.docx"
        versions={VERSIONS_NONE_FILED}
        gate={{ allowed: true, blockers: [] }}
        onMakePair={onMakePair}
      />
    );

    const fallbackSelect = screen.getByLabelText('Compare against') as HTMLSelectElement;
    expect(fallbackSelect.value).toBe('v1-earliest');
    expect(
      screen.getByText('No filed version yet. Using the earliest kept version.')
    ).toBeInTheDocument();

    // Also verifies latest-filed selection when labeled "Filing pair made" or given in oldest-first order.
    const multipleFiled: FilingBaselineVersion[] = [
      { id: 'old-first', label: 'First version in PatBeam', timestamp: 1000 },
      { id: 'first-filed', label: 'Filing pair made', timestamp: 2000 },
      { id: 'second-filed', label: 'Filing pair made', timestamp: 4000 },
      { id: 'newest-edit', label: 'Saved in Word', timestamp: 5000 },
    ];
    expect(selectDefaultBaselineId(multipleFiled)).toBe('second-filed');
    expect(selectDefaultBaselineId([...VERSIONS_NONE_FILED].reverse())).toBe('v1-earliest');
  });

  it('runs Make filing pair -> Open in Word -> Verify PDFs (both pass and 1-word mismatch)', async () => {
    let resolveMake!: (outcome: MakeFilingPairOutcome) => void;
    const onMakePair = vi.fn<(_baselineId: string) => Promise<MakeFilingPairOutcome>>(
      () =>
        new Promise((resolve) => {
          resolveMake = resolve;
        })
    );
    const onOpenInWord = vi.fn();
    const onVerifyPdfs = vi
      .fn<Parameters<NonNullable<Parameters<typeof MakeFilingPair>[0]['onVerifyPdfs']>> extends [infer T] ? (input: T) => Promise<FilingPdfVerifyOutcome> : never>()
      .mockResolvedValueOnce({
        ok: true,
        checks: [
          { label: 'Embedded fonts', passed: true, detail: 'All 4 fonts embedded' },
          { label: 'A4 page size', passed: true, detail: '210 × 297 mm' },
          { label: 'No encryption', passed: true },
        ],
      })
      .mockResolvedValueOnce({
        ok: false,
        mismatches: [
          {
            document: 'clean',
            paraId: '2B4C6D8E',
            paragraphIndex: 3,
            kind: 'changed',
            expectedSnippet: 'comprising a resilient seal',
            actualSnippet: 'comprising a rigid seal',
          },
        ],
        formalIssues: ['Font ArialMT is not embedded in Claims_clean.pdf'],
      });

    const user = userEvent.setup();

    render(
      <MakeFilingPair
        documentPath="Claims.docx"
        versions={VERSIONS_WITH_FILED}
        gate={{ allowed: true, blockers: [] }}
        onMakePair={onMakePair}
        onOpenInWord={onOpenInWord}
        onVerifyPdfs={onVerifyPdfs}
        signSlot={<button type="button">Sign in PatLeap</button>}
      />
    );

    // Choose a different baseline explicitly to verify the selected ID is passed through.
    const select = screen.getByLabelText('Compare against');
    await user.selectOptions(select, 'v1-first');

    expect(screen.getByRole('button', { name: 'Sign in PatLeap' })).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Make filing pair' }));
    expect(onMakePair).toHaveBeenCalledTimes(1);
    expect(onMakePair).toHaveBeenCalledWith('v1-first');
    expect(screen.getByRole('button', { name: 'Making filing pair…' })).toBeDisabled();

    resolveMake({
      ok: true,
      cleanPath: 'filing/Claims_clean.docx',
      markedUpPath: 'filing/Claims_marked-up.docx',
      stats: {
        changedParagraphs: 3,
        insertedRuns: 5,
        deletedRuns: 2,
      },
    });

    await screen.findByText('Filing pair ready');
    expect(screen.getByText('3 paragraphs changed · 5 insertions · 2 deletions')).toBeInTheDocument();
    expect(
      screen.getByText('Save both as PDF in Word, then verify the PDFs below.')
    ).toBeInTheDocument();

    const cleanCard = screen.getByLabelText('Clean copy');
    const markedUpCard = screen.getByLabelText('Marked-up copy');
    expect(within(cleanCard).getByText('filing/Claims_clean.docx')).toBeInTheDocument();
    expect(within(markedUpCard).getByText('filing/Claims_marked-up.docx')).toBeInTheDocument();

    await user.click(within(cleanCard).getByRole('button', { name: 'Open in Word' }));
    await user.click(within(markedUpCard).getByRole('button', { name: 'Open in Word' }));
    expect(onOpenInWord).toHaveBeenNthCalledWith(1, 'filing/Claims_clean.docx');
    expect(onOpenInWord).toHaveBeenNthCalledWith(2, 'filing/Claims_marked-up.docx');

    // Step 1: Verify PDFs -> pass with formal PDF checks.
    const fileInput = screen.getByLabelText('Choose saved PDF files') as HTMLInputElement;
    const cleanPdf = new File(['%PDF-1.7'], 'Claims_clean.pdf', { type: 'application/pdf' });
    const markedUpPdf = new File(['%PDF-1.7'], 'Claims_marked-up.pdf', {
      type: 'application/pdf',
    });
    await user.upload(fileInput, [cleanPdf, markedUpPdf]);

    await user.click(screen.getByRole('button', { name: 'Verify saved PDFs' }));
    await waitFor(() => expect(onVerifyPdfs).toHaveBeenCalledTimes(1));
    expect(onVerifyPdfs).toHaveBeenCalledWith({
      cleanDocxPath: 'filing/Claims_clean.docx',
      markedUpDocxPath: 'filing/Claims_marked-up.docx',
      cleanPdfPath: 'Claims_clean.pdf',
      markedUpPdfPath: 'Claims_marked-up.pdf',
      cleanPdfFile: cleanPdf,
      markedUpPdfFile: markedUpPdf,
    });

    expect(await screen.findByText('Both PDFs match the filing pair')).toBeInTheDocument();
    expect(screen.getByText(/Embedded fonts/)).toBeInTheDocument();
    expect(screen.getByText(/A4 page size/)).toBeInTheDocument();
    expect(screen.getByText(/No encryption/)).toBeInTheDocument();
    expect(everyVisibleText()).not.toMatch(GIT_WORDS);

    // Step 2: Re-verify against a PDF with a 1-word mismatch -> names the exact paragraph.
    await user.click(screen.getByRole('button', { name: 'Verify saved PDFs' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('PDF text does not match the filing pair');
    expect(alert).toHaveTextContent(
      'Paragraph 3 (2B4C6D8E): expected "comprising a resilient seal" vs PDF "comprising a rigid seal"'
    );
    expect(alert).toHaveTextContent('Font ArialMT is not embedded in Claims_clean.pdf');
    expect(everyVisibleText()).not.toMatch(GIT_WORDS);
  });

  it('shows an honest alert and blocker jump links when building the pair fails on disk', async () => {
    const onMakePair = vi.fn<(_baselineId: string) => Promise<MakeFilingPairOutcome>>(async () => ({
      ok: false,
      message: 'A staged change appeared in Claims.docx before the filing pair was written.',
      blockers: [CLAUDE_BLOCKER],
    }));
    const onJumpToBlocker = vi.fn();
    const user = userEvent.setup();

    render(
      <MakeFilingPair
        documentPath="drafts/Claims.docx"
        versions={VERSIONS_WITH_FILED}
        gate={{ allowed: true, blockers: [] }}
        onJumpToBlocker={onJumpToBlocker}
        onMakePair={onMakePair}
        onVerifyPdfs={vi.fn()}
      />
    );

    await user.click(screen.getByRole('button', { name: 'Make filing pair' }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(
      'A staged change appeared in Claims.docx before the filing pair was written.'
    );
    expect(screen.queryByLabelText('Generated filing pair')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Verify PDFs')).not.toBeInTheDocument();

    await user.click(
      within(alert).getByRole('button', {
        name: /Claims\.docx.*comprising a resilient sealing ring/i,
      })
    );
    expect(onJumpToBlocker).toHaveBeenCalledWith(CLAUDE_BLOCKER);
    expect(everyVisibleText()).not.toMatch(GIT_WORDS);
  });
});
