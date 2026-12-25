export type ManagedCliProviderId = 'claude-acp' | 'antigravity-acp' | 'vibe-acp';

export const MANAGED_CLI_PROVIDER_IDS: readonly ManagedCliProviderId[] = [
  'claude-acp',
  'antigravity-acp',
  'vibe-acp',
] as const;

export function isManagedCliProvider(id: string): id is ManagedCliProviderId {
  return (MANAGED_CLI_PROVIDER_IDS as readonly string[]).includes(id);
}

export type CliInstallPhase =
  | 'idle'
  | 'downloading'
  | 'verifying'
  | 'succeeded'
  | 'failed'
  | 'cancelled';

export type CliAuthPhase =
  | 'idle'
  | 'starting'
  | 'waiting'
  | 'verifying'
  | 'succeeded'
  | 'failed'
  | 'cancelled';

export type CliUpdatePhase = 'idle' | 'checking' | 'updating' | 'succeeded' | 'failed';

export type CliInstallSource = 'native' | 'package_manager' | 'unknown';

export type CliAuthStatus = 'authenticated' | 'unauthenticated' | 'unknown';

export interface CliAuthMethod {
  id: string;
  name: string;
  description: string;
}

export interface CliInstallState {
  phase: CliInstallPhase;
  message: string | null;
}

export interface CliAuthState {
  phase: CliAuthPhase;
  authorizationUrl: string | null;
  acceptsCode: boolean;
  message: string | null;
}

export interface CliUpdateState {
  phase: CliUpdatePhase;
  message: string | null;
}

export interface CliProviderSnapshot {
  providerId: ManagedCliProviderId;
  displayName: string;
  installed: boolean;
  adapterInstalled: boolean;
  binaryPath: string | null;
  installSource: CliInstallSource;
  currentVersion: string | null;
  latestVersion: string | null;
  updateAvailable: boolean;
  canOneClickUpdate: boolean;
  manualUpdateHint: string | null;
  docsUrl: string;
  installCommand: string;
  authStatus: CliAuthStatus;
  accountLabel: string | null;
  authMethods: CliAuthMethod[];
  canLogout: boolean;
  install: CliInstallState;
  auth: CliAuthState;
  update: CliUpdateState;
}

export interface CliProvidersElectronAPI {
  probe: (
    providerId: ManagedCliProviderId,
    options?: { checkUpdates?: boolean }
  ) => Promise<CliProviderSnapshot>;
  probeAll: (options?: { checkUpdates?: boolean }) => Promise<CliProviderSnapshot[]>;
  install: (providerId: ManagedCliProviderId) => Promise<CliProviderSnapshot>;
  cancelInstall: (providerId: ManagedCliProviderId) => Promise<CliProviderSnapshot>;
  startLogin: (
    providerId: ManagedCliProviderId,
    methodId?: string
  ) => Promise<CliProviderSnapshot>;
  submitLoginCode: (
    providerId: ManagedCliProviderId,
    code: string
  ) => Promise<CliProviderSnapshot>;
  cancelLogin: (providerId: ManagedCliProviderId) => Promise<CliProviderSnapshot>;
  logout: (providerId: ManagedCliProviderId) => Promise<CliProviderSnapshot>;
  checkUpdate: (
    providerId: ManagedCliProviderId,
    options?: { force?: boolean }
  ) => Promise<CliProviderSnapshot>;
  runUpdate: (providerId: ManagedCliProviderId) => Promise<CliProviderSnapshot>;
  onStateChange: (callback: (snapshot: CliProviderSnapshot) => void) => () => void;
}
