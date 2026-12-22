import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from 'react';
import * as Dialog from '@radix-ui/react-dialog';
import {
  AppWindow,
  Columns2,
  File,
  FileImage,
  FilePlus2,
  FileText,
  FileType,
  Globe,
  Minus,
  Plus,
  Search,
  Stamp,
} from 'lucide-react';
import { cn } from '../../utils';
import { smallIconButtonClass } from '../panes/paneStyles';
import { type FilesMenuFile, type FilesScope, filterFiles } from './filterFiles';

export interface FilesMenuView {
  /** Resource URI (e.g. `ui://apps/claim-chart`). */
  uri: string;
  /** Human-readable title shown in the Views section. */
  name: string;
  /** Optional description or extension label. */
  detail?: string;
}

export interface FilesMenuProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Every file of the matter. `inJob` marks the files that the job in front points to. */
  files: readonly FilesMenuFile[];
  /** Optional saved Agent Views / Goose Apps to display in a dedicated Views section. */
  views?: readonly FilesMenuView[];
  /** Opens the file in the active pane. The menu then closes. */
  onOpen: (file: FilesMenuFile) => void;
  /** Opens the file in the other pane. The menu then closes. */
  onOpenBeside: (file: FilesMenuFile) => void;
  /** Opens an Agent View in a tab (or beside). The menu then closes. */
  onOpenView?: (view: FilesMenuView, options?: { beside?: boolean }) => void;
  /** Adds a pointer from the job to the file. The file is not copied. The menu stays open. */
  onAddToJob: (file: FilesMenuFile) => void;
  /** Removes the pointer of the job. The file stays in the matter. The menu stays open. */
  onRemoveFromJob: (file: FilesMenuFile) => void;
  /** The file that is marked as the application as filed. */
  filedPath?: string;
  /** Marks a PDF or a Word file as filed, or takes the mark away (null). The menu stays open. */
  onMarkAsFiled?: (path: string | null) => void;
  /**
   * Copies files from the computer into the matter folder and points this job to them.
   * The menu stays open, so the new files show in the list at once.
   */
  onAddFiles?: () => void;
  /** `true` while an import runs: the "Add files" buttons wait. */
  addingFiles?: boolean;
}

function FileIcon({ kind }: { kind: FilesMenuFile['kind'] }) {
  const className = 'mt-0.5 size-3.5 flex-none text-text-tertiary';
  switch (kind) {
    case 'pdf':
    case 'markdown':
      return <FileText className={className} />;
    case 'docx':
      return <FileType className={className} />;
    case 'image':
      return <FileImage className={className} />;
    case 'view':
      return <AppWindow className={className} />;
    case 'web':
      return <Globe className={className} />;
    default:
      return <File className={className} />;
  }
}

const SCOPES: Array<{ id: FilesScope; label: string }> = [
  { id: 'job', label: 'This job' },
  { id: 'matter', label: 'Matter' },
];

/**
 * The quick file menu (⌘P): the files of this job, or of the full matter.
 * Type to search, ↑ and ↓ to choose, ↵ to open, ⌥↵ to open beside.
 */
export function FilesMenu({
  open,
  onOpenChange,
  files,
  views = [],
  onOpen,
  onOpenBeside,
  onOpenView,
  onAddToJob,
  onRemoveFromJob,
  filedPath,
  onMarkAsFiled,
  onAddFiles,
  addingFiles = false,
}: FilesMenuProps) {
  const [scope, setScope] = useState<FilesScope>('job');
  const [query, setQuery] = useState('');
  const [cursor, setCursor] = useState(0);
  const listRef = useRef<HTMLDivElement | null>(null);

  const hasJobFiles = useMemo(() => files.some((file) => file.inJob), [files]);

  // Each opening starts clean. A job with no file yet starts on the matter, so the list is never empty.
  useEffect(() => {
    if (!open) return;
    setQuery('');
    setCursor(0);
    setScope(hasJobFiles ? 'job' : 'matter');
    // Only when the menu opens: a file added to the job while it is open must not change the scope.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const shown = useMemo(() => filterFiles(files, scope, query), [files, scope, query]);
  const shownViews = useMemo(() => {
    if (!onOpenView || views.length === 0) return [];
    const words = query
      .normalize('NFD')
      .replace(/[\u0300-\u036f]/g, '')
      .toLowerCase()
      .split(/\s+/)
      .filter(Boolean);
    if (words.length === 0) return [...views];
    return views.filter((view) => {
      const haystack = `${view.name} ${view.detail ?? ''} ${view.uri}`
        .normalize('NFD')
        .replace(/[\u0300-\u036f]/g, '')
        .toLowerCase();
      return words.every((word) => haystack.includes(word));
    });
  }, [views, query, onOpenView]);

  const inOtherScope = useMemo(() => {
    if (scope !== 'job') return 0;
    const shownPaths = new Set(shown.map((file) => file.path));
    return filterFiles(files, 'matter', query).filter((file) => !shownPaths.has(file.path)).length;
  }, [files, scope, query, shown]);

  const totalShown = shown.length + shownViews.length;
  const activeIndex = Math.min(cursor, Math.max(0, totalShown - 1));

  useEffect(() => {
    listRef.current?.querySelector('[data-active="true"]')?.scrollIntoView?.({ block: 'nearest' });
  }, [activeIndex, shown, shownViews]);

  const openFile = (file: FilesMenuFile, beside: boolean) => {
    if (beside) onOpenBeside(file);
    else onOpen(file);
    onOpenChange(false);
  };

  const openView = (view: FilesMenuView, beside: boolean) => {
    onOpenView?.(view, { beside });
    onOpenChange(false);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      setCursor(totalShown === 0 ? 0 : (activeIndex + 1) % totalShown);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      setCursor(totalShown === 0 ? 0 : (activeIndex - 1 + totalShown) % totalShown);
    } else if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
      // ↵ on a button (a scope, an action of a row) is the act of that button.
      if ((event.target as HTMLElement).closest('button')) return;
      const beside = event.altKey || event.metaKey || event.ctrlKey;
      if (activeIndex < shown.length) {
        const file = shown[activeIndex];
        if (!file) return;
        event.preventDefault();
        openFile(file, beside);
      } else {
        const view = shownViews[activeIndex - shown.length];
        if (!view) return;
        event.preventDefault();
        openView(view, beside);
      }
    }
  };

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-[80] bg-black/20 dark:bg-black/40" />
        <Dialog.Content
          aria-describedby={undefined}
          onKeyDown={handleKeyDown}
          className="no-drag fixed left-1/2 top-[12vh] z-[81] flex max-h-[min(560px,76vh)] w-[560px] max-w-[calc(100vw-16px)] -translate-x-1/2 flex-col overflow-hidden rounded-xl border-[0.5px] border-border-primary bg-background-primary text-[13px] text-text-primary shadow-default outline-none"
        >
          <Dialog.Title className="sr-only">Files</Dialog.Title>

          <div className="flex flex-none items-center gap-2 border-b border-border-secondary px-3.5 py-2.5">
            <Search className="size-3.5 flex-none text-text-tertiary" />
            <input
              autoFocus
              type="text"
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setCursor(0);
              }}
              placeholder={
                scope === 'job' ? 'Search the files of this job' : 'Search the files of the matter'
              }
              aria-label="Search files"
              autoComplete="off"
              spellCheck={false}
              className="h-6 min-w-0 flex-1 bg-transparent text-[13px] text-text-primary outline-none placeholder:text-text-tertiary"
            />
            <div
              role="group"
              aria-label="Which files"
              className="inline-flex flex-none items-center rounded-full border border-border-secondary bg-background-secondary p-0.5"
            >
              {SCOPES.map((option) => (
                <button
                  key={option.id}
                  type="button"
                  aria-pressed={scope === option.id}
                  onClick={() => {
                    setScope(option.id);
                    setCursor(0);
                  }}
                  className={cn(
                    'h-6 rounded-full px-2.5 text-xs font-medium transition-colors duration-150',
                    scope === option.id
                      ? 'bg-background-primary text-text-primary shadow-sm'
                      : 'text-text-tertiary hover:text-text-primary'
                  )}
                >
                  {option.label}
                </button>
              ))}
            </div>
          </div>

          <div
            ref={listRef}
            role="listbox"
            aria-label="Files"
            className="min-h-0 flex-1 overflow-y-auto p-1"
          >
            {shown.map((file, index) => {
              const isActive = index === activeIndex;
              const isFiled = file.path === filedPath;
              const filedAction = isFiled ? 'Remove the mark “as filed”' : 'Mark as filed';
              return (
                <div
                  key={file.path}
                  role="option"
                  aria-selected={isActive}
                  data-active={isActive}
                  onClick={(event) => openFile(file, event.altKey)}
                  onPointerMove={() => {
                    if (!isActive) setCursor(index);
                  }}
                  className={cn(
                    'group flex cursor-default items-start gap-2.5 rounded-md px-2.5 py-1.5',
                    isActive && 'bg-background-secondary'
                  )}
                >
                  <FileIcon kind={file.kind} />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate font-medium">{file.name}</span>
                    {file.detail && (
                      <span className="block truncate text-xs text-text-secondary">
                        {file.detail}
                      </span>
                    )}
                  </span>
                  {isFiled && (
                    <span className="mt-0.5 flex-none rounded-full border border-border-secondary px-1.5 text-[11px] leading-4 text-text-secondary">
                      As filed
                    </span>
                  )}
                  <span
                    className={cn(
                      'flex flex-none items-center gap-0.5 transition-opacity duration-150',
                      isActive ? 'opacity-100' : 'opacity-0 group-hover:opacity-100'
                    )}
                  >
                    {onMarkAsFiled && /\.(pdf|docx)$/i.test(file.path) && (
                      <button
                        type="button"
                        tabIndex={isActive ? 0 : -1}
                        className={smallIconButtonClass}
                        title={filedAction}
                        aria-label={`${filedAction}: ${file.name}`}
                        onClick={(event) => {
                          event.stopPropagation();
                          onMarkAsFiled(isFiled ? null : file.path);
                        }}
                      >
                        <Stamp className="size-3.5" />
                      </button>
                    )}
                    <button
                      type="button"
                      tabIndex={isActive ? 0 : -1}
                      className={smallIconButtonClass}
                      title={file.inJob ? 'Remove from this job' : 'Add to this job'}
                      aria-label={`${file.inJob ? 'Remove from this job' : 'Add to this job'}: ${file.name}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        if (file.inJob) onRemoveFromJob(file);
                        else onAddToJob(file);
                      }}
                    >
                      {file.inJob ? <Minus className="size-3.5" /> : <Plus className="size-3.5" />}
                    </button>
                    <button
                      type="button"
                      tabIndex={isActive ? 0 : -1}
                      className={smallIconButtonClass}
                      title="Open beside"
                      aria-label={`Open beside: ${file.name}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        openFile(file, true);
                      }}
                    >
                      <Columns2 className="size-3.5" />
                    </button>
                  </span>
                </div>
              );
            })}

            {shownViews.length > 0 && onOpenView && (
              <div className={cn(shown.length > 0 && 'mt-1.5 border-t border-border-secondary pt-1.5')}>
                <div className="px-2.5 py-1 text-[11px] font-medium text-text-tertiary">Views</div>
                {shownViews.map((view, viewIdx) => {
                  const rowIndex = shown.length + viewIdx;
                  const isActive = rowIndex === activeIndex;
                  return (
                    <div
                      key={view.uri}
                      role="option"
                      aria-selected={isActive}
                      data-active={isActive}
                      onClick={(event) => openView(view, event.altKey)}
                      onPointerMove={() => {
                        if (!isActive) setCursor(rowIndex);
                      }}
                      className={cn(
                        'group flex cursor-default items-start gap-2.5 rounded-md px-2.5 py-1.5',
                        isActive && 'bg-background-secondary'
                      )}
                    >
                      <FileIcon kind="view" />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate font-medium">{view.name}</span>
                        {view.detail && (
                          <span className="block truncate text-xs text-text-secondary">
                            {view.detail}
                          </span>
                        )}
                      </span>
                      <span
                        className={cn(
                          'flex flex-none items-center gap-0.5 transition-opacity duration-150',
                          isActive ? 'opacity-100' : 'opacity-0 group-hover:opacity-100'
                        )}
                      >
                        <button
                          type="button"
                          tabIndex={isActive ? 0 : -1}
                          className={smallIconButtonClass}
                          title="Open beside"
                          aria-label={`Open beside: ${view.name}`}
                          onClick={(event) => {
                            event.stopPropagation();
                            openView(view, true);
                          }}
                        >
                          <Columns2 className="size-3.5" />
                        </button>
                      </span>
                    </div>
                  );
                })}
              </div>
            )}

            {shown.length === 0 && shownViews.length === 0 && (
              <div className="flex flex-col items-center px-3 py-6 text-center">
                <p className="text-xs leading-relaxed text-text-secondary">
                  {query.trim()
                    ? scope === 'job'
                      ? 'No file of this job has these words.'
                      : 'No file of the matter has these words.'
                    : files.length === 0
                      ? 'This matter folder has no files yet. Add the PDFs, Word files and prior art from your computer.'
                      : scope === 'job'
                        ? 'This job has no file yet. Add one from the matter, or ask the agent to make one.'
                        : 'The matter folder has no file that shows here yet.'}
                </p>
                {onAddFiles && !query.trim() && (
                  <>
                    <button
                      type="button"
                      onClick={onAddFiles}
                      disabled={addingFiles}
                      data-testid="files-menu-empty-add-files"
                      className="mt-3 inline-flex h-7 items-center gap-1.5 rounded-full bg-background-inverse px-3 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 disabled:pointer-events-none disabled:opacity-50"
                    >
                      <FilePlus2 className="size-3.5" />
                      {addingFiles ? 'Adding files…' : 'Add files…'}
                    </button>
                    <p className="mt-2 text-[11px] text-text-tertiary">
                      Or drop files on the window.
                    </p>
                  </>
                )}
              </div>
            )}

            {inOtherScope > 0 && (
              <button
                type="button"
                onClick={() => {
                  setScope('matter');
                  setCursor(0);
                }}
                className="mx-auto mb-1 mt-0.5 flex h-7 items-center rounded-full px-3 text-xs font-medium text-text-secondary transition-colors duration-150 hover:bg-background-secondary hover:text-text-primary"
              >
                {inOtherScope === 1
                  ? '1 more file in the matter'
                  : `${inOtherScope} more files in the matter`}
              </button>
            )}
          </div>

          <div className="flex flex-none items-center gap-3 border-t border-border-secondary px-3.5 py-2 text-xs text-text-tertiary">
            <span className="whitespace-nowrap">
              <kbd className="font-sans">↵</kbd> Open
            </span>
            <span className="whitespace-nowrap">
              <kbd className="font-sans">⌥↵</kbd> Open beside
            </span>
            <span className="min-w-0 flex-1 truncate text-right">
              A job points to its files. It never copies one.
            </span>
            {onAddFiles && (
              <button
                type="button"
                onClick={onAddFiles}
                disabled={addingFiles}
                title="Copy files from your computer into the matter folder"
                data-testid="files-menu-add-files"
                className="-my-1 -mr-1.5 inline-flex h-7 flex-none items-center gap-1.5 rounded-full px-2.5 text-xs font-medium text-text-secondary transition-colors duration-150 hover:bg-background-secondary hover:text-text-primary disabled:pointer-events-none disabled:opacity-50"
              >
                <FilePlus2 className="size-3.5 text-text-tertiary" />
                {addingFiles ? 'Adding…' : 'Add files…'}
              </button>
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** Opens the Files menu with ⌘P (Ctrl P on Windows and Linux). Call it one time, in the shell. */
export function useFilesMenuShortcut(onToggle: () => void) {
  const onToggleRef = useRef(onToggle);
  onToggleRef.current = onToggle;

  useEffect(() => {
    const handleKeyDown = (event: globalThis.KeyboardEvent) => {
      const isShortcut =
        event.key.toLowerCase() === 'p' &&
        (event.metaKey || event.ctrlKey) &&
        !event.altKey &&
        !event.shiftKey;
      if (!isShortcut) return;
      event.preventDefault();
      onToggleRef.current();
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, []);
}
