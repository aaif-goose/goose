import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { WorkbenchRail, workbenchControlSectionForPath } from './WorkbenchRail';

vi.mock('../../contexts/ThemeContext', () => ({
  useTheme: () => ({ resolvedTheme: 'light', setUserThemePreference: vi.fn() }),
}));
vi.mock('../../components/ConfigContext', () => ({ useConfig: () => ({ extensionsList: [] }) }));

describe('the Scheduler in the workbench rail', () => {
  it('is a control view, so it opens inside the workbench', () => {
    expect(workbenchControlSectionForPath('/schedules')).toBe('schedules');
  });

  it('opens from its button, which shows when it is in front', () => {
    const onOpenControl = vi.fn();
    render(
      <WorkbenchRail
        isAgentVisible
        activeFolderPath={null}
        recentMatters={[]}
        discoveredFolders={[]}
        onFocusAgent={vi.fn()}
        onOpenWebTab={vi.fn()}
        onChooseFolder={vi.fn()}
        onOpenFolderPath={vi.fn()}
        onOpenSettings={vi.fn()}
        activeControl="schedules"
        onOpenControl={onOpenControl}
      />
    );
    const button = screen.getByRole('button', { name: 'Scheduler' });
    expect(button).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(button);
    expect(onOpenControl).toHaveBeenCalledWith('schedules');
  });

  it('opens Usage inside the workbench from its rail button', () => {
    expect(workbenchControlSectionForPath('/usage')).toBe('usage');
    const onOpenControl = vi.fn();
    render(
      <WorkbenchRail
        isAgentVisible
        activeFolderPath={null}
        recentMatters={[]}
        discoveredFolders={[]}
        onFocusAgent={vi.fn()}
        onOpenWebTab={vi.fn()}
        onChooseFolder={vi.fn()}
        onOpenFolderPath={vi.fn()}
        onOpenSettings={vi.fn()}
        activeControl="usage"
        onOpenControl={onOpenControl}
      />
    );
    const button = screen.getByRole('button', { name: 'Usage' });
    expect(button).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(button);
    expect(onOpenControl).toHaveBeenCalledWith('usage');
  });
});
