import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../i18n/test-utils';
import { WorkbenchControlProvider } from '../../workbench/WorkbenchControlContext';
import { RecipeDeclinedError } from '../../acp/errors';
import { AiProviderContext } from '../onboarding/AiProviderContext';
import PatentStarterPlaybooksSection from './PatentStarterPlaybooksSection';
import { PATENT_PLAYBOOK_CATEGORIES, PATENT_STARTER_PLAYBOOKS } from './patentStarterPlaybooks';
import RecipesView from './RecipesView';
import type { RecipeManifest } from '../../recipe';
import type { Session } from '../../types/session';

const mocks = vi.hoisted(() => ({
  listSavedRecipes: vi.fn(),
  saveRecipe: vi.fn(),
  deleteRecipe: vi.fn(),
  recipeToYaml: vi.fn(),
  scheduleRecipe: vi.fn(),
  setRecipeSlashCommand: vi.fn(),
  encodeRecipe: vi.fn(),
  generateDeepLink: vi.fn(),
  createSession: vi.fn(),
  setView: vi.fn(),
  getInitialWorkingDir: vi.fn(),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
}));

vi.mock('../../recipe/recipe_management', () => ({
  convertToLocaleDateString: (val: string) => val,
  deleteRecipe: mocks.deleteRecipe,
  listSavedRecipes: mocks.listSavedRecipes,
  recipeToYaml: mocks.recipeToYaml,
  saveRecipe: mocks.saveRecipe,
  scheduleRecipe: mocks.scheduleRecipe,
  setRecipeSlashCommand: mocks.setRecipeSlashCommand,
}));

vi.mock('../../recipe', () => ({
  encodeRecipe: mocks.encodeRecipe,
  generateDeepLink: mocks.generateDeepLink,
}));

vi.mock('../../sessions', () => ({
  createSession: mocks.createSession,
}));

vi.mock('../../hooks/useNavigation', () => ({
  useNavigation: () => mocks.setView,
}));

vi.mock('../../utils/workingDir', () => ({
  getInitialWorkingDir: mocks.getInitialWorkingDir,
}));

vi.mock('../../toasts', () => ({
  toastSuccess: mocks.toastSuccess,
  toastError: mocks.toastError,
}));

vi.mock('../../utils/analytics', () => ({
  trackRecipeDeleted: vi.fn(),
  trackRecipeStarted: vi.fn(),
  trackRecipeDeeplinkCopied: vi.fn(),
  trackRecipeYamlCopied: vi.fn(),
  trackRecipeExportedToFile: vi.fn(),
  trackRecipeScheduled: vi.fn(),
  trackRecipeSlashCommandSet: vi.fn(),
  getErrorType: vi.fn(() => 'unknown'),
}));

vi.mock('../Layout/MainPanelLayout', () => ({
  MainPanelLayout: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

vi.mock('../conversation/SearchView', () => ({
  SearchView: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

vi.mock('./ImportRecipeForm', () => ({
  default: () => null,
  ImportRecipeButton: ({ onClick }: { onClick: () => void }) => (
    <button type="button" onClick={onClick}>
      Import Playbook
    </button>
  ),
}));

vi.mock('./CreateEditRecipeModal', () => ({
  default: () => null,
}));

vi.mock('../schedule/CronPicker', () => ({
  CronPicker: () => null,
}));

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: 'session-playbook-1',
    name: 'Office Action Response',
    working_dir: '/matters/idf',
    created_at: '2026-01-01T00:00:00.000Z',
    updated_at: '2026-01-01T00:00:00.000Z',
    message_count: 0,
    extension_data: {},
    recipe: {
      title: 'Office Action Response',
      description: 'Deconstruct rejections',
      prompt: 'Run an Office Action Response workflow on OA.pdf',
    },
    ...overrides,
  };
}

describe('PatentStarterPlaybooksSection', () => {
  it('renders all 7 starter patent playbooks by default and filters accurately by category', () => {
    render(
      <PatentStarterPlaybooksSection
        savedRecipeTitles={new Set()}
        runningPlaybookId={null}
        savingPlaybookId={null}
        onRunPlaybook={vi.fn()}
        onSavePlaybook={vi.fn()}
      />
    );

    expect(screen.getByText('Patent Starter Playbooks')).toBeInTheDocument();
    for (const playbook of PATENT_STARTER_PLAYBOOKS) {
      expect(screen.getByTestId(`starter-playbook-card-${playbook.id}`)).toBeInTheDocument();
      expect(screen.getByText(playbook.recipe.title)).toBeInTheDocument();
      expect(screen.getByText(playbook.badge)).toBeInTheDocument();
    }

    const expectedByCategory: Record<string, string[]> = {
      prosecution: PATENT_STARTER_PLAYBOOKS.filter((p) => p.category === 'prosecution').map(
        (p) => p.id
      ),
      drafting: PATENT_STARTER_PLAYBOOKS.filter((p) => p.category === 'drafting').map((p) => p.id),
      'search-risk': PATENT_STARTER_PLAYBOOKS.filter((p) => p.category === 'search-risk').map(
        (p) => p.id
      ),
    };

    for (const category of PATENT_PLAYBOOK_CATEGORIES) {
      if (category.id === 'all') continue;
      const pill = screen.getByRole('button', { name: category.label });
      fireEvent.click(pill);
      expect(pill).toHaveAttribute('aria-pressed', 'true');

      const visibleIds = expectedByCategory[category.id];
      expect(visibleIds.length).toBeGreaterThan(0);

      for (const playbook of PATENT_STARTER_PLAYBOOKS) {
        const card = screen.queryByTestId(`starter-playbook-card-${playbook.id}`);
        if (visibleIds.includes(playbook.id)) {
          expect(card).toBeInTheDocument();
        } else {
          expect(card).not.toBeInTheDocument();
        }
      }
    }

    // Return to All
    const allPill = screen.getByRole('button', { name: 'All' });
    fireEvent.click(allPill);
    expect(allPill).toHaveAttribute('aria-pressed', 'true');
    for (const playbook of PATENT_STARTER_PLAYBOOKS) {
      expect(screen.getByTestId(`starter-playbook-card-${playbook.id}`)).toBeInTheDocument();
    }
  });

  it('invokes onRunPlaybook with the exact playbook and disables Run while starting', () => {
    const onRunPlaybook = vi.fn();
    const targetPlaybook = PATENT_STARTER_PLAYBOOKS[0];

    const { rerender } = render(
      <PatentStarterPlaybooksSection
        savedRecipeTitles={new Set()}
        runningPlaybookId={null}
        savingPlaybookId={null}
        onRunPlaybook={onRunPlaybook}
        onSavePlaybook={vi.fn()}
      />
    );

    const card = screen.getByTestId(`starter-playbook-card-${targetPlaybook.id}`);
    const runButton = within(card).getByRole('button', { name: 'Run' });
    fireEvent.click(runButton);

    expect(onRunPlaybook).toHaveBeenCalledTimes(1);
    expect(onRunPlaybook).toHaveBeenCalledWith(targetPlaybook);

    rerender(
      <PatentStarterPlaybooksSection
        savedRecipeTitles={new Set()}
        runningPlaybookId={targetPlaybook.id}
        savingPlaybookId={null}
        onRunPlaybook={onRunPlaybook}
        onSavePlaybook={vi.fn()}
      />
    );

    const startingButton = within(card).getByRole('button', { name: 'Starting…' });
    expect(startingButton).toBeDisabled();

    // Other playbook Run buttons are also disabled while a launch is in flight
    const otherCard = screen.getByTestId(`starter-playbook-card-${PATENT_STARTER_PLAYBOOKS[1].id}`);
    expect(within(otherCard).getByRole('button', { name: 'Run' })).toBeDisabled();
  });

  it('invokes onSavePlaybook and disables Save with a Saved state when already saved', () => {
    const onSavePlaybook = vi.fn();
    const first = PATENT_STARTER_PLAYBOOKS[0];
    const second = PATENT_STARTER_PLAYBOOKS[1];

    render(
      <PatentStarterPlaybooksSection
        savedRecipeTitles={new Set([`  ${first.recipe.title.toLowerCase()}  `])}
        runningPlaybookId={null}
        savingPlaybookId={null}
        onRunPlaybook={vi.fn()}
        onSavePlaybook={onSavePlaybook}
      />
    );

    const firstCard = screen.getByTestId(`starter-playbook-card-${first.id}`);
    const savedButton = within(firstCard).getByRole('button', { name: 'Saved' });
    expect(savedButton).toBeDisabled();
    fireEvent.click(savedButton);
    expect(onSavePlaybook).not.toHaveBeenCalled();

    const secondCard = screen.getByTestId(`starter-playbook-card-${second.id}`);
    const saveButton = within(secondCard).getByRole('button', { name: 'Save' });
    expect(saveButton).toBeEnabled();
    fireEvent.click(saveButton);

    expect(onSavePlaybook).toHaveBeenCalledTimes(1);
    expect(onSavePlaybook).toHaveBeenCalledWith(second);
  });
});

describe('RecipesView starter playbooks & workbench launch', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.getInitialWorkingDir.mockReturnValue('/fallback/app/dir');
    mocks.listSavedRecipes.mockResolvedValue([]);
    mocks.encodeRecipe.mockResolvedValue('ENCODED_STARTER_DEEPLINK');
    mocks.createSession.mockResolvedValue(makeSession());
    mocks.saveRecipe.mockResolvedValue({
      id: 'saved-oa',
      fileName: 'office-action-response.yaml',
      filePath: '/recipes/office-action-response.yaml',
    });
  });

  it('runs a starter playbook using passed workingDir and onSessionCreated instead of setView', async () => {
    const onSessionCreated = vi.fn();
    const matterDir = '/Users/attorney/matters/EP123456';

    render(
      <IntlTestWrapper>
        <RecipesView workingDir={matterDir} onSessionCreated={onSessionCreated} />
      </IntlTestWrapper>
    );

    const card = await screen.findByTestId(
      `starter-playbook-card-${PATENT_STARTER_PLAYBOOKS[0].id}`,
      {},
      { timeout: 2000 }
    );
    fireEvent.click(within(card).getByRole('button', { name: 'Run' }));

    await waitFor(() => {
      expect(mocks.encodeRecipe).toHaveBeenCalledWith(PATENT_STARTER_PLAYBOOKS[0].recipe);
      expect(mocks.createSession).toHaveBeenCalledWith(matterDir, {
        recipeDeeplink: 'ENCODED_STARTER_DEEPLINK',
      });
      expect(onSessionCreated).toHaveBeenCalledWith(
        'session-playbook-1',
        'Office Action Response',
        {
          msg: 'Run an Office Action Response workflow on OA.pdf',
          images: [],
        }
      );
    });

    expect(mocks.setView).not.toHaveBeenCalled();
  });

  it('uses WorkbenchControlProvider workingDir and onSessionCreated for both starter playbooks and saved recipes', async () => {
    const onSessionCreated = vi.fn();
    const matterDir = '/Users/attorney/Downloads/IDF';
    const savedManifest: RecipeManifest = {
      id: 'saved-custom-1',
      file_path: '/recipes/saved-custom-1.yaml',
      last_modified: '2026-01-10T10:00:00.000Z',
      recipe: {
        title: 'Custom Claim Review',
        description: 'Firm-specific claim review checklist',
        instructions: 'Review claims carefully.',
      },
    };
    mocks.listSavedRecipes.mockResolvedValue([savedManifest]);
    mocks.createSession.mockResolvedValue(
      makeSession({
        id: 'session-saved-1',
        recipe: {
          title: 'Custom Claim Review',
          description: 'Firm-specific claim review checklist',
          prompt: 'Start custom review',
        },
      })
    );

    render(
      <IntlTestWrapper>
        <WorkbenchControlProvider value={{ workingDir: matterDir, onSessionCreated }}>
          <RecipesView />
        </WorkbenchControlProvider>
      </IntlTestWrapper>
    );

    // The list mounts again when the page fades in, so a button from before that is stale.
    await waitFor(
      () => expect(screen.getByTitle('Use playbook').closest('.opacity-100')).not.toBeNull(),
      { timeout: 2000 }
    );
    fireEvent.click(screen.getByTitle('Use playbook'));

    await waitFor(() => {
      expect(mocks.createSession).toHaveBeenCalledWith(matterDir, { recipeId: 'saved-custom-1' });
      expect(onSessionCreated).toHaveBeenCalledWith('session-saved-1', 'Custom Claim Review', {
        msg: 'Start custom review',
        images: [],
      });
    });

    expect(mocks.setView).not.toHaveBeenCalled();
  });

  it('saves a starter playbook, refreshes saved recipes, shows Saved state, and toasts success', async () => {
    const target = PATENT_STARTER_PLAYBOOKS[0];
    mocks.listSavedRecipes.mockResolvedValueOnce([]).mockResolvedValueOnce([
      {
        id: 'saved-oa',
        file_path: '/recipes/office-action-response.yaml',
        last_modified: '2026-01-10T10:00:00.000Z',
        recipe: target.recipe,
      },
    ]);

    render(
      <IntlTestWrapper>
        <RecipesView />
      </IntlTestWrapper>
    );

    const card = await screen.findByTestId(
      `starter-playbook-card-${target.id}`,
      {},
      { timeout: 2000 }
    );
    fireEvent.click(within(card).getByRole('button', { name: 'Save' }));

    await waitFor(() => {
      expect(mocks.saveRecipe).toHaveBeenCalledWith(target.recipe);
      expect(mocks.toastSuccess).toHaveBeenCalledWith(
        expect.objectContaining({ title: target.recipe.title })
      );
      expect(within(card).getByRole('button', { name: 'Saved' })).toBeDisabled();
    });
  });

  it('handles declined recipe consent quietly without error toast when hosted in workbench', async () => {
    const onSessionCreated = vi.fn();
    mocks.createSession.mockRejectedValueOnce(new RecipeDeclinedError());

    render(
      <IntlTestWrapper>
        <RecipesView workingDir="/matters/idf" onSessionCreated={onSessionCreated} />
      </IntlTestWrapper>
    );

    const card = await screen.findByTestId(
      `starter-playbook-card-${PATENT_STARTER_PLAYBOOKS[0].id}`,
      {},
      { timeout: 2000 }
    );
    fireEvent.click(within(card).getByRole('button', { name: 'Run' }));

    await waitFor(() => {
      expect(mocks.createSession).toHaveBeenCalledTimes(1);
    });

    expect(onSessionCreated).not.toHaveBeenCalled();
    expect(mocks.setView).not.toHaveBeenCalled();
    expect(mocks.toastError).not.toHaveBeenCalled();
  });

  it('falls back to getInitialWorkingDir and setView("pair", ...) when standalone', async () => {
    render(
      <IntlTestWrapper>
        <RecipesView />
      </IntlTestWrapper>
    );

    const card = await screen.findByTestId(
      `starter-playbook-card-${PATENT_STARTER_PLAYBOOKS[0].id}`,
      {},
      { timeout: 2000 }
    );
    fireEvent.click(within(card).getByRole('button', { name: 'Run' }));

    await waitFor(() => {
      expect(mocks.createSession).toHaveBeenCalledWith('/fallback/app/dir', {
        recipeDeeplink: 'ENCODED_STARTER_DEEPLINK',
      });
      expect(mocks.setView).toHaveBeenCalledWith('pair', {
        disableAnimation: true,
        resumeSessionId: 'session-playbook-1',
        initialMessage: {
          msg: 'Run an Office Action Response workflow on OA.pdf',
          images: [],
        },
      });
    });
  });

  it('without an AI provider, says so first, blocks each run and still lets the user save', async () => {
    const connect = vi.fn();
    mocks.listSavedRecipes.mockResolvedValue([
      {
        id: 'saved-1',
        recipe: { title: 'My recipe', description: 'Mine' },
        last_modified: '2026-01-01T00:00:00.000Z',
      } as RecipeManifest,
    ]);
    render(
      <AiProviderContext.Provider value={{ missing: true, connect }}>
        <RecipesView workingDir="/matters/idf" />
      </AiProviderContext.Provider>,
      { wrapper: IntlTestWrapper }
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Connect a provider' }));
    expect(connect).toHaveBeenCalledTimes(1);

    const playbook = PATENT_STARTER_PLAYBOOKS[0];
    expect(await screen.findByTitle(`Run ${playbook.recipe.title}`)).toBeDisabled();
    expect(screen.getByTitle('Use playbook')).toBeDisabled();
    expect(screen.getByTitle('Open in new window')).toBeDisabled();
    expect(screen.getByTitle(`Save ${playbook.recipe.title} to your playbooks`)).toBeEnabled();
  });
});
