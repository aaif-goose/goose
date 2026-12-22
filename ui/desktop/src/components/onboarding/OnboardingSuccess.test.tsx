import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../i18n/test-utils';
import OnboardingSuccess from './OnboardingSuccess';

describe('OnboardingSuccess', () => {
  it('does not ask for usage data and does not agree to it', async () => {
    const onFinish = vi.fn();
    render(<OnboardingSuccess providerName="Anthropic" onFinish={onFinish} />, {
      wrapper: IntlTestWrapper,
    });

    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
    expect(screen.queryByText(/usage data/i)).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Get Started' }));
    expect(onFinish).toHaveBeenCalledWith(false);
  });
});
