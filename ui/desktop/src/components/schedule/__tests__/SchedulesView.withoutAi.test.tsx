import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import { AiProviderContext } from '../../onboarding/AiProviderContext';
import SchedulesView from '../SchedulesView';

const job = {
  id: 'weekly-watch',
  source: 'watch.yaml',
  cron: '0 0 9 * * 1',
  currentlyRunning: false,
  paused: false,
};

vi.mock('../../../acp/schedules', () => ({
  acpListSchedules: async () => [job],
  acpListScheduleSessions: async () => [],
}));
vi.mock('../../../recipe/recipe_management', () => ({ scheduleRecipe: vi.fn() }));
vi.mock('../../../hooks/useNavigation', () => ({ useNavigation: () => vi.fn() }));
vi.mock('../../Layout/MainPanelLayout', () => ({
  MainPanelLayout: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));
vi.mock('../ScheduleModal', () => ({ ScheduleModal: () => null }));

function renderSchedules(missing: boolean) {
  const connect = vi.fn();
  render(
    <MemoryRouter>
      <AiProviderContext.Provider value={{ missing, connect }}>
        <SchedulesView />
      </AiProviderContext.Provider>
    </MemoryRouter>,
    { wrapper: IntlTestWrapper }
  );
  return connect;
}

describe('schedules without an AI provider', () => {
  it('says so in the list and in one schedule, and blocks the run', async () => {
    const connect = renderSchedules(true);
    fireEvent.click(await screen.findByRole('button', { name: 'Connect a provider' }));
    expect(connect).toHaveBeenCalledTimes(1);

    fireEvent.click(await screen.findByText('weekly-watch'));
    expect(await screen.findByRole('button', { name: 'Run Schedule Now' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Connect a provider' })).toBeInTheDocument();
  });

  it('shows no notice and allows the run with a provider', async () => {
    renderSchedules(false);
    fireEvent.click(await screen.findByText('weekly-watch'));
    expect(await screen.findByRole('button', { name: 'Run Schedule Now' })).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Connect a provider' })).not.toBeInTheDocument();
  });
});
