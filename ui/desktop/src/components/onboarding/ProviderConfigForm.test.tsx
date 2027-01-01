import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { acpAuthenticateProvider, acpReuseMuseCliLogin } from '../../acp/providers';
import { IntlTestWrapper } from '../../i18n/test-utils';
import type { ProviderDetails } from '../../types/providers';
import ProviderConfigForm from './ProviderConfigForm';

vi.mock('../../acp/providers', () => ({
  acpAuthenticateProvider: vi.fn(),
  acpReuseMuseCliLogin: vi.fn(),
}));

const provider: ProviderDetails = {
  name: 'muse_code',
  is_configured: false,
  is_available: false,
  visible_in_setup: true,
  deprecated: false,
  featured: true,
  uses_acp: false,
  provider_type: 'Builtin',
  metadata: {
    name: 'muse_code',
    display_name: 'Meta Muse Code',
    description: 'Muse models',
    model_doc_link: '',
    config_keys: [
      {
        name: 'MUSE_CODE_TOKEN',
        required: true,
        secret: true,
        oauth_flow: true,
        device_code_flow: true,
      },
    ],
  },
};

describe('Muse Code onboarding', () => {
  const getConnectionInfo = window.electron.getAcpConnectionInfo;

  beforeEach(() => {
    vi.clearAllMocks();
    window.electron.getAcpConnectionInfo = vi.fn().mockResolvedValue({ isManagedBackend: true });
  });

  afterEach(() => {
    window.electron.getAcpConnectionInfo = getConnectionInfo;
  });

  it('does not import the Muse CLI login during normal sign-in', async () => {
    const onConfigured = vi.fn();
    render(<ProviderConfigForm provider={provider} onConfigured={onConfigured} />, {
      wrapper: IntlTestWrapper,
    });
    await screen.findByRole('button', { name: 'Use existing Muse CLI login' });

    await userEvent.click(screen.getByRole('button', { name: 'Sign in with Meta Muse Code' }));

    expect(acpAuthenticateProvider).toHaveBeenCalledWith('muse_code');
    expect(acpReuseMuseCliLogin).not.toHaveBeenCalled();
    expect(onConfigured).toHaveBeenCalledWith('muse_code');
  });

  it('reuses the Muse CLI login on request', async () => {
    const onConfigured = vi.fn();
    render(<ProviderConfigForm provider={provider} onConfigured={onConfigured} />, {
      wrapper: IntlTestWrapper,
    });

    await userEvent.click(
      await screen.findByRole('button', { name: 'Use existing Muse CLI login' })
    );

    expect(acpReuseMuseCliLogin).toHaveBeenCalledOnce();
    expect(acpAuthenticateProvider).not.toHaveBeenCalled();
    expect(onConfigured).toHaveBeenCalledWith('muse_code');
  });
});
