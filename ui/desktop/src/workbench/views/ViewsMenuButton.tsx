import React, { useEffect, useRef, useState } from 'react';
import { AppWindow, Columns2, LayoutGrid } from 'lucide-react';
import { cn } from '../../utils';
import { smallIconButtonClass } from '../panes/paneStyles';
import type { AgentViewDescriptor } from './agentViewExtractor';

export interface ViewsMenuButtonProps {
  views: readonly AgentViewDescriptor[];
  onOpenView: (view: AgentViewDescriptor, options?: { beside?: boolean }) => void;
}

/**
 * Subtle top-bar dropdown listing available Goose / MCP Agent Views so the attorney
 * can open any saved view directly into a workbench tab (or beside the current pane).
 */
export const ViewsMenuButton: React.FC<ViewsMenuButtonProps> = ({ views, onOpenView }) => {
  const [open, setOpen] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return undefined;

    const handlePointerDown = (event: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setOpen(false);
      }
    };

    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [open]);

  if (views.length === 0) {
    return null;
  }

  return (
    <div ref={containerRef} className="relative flex flex-none items-center">
      <button
        type="button"
        onClick={() => setOpen((prev) => !prev)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label="Views"
        title="Agent views"
        data-testid="views-menu-button"
        className={cn(
          'inline-flex h-7 items-center gap-1.5 rounded-full border border-border-secondary bg-background-primary px-2.5 text-xs font-medium text-text-secondary transition-colors hover:bg-background-secondary hover:text-text-primary',
          open && 'bg-background-secondary text-text-primary'
        )}
      >
        <LayoutGrid className="h-3.5 w-3.5 text-text-tertiary" aria-hidden="true" />
        <span>Views</span>
      </button>

      {open && (
        <div
          role="menu"
          aria-label="Agent views"
          className="absolute right-0 top-9 z-[70] w-72 max-w-[calc(100vw-24px)] rounded-xl border border-border-primary bg-background-primary p-1.5 shadow-lg"
        >
          <div className="px-2.5 py-1.5 text-[11px] font-medium text-text-tertiary">
            Agent views
          </div>
          <div className="max-h-72 overflow-y-auto space-y-0.5">
            {views.map((view) => (
              <div
                key={view.resourceUri}
                role="menuitem"
                tabIndex={0}
                onClick={(event) => {
                  setOpen(false);
                  onOpenView(view, { beside: event.altKey });
                }}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    setOpen(false);
                    onOpenView(view, { beside: event.altKey });
                  }
                }}
                className="group flex cursor-pointer items-start gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-background-secondary focus-visible:bg-background-secondary focus-visible:outline-none"
              >
                <AppWindow
                  className="mt-0.5 size-3.5 flex-none text-text-tertiary"
                  aria-hidden="true"
                />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[13px] font-medium text-text-primary">
                    {view.title}
                  </span>
                  {view.description && (
                    <span className="block truncate text-[11px] text-text-tertiary">
                      {view.description}
                    </span>
                  )}
                </span>
                <button
                  type="button"
                  title="Open beside"
                  aria-label={`Open ${view.title} beside`}
                  onClick={(event) => {
                    event.stopPropagation();
                    setOpen(false);
                    onOpenView(view, { beside: true });
                  }}
                  className={cn(
                    smallIconButtonClass,
                    'opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100'
                  )}
                >
                  <Columns2 className="size-3.5" aria-hidden="true" />
                </button>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
};
