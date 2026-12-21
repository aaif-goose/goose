import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import {
  PATLEAP_SIGNING_TOOL_NAME,
  SignButton,
  isPatLeapSigningAvailable,
  type SigningGateBlocker,
} from './SignButton';

const GIT_WORDS =
  /\b(commits?|branch(es)?|diffs?|repositor(y|ies)|merges?|checkouts?|reset|HEAD|git)\b/i;

const SAMPLE_BLOCKERS: SigningGateBlocker[] = [
  {
    path: 'drafts/Claims.docx',
    changeId: 'chg-42',
    paraId: '1A2B3C4D',
    author: 'Claude',
    kind: 'ins',
    text: 'comprising a resilient sealing ring',
  },
  {
    path: 'drafts/Description.docx',
    changeId: 'chg-43',
    paraId: '5E6F7A8B',
    author: 'PatBeam',
    kind: 'del',
    text: 'rigid gasket',
  },
];

describe('SignButton (PatLeap F56 signing hook)', () => {
  it('renders nothing when PatLeap signing is unavailable', () => {
    const onCreateSignatureProposal = vi.fn();
    const { container } = render(
      <SignButton
        patleapSigningAvailable={false}
        gateResult={{ allowed: true, blockers: [] }}
        onCreateSignatureProposal={onCreateSignatureProposal}
      />
    );

    // Calibration: a button rendered without a connected PatLeap F56 tool must fail.
    expect(container.firstChild).toBeNull();
    expect(screen.queryByRole('button', { name: /Sign in PatLeap/i })).toBeNull();
  });

  it('disables signing when a staged change blocks the gate and jumps to the exact first blocker', async () => {
    const onCreateSignatureProposal = vi.fn();
    const onJumpToBlocker = vi.fn();
    const user = userEvent.setup();

    render(
      <SignButton
        patleapSigningAvailable
        gateResult={{ allowed: false, blockers: SAMPLE_BLOCKERS }}
        onCreateSignatureProposal={onCreateSignatureProposal}
        onJumpToBlocker={onJumpToBlocker}
      />
    );

    const signButton = screen.getByRole('button', { name: /Sign in PatLeap/i });
    expect(signButton).toBeDisabled();

    // Attempting to click the disabled button must neither open confirmation nor submit.
    await user.click(signButton);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(onCreateSignatureProposal).not.toHaveBeenCalled();

    // Clicking the calm inline blocker link jumps directly to the first blocking staged change.
    const blockerButton = screen.getByRole('button', {
      name: /2 staged changes — first in Claims\.docx/i,
    });
    await user.click(blockerButton);
    expect(onJumpToBlocker).toHaveBeenCalledTimes(1);
    expect(onJumpToBlocker).toHaveBeenCalledWith(SAMPLE_BLOCKERS[0]);

    expect(document.body.textContent ?? '').not.toMatch(GIT_WORDS);
  });

  it('requires explicit confirmation before calling onCreateSignatureProposal once', async () => {
    const onCreateSignatureProposal = vi.fn().mockResolvedValue(undefined);
    const user = userEvent.setup();

    render(
      <SignButton
        patleapSigningAvailable
        gateResult={{ allowed: true, blockers: [] }}
        documentLabel="Claims_clean.pdf"
        onCreateSignatureProposal={onCreateSignatureProposal}
      />
    );

    const signButton = screen.getByRole('button', { name: /Sign in PatLeap/i });
    expect(signButton).toBeEnabled();

    // Step 1: clicking "Sign in PatLeap" opens the confirmation step and does NOT submit yet.
    await user.click(signButton);
    expect(onCreateSignatureProposal).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog', { name: /Confirm signature request proposal/i });
    expect(dialog).toHaveTextContent(
      'This sends a signature request proposal to PatLeap. Nothing is signed inside PatBeam.'
    );
    expect(dialog).toHaveTextContent('Document: Claims_clean.pdf');
    expect(dialog.textContent ?? '').not.toMatch(GIT_WORDS);

    // Step 2: cancelling dismisses without submitting.
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(onCreateSignatureProposal).not.toHaveBeenCalled();

    // Step 3: re-open and explicitly confirm -> calls handler exactly once.
    await user.click(signButton);
    await user.click(screen.getByRole('button', { name: 'Send proposal to PatLeap' }));

    await waitFor(() => {
      expect(onCreateSignatureProposal).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('closes an open confirmation immediately if a staged change appears before confirmation', async () => {
    const onCreateSignatureProposal = vi.fn();
    const user = userEvent.setup();

    const { rerender } = render(
      <SignButton
        patleapSigningAvailable
        gateResult={{ allowed: true, blockers: [] }}
        onCreateSignatureProposal={onCreateSignatureProposal}
      />
    );

    await user.click(screen.getByRole('button', { name: /Sign in PatLeap/i }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();

    rerender(
      <SignButton
        patleapSigningAvailable
        gateResult={{ allowed: false, blockers: [SAMPLE_BLOCKERS[0]] }}
        onCreateSignatureProposal={onCreateSignatureProposal}
      />
    );

    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByRole('button', { name: /Sign in PatLeap/i })).toBeDisabled();
    expect(onCreateSignatureProposal).not.toHaveBeenCalled();
  });

  it('surfaces a plain-language alert if creating the signature proposal fails', async () => {
    const onCreateSignatureProposal = vi
      .fn()
      .mockRejectedValue(new Error('PatLeap connection dropped.'));
    const user = userEvent.setup();

    render(
      <SignButton
        patleapSigningAvailable
        gateResult={{ allowed: true, blockers: [] }}
        onCreateSignatureProposal={onCreateSignatureProposal}
      />
    );

    await user.click(screen.getByRole('button', { name: /Sign in PatLeap/i }));
    await user.click(screen.getByRole('button', { name: 'Send proposal to PatLeap' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('PatLeap connection dropped.');
    expect(onCreateSignatureProposal).toHaveBeenCalledTimes(1);
  });

  it('detects the F56 signing tool in raw and namespaced MCP tool lists', () => {
    expect(isPatLeapSigningAvailable([PATLEAP_SIGNING_TOOL_NAME])).toBe(true);
    expect(isPatLeapSigningAvailable(['patleap__create_signature_request'])).toBe(true);
    expect(isPatLeapSigningAvailable(['patleap:create_signature_request'])).toBe(true);
    expect(isPatLeapSigningAvailable(['patleap__list_matters', 'read_annotation'])).toBe(false);
    expect(isPatLeapSigningAvailable([])).toBe(false);
  });
});
