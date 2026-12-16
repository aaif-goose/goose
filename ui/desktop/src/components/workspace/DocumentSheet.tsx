import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  ExternalLink,
  FileCode2,
  FileImage,
  FileSpreadsheet,
  FileText,
  FolderOpen,
  LoaderCircle,
  Paperclip,
  RefreshCw,
  X,
} from 'lucide-react';
import { toast } from 'react-toastify';
import type {
  WorkspaceDocumentContent,
  WorkspaceDocumentKind,
  WorkspaceDocumentSummary,
} from '../../utils/workspaceDocuments';
import MarkdownContent from '../MarkdownContent';
import { Button } from '../ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '../ui/dropdown-menu';
import { cn } from '../../utils';

interface DocumentSheetProps {
  workingDir: string;
  files: WorkspaceDocumentSummary[];
  activePath: string | null;
  onSelectFile: (filePath: string) => void;
  onRefreshFiles: () => Promise<WorkspaceDocumentSummary[]>;
  onAttachToChat: (doc: WorkspaceDocumentSummary) => void;
  onClose: () => void;
}

function formatFileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function getKindBadge(kind: WorkspaceDocumentKind, ext: string): string {
  switch (kind) {
    case 'docx':
      return 'DOCX';
    case 'pdf':
      return 'PDF';
    case 'markdown':
      return 'MD';
    case 'html':
      return 'HTML';
    case 'image':
      return ext.replace('.', '').toUpperCase() || 'IMG';
    default:
      return ext.replace('.', '').toUpperCase() || 'TXT';
  }
}

function getExternalActionLabel(kind: WorkspaceDocumentKind): string {
  switch (kind) {
    case 'docx':
      return 'Open in Word';
    case 'pdf':
    case 'image':
      return 'Open in Preview';
    default:
      return 'Open externally';
  }
}

function DocumentKindIcon({
  kind,
  className = 'size-4',
}: {
  kind: WorkspaceDocumentKind;
  className?: string;
}) {
  switch (kind) {
    case 'image':
      return <FileImage className={className} />;
    case 'html':
      return <FileCode2 className={className} />;
    case 'docx':
      return <FileSpreadsheet className={className} />;
    default:
      return <FileText className={className} />;
  }
}

function buildDocxSrcDoc(bodyHtml: string): string {
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<style>
  :root { color-scheme: light; }
  * { box-sizing: border-box; }
  body {
    margin: 0;
    padding: 36px 40px 56px;
    background: #ffffff;
    color: #18181b;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Georgia, serif;
    font-size: 14.5px;
    line-height: 1.65;
    max-width: 780px;
    margin-left: auto;
    margin-right: auto;
  }
  h1, h2, h3, h4 {
    color: #09090b;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    letter-spacing: -0.015em;
    margin-top: 1.5em;
    margin-bottom: 0.5em;
    line-height: 1.3;
  }
  h1 { font-size: 1.55rem; border-bottom: 1px solid #e4e4e7; padding-bottom: 0.35em; margin-top: 0; }
  h2 { font-size: 1.2rem; }
  h3 { font-size: 1.02rem; }
  p { margin: 0 0 0.85em; }
  ul, ol { margin: 0 0 0.95em; padding-left: 1.5em; }
  li { margin-bottom: 0.35em; }
  table {
    width: 100%;
    border-collapse: collapse;
    margin: 1.1em 0;
    font-size: 13px;
    line-height: 1.45;
  }
  th, td {
    border: 1px solid #d4d4d8;
    padding: 7px 10px;
    text-align: left;
    vertical-align: top;
  }
  th {
    background: #f4f4f5;
    font-weight: 600;
    color: #18181b;
  }
  tr:nth-child(even) td { background: #fafafa; }
  blockquote {
    margin: 1em 0;
    padding: 0.5em 1em;
    border-left: 3px solid #a1a1aa;
    background: #fafafa;
    color: #3f3f46;
  }
  img { max-width: 100%; height: auto; }
  code {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 0.88em;
    background: #f4f4f5;
    padding: 1px 4px;
    border-radius: 3px;
  }
</style>
</head>
<body>${bodyHtml}</body>
</html>`;
}

export default function DocumentSheet({
  workingDir,
  files,
  activePath,
  onSelectFile,
  onRefreshFiles,
  onAttachToChat,
  onClose,
}: DocumentSheetProps) {
  const [content, setContent] = useState<WorkspaceDocumentContent | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pdfBlobUrl, setPdfBlobUrl] = useState<string | null>(null);
  const loadedMtimeRef = useRef<number | null>(null);

  const selectedSummary = useMemo(() => {
    if (files.length === 0) return null;
    if (activePath) {
      const found = files.find((f) => f.path === activePath);
      if (found) return found;
    }
    return files[0];
  }, [files, activePath]);

  const targetPath = selectedSummary?.path ?? activePath;

  // Close sheet on Escape
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented) {
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [onClose]);

  const loadDocument = useCallback(
    async (filePath: string, silent = false) => {
      if (!workingDir || !filePath) return;
      if (!silent) {
        setIsLoading(true);
        setError(null);
      }
      try {
        const doc = await window.electron.readWorkspaceDocument(workingDir, filePath);
        loadedMtimeRef.current = doc.mtimeMs;
        setContent(doc);
        setError(null);
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : 'Unable to preview document');
          setContent(null);
        }
      } finally {
        if (!silent) {
          setIsLoading(false);
        }
      }
    },
    [workingDir]
  );

  useEffect(() => {
    if (!targetPath) {
      setContent(null);
      setError(null);
      loadedMtimeRef.current = null;
      return;
    }
    void loadDocument(targetPath, false);
  }, [targetPath, loadDocument]);

  // Manage Blob URL for native Chromium PDF preview
  useEffect(() => {
    if (content?.kind !== 'pdf' || !content.base64) {
      setPdfBlobUrl(null);
      return;
    }

    const binary = window.atob(content.base64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    const blob = new Blob([bytes], { type: 'application/pdf' });
    const url = URL.createObjectURL(blob);
    setPdfBlobUrl(url);

    return () => {
      URL.revokeObjectURL(url);
    };
  }, [content]);

  // Poll for external edits (e.g. saving in Microsoft Word) and auto-reload preview
  useEffect(() => {
    if (!targetPath || !workingDir) return;
    const intervalId = window.setInterval(async () => {
      try {
        const latestFiles = await onRefreshFiles();
        const match = latestFiles.find((f) => f.path === targetPath);
        if (match && loadedMtimeRef.current !== null && match.mtimeMs !== loadedMtimeRef.current) {
          void loadDocument(targetPath, true);
        }
      } catch {
        // Ignore transient polling errors
      }
    }, 2500);

    return () => window.clearInterval(intervalId);
  }, [targetPath, workingDir, onRefreshFiles, loadDocument]);

  const handleOpenExternal = async () => {
    if (!targetPath) return;
    const result = await window.electron.openWorkspaceDocumentExternal(workingDir, targetPath);
    if (!result.ok) {
      toast.error(result.error ?? 'Could not open document externally');
    }
  };

  const handleReveal = async () => {
    if (!targetPath) return;
    const result = await window.electron.revealWorkspaceDocument(workingDir, targetPath);
    if (!result.ok) {
      toast.error(result.error ?? 'Could not reveal document');
    }
  };

  const handleManualRefresh = async () => {
    await onRefreshFiles();
    if (targetPath) {
      await loadDocument(targetPath, false);
    }
  };

  const docxSrcDoc = useMemo(() => {
    if (content?.kind !== 'docx') return '';
    return buildDocxSrcDoc(content.html ?? '');
  }, [content]);

  return (
    <aside
      aria-label="Document preview"
      className="flex h-full min-w-0 flex-col border-l border-border-primary bg-background-primary"
    >
      {/* Top bar */}
      <div className="flex items-center justify-between gap-2 border-b border-border-primary px-3 py-2.5 pt-11">
        <div className="flex min-w-0 items-center gap-1.5">
          {files.length > 0 ? (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  className="no-drag flex max-w-full min-w-0 items-center gap-2 rounded-md px-2 py-1 text-left text-sm font-medium text-text-primary hover:bg-background-secondary transition-colors"
                >
                  {selectedSummary && (
                    <DocumentKindIcon
                      kind={selectedSummary.kind}
                      className="size-4 flex-shrink-0 text-text-secondary"
                    />
                  )}
                  <span className="truncate">{selectedSummary?.name ?? 'Select document'}</span>
                  <ChevronDown className="size-3.5 flex-shrink-0 text-text-secondary" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="max-h-80 w-80 overflow-y-auto">
                {files.map((file) => (
                  <DropdownMenuItem
                    key={file.path}
                    onSelect={() => onSelectFile(file.path)}
                    className={cn(
                      'flex items-center justify-between gap-2',
                      file.path === targetPath && 'bg-background-secondary font-medium'
                    )}
                  >
                    <div className="flex min-w-0 items-center gap-2">
                      <DocumentKindIcon
                        kind={file.kind}
                        className="size-3.5 flex-shrink-0 text-text-secondary"
                      />
                      <div className="min-w-0">
                        <div className="truncate text-xs">{file.name}</div>
                        {file.relativePath !== file.name && (
                          <div className="truncate text-[10px] text-text-secondary">
                            {file.relativePath}
                          </div>
                        )}
                      </div>
                    </div>
                    <span className="flex-shrink-0 rounded bg-background-tertiary px-1.5 py-0.5 text-[10px] font-medium text-text-secondary">
                      {getKindBadge(file.kind, file.ext)}
                    </span>
                  </DropdownMenuItem>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
          ) : (
            <span className="px-2 text-sm font-medium text-text-secondary">Workspace Files</span>
          )}
        </div>

        <div className="flex flex-shrink-0 items-center gap-1">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 w-7 p-0 text-text-secondary hover:text-text-primary"
            onClick={() => void handleManualRefresh()}
            title="Refresh files"
            aria-label="Refresh files"
          >
            <RefreshCw className="size-3.5" />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 w-7 p-0 text-text-secondary hover:text-text-primary"
            onClick={onClose}
            title="Close preview (Esc)"
            aria-label="Close document preview"
          >
            <X className="size-4" />
          </Button>
        </div>
      </div>

      {/* Action bar for active document */}
      {selectedSummary && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border-primary/70 bg-background-secondary/40 px-3 py-1.5 text-xs">
          <div className="flex min-w-0 items-center gap-2 text-text-secondary">
            <span className="rounded bg-background-tertiary px-1.5 py-0.5 text-[10px] font-semibold tracking-wide text-text-primary">
              {getKindBadge(selectedSummary.kind, selectedSummary.ext)}
            </span>
            <span className="truncate" title={selectedSummary.relativePath}>
              {selectedSummary.relativePath}
            </span>
            <span className="flex-shrink-0 opacity-70">{formatFileSize(selectedSummary.size)}</span>
          </div>

          <div className="flex flex-shrink-0 items-center gap-1">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 gap-1.5 px-2 text-xs"
              onClick={() => onAttachToChat(selectedSummary)}
            >
              <Paperclip className="size-3.5" />
              Attach to Chat
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 gap-1.5 px-2 text-xs"
              onClick={() => void handleOpenExternal()}
            >
              <ExternalLink className="size-3.5" />
              {getExternalActionLabel(selectedSummary.kind)}
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 w-7 p-0 text-text-secondary hover:text-text-primary"
              onClick={() => void handleReveal()}
              title="Reveal in Finder"
              aria-label="Reveal in Finder"
            >
              <FolderOpen className="size-3.5" />
            </Button>
          </div>
        </div>
      )}

      {/* Document body */}
      <div className="flex-1 min-h-0 overflow-hidden bg-background-secondary/20">
        {files.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center p-8 text-center">
            <FileText className="mb-3 size-8 text-text-secondary/50" />
            <p className="text-sm font-medium text-text-primary">No documents in this folder yet</p>
            <p className="mt-1 max-w-xs text-xs text-text-secondary">
              Drop a PDF or Word file into chat, or ask PatBeam to draft a memo, claim chart, or
              office-action summary — files saved here appear automatically.
            </p>
          </div>
        ) : isLoading ? (
          <div className="flex h-full items-center justify-center gap-2 text-sm text-text-secondary">
            <LoaderCircle className="size-4 animate-spin" />
            Loading document…
          </div>
        ) : error ? (
          <div className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
            <p className="text-sm text-text-secondary max-w-sm">{error}</p>
            <Button variant="outline" size="sm" onClick={() => void handleOpenExternal()}>
              <ExternalLink className="size-3.5 mr-1.5" />
              Open externally
            </Button>
          </div>
        ) : content?.kind === 'docx' ? (
          <iframe
            title={content.name}
            sandbox=""
            srcDoc={docxSrcDoc}
            className="h-full w-full border-0 bg-white"
          />
        ) : content?.kind === 'pdf' && pdfBlobUrl ? (
          <iframe
            title={content.name}
            src={pdfBlobUrl}
            className="h-full w-full border-0 bg-background-primary"
          />
        ) : content?.kind === 'html' ? (
          <iframe
            title={content.name}
            sandbox=""
            srcDoc={content.html ?? ''}
            className="h-full w-full border-0 bg-white"
          />
        ) : content?.kind === 'markdown' ? (
          <div className="h-full overflow-y-auto px-7 py-6">
            <MarkdownContent content={content.text ?? ''} />
          </div>
        ) : content?.kind === 'image' && content.dataUrl ? (
          <div className="flex h-full items-center justify-center overflow-auto p-6">
            <img
              src={content.dataUrl}
              alt={content.name}
              className="max-h-full max-w-full rounded border border-border-primary object-contain shadow-sm"
            />
          </div>
        ) : content?.kind === 'text' ? (
          <div className="h-full overflow-y-auto px-6 py-5">
            <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-text-primary">
              {content.text ?? ''}
            </pre>
          </div>
        ) : null}
      </div>
    </aside>
  );
}
