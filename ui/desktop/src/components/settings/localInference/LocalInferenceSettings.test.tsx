import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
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
    vi.resetAllMocks();
    window.electron.ggufFilePicker = mocks.pickFile;
    mocks.defaultModel = oldId;
    mocks.list.mockResolvedValueOnce([model(oldId, 'Unavailable')]);
    mocks.pickFile.mockResolvedValue(newId);
    mocks.register.mockResolvedValue(newId);
    mocks.unregister.mockResolvedValue(undefined);
    mocks.readSettings.mockResolvedValue(settings);
    mocks.readDefaults.mockImplementation(async () => ({
      providerId: 'local',
      modelId: mocks.defaultModel,
    }));
    mocks.saveDefaults.mockImplementation(async (_providerId, modelId: string) => {
      mocks.defaultModel = modelId;
    });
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

  it('rejects an already registered replacement before changing settings or the default', async () => {
    const duplicate = 'That GGUF file is already registered. Choose a different file.';
    mocks.list
      .mockReset()
      .mockResolvedValueOnce([model(oldId, 'Unavailable'), model(newId, 'Downloaded')]);
    mocks.register.mockImplementationOnce(async (_path: string, replacingModelId?: string) => {
      if (replacingModelId === oldId) {
        throw Object.assign(new Error('Invalid params'), { data: duplicate });
      }
      return newId;
    });
    const user = userEvent.setup();
    render(<LocalInferenceSettings />, { wrapper: IntlTestWrapper });
    await user.click(await screen.findByRole('button', { name: 'Locate...' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(duplicate);
    expect(mocks.register).toHaveBeenCalledWith(newId, oldId);
    expect(mocks.saveSettings).not.toHaveBeenCalled();
    expect(mocks.saveDefaults).not.toHaveBeenCalled();
    expect(mocks.unregister).not.toHaveBeenCalled();
    expect(mocks.defaultModel).toBe(oldId);
    expect(screen.getByRole('button', { name: 'Locate...' })).toBeVisible();
  });

  it('leaves the old registration available to retry when saving the default fails', async () => {
    mocks.saveDefaults.mockRejectedValueOnce(new Error('save failed'));
    mocks.list.mockResolvedValueOnce([model(newId, 'Downloaded')]);
    const user = userEvent.setup();
    render(<LocalInferenceSettings />, { wrapper: IntlTestWrapper });
    const locate = await screen.findByRole('button', { name: 'Locate...' });
    await user.click(locate);

    expect(await screen.findByRole('alert')).toHaveTextContent('save failed');
    expect(mocks.unregister).toHaveBeenCalledWith(newId);
    expect(mocks.unregister).not.toHaveBeenCalledWith(oldId);
    expect(mocks.defaultModel).toBe(oldId);

    await user.click(locate);
    expect(await screen.findByRole('radio')).toBeChecked();
    expect(mocks.unregister).toHaveBeenCalledWith(oldId);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('keeps the replacement registered if a save error arrives after the default changed', async () => {
    mocks.saveDefaults.mockImplementationOnce(async (_providerId, modelId: string) => {
      mocks.defaultModel = modelId;
      throw new Error('response lost');
    });
    const user = userEvent.setup();
    render(<LocalInferenceSettings />, { wrapper: IntlTestWrapper });
    await user.click(await screen.findByRole('button', { name: 'Locate...' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('response lost');
    expect(mocks.defaultModel).toBe(newId);
    expect(mocks.unregister).not.toHaveBeenCalled();
  });
});
