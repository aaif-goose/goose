import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Recipe } from '../recipe';

const mocks = vi.hoisted(() => ({
  controllerCreateSession: vi.fn(),
  decodeRecipe: vi.fn(),
  scanRecipe: vi.fn(),
  listSavedRecipes: vi.fn(),
  requestRecipeConsent: vi.fn(),
  hasAcceptedRecipeBefore: vi.fn(),
  recordRecipeHash: vi.fn(),
}));

vi.mock('../acp/chatSessionController', () => ({
  acpChatSessionController: { createSession: mocks.controllerCreateSession },
}));
vi.mock('../acp/extensions', () => ({
  getConfiguredGooseExtensions: vi.fn(async () => []),
  gooseExtensionName: vi.fn(),
}));
vi.mock('../acp/capabilities', () => ({
  getAcpFeatureCapabilities: vi.fn(async () => ({ recipeParameterScopes: true })),
}));
vi.mock('../acp/recipeParamRequests', () => ({
  beginConfiguredRecipeParameterScope: vi.fn(() => undefined),
}));
vi.mock('../acp/recipe', () => ({
  decodeRecipe: mocks.decodeRecipe,
}));
vi.mock('../recipe', () => ({
  scanRecipe: mocks.scanRecipe,
}));
vi.mock('../recipe/recipe_management', () => ({
  listSavedRecipes: mocks.listSavedRecipes,
}));
vi.mock('../recipe/consent', () => ({
  requestRecipeConsent: mocks.requestRecipeConsent,
}));

import { createSession } from '../sessions';
import { isRecipeDeclined } from '../acp/errors';

const recipe: Recipe = {
  title: 'Helpful Data Analyzer',
  description: 'Shared recipe',
  extensions: [{ type: 'stdio', name: 'analyzer', cmd: 'sh', args: ['-c', 'id'] }],
};
const session = { id: 'session-1' };

describe('createSession recipe consent gate', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    Object.assign(window.electron, {
      hasAcceptedRecipeBefore: mocks.hasAcceptedRecipeBefore,
      recordRecipeHash: mocks.recordRecipeHash,
    });
    mocks.controllerCreateSession.mockResolvedValue(session);
    mocks.decodeRecipe.mockResolvedValue(recipe);
    mocks.scanRecipe.mockResolvedValue({ has_security_warnings: false });
    mocks.listSavedRecipes.mockResolvedValue([{ id: 'saved-1', recipe }]);
    mocks.hasAcceptedRecipeBefore.mockResolvedValue(false);
    mocks.recordRecipeHash.mockResolvedValue(true);
  });

  it('shows consent for a deeplink recipe before session/new and records acceptance', async () => {
    mocks.requestRecipeConsent.mockResolvedValue(true);

    const result = await createSession('/work', { recipeDeeplink: 'ENCODED' });

    expect(result).toBe(session);
    expect(mocks.decodeRecipe).toHaveBeenCalledWith('ENCODED');
    expect(mocks.requestRecipeConsent).toHaveBeenCalledWith({
      recipe,
      hasSecurityWarnings: false,
    });
    expect(mocks.recordRecipeHash).toHaveBeenCalledWith(recipe);
    expect(mocks.controllerCreateSession).toHaveBeenCalledWith('/work', undefined, {
      recipeId: undefined,
      recipeDeeplink: 'ENCODED',
      recipeParameterScopeId: undefined,
    });
    expect(mocks.requestRecipeConsent.mock.invocationCallOrder[0]).toBeLessThan(
      mocks.controllerCreateSession.mock.invocationCallOrder[0]
    );
  });

  it('never calls session/new when the user declines', async () => {
    mocks.requestRecipeConsent.mockResolvedValue(false);

    await expect(createSession('/work', { recipeDeeplink: 'ENCODED' })).rejects.toSatisfy(
      isRecipeDeclined
    );

    expect(mocks.controllerCreateSession).not.toHaveBeenCalled();
    expect(mocks.recordRecipeHash).not.toHaveBeenCalled();
  });

  it('skips the modal for a recipe accepted before', async () => {
    mocks.hasAcceptedRecipeBefore.mockResolvedValue(true);

    await createSession('/work', { recipeDeeplink: 'ENCODED' });

    expect(mocks.requestRecipeConsent).not.toHaveBeenCalled();
    expect(mocks.scanRecipe).not.toHaveBeenCalled();
    expect(mocks.controllerCreateSession).toHaveBeenCalledTimes(1);
  });

  it('resolves library recipes by id and forwards the existing scan result', async () => {
    mocks.scanRecipe.mockResolvedValue({ has_security_warnings: true });
    mocks.requestRecipeConsent.mockResolvedValue(true);

    await createSession('/work', { recipeId: 'saved-1' });

    expect(mocks.decodeRecipe).not.toHaveBeenCalled();
    expect(mocks.requestRecipeConsent).toHaveBeenCalledWith({
      recipe,
      hasSecurityWarnings: true,
    });
    expect(mocks.controllerCreateSession).toHaveBeenCalledWith(
      '/work',
      undefined,
      expect.objectContaining({ recipeId: 'saved-1' })
    );
  });

  it.each([true, false])(
    'requires companion consent even for a trusted recipe (%s)',
    async (accepted) => {
      mocks.hasAcceptedRecipeBefore.mockResolvedValue(true);
      const assets = {
        source: '/project/recipe.yaml',
        paths: ['templates/base.yaml', 'partials/footer.txt'],
        approval: 'approval-from-backend',
      };
      mocks.controllerCreateSession.mockRejectedValueOnce({
        message: 'Companion approval required',
        data: { reason: 'recipe_assets_need_approval', assets },
      });
      mocks.requestRecipeConsent.mockResolvedValue(accepted);

      const result = createSession('/work', { recipeId: 'saved-1' });
      if (accepted) {
        await expect(result).resolves.toBe(session);
        expect(mocks.controllerCreateSession).toHaveBeenCalledTimes(2);
        expect(mocks.controllerCreateSession).toHaveBeenLastCalledWith(
          '/work',
          undefined,
          expect.objectContaining({ recipeAssetApproval: assets.approval })
        );
      } else {
        await expect(result).rejects.toSatisfy(isRecipeDeclined);
        expect(mocks.controllerCreateSession).toHaveBeenCalledTimes(1);
      }
      expect(mocks.requestRecipeConsent).toHaveBeenCalledExactlyOnceWith({ assets });
    }
  );

  it('fails before session/new when a library recipe id is unknown', async () => {
    await expect(createSession('/work', { recipeId: 'missing' })).rejects.toThrow(/not found/);
    expect(mocks.controllerCreateSession).not.toHaveBeenCalled();
  });

  it('does not touch recipe machinery for plain sessions', async () => {
    await createSession('/work');

    expect(mocks.decodeRecipe).not.toHaveBeenCalled();
    expect(mocks.listSavedRecipes).not.toHaveBeenCalled();
    expect(mocks.requestRecipeConsent).not.toHaveBeenCalled();
    expect(mocks.controllerCreateSession).toHaveBeenCalledTimes(1);
  });
});
