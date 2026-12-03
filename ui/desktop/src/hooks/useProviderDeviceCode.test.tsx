import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useProviderDeviceCode } from './useProviderDeviceCode';

function dispatchDeviceCode(providerId: string, userCode: string, verificationUri?: string) {
  window.dispatchEvent(
    new CustomEvent('goose:device-code', {
      detail: {
        providerId,
        userCode,
        verificationUri: verificationUri ?? 'https://example.com/device',
        expiresIn: 300,
      },
    })
  );
}

describe('useProviderDeviceCode', () => {
  beforeEach(() => {
    window.electron = {
      ...(window.electron ?? {}),
      openExternal: vi.fn().mockResolvedValue('opened'),
    } as typeof window.electron;
  });

  it('only accepts device codes for the requested provider', () => {
    const { result } = renderHook(() => useProviderDeviceCode('github_copilot'));

    act(() => {
      dispatchDeviceCode('kimicode', 'KIMI-CODE');
    });
    expect(result.current.deviceCode).toBeNull();
    expect(window.electron.openExternal).not.toHaveBeenCalled();

    act(() => {
      dispatchDeviceCode('github_copilot', 'COPILOT-CODE', 'https://github.com/login/device');
    });
    expect(result.current.deviceCode?.userCode).toBe('COPILOT-CODE');
    expect(window.electron.openExternal).toHaveBeenCalledWith('https://github.com/login/device');
  });
});
