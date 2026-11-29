import { useEffect, useState } from 'react';
import type { ProviderDeviceCodeNotification_unstable } from '@aaif/goose-acp-client';

export function useProviderDeviceCode(providerId: string) {
  const [deviceCode, setDeviceCode] = useState<ProviderDeviceCodeNotification_unstable | null>(
    null
  );

  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<ProviderDeviceCodeNotification_unstable>).detail;
      if (detail.providerId === providerId) {
        setDeviceCode(detail);
        // Electron shell.openExternal is reliable when the agent process is
        // spawned with windowsHide and cannot raise a browser itself.
        if (detail.verificationUri) {
          void window.electron?.openExternal?.(detail.verificationUri);
        }
      }
    };
    window.addEventListener('goose:device-code', handler);
    return () => window.removeEventListener('goose:device-code', handler);
  }, [providerId]);

  return {
    deviceCode: deviceCode?.providerId === providerId ? deviceCode : null,
    clearDeviceCode: () => setDeviceCode(null),
  };
}
