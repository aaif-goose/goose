import React, { useEffect, useRef, useState } from 'react';
import { FolderOpen } from 'lucide-react';
import type { PendingMatterFolder } from '../state/useWorkbenchMatter';

interface ConfirmMatterDialogProps {
  pending: PendingMatterFolder | null;
  onConfirm: (folderPath: string, name?: string) => Promise<void>;
  onCancel: () => void;
}

/**
 * One-question confirmation when opening a folder that has no `.patbeam/matter.json`.
 */
export const ConfirmMatterDialog: React.FC<ConfirmMatterDialogProps> = ({
  pending,
  onConfirm,
  onCancel,
}) => {
  const [name, setName] = useState('');
  const [isSubmitting, setIsSubmitting] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (pending) {
      setName(pending.suggestedName);
      setIsSubmitting(false);
      requestAnimationFrame(() => inputRef.current?.select());
    }
  }, [pending]);

  useEffect(() => {
    if (!pending) {
      return undefined;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onCancel();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [pending, onCancel]);

  if (!pending) {
    return null;
  }

  const handleSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (isSubmitting) {
      return;
    }
    setIsSubmitting(true);
    try {
      await onConfirm(pending.folderPath, name.trim() || pending.suggestedName);
    } finally {
      setIsSubmitting(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/30 p-4"
      role="dialog"
      aria-modal="true"
      aria-labelledby="confirm-matter-title"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onCancel();
        }
      }}
    >
      <form
        onSubmit={handleSubmit}
        className="w-full max-w-md rounded-xl border border-border-primary bg-background-primary p-5 shadow-lg"
      >
        <div className="flex items-start gap-3">
          <div className="flex h-9 w-9 flex-none items-center justify-center rounded-lg bg-background-secondary text-text-secondary">
            <FolderOpen className="h-4 w-4" />
          </div>
          <div className="min-w-0 flex-1">
            <h2
              id="confirm-matter-title"
              className="text-sm font-semibold text-text-primary leading-snug"
            >
              Use this folder as a matter?
            </h2>
            <p
              className="mt-1 truncate text-xs text-text-secondary"
              title={pending.folderPath}
            >
              {pending.folderPath}
            </p>
          </div>
        </div>

        <div className="mt-4">
          <label
            htmlFor="matter-name-input"
            className="block text-xs font-medium text-text-secondary"
          >
            Matter name
          </label>
          <input
            ref={inputRef}
            id="matter-name-input"
            type="text"
            value={name}
            onChange={(event) => setName(event.target.value)}
            placeholder={pending.suggestedName}
            className="mt-1.5 w-full rounded-lg border border-border-primary bg-background-secondary px-3 py-1.5 text-sm text-text-primary outline-none focus:border-border-inverse"
          />
          <p className="mt-2 text-xs text-text-tertiary">
            Stores jobs and notes inside a hidden <code>.patbeam</code> folder. Your files stay
            untouched.
          </p>
        </div>

        <div className="mt-5 flex items-center justify-end gap-2">
          <button
            type="button"
            onClick={onCancel}
            className="rounded-full px-3 py-1.5 text-xs font-medium text-text-secondary hover:bg-background-secondary hover:text-text-primary transition-colors"
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={isSubmitting}
            className="rounded-full bg-background-inverse px-3.5 py-1.5 text-xs font-medium text-text-inverse hover:opacity-90 disabled:opacity-50 transition-opacity"
          >
            {isSubmitting ? 'Opening…' : 'Use as matter'}
          </button>
        </div>
      </form>
    </div>
  );
};
