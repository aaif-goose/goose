import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  BarChart2,
  Blocks,
  BookOpen,
  Clock,
  FolderOpen,
  Globe,
  KeyRound,
  MessageSquare,
  Moon,
  ScrollText,
  Settings,
  Sun,
  type LucideIcon,
} from 'lucide-react';
import type { RecentMatterEntry } from '@patbeam/craft';
import type { ProjectGroup } from '../../utils/projectSessions';
import { useConfig } from '../../components/ConfigContext';
import { useTheme } from '../../contexts/ThemeContext';
import { cn } from '../../utils';

/**
 * The control views that open beside the rail, inside the workbench frame.
 * Each one is a real Goose view (`ExtensionsView`, `SkillsView`, `RecipesView`, `SchedulesView`,
 * `SettingsView`).
 */
export type WorkbenchControlSection =
  | 'extensions'
  | 'skills'
  | 'recipes'
  | 'schedules'
  | 'usage'
  | 'settings';

export const WORKBENCH_CONTROL_TITLES: Record<WorkbenchControlSection, string> = {
  extensions: 'MCP & Extensions',
  skills: 'Skills',
  recipes: 'Playbooks',
  schedules: 'Scheduler',
  usage: 'Usage',
  settings: 'Settings',
};

/** The route of each control view. */
export const WORKBENCH_CONTROL_PATHS: Record<WorkbenchControlSection, string> = {
  extensions: '/extensions',
  skills: '/skills',
  recipes: '/recipes',
  schedules: '/schedules',
  usage: '/usage',
  settings: '/settings',
};

/** The control section of a route path, or `null` when the path is not a control view. */
export function workbenchControlSectionForPath(pathname: string): WorkbenchControlSection | null {
  const match = (Object.keys(WORKBENCH_CONTROL_PATHS) as WorkbenchControlSection[]).find(
    (section) => WORKBENCH_CONTROL_PATHS[section] === pathname
  );
  return match ?? null;
}

const CONTROL_ITEMS: Array<{ section: Exclude<WorkbenchControlSection, 'settings'>; icon: LucideIcon }> =
  [
    { section: 'extensions', icon: Blocks },
    { section: 'skills', icon: BookOpen },
    { section: 'recipes', icon: ScrollText },
    { section: 'schedules', icon: Clock },
    { section: 'usage', icon: BarChart2 },
  ];

const railButtonClass = 'relative flex h-7 w-7 items-center justify-center rounded-full transition-colors';
const railIdleClass = 'text-text-tertiary hover:bg-background-tertiary/70 hover:text-text-primary';
const railActiveClass = 'bg-background-tertiary text-text-primary';

interface WorkbenchRailProps {
  isAgentVisible: boolean;
  hasActiveWebTab?: boolean;
  activeFolderPath: string | null;
  recentMatters: RecentMatterEntry[];
  discoveredFolders: ProjectGroup[];
  onFocusAgent: () => void;
  onOpenWebTab: () => void;
  onChooseFolder: () => void;
  onOpenFolderPath: (folderPath: string) => void;
  onOpenSettings: (section?: string) => void;
  /** The control view in front (MCP, Skills, Playbooks, Scheduler or Settings), or `null` on the workbench. */
  activeControl?: WorkbenchControlSection | null;
  /** Opens a control view beside the rail. The workbench stays mounted behind it. */
  onOpenControl: (section: WorkbenchControlSection) => void;
}

/**
 * Compact 44px left rail matching the calm v3 craft workbench proportions.
 * Top: Agent, Matters switcher, Web / PatLeap. Middle: MCP & Extensions, Skills, Playbooks, Scheduler.
 * Bottom: Theme, Patent Data Keys, Settings. No developer routes.
 */
export const WorkbenchRail: React.FC<WorkbenchRailProps> = ({
  isAgentVisible,
  hasActiveWebTab = false,
  activeFolderPath,
  recentMatters,
  discoveredFolders,
  onFocusAgent,
  onOpenWebTab,
  onChooseFolder,
  onOpenFolderPath,
  onOpenSettings,
  activeControl = null,
  onOpenControl,
}) => {
  const { resolvedTheme, setUserThemePreference } = useTheme();
  const { extensionsList } = useConfig();
  const enabledExtensionCount = useMemo(
    () => (extensionsList ?? []).filter((extension) => extension.enabled).length,
    [extensionsList]
  );
  const [mattersOpen, setMattersOpen] = useState(false);
  const popoverRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!mattersOpen) {
      return undefined;
    }
    const handlePointerDown = (event: MouseEvent) => {
      if (popoverRef.current && !popoverRef.current.contains(event.target as Node)) {
        setMattersOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setMattersOpen(false);
      }
    };
    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [mattersOpen]);

  const toggleTheme = () => {
    setUserThemePreference(resolvedTheme === 'dark' ? 'light' : 'dark');
  };

  return (
    <nav
      ref={popoverRef}
      aria-label="Workbench"
      className="no-drag relative flex w-[44px] flex-none flex-col items-center justify-between border-r border-border-secondary bg-background-secondary py-2"
    >
      <div className="flex flex-col items-center gap-1">
        <button
          type="button"
          onClick={onFocusAgent}
          aria-pressed={isAgentVisible && !activeControl}
          aria-label="Agent"
          title="Agent"
          className={cn(
            railButtonClass,
            isAgentVisible && !activeControl ? railActiveClass : railIdleClass
          )}
        >
          <MessageSquare className="h-3.5 w-3.5" />
        </button>

        <button
          type="button"
          onClick={() => setMattersOpen((prev) => !prev)}
          aria-expanded={mattersOpen}
          aria-haspopup="menu"
          aria-label="Matters"
          title="Matters"
          className={cn(
            'flex h-7 w-7 items-center justify-center rounded-full transition-colors',
            mattersOpen
              ? 'bg-background-tertiary text-text-primary'
              : 'text-text-tertiary hover:bg-background-tertiary/70 hover:text-text-primary'
          )}
        >
          <FolderOpen className="h-3.5 w-3.5" />
        </button>

        <button
          type="button"
          onClick={onOpenWebTab}
          disabled={!activeFolderPath}
          aria-pressed={hasActiveWebTab && !activeControl}
          aria-label="Open PatLeap / Web tab"
          title="Open PatLeap / Web tab"
          data-testid="rail-open-web-button"
          className={cn(
            railButtonClass,
            'disabled:pointer-events-none disabled:opacity-40',
            hasActiveWebTab && !activeControl ? railActiveClass : railIdleClass
          )}
        >
          <Globe className="h-3.5 w-3.5" />
        </button>

        <div
          role="group"
          aria-label="Agent tools"
          className="mt-1 flex flex-col items-center gap-1 border-t border-border-secondary pt-2"
        >
          {CONTROL_ITEMS.map(({ section, icon: Icon }) => {
            const isActive = activeControl === section;
            const title = WORKBENCH_CONTROL_TITLES[section];
            const showBadge = section === 'extensions' && enabledExtensionCount > 0;
            const label = showBadge ? `${title} (${enabledExtensionCount} enabled)` : title;
            return (
              <button
                key={section}
                type="button"
                onClick={() => onOpenControl(section)}
                aria-pressed={isActive}
                aria-label={label}
                title={label}
                data-testid={`rail-${section}-button`}
                className={cn(railButtonClass, isActive ? railActiveClass : railIdleClass)}
              >
                <Icon className="h-3.5 w-3.5" />
                {showBadge && (
                  <span
                    aria-hidden="true"
                    data-testid="rail-extensions-count"
                    className="absolute -right-1 -top-0.5 flex h-3.5 min-w-3.5 items-center justify-center rounded-full border border-background-secondary bg-background-tertiary px-[3px] text-[9px] font-medium leading-none tabular-nums text-text-secondary"
                  >
                    {enabledExtensionCount > 99 ? '99+' : enabledExtensionCount}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      </div>

      <div className="flex flex-col items-center gap-1">
        <button
          type="button"
          onClick={toggleTheme}
          aria-label={resolvedTheme === 'dark' ? 'Switch to light mode' : 'Switch to dark mode'}
          title={resolvedTheme === 'dark' ? 'Light mode' : 'Dark mode'}
          className="flex h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary/70 hover:text-text-primary"
        >
          {resolvedTheme === 'dark' ? (
            <Sun className="h-3.5 w-3.5" />
          ) : (
            <Moon className="h-3.5 w-3.5" />
          )}
        </button>

        <button
          type="button"
          onClick={() => onOpenSettings('patent-data')}
          aria-label="Patent data keys"
          title="Patent data keys"
          className="flex h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary/70 hover:text-text-primary"
        >
          <KeyRound className="h-3.5 w-3.5" />
        </button>

        <button
          type="button"
          onClick={() => onOpenSettings()}
          aria-pressed={activeControl === 'settings'}
          aria-label="Settings"
          title="Settings"
          data-testid="rail-settings-button"
          className={cn(
            railButtonClass,
            activeControl === 'settings' ? railActiveClass : railIdleClass
          )}
        >
          <Settings className="h-3.5 w-3.5" />
        </button>
      </div>

      {mattersOpen && (
        <div
          role="menu"
          className="absolute left-12 top-2 z-50 w-72 max-w-[calc(100vw-60px)] rounded-xl border border-border-primary bg-background-primary p-1.5 shadow-lg"
        >
          <div className="px-2.5 py-1.5 text-[11px] font-medium text-text-tertiary">Matters</div>
          <div className="max-h-72 overflow-y-auto">
            {recentMatters.length === 0 ? (
              <div className="px-2.5 py-2 text-xs text-text-tertiary">
                Open a folder to start working on a matter.
              </div>
            ) : (
              recentMatters.map((entry) => {
                const isActive = entry.folderPath === activeFolderPath;
                return (
                  <button
                    key={entry.folderPath}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMattersOpen(false);
                      onOpenFolderPath(entry.folderPath);
                    }}
                    className={cn(
                      'flex w-full flex-col rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-background-secondary',
                      isActive && 'bg-background-secondary'
                    )}
                  >
                    <span className="truncate text-[13px] font-medium text-text-primary">
                      {entry.name}
                    </span>
                    <span className="truncate text-[11px] text-text-tertiary">
                      {entry.folderPath}
                    </span>
                  </button>
                );
              })
            )}

            {discoveredFolders.length > 0 && (
              <>
                <div className="mt-1.5 border-t border-border-secondary px-2.5 pb-1 pt-2 text-[11px] font-medium text-text-tertiary">
                  Folders with recent chats
                </div>
                {discoveredFolders.slice(0, 6).map((group) => (
                  <button
                    key={group.path}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMattersOpen(false);
                      onOpenFolderPath(group.path);
                    }}
                    className="flex w-full flex-col rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-background-secondary"
                  >
                    <span className="truncate text-[13px] font-medium text-text-primary">
                      {group.label}
                    </span>
                    <span className="truncate text-[11px] text-text-tertiary">{group.path}</span>
                  </button>
                ))}
              </>
            )}
          </div>

          <div className="mt-1 border-t border-border-secondary pt-1">
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setMattersOpen(false);
                onChooseFolder();
              }}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] font-medium text-text-primary transition-colors hover:bg-background-secondary"
            >
              <FolderOpen className="h-3.5 w-3.5 text-text-secondary" />
              <span>Open folder…</span>
            </button>
          </div>
        </div>
      )}
    </nav>
  );
};
