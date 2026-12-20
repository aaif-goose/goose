import { Maximize2, Minimize2 } from 'lucide-react';
import { cn } from '../../utils';
import { iconButtonClass } from './paneStyles';
import { zoomShortcutLabel } from './paneZoom';

export interface ZoomButtonProps {
  /** True when this surface fills the workspace now. */
  zoomed: boolean;
  onToggle: () => void;
  className?: string;
}

/** The zoom control of the Agent panel and of each document pane. One click goes back. */
export function ZoomButton({ zoomed, onToggle, className }: ZoomButtonProps) {
  const label = zoomed ? 'Restore layout' : 'Zoom pane';
  const Icon = zoomed ? Minimize2 : Maximize2;
  return (
    <button
      type="button"
      onClick={onToggle}
      aria-pressed={zoomed}
      aria-label={label}
      title={`${label} (${zoomShortcutLabel()})`}
      className={cn(
        iconButtonClass,
        zoomed && 'bg-background-tertiary text-text-primary',
        className
      )}
    >
      <Icon className="size-3.5" />
    </button>
  );
}
