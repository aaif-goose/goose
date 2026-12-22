import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import { WorkbenchControlProvider } from '../../../workbench/WorkbenchControlContext';
import { AiProviderContext } from '../../onboarding/AiProviderContext';
import SchedulesView from '../SchedulesView';

const setView = vi.hoisted(() => vi.fn());

const job = {
  id: 'weekly-watch',
  source: 'watch.yaml',
  cron: '0 0 9 * * 1',
  currentlyRunning: false,
  paused: false,
};

vi.mock('../../../acp/schedules', () => ({
  acpListSchedules: async () => [job],
  acpListScheduleSessions: async () => [{ sessionId: 'run-1', title: 'Monday run' }],
}));
vi.mock('../../../recipe/recipe_management', () => ({ scheduleRecipe: vi.fn() }));
vi.mock('../../../hooks/useNavigation', () => ({ useNavigation: () => setView }));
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

describe('a run of a schedule', () => {
  it('opens in the Agent panel of the open job', async () => {
    const onSessionCreated = vi.fn();
    render(
      <MemoryRouter>
        <WorkbenchControlProvider value={{ onSessionCreated }}>
          <SchedulesView />
        </WorkbenchControlProvider>
      </MemoryRouter>,
      { wrapper: IntlTestWrapper }
    );
    fireEvent.click(await screen.findByText('weekly-watch'));
    fireEvent.click(await screen.findByText('Monday run'));
    expect(onSessionCreated).toHaveBeenCalledWith('run-1', 'weekly-watch');
    expect(setView).not.toHaveBeenCalled();
  });
});
