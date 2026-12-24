import { useId } from 'react';
import { formatHistoryTime } from '../history/historyFormat';
import type { VersionComparison } from './useVersionComparison';

/** Which version the amendments start from, for a Word file with no tracked changes. */
export function VersionChoice({ comparison }: { comparison: VersionComparison }) {
  const selectId = useId();
  const { versions, reload, choose, status } = comparison;
  if (!versions) return null;
  if (versions === 'unavailable') {
    return (
      <div role="alert" className="px-3 py-4 text-[13px] leading-[19px] text-text-primary">
        <p>PatBeam could not read the history of this document.</p>
        <button
          type="button"
          className="mt-1 rounded-sm underline underline-offset-2 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
          onClick={reload}
        >
          Try again
        </button>
      </div>
    );
  }
  if (versions.length === 0) {
    return (
      <p className="px-3 py-4 text-[13px] leading-[19px] text-text-primary">
        This document has no tracked changes, and PatBeam has no earlier version of it to compare
        with.
      </p>
    );
  }
  const hasOpenChanges = status === 'done' && comparison.redline.hasEarlierChanges;
  return (
    <div className="flex flex-col gap-1.5 border-b border-border-secondary px-3 py-2.5 text-xs leading-[17px] text-text-secondary">
      {status === 'not-chosen' && (
        <p className="text-[13px] leading-[19px] text-text-primary">
          This document has no tracked changes. Choose the version from before the amendments.
        </p>
      )}
      <label htmlFor={selectId} className="font-medium text-text-primary">
        Compare with
      </label>
      <select
        id={selectId}
        value={status === 'not-chosen' ? '' : comparison.version.id}
        onChange={(event) => choose(event.target.value)}
        className="h-7 w-full rounded-lg border border-border-secondary bg-background-primary px-2 text-xs text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
      >
        <option value="" disabled>
          Choose a version
        </option>
        {versions.map((version) => (
          <option key={version.id} value={version.id}>
            {formatHistoryTime(version.timestamp)} — {version.label}
          </option>
        ))}
      </select>
      {status === 'failed' && (
        <p role="alert">This version cannot be compared. Choose another version.</p>
      )}
      {hasOpenChanges && (
        <p>
          {comparison.version.kind === 'filing-pair'
            ? 'This version was filed. Its tracked changes count as accepted.'
            : 'This version has tracked changes. They count as amendments here.'}
        </p>
      )}
      {status === 'done' && comparison.redline.model.changes.length === 0 && (
        <p className="text-text-primary">The text is the same as in this version.</p>
      )}
    </div>
  );
}
