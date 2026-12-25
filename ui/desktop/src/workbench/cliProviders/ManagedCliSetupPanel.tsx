import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowUpCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Copy,
  Download,
  ExternalLink,
  LoaderCircle,
  LogIn,
  LogOut,
  RefreshCw,
} from 'lucide-react';
import { acpEnableProvider, acpRefreshProviderDetails } from '../../acp/providers';
import type { CliProviderSnapshot, ManagedCliProviderId } from '../../cliProviders/types';
import type { ProviderDetails } from '../../types/providers';
import { errorMessage } from '../../utils/conversionUtils';
import { Button } from '../../components/ui/button';
import { Input } from '../../components/ui/input';

interface ManagedCliSetupPanelProps {
  provider: ProviderDetails;
  providerId: ManagedCliProviderId;
  actionLabel: string;
  removeLabel?: string;
  onConfigured: (provider: ProviderDetails) => void | Promise<void>;
  onRemove?: () => void;
  onError: (message: string | null) => void;
}

function wasAborted(error: unknown): boolean {
  return error instanceof DOMException && error.name === 'AbortError';
}

export default function ManagedCliSetupPanel({
  provider,
  providerId,
  actionLabel,
  removeLabel,
  onConfigured,
  onRemove,
  onError,
}: ManagedCliSetupPanelProps) {
  const api = window.electron?.cliProviders;
  const [cli, setCli] = useState<CliProviderSnapshot | null>(null);
  const [probing, setProbing] = useState(true);
  const [selectedMethod, setSelectedMethod] = useState<string>('');
  const [codeInput, setCodeInput] = useState('');
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [showManualCmd, setShowManualCmd] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  const [acpStatus, setAcpStatus] = useState<ProviderDetails>(provider);
  const [checkingAcp, setCheckingAcp] = useState(false);
  const [acpChecked, setAcpChecked] = useState(false);
  const [acpError, setAcpError] = useState<string | null>(null);
  const [enabling, setEnabling] = useState(false);
  const acpRequest = useRef<AbortController | null>(null);

  const startAcpRequest = useCallback(() => {
    acpRequest.current?.abort();
    const controller = new AbortController();
    acpRequest.current = controller;
    return controller;
  }, []);

  const checkAcpReadiness = useCallback(async () => {
    const controller = startAcpRequest();
    setCheckingAcp(true);
    setAcpChecked(false);
    setAcpError(null);
    onError(null);
    try {
      const result = await acpRefreshProviderDetails(provider.name, controller.signal);
      setAcpStatus(result.provider);
      setAcpChecked(result.connectionChecked);
      setAcpError(result.readinessError);
    } catch (error) {
      if (!wasAborted(error)) {
        const msg = errorMessage(error);
        setAcpError(msg);
        onError(msg);
      }
    } finally {
      if (!controller.signal.aborted) setCheckingAcp(false);
    }
  }, [onError, provider.name, startAcpRequest]);

  useEffect(() => {
    if (!api) {
      setProbing(false);
      return;
    }
    let cancelled = false;
    setProbing(true);
    const unsubscribe = api.onStateChange((snapshot) => {
      if (!cancelled && snapshot.providerId === providerId) {
        setCli(snapshot);
      }
    });
    void api
      .probe(providerId, { checkUpdates: true })
      .then((snapshot) => {
        if (cancelled) return;
        setCli(snapshot);
        if (snapshot.authMethods.length > 0) {
          setSelectedMethod((prev) => prev || snapshot.authMethods[0].id);
        }
      })
      .catch((error) => {
        if (!cancelled) setLocalError(errorMessage(error));
      })
      .finally(() => {
        if (!cancelled) setProbing(false);
      });

    return () => {
      cancelled = true;
      unsubscribe();
      acpRequest.current?.abort();
    };
  }, [api, providerId]);

  const readyForAcp = Boolean(
    cli && cli.installed && cli.adapterInstalled && cli.authStatus === 'authenticated'
  );
  const prevReadyForAcp = useRef(false);

  useEffect(() => {
    if (readyForAcp && !prevReadyForAcp.current) {
      void checkAcpReadiness();
    }
    prevReadyForAcp.current = readyForAcp;
  }, [readyForAcp, checkAcpReadiness]);

  const installActive = cli?.install.phase === 'downloading' || cli?.install.phase === 'verifying';
  const authActive =
    cli?.auth.phase === 'starting' ||
    cli?.auth.phase === 'waiting' ||
    cli?.auth.phase === 'verifying';
  const updateActive = cli?.update.phase === 'checking' || cli?.update.phase === 'updating';
  const busy = probing || installActive || updateActive || enabling;

  const handleInstall = async () => {
    if (!api) return;
    setLocalError(null);
    onError(null);
    try {
      const next = await api.install(providerId);
      setCli(next);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleCancelInstall = async () => {
    if (!api) return;
    setLocalError(null);
    try {
      const next = await api.cancelInstall(providerId);
      setCli(next);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleCheckUpdate = async () => {
    if (!api) return;
    setLocalError(null);
    try {
      const next = await api.checkUpdate(providerId, { force: true });
      setCli(next);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleRunUpdate = async () => {
    if (!api) return;
    setLocalError(null);
    try {
      const next = await api.runUpdate(providerId);
      setCli(next);
      if (next.installed && next.adapterInstalled && next.authStatus === 'authenticated') {
        void checkAcpReadiness();
      }
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleStartLogin = async () => {
    if (!api) return;
    setLocalError(null);
    setCodeInput('');
    onError(null);
    try {
      const next = await api.startLogin(providerId, selectedMethod || undefined);
      setCli(next);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleSubmitCode = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!api || !codeInput.trim()) return;
    setLocalError(null);
    try {
      const next = await api.submitLoginCode(providerId, codeInput.trim());
      setCli(next);
      setCodeInput('');
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleCancelLogin = async () => {
    if (!api) return;
    setLocalError(null);
    try {
      const next = await api.cancelLogin(providerId);
      setCli(next);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleLogout = async () => {
    if (!api) return;
    setLocalError(null);
    try {
      const next = await api.logout(providerId);
      setCli(next);
      setAcpChecked(false);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleOpenBrowser = async () => {
    if (!cli?.auth.authorizationUrl) return;
    try {
      await window.electron.openExternal(cli.auth.authorizationUrl);
    } catch (error) {
      setLocalError(errorMessage(error));
    }
  };

  const handleCopyText = async (text: string, kind: 'url' | 'cmd') => {
    try {
      await navigator.clipboard.writeText(text);
      if (kind === 'url') {
        setCopiedUrl(true);
        setTimeout(() => setCopiedUrl(false), 1800);
      } else {
        setCopiedCmd(true);
        setTimeout(() => setCopiedCmd(false), 1800);
      }
    } catch {
      setLocalError('Could not copy to clipboard.');
    }
  };

  const handleEnable = async () => {
    const controller = startAcpRequest();
    setEnabling(true);
    onError(null);
    try {
      const configured = await acpEnableProvider(provider.name, controller.signal);
      await onConfigured(configured);
    } catch (error) {
      if (!wasAborted(error)) {
        const msg = errorMessage(error);
        setLocalError(msg);
        onError(msg);
      }
    } finally {
      if (!controller.signal.aborted) setEnabling(false);
    }
  };

  const displayName = cli?.displayName ?? provider.metadata.display_name;
  const canContinue =
    !busy &&
    !authActive &&
    !checkingAcp &&
    readyForAcp &&
    acpStatus.is_available &&
    acpChecked &&
    !acpError;

  const runtimeSummary = probing
    ? `Checking ${displayName}…`
    : installActive
      ? (cli?.install.message ?? `Installing ${displayName}…`)
      : cli?.update.phase === 'updating'
        ? (cli.update.message ?? `Updating ${displayName}…`)
        : cli?.installed
          ? cli.currentVersion
            ? `Installed · v${cli.currentVersion}`
            : 'Installed'
          : 'Not installed';

  const accountSummary = !cli?.installed
    ? `Install ${displayName} first to sign in.`
    : authActive
      ? (cli.auth.message ?? 'Signing in…')
      : cli.authStatus === 'authenticated'
        ? cli.accountLabel
          ? `Signed in as ${cli.accountLabel}`
          : 'Signed in'
        : `Sign in with your ${displayName} account.`;

  return (
    <div className="space-y-4">
      <div className="divide-y divide-border-primary rounded-lg border border-border-primary bg-background-primary">
        {/* Row 1: Runtime (Install / Version / Updates) */}
        <div className="p-3.5 space-y-2.5">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 space-y-0.5">
              <div className="flex items-center gap-2 text-sm font-medium text-text-primary">
                {probing || installActive || cli?.update.phase === 'updating' ? (
                  <LoaderCircle className="h-4 w-4 animate-spin text-text-muted" />
                ) : cli?.installed && cli.adapterInstalled ? (
                  <CheckCircle2 className="h-4 w-4 text-green-600" />
                ) : (
                  <CircleAlert className="h-4 w-4 text-yellow-600" />
                )}
                <span>Runtime</span>
                {cli?.updateAvailable && cli.latestVersion && (
                  <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-600 dark:text-amber-400">
                    <ArrowUpCircle className="h-3 w-3" />
                    v{cli.latestVersion} available
                  </span>
                )}
              </div>
              <p role="status" className="text-xs text-text-secondary">
                {runtimeSummary}
              </p>
              {cli?.installed && !cli.adapterInstalled && (
                <p className="text-xs text-yellow-600">
                  ACP adapter missing. Click Install to set up the adapter or install it manually.
                </p>
              )}
              {cli?.update.message && !updateActive && !cli.updateAvailable && (
                <p className="text-xs text-text-muted">{cli.update.message}</p>
              )}
              {cli?.updateAvailable && !cli.canOneClickUpdate && cli.manualUpdateHint && (
                <p className="text-xs text-text-muted">{cli.manualUpdateHint}</p>
              )}
              {cli?.install.phase === 'failed' && cli.install.message && (
                <p role="alert" className="text-xs text-red-600">
                  {cli.install.message}
                </p>
              )}
            </div>

            <div className="flex items-center gap-1.5 shrink-0">
              {installActive ? (
                <Button type="button" size="sm" variant="outline" onClick={handleCancelInstall}>
                  Cancel
                </Button>
              ) : !cli?.installed || !cli.adapterInstalled ? (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={busy || authActive}
                  onClick={handleInstall}
                >
                  <Download className="mr-1.5 h-3.5 w-3.5" />
                  {cli?.install.phase === 'failed' || cli?.install.phase === 'cancelled'
                    ? 'Retry install'
                    : `Install ${displayName}`}
                </Button>
              ) : (
                <>
                  {cli.updateAvailable && cli.canOneClickUpdate && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={busy || authActive}
                      onClick={handleRunUpdate}
                    >
                      <ArrowUpCircle className="mr-1.5 h-3.5 w-3.5" />
                      Update to v{cli.latestVersion}
                    </Button>
                  )}
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={busy || authActive}
                    onClick={handleCheckUpdate}
                    title="Check for CLI updates"
                  >
                    <RefreshCw
                      className={`mr-1.5 h-3.5 w-3.5 ${cli.update.phase === 'checking' ? 'animate-spin' : ''}`}
                    />
                    Check updates
                  </Button>
                </>
              )}
            </div>
          </div>

          {cli && (!cli.installed || cli.install.phase === 'failed') && (
            <div className="pt-0.5">
              <button
                type="button"
                className="inline-flex items-center gap-1 text-xs text-text-muted hover:text-text-primary"
                onClick={() => setShowManualCmd((prev) => !prev)}
              >
                {showManualCmd ? (
                  <ChevronDown className="h-3.5 w-3.5" />
                ) : (
                  <ChevronRight className="h-3.5 w-3.5" />
                )}
                Manual install command
              </button>
              {showManualCmd && (
                <div className="mt-1.5 flex items-center justify-between gap-2 rounded-md border border-border-primary bg-background-secondary px-2.5 py-1.5">
                  <code className="text-[11px] font-mono text-text-primary break-all">
                    {cli.installCommand}
                  </code>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 shrink-0"
                    onClick={() => void handleCopyText(cli.installCommand, 'cmd')}
                  >
                    {copiedCmd ? (
                      <Check className="h-3.5 w-3.5 text-green-600" />
                    ) : (
                      <Copy className="h-3.5 w-3.5" />
                    )}
                  </Button>
                </div>
              )}
            </div>
          )}
        </div>

        {/* Row 2: Account (Sign in / Open browser / Paste code / Sign out) */}
        <div className="p-3.5 space-y-2.5">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 space-y-0.5">
              <div className="flex items-center gap-2 text-sm font-medium text-text-primary">
                {authActive ? (
                  <LoaderCircle className="h-4 w-4 animate-spin text-text-muted" />
                ) : cli?.authStatus === 'authenticated' ? (
                  <CheckCircle2 className="h-4 w-4 text-green-600" />
                ) : (
                  <CircleAlert className="h-4 w-4 text-text-muted" />
                )}
                <span>Account</span>
              </div>
              <p role="status" className="text-xs text-text-secondary break-words">
                {accountSummary}
              </p>
              {cli?.auth.phase === 'failed' && cli.auth.message && (
                <p role="alert" className="text-xs text-red-600 break-words">
                  {cli.auth.message}
                </p>
              )}
            </div>

            <div className="flex flex-wrap items-center gap-1.5 shrink-0">
              {!authActive && cli && cli.authMethods.length > 1 && cli.installed && (
                <select
                  aria-label="Sign-in method"
                  className="h-8 rounded-md border border-border-primary bg-background-primary px-2 text-xs text-text-primary"
                  value={selectedMethod}
                  disabled={busy}
                  onChange={(e) => setSelectedMethod(e.target.value)}
                >
                  {cli.authMethods.map((method) => (
                    <option key={method.id} value={method.id}>
                      {method.name}
                    </option>
                  ))}
                </select>
              )}

              {cli?.auth.authorizationUrl && (
                <>
                  <Button type="button" size="sm" variant="outline" onClick={handleOpenBrowser}>
                    <ExternalLink className="mr-1.5 h-3.5 w-3.5" />
                    Open browser
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    aria-label="Copy sign-in link"
                    onClick={() => void handleCopyText(cli.auth.authorizationUrl!, 'url')}
                  >
                    {copiedUrl ? (
                      <Check className="h-3.5 w-3.5 text-green-600" />
                    ) : (
                      <Copy className="h-3.5 w-3.5" />
                    )}
                  </Button>
                </>
              )}

              {authActive ? (
                <Button type="button" size="sm" variant="ghost" onClick={handleCancelLogin}>
                  Cancel
                </Button>
              ) : cli?.authStatus === 'authenticated' ? (
                cli.canLogout && (
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={busy}
                    onClick={handleLogout}
                  >
                    <LogOut className="mr-1.5 h-3.5 w-3.5" />
                    Sign out
                  </Button>
                )
              ) : (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={busy || !cli?.installed}
                  onClick={handleStartLogin}
                >
                  <LogIn className="mr-1.5 h-3.5 w-3.5" />
                  {cli?.auth.phase === 'failed' || cli?.auth.phase === 'cancelled'
                    ? 'Retry sign-in'
                    : 'Sign in'}
                </Button>
              )}
            </div>
          </div>

          {authActive && cli?.auth.acceptsCode && cli.auth.authorizationUrl && (
            <form onSubmit={handleSubmitCode} className="flex items-center gap-2 pt-1">
              <Input
                type="text"
                value={codeInput}
                onChange={(e) => setCodeInput(e.target.value)}
                placeholder="Paste sign-in code from browser"
                className="h-8 text-xs font-mono"
              />
              <Button type="submit" size="sm" disabled={!codeInput.trim()}>
                Submit code
              </Button>
            </form>
          )}
        </div>

        {/* Row 3: Connection status */}
        {readyForAcp && (
          <div className="p-3.5 flex items-center justify-between gap-3">
            <div className="min-w-0 space-y-0.5">
              <div className="flex items-center gap-2 text-sm font-medium text-text-primary">
                {checkingAcp ? (
                  <LoaderCircle className="h-4 w-4 animate-spin text-text-muted" />
                ) : acpChecked && !acpError ? (
                  <CheckCircle2 className="h-4 w-4 text-green-600" />
                ) : (
                  <CircleAlert className="h-4 w-4 text-yellow-600" />
                )}
                <span>Connection</span>
              </div>
              <p className="text-xs text-text-secondary break-words">
                {checkingAcp
                  ? `Checking ${displayName} connection…`
                  : acpError
                    ? acpError
                    : acpChecked
                      ? 'Connected and ready'
                      : 'Verify connection before continuing.'}
              </p>
            </div>
            {!checkingAcp && (
              <Button type="button" size="sm" variant="ghost" onClick={checkAcpReadiness}>
                <RefreshCw className="mr-1.5 h-3.5 w-3.5" />
                Recheck
              </Button>
            )}
          </div>
        )}
      </div>

      {localError && (
        <p role="alert" className="text-xs text-red-600 break-words">
          {localError}
        </p>
      )}

      <p className="text-xs text-text-muted">
        PatBeam runs {displayName} locally on your machine and never reads or stores your login
        credentials.
      </p>

      <div className="flex justify-end gap-2 border-t border-border-primary pt-4">
        {canContinue && (
          <Button type="button" disabled={enabling} onClick={handleEnable}>
            {enabling ? 'Connecting…' : actionLabel}
          </Button>
        )}
        {acpStatus.is_configured && onRemove && removeLabel && (
          <Button type="button" variant="destructive" onClick={onRemove}>
            {removeLabel}
          </Button>
        )}
      </div>
    </div>
  );
}
