import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../../../../i18n/test-utils';
import CustomProviderForm from './CustomProviderForm';

describe('CustomProviderForm', () => {
  it.each([
    ['anthropic_compatible', 'anthropic_compatible'],
    ['ollama_compatible', 'ollama_compatible'],
    ['openai_compatible', 'openai_compatible'],
    ['anthropic', 'anthropic_compatible'],
    ['ollama', 'ollama_compatible'],
    ['openai', 'openai_compatible'],
  ])('saves a provider stored as %s with engine %s', async (engine, expectedEngine) => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    render(
      <CustomProviderForm
        initialData={{
          engine,
          display_name: 'Existing Provider',
          api_url: 'https://existing.example.com',
          api_key: '',
          models: ['model-a'],
          supports_streaming: true,
          requires_auth: true,
          toolshim: false,
        }}
        isEditable
        onSubmit={onSubmit}
        onCancel={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    await user.click(screen.getByRole('button', { name: 'Update Provider' }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledOnce());
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({ engine: expectedEngine }));
  });

  const existingProvider = {
    engine: 'openai',
    display_name: 'Gateway',
    api_url: 'https://gateway.example.com/v1',
    api_key: '',
    models: ['model-a'],
    supports_streaming: true,
    requires_auth: true,
    toolshim: false,
  };

  it('offers sign-in instead of an API key and shows why sign-in failed', async () => {
    const user = userEvent.setup();
    const onSignIn = vi.fn().mockRejectedValue(new Error('issuer unreachable'));
    render(
      <CustomProviderForm
        initialData={existingProvider}
        isEditable
        onSubmit={vi.fn()}
        onCancel={vi.fn()}
        onSignIn={onSignIn}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(document.getElementById('api-key')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    expect(onSignIn).toHaveBeenCalledOnce();
    expect(await screen.findByText('OAuth login failed: issuer unreachable')).toBeInTheDocument();
  });

  it('asks for an API key when the provider does not sign in', () => {
    render(
      <CustomProviderForm
        initialData={existingProvider}
        isEditable
        onSubmit={vi.fn()}
        onCancel={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(document.getElementById('api-key')).not.toBeNull();
    expect(screen.queryByRole('button', { name: 'Sign in' })).not.toBeInTheDocument();
  });
});
