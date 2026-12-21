import React, { useCallback, useEffect, useState } from 'react';
import { IpcRendererEvent } from 'electron';
import { useLocation, useNavigate, useSearchParams } from 'react-router';
import { FolderOpen, PanelLeft, PanelRight } from 'lucide-react';
import type { WorkbenchLayout } from '@patbeam/craft';
import type { UserInput } from '../types/message';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';
import { AppEvents } from '../constants/events';
import { cn } from '../utils';
import { useWorkbenchMatter } from './state/useWorkbenchMatter';
import { MatterJobSelector } from './top-bar/MatterJobSelector';
import { ConfirmMatterDialog } from './top-bar/ConfirmMatterDialog';
import { WorkbenchRail } from './rail/WorkbenchRail';
import { AgentPanel, type ActiveWorkbenchSession } from './agent/AgentPanel';
import { EmptyDocumentArea } from './EmptyDocumentArea';

export interface WorkbenchShellProps {
  activeSessions: ActiveWorkbenchSession[];
  setActiveSessions?: (sessions: ActiveWorkbenchSession[]) => void;
  liveVoice: LiveVoiceController;
}

const LAYOUT_OPTIONS: Array<{ id: WorkbenchLayout; label: string; hideOnNarrow?: boolean }> = [
  { id: 'agent', label: 'Agent' },
  { id: 'both', label: 'Both', hideOnNarrow: true },
  { id: 'documents', label: 'Documents' },
];

/**
 * The calm craft PatBeam Workbench shell (M1-T1).
 *
 * Frame:
 * - 44px top bar (`Matter › Job`, layout segmented toggle `Agent / Both / Documents`)
 * - 44px left rail (Agent, Matters, Theme, Patent Data Keys, Settings)
 * - Main workspace: Agent panel (home or side panel) + Document panes area
 */
export const WorkbenchShell: React.FC<WorkbenchShellProps> = ({ activeSessions, liveVoice }) => {
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const workbench = useWorkbenchMatter();

  const isMac = (window?.electron?.platform || 'darwin') === 'darwin';
  const [isFullScreen, setIsFullScreen] = useState(false);

  useEffect(() => {
    if (!isMac || typeof window.electron?.getIsFullScreen !== 'function') {
      return undefined;
    }
    window.electron
      .getIsFullScreen()
      .then(setIsFullScreen)
      .catch(() => {});
    const handler = (_event: IpcRendererEvent, ...args: unknown[]) => {
      setIsFullScreen(Boolean(args[0]));
    };
    return window.electron.on('fullscreen-change', handler);
  }, [isMac]);

  // Honor incoming `/pair?resumeSessionId=...` deep links when a matter/job is active
  const resumeSessionId = searchParams.get('resumeSessionId') ?? undefined;
  const routeState = (location.state as { initialMessage?: UserInput; noAutoSubmit?: boolean } | null) ?? null;

  useEffect(() => {
    if (!resumeSessionId) {
      return;
    }
    if (!activeSessions.some((s) => s.sessionId === resumeSessionId)) {
      window.dispatchEvent(
        new CustomEvent(AppEvents.ADD_ACTIVE_SESSION, {
          detail: {
            sessionId: resumeSessionId,
            initialMessage: routeState?.initialMessage,
            noAutoSubmit: routeState?.noAutoSubmit,
          },
        })
      );
    }
    if (workbench.matter && workbench.activeJob && workbench.activeJobState.activeChatId !== resumeSessionId) {
      void workbench.recordJobChat(resumeSessionId);
    }
  }, [
    resumeSessionId,
    activeSessions,
    routeState?.initialMessage,
    routeState?.noAutoSubmit,
    workbench,
  ]);

  const { arrangement, updateArrangement } = workbench;

  const setLayout = useCallback(
    (nextLayout: WorkbenchLayout) => {
      updateArrangement((prev) => ({
        ...prev,
        layout: nextLayout,
        agentHidden: nextLayout === 'documents',
      }));
    },
    [updateArrangement]
  );

  const toggleAgentHidden = useCallback(() => {
    updateArrangement((prev) => {
      const nextHidden = !prev.agentHidden;
      if (nextHidden) {
        return {
          ...prev,
          agentHidden: true,
          layout: prev.layout === 'agent' ? 'documents' : prev.layout,
        };
      }
      return {
        ...prev,
        agentHidden: false,
        layout: prev.layout === 'documents' ? 'both' : prev.layout,
      };
    });
  }, [updateArrangement]);

  const swapAgentSide = useCallback(() => {
    updateArrangement((prev) => ({
      ...prev,
      agentSide: prev.agentSide === 'left' ? 'right' : 'left',
    }));
  }, [updateArrangement]);

  const focusAgent = useCallback(() => {
    updateArrangement((prev) => ({
      ...prev,
      agentHidden: false,
      layout: prev.layout === 'documents' ? 'agent' : prev.layout,
    }));
  }, [updateArrangement]);

  // Keyboard shortcut: ⌘\ (macOS) or Ctrl+\ (Windows/Linux) toggles agent panel visibility
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      const modifier = isMac ? event.metaKey : event.ctrlKey;
      if (modifier && !event.shiftKey && !event.altKey && event.key === '\\') {
        event.preventDefault();
        toggleAgentHidden();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isMac, toggleAgentHidden]);

  const handleOpenSettings = useCallback(
    (section?: string) => {
      if (section) {
        navigate(`/settings?section=${encodeURIComponent(section)}`);
      } else {
        navigate('/settings');
      }
    },
    [navigate]
  );

  const isAgentVisible = !arrangement.agentHidden && arrangement.layout !== 'documents';
  const showDocumentsArea = arrangement.layout === 'both' || arrangement.layout === 'documents' || arrangement.agentHidden;
  const isSidePanel = arrangement.layout === 'both' && !arrangement.agentHidden;

  const topBarLeftPadding = isMac && !isFullScreen ? 'pl-[78px]' : 'pl-3';

  return (
    <div
      className="flex h-full w-full min-w-0 flex-col overflow-x-hidden bg-background-primary text-text-primary"
      data-testid="workbench-shell"
    >
      {/* 44px Top bar */}
      <header
        className={cn(
          'relative z-[60] flex h-[44px] w-full flex-none items-center gap-2 border-b border-border-secondary bg-background-primary pr-3 min-w-0',
          topBarLeftPadding
        )}
        style={{ WebkitAppRegion: 'drag' } as React.CSSProperties}
      >
        <MatterJobSelector
          matter={workbench.matter}
          folderPath={workbench.folderPath}
          jobs={workbench.jobs}
          activeJob={workbench.activeJob}
          jobStates={workbench.jobStates}
          recentMatters={workbench.recentMatters}
          discoveredFolders={workbench.discoveredFolders}
          onChooseFolder={() => void workbench.chooseFolderAndOpen()}
          onOpenFolderPath={(target) => void workbench.openFolderPath(target)}
          onSelectJob={(jobId) => void workbench.selectJob(jobId)}
          onCreateJob={workbench.createJob}
          onRenameJob={workbench.renameJob}
          onUpdateJobState={workbench.updateJobState}
        />

        <div className="min-w-0 flex-1" />

        {/* Layout segmented control + agent side controls */}
        {workbench.matter && workbench.activeJob && (
          <div className="no-drag flex flex-none items-center gap-1.5">
            <div
              role="group"
              aria-label="Layout"
              className="inline-flex items-center rounded-full bg-background-secondary p-0.5 border border-border-secondary"
            >
              {LAYOUT_OPTIONS.map((option) => {
                const isPressed =
                  option.id === 'documents'
                    ? arrangement.layout === 'documents' || arrangement.agentHidden
                    : arrangement.layout === option.id && !arrangement.agentHidden;

                return (
                  <button
                    key={option.id}
                    type="button"
                    aria-pressed={isPressed}
                    onClick={() => setLayout(option.id)}
                    className={cn(
                      'h-6 rounded-full px-2.5 text-xs font-medium transition-colors',
                      option.hideOnNarrow && 'hidden md:inline-flex md:items-center',
                      isPressed
                        ? 'bg-background-primary text-text-primary shadow-xs'
                        : 'text-text-tertiary hover:text-text-primary'
                    )}
                    data-testid={`layout-${option.id}`}
                  >
                    {option.label}
                  </button>
                );
              })}
            </div>

            {arrangement.layout === 'both' && !arrangement.agentHidden && (
              <button
                type="button"
                onClick={swapAgentSide}
                title={
                  arrangement.agentSide === 'left'
                    ? 'Move agent panel to right'
                    : 'Move agent panel to left'
                }
                aria-label="Swap agent panel side"
                className="hidden h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary md:inline-flex"
                data-testid="swap-agent-side-button"
              >
                {arrangement.agentSide === 'left' ? (
                  <PanelRight className="h-3.5 w-3.5" />
                ) : (
                  <PanelLeft className="h-3.5 w-3.5" />
                )}
              </button>
            )}
          </div>
        )}
      </header>

      {/* Main row: 44px left rail + workspace */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-row">
        <WorkbenchRail
          isAgentVisible={isAgentVisible}
          activeFolderPath={workbench.folderPath}
          recentMatters={workbench.recentMatters}
          discoveredFolders={workbench.discoveredFolders}
          onFocusAgent={focusAgent}
          onChooseFolder={() => void workbench.chooseFolderAndOpen()}
          onOpenFolderPath={(target) => void workbench.openFolderPath(target)}
          onOpenSettings={handleOpenSettings}
        />

        <main className="flex min-h-0 min-w-0 flex-1 flex-row overflow-hidden">
          {workbench.isLoading ? (
            <div className="flex flex-1 items-center justify-center text-xs text-text-tertiary">
              Loading matter…
            </div>
          ) : !workbench.matter || !workbench.folderPath || !workbench.activeJob ? (
            <div className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center px-6 py-10">
              <div className="w-full max-w-md text-center">
                <h1 className="text-lg font-semibold tracking-tight text-text-primary">
                  Open a matter folder
                </h1>
                <p className="mt-1.5 text-xs leading-relaxed text-text-secondary">
                  Choose any folder on your computer or shared drive. Your files stay in place.
                </p>

                <button
                  type="button"
                  onClick={() => void workbench.chooseFolderAndOpen()}
                  className="mt-5 inline-flex items-center gap-2 rounded-full bg-background-inverse px-4 py-2 text-xs font-medium text-text-inverse hover:opacity-90 transition-opacity"
                  data-testid="empty-open-folder-button"
                >
                  <FolderOpen className="h-3.5 w-3.5" />
                  <span>Open folder…</span>
                </button>

                {workbench.recentMatters.length > 0 && (
                  <div className="mt-7 text-left">
                    <div className="mb-2 text-[11px] font-medium text-text-tertiary">
                      Recent matters
                    </div>
                    <div className="space-y-1">
                      {workbench.recentMatters.slice(0, 6).map((entry) => (
                        <button
                          key={entry.folderPath}
                          type="button"
                          onClick={() => void workbench.openFolderPath(entry.folderPath)}
                          className="flex w-full items-center gap-2.5 rounded-lg border border-border-secondary bg-background-primary px-3 py-2 text-left transition-colors hover:bg-background-secondary"
                        >
                          <FolderOpen className="h-3.5 w-3.5 flex-none text-text-tertiary" />
                          <span className="min-w-0 flex-1">
                            <span className="block truncate text-[13px] font-medium text-text-primary">
                              {entry.name}
                            </span>
                            <span className="block truncate text-[11px] text-text-tertiary">
                              {entry.folderPath}
                            </span>
                          </span>
                        </button>
                      ))}
                    </div>
                  </div>
                )}

                {workbench.error && (
                  <p className="mt-4 text-xs text-text-danger" role="alert">
                    {workbench.error}
                  </p>
                )}
              </div>
            </div>
          ) : (
            <>
              {isAgentVisible && (
                <AgentPanel
                  matter={workbench.matter}
                  matterFolder={workbench.folderPath}
                  job={workbench.activeJob}
                  jobState={workbench.activeJobState}
                  isSidePanel={isSidePanel}
                  agentSide={arrangement.agentSide}
                  activeSessions={activeSessions}
                  liveVoice={liveVoice}
                  onRecordJobChat={workbench.recordJobChat}
                  onSelectJobChat={workbench.selectJobChat}
                  onRenameJob={workbench.renameJob}
                  onSwapSide={swapAgentSide}
                  onHidePanel={toggleAgentHidden}
                />
              )}

              {showDocumentsArea && (
                <div
                  className={cn(
                    'min-h-0 min-w-0 flex-1 flex-col',
                    isSidePanel ? 'hidden md:flex' : 'flex'
                  )}
                >
                  <EmptyDocumentArea
                    job={workbench.activeJob}
                    agentHidden={arrangement.agentHidden || arrangement.layout === 'documents'}
                    onShowAgent={focusAgent}
                  />
                </div>
              )}
            </>
          )}
        </main>
      </div>

      <ConfirmMatterDialog
        pending={workbench.pendingFolder}
        onConfirm={workbench.confirmInitMatter}
        onCancel={workbench.cancelInitMatter}
      />
    </div>
  );
};
