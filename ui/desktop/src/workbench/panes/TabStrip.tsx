import { memo, useEffect, useRef, type KeyboardEvent, type ReactNode } from 'react';
import {
  AppWindow,
  ArrowLeftRight,
  ArrowRightLeft,
  Columns2,
  Ellipsis,
  FileImage,
  FileText,
  FileType,
  Globe,
  Plus,
  X,
} from 'lucide-react';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '../../components/ui/dropdown-menu';
import { cn } from '../../utils';
import type { PaneTab, PaneTabKind } from './paneReducer';
import { iconButtonClass } from './paneStyles';
import { ZoomButton } from './ZoomButton';

export interface TabStripProps {
  tabs: readonly PaneTab[];
  activeTabId: string;
  /** False for the pane that the person does not work in: its tab in front is shown quieter. */
  isActivePane: boolean;
  onSelectTab: (tabId: string) => void;
  onCloseTab: (tabId: string) => void;
  /** Opens the tab in front in the other pane too. Absent: no button. */
  onOpenBeside?: (tabId: string) => void;
  /** Moves the tab in front to the other pane. Absent: not possible now. */
  onMoveToOtherPane?: (tabId: string) => void;
  /** Absent with one pane. */
  onSwapPanes?: () => void;
  /** The "+" button: the Files menu (⌘P). */
  onOpenFilesMenu?: () => void;
  /** In a narrow window one pane shows. This goes to the other pane. */
  otherPane?: { label: string; onShow: () => void };
  /** A place at the right of the tabs, for example for a page number. */
  trailing?: ReactNode;
  /** True when this pane fills the workspace now. */
  isZoomed?: boolean;
  /** The zoom button, at the far right. Absent: no button. */
  onToggleZoom?: () => void;
}

function TabIcon({ kind }: { kind: PaneTabKind }) {
  const className = 'size-3 flex-none';
  switch (kind) {
    case 'image':
      return <FileImage className={className} />;
    case 'docx':
      return <FileType className={className} />;
    case 'view':
      return <AppWindow className={className} />;
    case 'web':
      return <Globe className={className} />;
    default:
      return <FileText className={className} />;
  }
}

function TabStripInner({
  tabs,
  activeTabId,
  isActivePane,
  onSelectTab,
  onCloseTab,
  onOpenBeside,
  onMoveToOtherPane,
  onSwapPanes,
  onOpenFilesMenu,
  otherPane,
  trailing,
  isZoomed = false,
  onToggleZoom,
}: TabStripProps) {
  const listRef = useRef<HTMLDivElement | null>(null);

  // With many tabs the list scrolls. The tab in front always stays in view, with its name.
  useEffect(() => {
    const active = listRef.current?.querySelector('[aria-selected="true"]');
    active?.parentElement?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [activeTabId, tabs.length]);

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = tabs.findIndex((tab) => tab.id === activeTabId);
    let next = -1;
    if (event.key === 'ArrowRight') next = (index + 1) % tabs.length;
    else if (event.key === 'ArrowLeft') next = (index - 1 + tabs.length) % tabs.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = tabs.length - 1;
    else if (event.key === 'Delete' || event.key === 'Backspace') {
      event.preventDefault();
      onCloseTab(activeTabId);
      return;
    }
    if (next === -1) return;
    event.preventDefault();
    onSelectTab(tabs[next].id);
    window.requestAnimationFrame(() => {
      listRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.focus();
    });
  };

  const hasMenu = Boolean(onOpenBeside || onMoveToOtherPane || onSwapPanes);
  const isSingleTab = tabs.length === 1;

  return (
    <div className="@container flex h-10 min-w-0 flex-none items-center gap-0.5 border-b border-border-secondary bg-background-primary pl-2 pr-1.5">
      {otherPane && (
        <button
          type="button"
          className={iconButtonClass}
          onClick={otherPane.onShow}
          title={`Show the other pane: ${otherPane.label}`}
          aria-label={`Show the other pane: ${otherPane.label}`}
        >
          <ArrowRightLeft className="size-3.5" />
        </button>
      )}

      <div
        ref={listRef}
        role="tablist"
        aria-label="Open documents"
        onKeyDown={handleKeyDown}
        className="pb-no-scrollbar flex min-w-0 flex-initial gap-0.5 overflow-x-auto"
      >
        {tabs.map((tab) => {
          const isActive = tab.id === activeTabId;
          return (
            <div
              key={tab.id}
              // Cap long filenames so every open tab stays readable and right-side controls stay clear.
              className={cn(
                'group relative flex h-7 items-center overflow-hidden rounded-full pl-2.5 text-xs font-medium transition-colors duration-150',
                isActive
                  ? isSingleTab
                    ? 'max-w-[min(280px,70cqw)] flex-initial pr-1 text-text-primary'
                    : 'max-w-[min(200px,46cqw)] min-w-[96px] flex-initial pr-1 text-text-primary'
                  : 'max-w-[160px] min-w-[84px] flex-initial pr-2.5 text-text-secondary hover:text-text-primary',
                isActive && isActivePane && 'bg-background-tertiary',
                isActive &&
                  !isActivePane &&
                  'shadow-[inset_0_0_0_0.5px_var(--color-border-primary)]',
                'has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-ring-primary'
              )}
              onAuxClick={(event) => {
                if (event.button === 1) onCloseTab(tab.id);
              }}
            >
              <button
                type="button"
                role="tab"
                aria-selected={isActive}
                tabIndex={isActive ? 0 : -1}
                title={tab.path ?? tab.url ?? tab.title}
                onClick={() => onSelectTab(tab.id)}
                className="flex h-full min-w-0 flex-1 items-center gap-1.5 overflow-hidden rounded-full outline-none"
              >
                <span className="flex-none text-text-tertiary">
                  <TabIcon kind={tab.kind} />
                </span>
                <span className="min-w-0 truncate">{tab.title}</span>
              </button>
              <button
                type="button"
                tabIndex={-1}
                onClick={() => onCloseTab(tab.id)}
                title="Close"
                aria-label={`Close ${tab.title}`}
                className={cn(
                  'grid size-[18px] flex-none place-items-center rounded-full text-text-tertiary transition-colors duration-150 hover:bg-background-secondary hover:text-text-primary',
                  isActive
                    ? 'ml-1'
                    : 'absolute right-1 top-1/2 -translate-y-1/2 bg-background-primary opacity-0 group-hover:opacity-100'
                )}
              >
                <X className="size-2.5" strokeWidth={2.5} />
              </button>
            </div>
          );
        })}
      </div>

      {onOpenFilesMenu && (
        <button
          type="button"
          className={iconButtonClass}
          onClick={onOpenFilesMenu}
          title="Open a file (⌘P)"
          aria-label="Open a file"
        >
          <Plus className="size-3.5" />
        </button>
      )}

      <div className="min-w-0 flex-1" />
      {trailing}

      {onOpenBeside && (
        <button
          type="button"
          className={iconButtonClass}
          onClick={() => onOpenBeside(activeTabId)}
          title="Open beside"
          aria-label="Open this document beside"
        >
          <Columns2 className="size-3.5" />
        </button>
      )}

      {hasMenu && (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              className={iconButtonClass}
              title="More"
              aria-label="More for this document"
            >
              <Ellipsis className="size-3.5" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-52">
            {onOpenBeside && (
              <DropdownMenuItem onSelect={() => onOpenBeside(activeTabId)}>
                <Columns2 className="size-3.5" />
                Open beside
              </DropdownMenuItem>
            )}
            {onMoveToOtherPane && (
              <DropdownMenuItem onSelect={() => onMoveToOtherPane(activeTabId)}>
                <ArrowRightLeft className="size-3.5" />
                Move to other pane
              </DropdownMenuItem>
            )}
            {onSwapPanes && (
              <DropdownMenuItem onSelect={onSwapPanes}>
                <ArrowLeftRight className="size-3.5" />
                Swap panes
              </DropdownMenuItem>
            )}
            <DropdownMenuSeparator />
            <DropdownMenuItem onSelect={() => onCloseTab(activeTabId)}>
              <X className="size-3.5" />
              Close
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      )}

      {onToggleZoom && <ZoomButton zoomed={isZoomed} onToggle={onToggleZoom} />}
    </div>
  );
}

export const TabStrip = memo(TabStripInner);
