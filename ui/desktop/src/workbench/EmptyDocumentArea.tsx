import React from 'react';
import { FileText } from 'lucide-react';
import type { Job } from '@patbeam/craft';

interface EmptyDocumentAreaProps {
  job: Job | null;
  agentHidden: boolean;
  onShowAgent: () => void;
}

/**
 * Calm placeholder surface for the document panes area (populated with 2-pane tabs,
 * PDF & DOCX viewers in M1-T2).
 */
export const EmptyDocumentArea: React.FC<EmptyDocumentAreaProps> = ({
  job,
  agentHidden,
  onShowAgent,
}) => {
  const docCount = job?.documents.length ?? 0;

  return (
    <section
      aria-label="Documents"
      className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center bg-background-secondary/50 px-6 text-center"
    >
      <div className="flex max-w-sm flex-col items-center">
        <div className="mb-3 flex h-10 w-10 items-center justify-center rounded-xl border border-border-secondary bg-background-primary text-text-tertiary">
          <FileText className="h-4 w-4" />
        </div>
        <h2 className="text-sm font-medium text-text-primary">No documents open</h2>
        <p className="mt-1 text-xs leading-relaxed text-text-secondary">
          {docCount > 0
            ? `${docCount} ${docCount === 1 ? 'document is' : 'documents are'} linked to this job. Side-by-side document panes open here.`
            : 'Documents for this job open here side by side while you work with the agent.'}
        </p>
        {agentHidden && (
          <button
            type="button"
            onClick={onShowAgent}
            className="mt-4 rounded-full border border-border-primary bg-background-primary px-3 py-1.5 text-xs font-medium text-text-primary hover:bg-background-tertiary transition-colors"
          >
            Show agent panel
          </button>
        )}
      </div>
    </section>
  );
};
