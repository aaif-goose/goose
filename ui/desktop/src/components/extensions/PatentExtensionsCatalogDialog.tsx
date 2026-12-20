import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  CheckCircle2,
  ExternalLink,
  KeyRound,
  Plus,
  RefreshCw,
  Search,
  SlidersHorizontal,
} from 'lucide-react';
import type { DarklineDetectionResult } from '../../matter/types';
import type { FixedExtensionEntry } from '../ConfigContext';
import type { ExtensionFormData } from '../settings/extensions/utils';
import { Button } from '../ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '../ui/dialog';
import { Input } from '../ui/input';
import { cn } from '../../utils';
import {
  PATENT_CATALOG_CATEGORIES,
  PATENT_EXTENSIONS_CATALOG,
  type PatentCatalogCategory,
  type PatentCatalogEntry,
} from './patentExtensionsCatalog';

interface PatentExtensionsCatalogDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  installedExtensions: FixedExtensionEntry[];
  onSelectTemplate: (template: ExtensionFormData) => void;
  onOpenPatentDataSettings: () => void;
  onOpenCustomExtension: () => void;
}

export default function PatentExtensionsCatalogDialog({
  open,
  onOpenChange,
  installedExtensions,
  onSelectTemplate,
  onOpenPatentDataSettings,
  onOpenCustomExtension,
}: PatentExtensionsCatalogDialogProps) {
  const [selectedCategory, setSelectedCategory] = useState<PatentCatalogCategory | 'all'>('all');
  const [query, setQuery] = useState('');
  const [darklineStatus, setDarklineStatus] = useState<DarklineDetectionResult | null>(null);
  const [isCheckingDarkline, setIsCheckingDarkline] = useState(false);
  const darklineRequestIdRef = useRef(0);

  const checkDarklineStatus = useCallback(async () => {
    const getStatus = window.electron?.matter?.getDarklineStatus;
    if (typeof getStatus !== 'function') {
      return;
    }
    const requestId = ++darklineRequestIdRef.current;
    setIsCheckingDarkline(true);
    try {
      const result = await getStatus();
      if (darklineRequestIdRef.current === requestId) {
        setDarklineStatus(result);
      }
    } catch {
      // Optional CLI check: fail silently in web/test/unavailable IPC environments.
    } finally {
      if (darklineRequestIdRef.current === requestId) {
        setIsCheckingDarkline(false);
      }
    }
  }, []);

  useEffect(() => {
    if (!open) {
      return;
    }
    void checkDarklineStatus();
    return () => {
      darklineRequestIdRef.current += 1;
    };
  }, [open, checkDarklineStatus]);

  const installedNames = useMemo(
    () => new Set(installedExtensions.map((ext) => ext.name.toLowerCase())),
    [installedExtensions]
  );

  const filteredEntries = useMemo(() => {
    const q = query.trim().toLowerCase();
    return PATENT_EXTENSIONS_CATALOG.filter((entry) => {
      if (selectedCategory !== 'all' && entry.category !== selectedCategory) {
        return false;
      }
      if (!q) return true;
      return (
        entry.title.toLowerCase().includes(q) ||
        entry.summary.toLowerCase().includes(q) ||
        entry.badge.toLowerCase().includes(q)
      );
    });
  }, [query, selectedCategory]);

  const handleAction = (entry: PatentCatalogEntry) => {
    onOpenChange(false);
    if (entry.actionKind === 'patent-data-settings') {
      onOpenPatentDataSettings();
      return;
    }
    if (entry.template) {
      onSelectTemplate(entry.template);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="grid max-h-[85vh] grid-rows-[auto_auto_minmax(0,1fr)_auto] sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>Patent Extensions Catalog</DialogTitle>
          <DialogDescription>
            Curated MCP integrations for patent prosecution, prior art, firm dockets, and document
            storage. You can also connect any third-party MCP server (such as IPRally or DeepIP).
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-3">
          <div className="relative">
            <Search className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-text-secondary" />
            <Input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Filter patent offices, dockets, document tools..."
              className="pl-9 text-sm"
            />
          </div>

          <div className="flex flex-wrap gap-1.5">
            {PATENT_CATALOG_CATEGORIES.map((category) => (
              <button
                key={category.id}
                type="button"
                onClick={() => setSelectedCategory(category.id)}
                className={cn(
                  'rounded-full px-3 py-1 text-xs font-medium transition-colors',
                  selectedCategory === category.id
                    ? 'bg-background-inverse text-text-inverse'
                    : 'bg-background-secondary text-text-secondary hover:bg-background-tertiary hover:text-text-primary'
                )}
              >
                {category.label}
              </button>
            ))}
          </div>
        </div>

        <div className="min-h-0 overflow-y-auto pr-1 space-y-2.5">
          {filteredEntries.map((entry) => {
            const isInstalled =
              entry.actionKind === 'install-template' &&
              installedNames.has(entry.extensionName.toLowerCase());
            const isBuiltInData = entry.actionKind === 'patent-data-settings';
            const isDarklineEntry = entry.extensionName === 'darkline';
            const showDarklineRecheck =
              isDarklineEntry && darklineStatus !== null && !darklineStatus.available;
            const darklineVersionLabel =
              darklineStatus && darklineStatus.available
                ? darklineStatus.version
                  ? `Installed (v${darklineStatus.version.replace(/^v/i, '')})`
                  : 'Installed'
                : null;

            return (
              <div
                key={entry.id}
                className="flex items-start justify-between gap-4 rounded-lg border border-border-primary p-3.5 hover:bg-background-secondary/50 transition-colors"
              >
                <div className="min-w-0 space-y-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <h4 className="text-sm font-medium text-text-primary">{entry.title}</h4>
                    <span className="rounded-full bg-background-secondary px-2 py-0.5 text-[11px] font-medium text-text-secondary border border-border-primary">
                      {entry.badge}
                    </span>
                    {isDarklineEntry && darklineStatus && (
                      darklineStatus.available ? (
                        <span
                          title={darklineStatus.binaryPath}
                          className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300"
                        >
                          <CheckCircle2 className="size-3" />
                          {darklineVersionLabel}
                        </span>
                      ) : (
                        <span className="inline-flex items-center rounded-full bg-background-secondary px-2 py-0.5 text-[11px] font-medium text-text-secondary border border-border-primary">
                          Not installed
                        </span>
                      )
                    )}
                    {isInstalled && !isDarklineEntry && (
                      <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
                        <CheckCircle2 className="size-3" />
                        Installed
                      </span>
                    )}
                    {isInstalled && isDarklineEntry && (
                      <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
                        <CheckCircle2 className="size-3" />
                        Connected
                      </span>
                    )}
                  </div>
                  <p className="text-xs leading-relaxed text-text-secondary">{entry.summary}</p>
                  {(entry.docsUrl || showDarklineRecheck) && (
                    <div className="flex items-center gap-3 pt-1">
                      {entry.docsUrl && (
                        <button
                          type="button"
                          onClick={() => {
                            void window.electron?.openExternal?.(entry.docsUrl!);
                          }}
                          className="inline-flex items-center gap-1 text-xs font-medium text-text-secondary hover:text-text-primary transition-colors underline underline-offset-2"
                        >
                          <ExternalLink className="size-3" />
                          Install guide
                        </button>
                      )}
                      {showDarklineRecheck && (
                        <button
                          type="button"
                          disabled={isCheckingDarkline}
                          onClick={() => {
                            void checkDarklineStatus();
                          }}
                          className="inline-flex items-center gap-1 text-xs font-medium text-text-secondary hover:text-text-primary disabled:opacity-50 transition-colors"
                        >
                          <RefreshCw className={cn('size-3', isCheckingDarkline && 'animate-spin')} />
                          Recheck
                        </button>
                      )}
                    </div>
                  )}
                </div>

                <Button
                  type="button"
                  variant={isBuiltInData || isInstalled ? 'outline' : 'default'}
                  size="sm"
                  className="flex-shrink-0 gap-1.5"
                  onClick={() => handleAction(entry)}
                >
                  {isBuiltInData ? (
                    <>
                      <KeyRound className="size-3.5" />
                      Configure Keys
                    </>
                  ) : isInstalled ? (
                    <>
                      <SlidersHorizontal className="size-3.5" />
                      Add Another
                    </>
                  ) : (
                    <>
                      <Plus className="size-3.5" />
                      Connect
                    </>
                  )}
                </Button>
              </div>
            );
          })}

          {filteredEntries.length === 0 && (
            <div className="py-10 text-center text-sm text-text-secondary">
              No catalog entries match &ldquo;{query}&rdquo;.
            </div>
          )}
        </div>

        <DialogFooter className="flex items-center justify-between sm:justify-between border-t border-border-primary pt-3">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              onOpenChange(false);
              onOpenCustomExtension();
            }}
          >
            <Plus className="size-3.5 mr-1.5" />
            Add custom MCP server…
          </Button>
          <Button type="button" variant="outline" size="sm" onClick={() => onOpenChange(false)}>
            Close
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
