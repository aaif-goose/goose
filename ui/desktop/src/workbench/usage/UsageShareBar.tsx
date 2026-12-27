import React from 'react';
import { formatPercent } from '../../usage/format';
import { Tooltip, TooltipContent, TooltipTrigger } from '../../components/ui/Tooltip';

export interface ShareSegment {
  label: string;
  value: number;
  color: string;
}

export const UsageShareBar: React.FC<{
  label: string;
  segments: readonly ShareSegment[];
  format: (value: number) => string;
  aside?: React.ReactNode;
}> = ({ label, segments, format, aside }) => {
  const visible = segments.filter((segment) => segment.value > 0);
  const total = visible.reduce((sum, segment) => sum + segment.value, 0);
  if (total <= 0) return null;

  return (
    <div className="flex min-w-0 flex-col gap-2.5">
      <div className="flex items-baseline justify-between gap-3">
        <h3 className="text-sm font-medium text-text-primary">{label}</h3>
        {aside}
      </div>

      <div aria-hidden="true" className="flex h-2 gap-0.5">
        {visible.map((segment) => (
          <Tooltip key={segment.label}>
            <TooltipTrigger asChild>
              <div
                className="h-full min-w-1 rounded-[2px] first:rounded-l-full last:rounded-r-full"
                style={{
                  flex: `${(segment.value / total) * 100} 1 0`,
                  backgroundColor: segment.color,
                }}
              />
            </TooltipTrigger>
            <TooltipContent side="top">
              {segment.label} · {format(segment.value)} · {formatPercent(segment.value / total)}
            </TooltipContent>
          </Tooltip>
        ))}
      </div>

      <ul aria-label={label} className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
        {visible.map((segment) => (
          <li key={segment.label} className="flex items-center gap-1.5">
            <span
              aria-hidden="true"
              className="h-2 w-2 rounded-[2px]"
              style={{ backgroundColor: segment.color }}
            />
            <span className="text-text-tertiary">{segment.label}</span>
            <span className="tabular-nums text-text-primary">{format(segment.value)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
};
