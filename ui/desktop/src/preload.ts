import Electron, { contextBridge, ipcRenderer, webUtils } from 'electron';
import type { AcpConnectionInfo } from './gooseServeLeaseRegistry';
import { Recipe } from './recipe';
import type { GooseApp } from './types/apps';
import type { StartRecipePayload } from './types/recipeDeepLink';
import type { Settings, SettingKey } from './utils/settings';
import { defaultSettings } from './utils/settings';
import type { OpenExternalUrlResult } from './utils/urlSecurity';
import type {
  WorkspaceDocumentContent,
  WorkspaceDocumentSummary,
} from './utils/workspaceDocuments';
import type { HistoryChangedEvent } from './history/historyTypes';
import type {
  MatterAnnotationsChangedEvent,
  MatterChangedEvent,
  MatterElectronAPI,
  MatterFilesChangedEvent,
} from './matter/types';
import type { CliProviderSnapshot, CliProvidersElectronAPI } from './cliProviders/types';
import type { UsageElectronAPI } from './usage/types';

// Mapping from settings keys to their old localStorage keys for lazy migration
const localStorageKeyMap: Partial<Record<SettingKey, string>> = {
  theme: 'theme',
  useSystemTheme: 'use_system_theme',
  responseStyle: 'response_style',
  showPricing: 'show_pricing',
  seenAnnouncementIds: 'seenAnnouncementIds',
};

// Parse localStorage value based on the setting key
function parseLocalStorageValue<K extends SettingKey>(
  key: K,
  rawValue: string
): Settings[K] | null {
  try {
    switch (key) {
      case 'theme':
        return (rawValue === 'dark' || rawValue === 'light' ? rawValue : null) as Settings[K];
      case 'useSystemTheme':
        return (rawValue === 'true') as unknown as Settings[K];
      case 'responseStyle':
        return rawValue as Settings[K];
      case 'showPricing':
        return (rawValue === 'true') as unknown as Settings[K];
      case 'seenAnnouncementIds':
        return JSON.parse(rawValue) as Settings[K];
      default:
        return null;
    }
  } catch {
    return null;
  }
}

interface NotificationData {
  title: string;
  body: string;
}

interface MessageBoxOptions {
  type?: 'none' | 'info' | 'error' | 'question' | 'warning';
  buttons?: string[];
  defaultId?: number;
  title?: string;
  message: string;
  detail?: string;
}

interface MessageBoxResponse {
  response: number;
  checkboxChecked?: boolean;
}

interface SaveDialogOptions {
  title?: string;
  defaultPath?: string;
  buttonLabel?: string;
  filters?: Array<{ name: string; extensions: string[] }>;
  message?: string;
  nameFieldLabel?: string;
  showsTagField?: boolean;
}

interface SaveDialogResponse {
  canceled: boolean;
  filePath?: string;
}

interface FileResponse {
  file: string;
  filePath: string;
  error: string | null;
  found: boolean;
}

const config = JSON.parse(process.argv.find((arg) => arg.startsWith('{')) || '{}');

interface UpdaterEvent {
  event: string;
  data?: unknown;
}

export interface CreateChatWindowOptions {
  query?: string;
  dir?: string;
  version?: string;
  resumeSessionId?: string;
  viewType?: string;
  recipeId?: string;
}

// Define the API types in a single place
type ElectronAPI = {
  platform: string;
  arch: string;
  reactReady: () => void;
  getConfig: () => Record<string, unknown>;
  hideWindow: () => void;
  directoryChooser: () => Promise<Electron.OpenDialogReturnValue>;
  createChatWindow: (options?: CreateChatWindowOptions) => void;
  logInfo: (txt: string) => void;
  showNotification: (data: NotificationData) => void;
  showMessageBox: (options: MessageBoxOptions) => Promise<MessageBoxResponse>;
  showSaveDialog: (options: SaveDialogOptions) => Promise<SaveDialogResponse>;
  reloadApp: () => void;
  checkForOllama: () => Promise<boolean>;
  selectFileOrDirectory: (defaultPath?: string) => Promise<string | null>;
  selectImportSessionFile: () => Promise<{
    filePath: string;
    contents: string;
    error?: string;
  } | null>;
  getBinaryPath: (binaryName: string) => Promise<string>;
  selectRecipeFile: () => Promise<FileResponse | null>;
  readGoosehints: () => Promise<FileResponse>;
  writeGoosehints: (content: string) => Promise<boolean>;
  writeFile: (directory: string, content: string) => Promise<boolean>;
  ensureDirectory: (dirPath: string) => Promise<boolean>;
  listFiles: (dirPath: string, extension?: string) => Promise<string[]>;
  getAllowedExtensions: () => Promise<string[] | null>;
  getPathForFile: (file: File) => string;
  setMenuBarIcon: (show: boolean) => Promise<boolean>;
  getMenuBarIconState: () => Promise<boolean>;
  setDockIcon: (show: boolean) => Promise<boolean>;
  getDockIconState: () => Promise<boolean>;
  getSetting: <K extends SettingKey>(key: K) => Promise<Settings[K]>;
  setSetting: <K extends SettingKey>(key: K, value: Settings[K]) => Promise<void>;
  getSecretKey: () => Promise<string | null>;
  getAcpUrl: () => Promise<string | null>;
  getAcpConnectionInfo: () => Promise<AcpConnectionInfo | null>;
  setWakelock: (enable: boolean) => Promise<boolean>;
  getWakelockState: () => Promise<boolean>;
  setSpellcheck: (enable: boolean) => Promise<boolean>;
  getSpellcheckState: () => Promise<boolean>;
  openNotificationsSettings: () => Promise<boolean>;
  isAnyWindowFocused: () => Promise<boolean>;
  getIsFullScreen: () => Promise<boolean>;
  on: (
    channel: string,
    callback: (event: Electron.IpcRendererEvent, ...args: unknown[]) => void
  ) => () => void;
  emit: (channel: string, ...args: unknown[]) => void;
  broadcastThemeChange: (themeData: {
    mode: string;
    useSystemTheme: boolean;
    theme: string;
    tokensUpdated?: boolean;
  }) => void;
  openExternal: (url: string) => Promise<OpenExternalUrlResult>;
  // Update-related functions
  getVersion: () => string;
  checkForUpdates: () => Promise<{ updateInfo: unknown; error: string | null }>;
  downloadUpdate: () => Promise<{ success: boolean; error: string | null }>;
  installUpdate: () => Promise<{ success: boolean; error: string | null }>;
  restartApp: () => void;
  onUpdaterEvent: (callback: (event: UpdaterEvent) => void) => void;
  getUpdateState: () => Promise<{ updateAvailable: boolean; latestVersion?: string } | null>;
  isUsingGitHubFallback: () => Promise<boolean>;
  getAutoDownloadDisabled: () => Promise<boolean>;
  // Recipe warning functions
  onStartRecipe: (callback: (payload: StartRecipePayload) => void) => () => void;
  closeWindow: () => void;
  hasAcceptedRecipeBefore: (recipe: Recipe) => Promise<boolean>;
  recordRecipeHash: (recipe: Recipe) => Promise<boolean>;
  openDirectoryInExplorer: (directoryPath: string) => Promise<boolean>;
  listWorkspaceDocuments: (dirPath: string) => Promise<WorkspaceDocumentSummary[]>;
  readWorkspaceDocument: (dirPath: string, filePath: string) => Promise<WorkspaceDocumentContent>;
  openWorkspaceDocumentExternal: (
    dirPath: string,
    filePath: string
  ) => Promise<{ ok: boolean; error?: string }>;
  revealWorkspaceDocument: (
    dirPath: string,
    filePath: string
  ) => Promise<{ ok: boolean; error?: string }>;
  launchApp: (app: GooseApp) => Promise<void>;
  refreshApp: (app: GooseApp) => Promise<void>;
  closeApp: (appName: string) => Promise<void>;
  addRecentDir: (dir: string) => Promise<boolean>;
  listRecentDirs: () => Promise<string[]>;
  listGitWorktreeDirs: (dir: string) => Promise<string[]>;
  getGitBranchInfo: (dir: string) => Promise<{ branch: string } | null>;
  listGitBranches: (dir: string) => Promise<string[]>;
  switchGitBranch: (dir: string, branch: string) => Promise<{ success: boolean; error?: string }>;
  matter: MatterElectronAPI;
  cliProviders: CliProvidersElectronAPI;
  usage: UsageElectronAPI;
};

type AppConfigAPI = {
  get: (key: string) => unknown;
  getAll: () => Record<string, unknown>;
};

const electronAPI: ElectronAPI = {
  platform: process.platform,
  arch: process.arch,
  reactReady: () => ipcRenderer.send('react-ready'),
  getConfig: () => {
    if (!config || Object.keys(config).length === 0) {
      console.warn(
        'No config provided by main process. This may indicate an initialization issue.'
      );
    }
    return config;
  },
  hideWindow: () => ipcRenderer.send('hide-window'),
  directoryChooser: () => ipcRenderer.invoke('directory-chooser'),
  createChatWindow: (options?: CreateChatWindowOptions) =>
    ipcRenderer.send('create-chat-window', options || {}),
  logInfo: (txt: string) => ipcRenderer.send('logInfo', txt),
  showNotification: (data: NotificationData) => ipcRenderer.send('notify', data),
  showMessageBox: (options: MessageBoxOptions) => ipcRenderer.invoke('show-message-box', options),
  showSaveDialog: (options: SaveDialogOptions) => ipcRenderer.invoke('show-save-dialog', options),
  reloadApp: () => ipcRenderer.send('reload-app'),
  checkForOllama: () => ipcRenderer.invoke('check-ollama'),

  selectFileOrDirectory: (defaultPath?: string) =>
    ipcRenderer.invoke('select-file-or-directory', defaultPath),
  selectImportSessionFile: () => ipcRenderer.invoke('select-import-session-file'),
  getBinaryPath: (binaryName: string) => ipcRenderer.invoke('get-binary-path', binaryName),
  selectRecipeFile: () => ipcRenderer.invoke('select-recipe-file'),
  readGoosehints: () => ipcRenderer.invoke('read-goosehints'),
  writeGoosehints: (content: string) => ipcRenderer.invoke('write-goosehints', content),
  writeFile: (filePath: string, content: string) =>
    ipcRenderer.invoke('write-file', filePath, content),
  ensureDirectory: (dirPath: string) => ipcRenderer.invoke('ensure-directory', dirPath),
  listFiles: (dirPath: string, extension?: string) =>
    ipcRenderer.invoke('list-files', dirPath, extension),
  getPathForFile: (file: File) => webUtils.getPathForFile(file),
  getAllowedExtensions: () => ipcRenderer.invoke('get-allowed-extensions'),
  setMenuBarIcon: (show: boolean) => ipcRenderer.invoke('set-menu-bar-icon', show),
  getMenuBarIconState: () => ipcRenderer.invoke('get-menu-bar-icon-state'),
  setDockIcon: (show: boolean) => ipcRenderer.invoke('set-dock-icon', show),
  getDockIconState: () => ipcRenderer.invoke('get-dock-icon-state'),
  getSetting: async <K extends SettingKey>(key: K): Promise<Settings[K]> => {
    try {
      // Check for localStorage value first (lazy migration)
      const localStorageKey = localStorageKeyMap[key];
      if (localStorageKey) {
        const rawValue = localStorage.getItem(localStorageKey);
        if (rawValue !== null) {
          const parsed = parseLocalStorageValue(key, rawValue);
          if (parsed !== null) {
            return parsed;
          }
        }
      }
      return await ipcRenderer.invoke('get-setting', key);
    } catch (error) {
      console.error(`Failed to get setting '${key}', using default`, error);
      return defaultSettings[key];
    }
  },
  setSetting: async <K extends SettingKey>(key: K, value: Settings[K]): Promise<void> => {
    // Clear any localStorage version when writing
    const localStorageKey = localStorageKeyMap[key];
    if (localStorageKey) {
      localStorage.removeItem(localStorageKey);
    }
    return ipcRenderer.invoke('set-setting', key, value);
  },
  getSecretKey: () => ipcRenderer.invoke('get-secret-key'),
  getAcpUrl: () => ipcRenderer.invoke('get-acp-url'),
  getAcpConnectionInfo: () => ipcRenderer.invoke('get-acp-connection-info'),
  setWakelock: (enable: boolean) => ipcRenderer.invoke('set-wakelock', enable),
  getWakelockState: () => ipcRenderer.invoke('get-wakelock-state'),
  setSpellcheck: (enable: boolean) => ipcRenderer.invoke('set-spellcheck', enable),
  getSpellcheckState: () => ipcRenderer.invoke('get-spellcheck-state'),
  openNotificationsSettings: () => ipcRenderer.invoke('open-notifications-settings'),
  isAnyWindowFocused: () => ipcRenderer.invoke('is-any-window-focused'),
  getIsFullScreen: () => ipcRenderer.invoke('get-is-fullscreen'),
  on: (
    channel: string,
    callback: (event: Electron.IpcRendererEvent, ...args: unknown[]) => void
  ) => {
    const listener: typeof callback = (event, ...args) => callback(event, ...args);
    ipcRenderer.on(channel, listener);
    return () => {
      ipcRenderer.removeListener(channel, listener);
    };
  },
  emit: (channel: string, ...args: unknown[]) => {
    ipcRenderer.emit(channel, ...args);
  },
  broadcastThemeChange: (themeData: {
    mode: string;
    useSystemTheme: boolean;
    theme: string;
    tokensUpdated?: boolean;
  }) => {
    ipcRenderer.send('broadcast-theme-change', themeData);
  },
  openExternal: (url: string): Promise<OpenExternalUrlResult> => {
    return ipcRenderer.invoke('open-external', url);
  },
  getVersion: (): string => {
    return config.GOOSE_VERSION || ipcRenderer.sendSync('get-app-version') || '';
  },
  checkForUpdates: (): Promise<{ updateInfo: unknown; error: string | null }> => {
    return ipcRenderer.invoke('check-for-updates');
  },
  downloadUpdate: (): Promise<{ success: boolean; error: string | null }> => {
    return ipcRenderer.invoke('download-update');
  },
  installUpdate: (): Promise<{ success: boolean; error: string | null }> => {
    return ipcRenderer.invoke('install-update');
  },
  restartApp: (): void => {
    ipcRenderer.send('restart-app');
  },
  onUpdaterEvent: (callback: (event: UpdaterEvent) => void): void => {
    ipcRenderer.on('updater-event', (_event, data) => callback(data));
  },
  getUpdateState: (): Promise<{ updateAvailable: boolean; latestVersion?: string } | null> => {
    return ipcRenderer.invoke('get-update-state');
  },
  isUsingGitHubFallback: (): Promise<boolean> => {
    return ipcRenderer.invoke('is-using-github-fallback');
  },
  getAutoDownloadDisabled: (): Promise<boolean> => {
    return ipcRenderer.invoke('get-auto-download-disabled');
  },
  onStartRecipe: (callback) => {
    const listener = (_event: Electron.IpcRendererEvent, payload: StartRecipePayload) => {
      callback(payload);
    };
    ipcRenderer.on('start-recipe', listener);
    return () => {
      ipcRenderer.off('start-recipe', listener);
    };
  },
  closeWindow: () => ipcRenderer.send('close-window'),
  hasAcceptedRecipeBefore: (recipe: Recipe) =>
    ipcRenderer.invoke('has-accepted-recipe-before', recipe),
  recordRecipeHash: (recipe: Recipe) => ipcRenderer.invoke('record-recipe-hash', recipe),
  openDirectoryInExplorer: (directoryPath: string) =>
    ipcRenderer.invoke('open-directory-in-explorer', directoryPath),
  listWorkspaceDocuments: (dirPath: string) =>
    ipcRenderer.invoke('list-workspace-documents', dirPath),
  readWorkspaceDocument: (dirPath: string, filePath: string) =>
    ipcRenderer.invoke('read-workspace-document', dirPath, filePath),
  openWorkspaceDocumentExternal: (dirPath: string, filePath: string) =>
    ipcRenderer.invoke('open-workspace-document-external', dirPath, filePath),
  revealWorkspaceDocument: (dirPath: string, filePath: string) =>
    ipcRenderer.invoke('reveal-workspace-document', dirPath, filePath),
  launchApp: (app: GooseApp) => ipcRenderer.invoke('launch-app', app),
  refreshApp: (app: GooseApp) => ipcRenderer.invoke('refresh-app', app),
  closeApp: (appName: string) => ipcRenderer.invoke('close-app', appName),
  addRecentDir: (dir: string) => ipcRenderer.invoke('add-recent-dir', dir),
  listRecentDirs: () => ipcRenderer.invoke('list-recent-dirs'),
  listGitWorktreeDirs: (dir: string) => ipcRenderer.invoke('list-git-worktree-dirs', dir),
  getGitBranchInfo: (dir: string) => ipcRenderer.invoke('get-git-branch-info', dir),
  listGitBranches: (dir: string) => ipcRenderer.invoke('list-git-branches', dir),
  switchGitBranch: (dir: string, branch: string) =>
    ipcRenderer.invoke('switch-git-branch', dir, branch),
  matter: {
    checkFolder: (folderPath) => ipcRenderer.invoke('matter:check-folder', folderPath),
    initMatter: (folderPath, options) => ipcRenderer.invoke('matter:init', folderPath, options),
    openMatter: (folderPath) => ipcRenderer.invoke('matter:open', folderPath),
    listRecent: () => ipcRenderer.invoke('matter:list-recent'),
    listJobs: (folderPath) => ipcRenderer.invoke('matter:list-jobs', folderPath),
    createJob: (folderPath, input) => ipcRenderer.invoke('matter:create-job', folderPath, input),
    renameJob: (folderPath, jobId, newTitle) =>
      ipcRenderer.invoke('matter:rename-job', folderPath, jobId, newTitle),
    updateJobState: (folderPath, jobId, state) =>
      ipcRenderer.invoke('matter:update-job-state', folderPath, jobId, state),
    addJobDocument: (folderPath, jobId, relativePath) =>
      ipcRenderer.invoke('matter:add-job-document', folderPath, jobId, relativePath),
    removeJobDocument: (folderPath, jobId, relativePath) =>
      ipcRenderer.invoke('matter:remove-job-document', folderPath, jobId, relativePath),
    getPersonJobState: (matterId, jobId) =>
      ipcRenderer.invoke('matter:get-person-job-state', matterId, jobId),
    addJobChat: (matterId, jobId, chatId, setActive = true) =>
      ipcRenderer.invoke('matter:add-job-chat', matterId, jobId, chatId, setActive),
    setActiveJobChat: (matterId, jobId, chatId) =>
      ipcRenderer.invoke('matter:set-active-job-chat', matterId, jobId, chatId),
    removeJobChat: (matterId, jobId, chatId) =>
      ipcRenderer.invoke('matter:remove-job-chat', matterId, jobId, chatId),
    saveArrangement: (matterId, jobId, arrangement) =>
      ipcRenderer.invoke('matter:save-arrangement', matterId, jobId, arrangement),
    setLastJob: (folderPath, jobId) => ipcRenderer.invoke('matter:set-last-job', folderPath, jobId),
    removeRecent: (folderPath) => ipcRenderer.invoke('matter:remove-recent', folderPath),
    unwatch: () => ipcRenderer.invoke('matter:unwatch'),
    onMatterChanged: (callback) => {
      const listener = (_event: Electron.IpcRendererEvent, payload: MatterChangedEvent) => {
        callback(payload);
      };
      ipcRenderer.on('matter:changed', listener);
      return () => {
        ipcRenderer.removeListener('matter:changed', listener);
      };
    },
    listFiles: (folderPath) => ipcRenderer.invoke('matter:list-files', folderPath),
    getFileUrl: (folderPath, relativePath) =>
      ipcRenderer.invoke('matter:get-file-url', folderPath, relativePath),
    readFileBytes: (folderPath, relativePath) =>
      ipcRenderer.invoke('matter:read-file-bytes', folderPath, relativePath),
    readDocxHtml: (folderPath, relativePath) =>
      ipcRenderer.invoke('matter:read-docx-html', folderPath, relativePath),
    readTextFile: (folderPath, relativePath) =>
      ipcRenderer.invoke('matter:read-text-file', folderPath, relativePath),
    openInExternalApp: (folderPath, relativePath) =>
      ipcRenderer.invoke('matter:open-in-external-app', folderPath, relativePath),
    onMatterFilesChanged: (callback) => {
      const listener = (_event: Electron.IpcRendererEvent, payload: MatterFilesChangedEvent) => {
        callback(payload);
      };
      ipcRenderer.on('matter:files-changed', listener);
      return () => {
        ipcRenderer.removeListener('matter:files-changed', listener);
      };
    },
    pickAndImportFiles: (folderPath, jobId) =>
      ipcRenderer.invoke('matter:pick-and-import-files', folderPath, jobId),
    importFiles: (folderPath, files, jobId) => {
      // Only real dropped files have a path. A File made in the page has none and is left out.
      const sourcePaths = Array.from(files ?? [])
        .map((file) => {
          try {
            return webUtils.getPathForFile(file);
          } catch {
            return '';
          }
        })
        .filter((sourcePath): sourcePath is string => Boolean(sourcePath));
      return ipcRenderer.invoke('matter:import-files', folderPath, sourcePaths, jobId);
    },
    listAnnotations: (folderPath, documentFilter) =>
      ipcRenderer.invoke('matter:list-annotations', folderPath, documentFilter),
    getAnnotation: (folderPath, id) => ipcRenderer.invoke('matter:get-annotation', folderPath, id),
    createAnnotation: (folderPath, input) =>
      ipcRenderer.invoke('matter:create-annotation', folderPath, input),
    replyAnnotation: (folderPath, id, reply) =>
      ipcRenderer.invoke('matter:reply-annotation', folderPath, id, reply),
    resolveAnnotation: (folderPath, id, resolvedBy) =>
      ipcRenderer.invoke('matter:resolve-annotation', folderPath, id, resolvedBy),
    reopenAnnotation: (folderPath, id) =>
      ipcRenderer.invoke('matter:reopen-annotation', folderPath, id),
    getFileSha256: (folderPath, relativePath) =>
      ipcRenderer.invoke('matter:get-file-sha256', folderPath, relativePath),
    onMatterAnnotationsChanged: (callback) => {
      const listener = (
        _event: Electron.IpcRendererEvent,
        payload: MatterAnnotationsChangedEvent
      ) => {
        callback(payload);
      };
      ipcRenderer.on('matter:annotations-changed', listener);
      return () => {
        ipcRenderer.removeListener('matter:annotations-changed', listener);
      };
    },
    listFileHistory: (relativePath) => ipcRenderer.invoke('history:list', relativePath),
    readFileVersion: (versionId, relativePath) =>
      ipcRenderer.invoke('history:read-version', versionId, relativePath),
    restoreFileVersion: (versionId, relativePath) =>
      ipcRenderer.invoke('history:restore', versionId, relativePath),
    getHistoryStats: () => ipcRenderer.invoke('history:stats'),
    takeHistorySnapshot: (input) => ipcRenderer.invoke('history:snapshot', input),
    onHistoryChanged: (callback) => {
      const listener = (_event: Electron.IpcRendererEvent, payload: HistoryChangedEvent) => {
        callback(payload);
      };
      ipcRenderer.on('history:changed', listener);
      return () => {
        ipcRenderer.removeListener('history:changed', listener);
      };
    },
    readBasis: () => ipcRenderer.invoke('basis:read'),
    markBasisSource: (relativePath) => ipcRenderer.invoke('basis:mark-source', relativePath),
    saveBasisChoice: (choice) => ipcRenderer.invoke('basis:save-choice', choice),
    removeBasisChoice: (document, key) => ipcRenderer.invoke('basis:remove-choice', document, key),
    saveBasisAnswer: (folderPath, answer) =>
      ipcRenderer.invoke('basis:save-answer', folderPath, answer),
    writeBasisTable: (claimsPath, docx) =>
      ipcRenderer.invoke('basis:write-table', claimsPath, docx),
    readDocxRedline: (relativePath) => ipcRenderer.invoke('docx:read-redline', relativePath),
    acceptDocxChanges: (relativePath, revisionIds, options) =>
      ipcRenderer.invoke('docx:accept-changes', relativePath, revisionIds, options),
    rejectDocxChanges: (relativePath, revisionIds, options) =>
      ipcRenderer.invoke('docx:reject-changes', relativePath, revisionIds, options),
    checkFilingGate: (relativePaths) => ipcRenderer.invoke('filing:check-gate', relativePaths),
    makeFilingPair: (relativePath, baselineVersionId) =>
      ipcRenderer.invoke('filing:make-pair', relativePath, baselineVersionId),
    verifyFilingPdfs: (input) => ipcRenderer.invoke('filing:verify-pdfs', input),
    keepView: (name) => ipcRenderer.invoke('views:keep', name),
    listKeptViews: () => ipcRenderer.invoke('views:list-kept'),
    getDarklineStatus: () => ipcRenderer.invoke('darkline:status'),
    ocrPdfPage: (relativePath, pageNumber) =>
      ipcRenderer.invoke('darkline:ocr-page', { relativePath, pageNumber }),
    diffPdfVersion: (versionId, relativePath) =>
      ipcRenderer.invoke('darkline:diff-pdf', { versionId, relativePath }),
  },
  cliProviders: {
    probe: (providerId, options) => ipcRenderer.invoke('cli-providers:probe', providerId, options),
    probeAll: (options) => ipcRenderer.invoke('cli-providers:probe-all', options),
    install: (providerId) => ipcRenderer.invoke('cli-providers:install', providerId),
    cancelInstall: (providerId) => ipcRenderer.invoke('cli-providers:cancel-install', providerId),
    startLogin: (providerId, methodId) =>
      ipcRenderer.invoke('cli-providers:start-login', providerId, methodId),
    submitLoginCode: (providerId, code) =>
      ipcRenderer.invoke('cli-providers:submit-login-code', providerId, code),
    cancelLogin: (providerId) => ipcRenderer.invoke('cli-providers:cancel-login', providerId),
    logout: (providerId) => ipcRenderer.invoke('cli-providers:logout', providerId),
    checkUpdate: (providerId, options) =>
      ipcRenderer.invoke('cli-providers:check-update', providerId, options),
    runUpdate: (providerId) => ipcRenderer.invoke('cli-providers:run-update', providerId),
    onStateChange: (callback) => {
      const listener = (_event: Electron.IpcRendererEvent, snapshot: CliProviderSnapshot) => {
        callback(snapshot);
      };
      ipcRenderer.on('cli-providers:state', listener);
      return () => {
        ipcRenderer.removeListener('cli-providers:state', listener);
      };
    },
  },
  usage: {
    getSummary: (input) => ipcRenderer.invoke('usage:get-summary', input),
    getLimits: (options) => ipcRenderer.invoke('usage:get-limits', options),
  },
};

function getAppLocale(): unknown {
  try {
    return ipcRenderer.sendSync('get-app-locale') ?? config.GOOSE_LOCALE;
  } catch {
    return config.GOOSE_LOCALE;
  }
}

const appConfigAPI: AppConfigAPI = {
  get: (key: string) => (key === 'GOOSE_LOCALE' ? getAppLocale() : config[key]),
  getAll: () => ({ ...config, GOOSE_LOCALE: getAppLocale() }),
};

// Expose the APIs
contextBridge.exposeInMainWorld('electron', electronAPI);
contextBridge.exposeInMainWorld('appConfig', appConfigAPI);

// Type declaration for TypeScript
declare global {
  interface Window {
    electron: ElectronAPI;
    appConfig: AppConfigAPI;
  }
}
