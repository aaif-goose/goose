import { memo, useEffect, useId, useRef, useState } from 'react';
import { FileSignature } from 'lucide-react';
import { cn } from '../../utils';

/**
 * The F56 PatLeap MCP tool name that advertises signature-request proposals.
 * PatBeam never performs local or visual certificate signing.
 */
export const PATLEAP_SIGNING_TOOL_NAME = 'create_signature_request';

/**
 * Checks whether an active PatLeap MCP tool list advertises the F56 signing tool.
 */
export function isPatLeapSigningAvailable(toolNames: readonly string[]): boolean {
  return toolNames.some((toolName) => {
    const normalized = toolName.trim().toLowerCase();
    return (
      normalized === PATLEAP_SIGNING_TOOL_NAME ||
      normalized.endsWith(`__${PATLEAP_SIGNING_TOOL_NAME}`) ||
      normalized.endsWith(`:${PATLEAP_SIGNING_TOOL_NAME}`) ||
      normalized.endsWith(`/${PATLEAP_SIGNING_TOOL_NAME}`)
    );
  });
}

/**
 * Structural match for `FilingGateBlocker` from `@patbeam/craft`.
 */
export interface SigningGateBlocker {
  path: string;
  changeId: string;
  paraId?: string;
  author: string;
  text: string;
  kind?: 'ins' | 'del' | 'other';
  element?: string;
  date?: string;
}

/**
 * Structural match for `FilingGateResult` from `@patbeam/craft`.
 */
export type SigningGateState =
  | { allowed: true; blockers: readonly SigningGateBlocker[] }
  | { allowed: false; blockers: readonly SigningGateBlocker[] };

export interface SignButtonProps {
  /**
   * True only when PatBeam is connected to a PatLeap MCP server that advertises
   * the F56 signing command (`create_signature_request`). When false, nothing renders.
   */
  patleapSigningAvailable: boolean;
  /** Result of the byte-level staged-change gate across the documents of the act. */
  gateResult: SigningGateState;
  /** Called only after explicit attorney confirmation inside the popover. */
  onCreateSignatureProposal: () => void | Promise<void>;
  /** Called when the attorney clicks the inline link for the first blocking staged change. */
  onJumpToBlocker?: (blocker: SigningGateBlocker) => void;
  /** Optional document name shown in the confirmation popover. */
  documentLabel?: string;
  /** Optional external disable flag (e.g. while the gate is being checked). */
  disabled?: boolean;
  className?: string;
}

const triggerPillClass =
  'inline-flex h-7 flex-none items-center gap-1.5 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2.5 text-xs font-medium text-text-primary transition-colors duration-150 hover:bg-background-tertiary disabled:pointer-events-none disabled:opacity-45 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const primaryPillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full bg-background-inverse px-2.5 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const secondaryPillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2.5 text-xs font-medium text-text-secondary transition-colors duration-150 hover:text-text-primary disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

function fileBasename(filePath: string): string {
  const parts = filePath.split(/[\\/]/);
  return parts[parts.length - 1] || filePath;
}

function formatErrorMessage(reason: unknown): string {
  if (reason instanceof Error && reason.message.trim()) {
    return reason.message.trim();
  }
  return 'Could not send the signature request proposal to PatLeap.';
}

function SignButtonInner({
  patleapSigningAvailable,
  gateResult,
  onCreateSignatureProposal,
  onJumpToBlocker,
  documentLabel,
  disabled = false,
  className,
}: SignButtonProps) {
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const descriptionId = useId();

  // Enforce the gate invariant defensively: any blocker blocks signing.
  const gateAllowed = gateResult.allowed && gateResult.blockers.length === 0;
  const firstBlocker = gateResult.blockers[0];
  const isDisabled = disabled || !gateAllowed || submitting;

  // Immediately close any open confirmation if the gate becomes blocked or PatLeap disconnects.
  useEffect(() => {
    if (!patleapSigningAvailable || !gateAllowed) {
      setConfirmOpen(false);
    }
  }, [patleapSigningAvailable, gateAllowed]);

  useEffect(() => {
    if (!confirmOpen) return;

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !submitting) {
        setConfirmOpen(false);
      }
    };

    const handlePointerDown = (event: MouseEvent) => {
      if (
        !submitting &&
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setConfirmOpen(false);
      }
    };

    document.addEventListener('keydown', handleKeyDown);
    document.addEventListener('mousedown', handlePointerDown);
    return () => {
      document.removeEventListener('keydown', handleKeyDown);
      document.removeEventListener('mousedown', handlePointerDown);
    };
  }, [confirmOpen, submitting]);

  // ADR 0002 Ticket 8: Never shown alone when PatLeap F56 signing is unavailable.
  if (!patleapSigningAvailable) {
    return null;
  }

  const handleOpenConfirm = () => {
    if (isDisabled) return;
    setError(null);
    setConfirmOpen((open) => !open);
  };

  const handleConfirm = async () => {
    if (!gateAllowed || disabled || submitting) return;
    setSubmitting(true);
    setError(null);
    try {
      await onCreateSignatureProposal();
      setConfirmOpen(false);
    } catch (reason) {
      setError(formatErrorMessage(reason));
    } finally {
      setSubmitting(false);
    }
  };

  const blockerCount = gateResult.blockers.length;
  const blockerLabel = firstBlocker
    ? blockerCount === 1
      ? `1 staged change in ${fileBasename(firstBlocker.path)}`
      : `${blockerCount} staged changes — first in ${fileBasename(firstBlocker.path)}`
    : 'Resolve staged changes first';

  return (
    <div ref={containerRef} className={cn('relative inline-flex items-center gap-2', className)}>
      <button
        type="button"
        className={triggerPillClass}
        disabled={isDisabled}
        aria-haspopup="dialog"
        aria-expanded={confirmOpen}
        aria-describedby={!gateAllowed ? descriptionId : undefined}
        onClick={handleOpenConfirm}
      >
        <FileSignature className="size-3.5 text-text-secondary" aria-hidden="true" />
        <span>Sign in PatLeap</span>
      </button>

      {!gateAllowed && (
        <span id={descriptionId} className="inline-flex items-center text-xs text-text-tertiary">
          {firstBlocker ? (
            <button
              type="button"
              className="underline decoration-border-primary underline-offset-2 transition-colors hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
              onClick={() => onJumpToBlocker?.(firstBlocker)}
            >
              {blockerLabel}
            </button>
          ) : (
            <span>{blockerLabel}</span>
          )}
        </span>
      )}

      {confirmOpen && gateAllowed && (
        <div
          role="dialog"
          aria-label="Confirm signature request proposal"
          className="absolute right-0 top-full z-40 mt-1.5 w-72 rounded-xl border border-border-secondary bg-background-primary p-3 text-xs text-text-secondary shadow-lg"
        >
          <p className="leading-[18px] text-text-primary">
            This sends a signature request proposal to PatLeap. Nothing is signed inside PatBeam.
          </p>
          {documentLabel && (
            <p className="mt-1.5 truncate text-[11px] text-text-tertiary" title={documentLabel}>
              Document: {documentLabel}
            </p>
          )}
          {error && (
            <p role="alert" className="mt-2 rounded-md bg-background-secondary px-2 py-1.5 text-text-danger">
              {error}
            </p>
          )}
          <div className="mt-3 flex items-center justify-end gap-1.5">
            <button
              type="button"
              className={secondaryPillClass}
              disabled={submitting}
              onClick={() => setConfirmOpen(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              className={primaryPillClass}
              disabled={submitting || !gateAllowed}
              onClick={() => void handleConfirm()}
            >
              {submitting ? 'Sending…' : 'Send proposal to PatLeap'}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * Optional PatLeap F56 signing hook (ADR 0002 Ticket 8).
 * Shown only when connected to a PatLeap MCP server offering `create_signature_request`,
 * disabled while any file holds an agent-staged change, and requires explicit confirmation
 * before sending a signature request proposal to PatLeap.
 */
export const SignButton = memo(SignButtonInner);
