import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { acpGetSessionCostAggregate } from '../../acp/sessions';
import { IntlTestWrapper } from '../../i18n/test-utils';
import { Navigation } from './NavigationPanel';

vi.mock('./NavigationContext', () => ({
  useNavigationContext: () => ({ isNavExpanded: true }),
}));

vi.mock('../ConfigContext', () => ({
  useConfig: () => ({ extensionsList: [] }),
}));

vi.mock('../../acp/sessions', () => ({
  acpListRecentSessions: vi.fn().mockResolvedValue([
    {
      id: 'chat',
      name: 'Existing chat',
      workingDir: '/home/work/project/',
      workingDirectoryGroupKey: '/home/work/project',
      updatedAt: '2026-12-01T00:00:00Z',
      messageCount: 1,
    },
  ]),
  acpGetSessionCostAggregate: vi.fn(),
}));

function renderNavigation(totalCost: number | null, sessionsWithCost: number) {
  vi.mocked(acpGetSessionCostAggregate).mockResolvedValue([
    { groupKey: '/home/work/project', totalCost, sessionCount: 57, sessionsWithCost },
  ]);
  render(
    <IntlTestWrapper>
      <MemoryRouter>
        <Navigation activeLiveVoiceSessionId={null} />
      </MemoryRouter>
    </IntlTestWrapper>
  );
}

describe('navigation project cost', () => {
  beforeEach(async () => {
    await window.electron.setSetting('showPricing', true);
  });

  afterEach(async () => {
    await window.electron.setSetting('showPricing', true);
  });

  it('shows an accessible partial total for one project and honors the pricing preference', async () => {
    const user = userEvent.setup();
    renderNavigation(4.25, 2);
    await screen.findByText('$4.25+');
    const header = screen.getByRole('button', { name: /project/i });
    expect(header).toHaveAccessibleDescription('At least $4.25 — 2 of 57 sessions have cost data');
    await waitFor(() => expect(screen.getByText('$4.25+')).toBeVisible());
    expect(header).toHaveAttribute('title', '/home/work/project');
    expect(header).toHaveAttribute('aria-expanded', 'true');

    header.focus();
    await user.keyboard('{Enter}');
    expect(header).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Existing chat')).not.toBeInTheDocument();

    await act(async () => {
      await window.electron.setSetting('showPricing', false);
      window.dispatchEvent(new Event('showPricingChanged'));
    });
    await waitFor(() => expect(screen.queryByText('$4.25+')).not.toBeInTheDocument());
    expect(screen.getByText('Existing chat')).toBeVisible();
  });

  it('distinguishes an actual zero from unavailable cost', async () => {
    renderNavigation(0, 57);
    await waitFor(() => expect(screen.getByText('$0.00')).toBeVisible());
  });

  it('shows an em dash with an accessible description when costs are unavailable', async () => {
    renderNavigation(null, 0);
    const header = await screen.findByRole('button', { name: /project/i });
    expect(header).toHaveAccessibleDescription('Cost unavailable');
    await waitFor(() => expect(screen.getByText('—')).toBeVisible());
    expect(screen.queryByText('$0.00')).not.toBeInTheDocument();
  });
});
