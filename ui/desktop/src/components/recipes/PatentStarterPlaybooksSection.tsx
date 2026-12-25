import { useMemo, useState } from 'react';
import { BookmarkPlus, Check, Loader2, Play } from 'lucide-react';
import { Button } from '../ui/button';
import { cn } from '../../utils';
import {
  PATENT_PLAYBOOK_CATEGORIES,
  PATENT_STARTER_PLAYBOOKS,
  type PatentPlaybookCategory,
  type PatentStarterPlaybook,
} from './patentStarterPlaybooks';

export interface PatentStarterPlaybooksSectionProps {
  savedRecipeTitles: ReadonlySet<string>;
  runningPlaybookId: string | null;
  savingPlaybookId: string | null;
  searchTerm?: string;
  canRun?: boolean;
  onRunPlaybook: (playbook: PatentStarterPlaybook) => void | Promise<void>;
  onSavePlaybook: (playbook: PatentStarterPlaybook) => void | Promise<void>;
}

function normalizeTitle(title: string): string {
  return title.trim().toLowerCase();
}

export function filterStarterPlaybooks(
  playbooks: readonly PatentStarterPlaybook[],
  category: PatentPlaybookCategory | 'all',
  searchTerm: string
): PatentStarterPlaybook[] {
  const query = searchTerm.trim().toLowerCase();
  return playbooks.filter((playbook) => {
    if (category !== 'all' && playbook.category !== category) {
      return false;
    }
    if (!query) {
      return true;
    }
    const haystack = [
      playbook.recipe.title,
      playbook.recipe.description,
      playbook.badge,
      ...playbook.skills,
      ...playbook.deliverables,
    ]
      .join(' ')
      .toLowerCase();
    return haystack.includes(query);
  });
}

export default function PatentStarterPlaybooksSection({
  savedRecipeTitles,
  runningPlaybookId,
  savingPlaybookId,
  searchTerm = '',
  canRun = true,
  onRunPlaybook,
  onSavePlaybook,
}: PatentStarterPlaybooksSectionProps) {
  const [selectedCategory, setSelectedCategory] = useState<PatentPlaybookCategory | 'all'>('all');

  const normalizedSavedTitles = useMemo(() => {
    const normalized = new Set<string>();
    for (const title of savedRecipeTitles) {
      normalized.add(normalizeTitle(title));
    }
    return normalized;
  }, [savedRecipeTitles]);

  const visiblePlaybooks = useMemo(
    () => filterStarterPlaybooks(PATENT_STARTER_PLAYBOOKS, selectedCategory, searchTerm),
    [selectedCategory, searchTerm]
  );

  return (
    <section aria-labelledby="patent-starter-playbooks-heading" className="space-y-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <h2
              id="patent-starter-playbooks-heading"
              className="text-base font-medium tracking-tight text-text-primary"
            >
              Patent Starter Playbooks
            </h2>
            <span className="inline-flex items-center rounded-full border border-border-secondary bg-background-secondary px-2 py-0.5 text-[11px] font-medium text-text-tertiary">
              {PATENT_STARTER_PLAYBOOKS.length} built-in
            </span>
          </div>
          <p className="mt-1 text-xs leading-relaxed text-text-secondary">
            Ready-to-run patent workflows backed by PatBeam&apos;s built-in method skills. Run
            directly in your active matter or save a copy to customize.
          </p>
        </div>

        <div
          role="group"
          aria-label="Filter starter playbooks by category"
          className="flex flex-wrap items-center gap-1.5"
        >
          {PATENT_PLAYBOOK_CATEGORIES.map((category) => {
            const isActive = selectedCategory === category.id;
            return (
              <button
                key={category.id}
                type="button"
                aria-pressed={isActive}
                onClick={() => setSelectedCategory(category.id)}
                className={cn(
                  'inline-flex h-7 items-center rounded-full px-3 text-xs font-medium transition-colors',
                  isActive
                    ? 'bg-background-inverse text-text-inverse'
                    : 'border border-border-secondary bg-background-primary text-text-secondary hover:border-border-primary hover:bg-background-secondary hover:text-text-primary'
                )}
              >
                {category.label}
              </button>
            );
          })}
        </div>
      </div>

      {visiblePlaybooks.length === 0 ? (
        <div className="rounded-xl border border-border-secondary bg-background-primary px-4 py-6 text-center">
          <p className="text-sm text-text-secondary">
            No starter playbooks match the current filter.
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2 lg:grid-cols-3">
          {visiblePlaybooks.map((playbook) => {
            const isRunning = runningPlaybookId === playbook.id;
            const isAnyRunning = runningPlaybookId !== null;
            const isSaving = savingPlaybookId === playbook.id;
            const isSaved = normalizedSavedTitles.has(normalizeTitle(playbook.recipe.title));

            return (
              <article
                key={playbook.id}
                data-testid={`starter-playbook-card-${playbook.id}`}
                className="flex flex-col justify-between rounded-xl border border-border-secondary bg-background-primary p-4 transition-colors hover:border-border-primary hover:bg-background-secondary/40"
              >
                <div className="min-w-0">
                  <div className="flex items-center justify-between gap-2">
                    <span className="inline-flex max-w-full items-center truncate rounded-full border border-border-secondary bg-background-secondary px-2 py-0.5 text-[11px] font-medium text-text-secondary">
                      {playbook.badge}
                    </span>
                  </div>

                  <h3 className="mt-2.5 text-[14px] font-medium leading-snug text-text-primary">
                    {playbook.recipe.title}
                  </h3>

                  <p
                    className="mt-1.5 line-clamp-2 text-xs leading-relaxed text-text-secondary"
                    title={playbook.recipe.description}
                  >
                    {playbook.recipe.description}
                  </p>

                  <div className="mt-3 flex flex-wrap gap-1.5">
                    {playbook.skills.map((skill) => (
                      <span
                        key={skill}
                        className="inline-flex items-center rounded-md border border-border-secondary/80 bg-background-secondary px-1.5 py-0.5 font-mono text-[11px] text-text-tertiary"
                      >
                        {skill}
                      </span>
                    ))}
                  </div>

                  <p
                    className="mt-2 line-clamp-1 text-[11px] text-text-tertiary"
                    title={playbook.deliverables.join(' · ')}
                  >
                    {playbook.deliverables.join(' · ')}
                  </p>
                </div>

                <div className="mt-4 flex items-center gap-2 border-t border-border-secondary/70 pt-3">
                  <Button
                    type="button"
                    size="sm"
                    disabled={isAnyRunning || !canRun}
                    onClick={() => void onRunPlaybook(playbook)}
                    title={`Run ${playbook.recipe.title}`}
                    className="h-8 flex-1 gap-1.5 text-xs font-medium"
                  >
                    {isRunning ? (
                      <>
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        <span>Starting…</span>
                      </>
                    ) : (
                      <>
                        <Play className="h-3.5 w-3.5" />
                        <span>Run</span>
                      </>
                    )}
                  </Button>

                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={isSaved || isSaving}
                    onClick={() => void onSavePlaybook(playbook)}
                    title={
                      isSaved
                        ? `${playbook.recipe.title} is already in your saved playbooks`
                        : `Save ${playbook.recipe.title} to your playbooks`
                    }
                    className={cn(
                      'h-8 gap-1.5 px-3 text-xs font-medium',
                      isSaved && 'text-text-secondary'
                    )}
                  >
                    {isSaved ? (
                      <>
                        <Check className="h-3.5 w-3.5" />
                        <span>Saved</span>
                      </>
                    ) : isSaving ? (
                      <>
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        <span>Saving…</span>
                      </>
                    ) : (
                      <>
                        <BookmarkPlus className="h-3.5 w-3.5" />
                        <span>Save</span>
                      </>
                    )}
                  </Button>
                </div>
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}
