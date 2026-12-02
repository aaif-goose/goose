import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LocalModelResponse, ModelSettings } from '../../../acp/local-inference';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import { LocalInferenceSettings } from './LocalInferenceSettings';

const mocks = vi.hoisted(() => ({
  list: vi.fn(),
  pickFile: vi.fn(),
  register: vi.fn(),
  unregister: vi.fn(),
  readSettings: vi.fn(),
  saveSettings: vi.fn(),
  readDefaults: vi.fn(),
  saveDefaults: vi.fn(),
  refresh: vi.fn(),
  defaultModel: '/old/model.gguf',
}));

vi.mock('../../../acp/local-inference', () => ({
  listLocalModels: mocks.list,
  registerLocalModel: mocks.register,
  unregisterLocalModel: mocks.unregister,
  getModelSettings: mocks.readSettings,
  updateModelSettings: mocks.saveSettings,
}));
vi.mock('../../../acp/providers', () => ({
  acpReadDefaults: mocks.readDefaults,
  acpSaveDefaults: mocks.saveDefaults,
}));
vi.mock('../../ModelAndProviderContext', () => ({
  useModelAndProvider: () => ({
    currentProvider: 'local',
    currentModel: mocks.defaultModel,
    refreshCurrentModelAndProvider: mocks.refresh,
  }),
}));
vi.mock('../auth/HuggingFaceSignInPrompt', () => ({ default: () => null }));
vi.mock('./HuggingFaceModelSearch', () => ({ HuggingFaceModelSearch: () => null }));
vi.mock('./ModelSettingsPanel', () => ({ ModelSettingsPanel: () => null }));

const oldId = '/old/model.gguf';
const newId = '/moved/model.gguf';
const settings: ModelSettings = {
  contextSize: 8192,
  repeatPenalty: 1.1,
  repeatLastN: 64,
  frequencyPenalty: 0,
  presencePenalty: 0,
  useMlock: false,
  enableThinking: true,
  visionCapable: false,
  imageTokenEstimate: 256,
  mmprojSizeBytes: 0,
};

function model(id: string, state: LocalModelResponse['status']['state']): LocalModelResponse {
  return {
    id,
    localFilePath: id,
    repoId: '',
    filename: 'model.gguf',
    quantization: '',
    sizeBytes: 0,
    status: { state },
    recommended: false,
    isLoaded: false,
    settings,
    visionCapable: false,
  };
}

describe('locating a local GGUF file', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    window.electron.ggufFilePicker = mocks.pickFile;
    mocks.defaultModel = oldId;
    mocks.list.mockResolvedValueOnce([model(oldId, 'Unavailable')]);
    mocks.pickFile.mockResolvedValue(newId);
    mocks.register.mockResolvedValue(newId);
    mocks.readSettings.mockResolvedValue(settings);
    mocks.readDefaults.mockImplementation(async () => ({
      providerId: 'local',
      modelId: mocks.defaultModel,
    }));
    mocks.saveDefaults.mockImplementation(async (_providerId, modelId: string) => {
      mocks.defaultModel = modelId;
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('preserves settings and the selected default before forgetting the old path', async () => {
    mocks.list.mockResolvedValueOnce([model(newId, 'Downloaded')]);
    const user = userEvent.setup();
    render(<LocalInferenceSettings />, { wrapper: IntlTestWrapper });
    await user.click(await screen.findByRole('button', { name: 'Locate...' }));

    expect(await screen.findByRole('radio')).toBeChecked();
    expect(mocks.readSettings).toHaveBeenCalledWith(oldId);
    expect(mocks.saveSettings).toHaveBeenCalledWith(newId, settings);
    expect(mocks.saveDefaults).toHaveBeenCalledWith('local', newId);
    expect(mocks.unregister).toHaveBeenCalledWith(oldId);
  });

  it('keeps the registration when the original file is restored', async () => {
    mocks.pickFile.mockResolvedValue(oldId);
    mocks.register.mockResolvedValue(oldId);
    mocks.list.mockResolvedValueOnce([model(oldId, 'Downloaded')]);
    const user = userEvent.setup();
    render(<LocalInferenceSettings />, { wrapper: IntlTestWrapper });
    await user.click(await screen.findByRole('button', { name: 'Locate...' }));

    expect(await screen.findByRole('radio')).toBeChecked();
    expect(mocks.unregister).not.toHaveBeenCalled();
    expect(mocks.saveSettings).not.toHaveBeenCalled();
    expect(mocks.saveDefaults).not.toHaveBeenCalled();
  });

  it('leaves the old registration available to retry when saving the default fails', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    mocks.saveDefaults.mockRejectedValueOnce(new Error('save failed'));
    const user = userEvent.setup();
    render(<LocalInferenceSettings />, { wrapper: IntlTestWrapper });
    await user.click(await screen.findByRole('button', { name: 'Locate...' }));

    await waitFor(() => expect(consoleError).toHaveBeenCalled());
    expect(mocks.unregister).not.toHaveBeenCalled();
    expect(mocks.defaultModel).toBe(oldId);
    expect(screen.getByRole('button', { name: 'Locate...' })).toBeVisible();
  });
});
