import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../i18n/test-utils';
import { DirSwitcher } from './DirSwitcher';

// Radix Tooltip positioning (floating-ui) needs ResizeObserver, which jsdom lacks.
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}

const WORKING_DIR = '/home/goose/projects/a-long-project-name/packages/desktop-app';

beforeAll(() => {
  vi.stubGlobal('ResizeObserver', ResizeObserverStub);
});

afterAll(() => {
  vi.unstubAllGlobals();
});

beforeEach(() => {
  Object.assign(window.electron, {
    listRecentDirs: vi.fn().mockResolvedValue([]),
    listGitWorktreeDirs: vi.fn().mockResolvedValue([]),
    addRecentDir: vi.fn().mockResolvedValue(true),
    openDirectoryInExplorer: vi.fn().mockResolvedValue(true),
  });
});

function renderDirSwitcher() {
  return render(
    <IntlTestWrapper>
      <DirSwitcher
        className=""
        sessionId="session-1"
        workingDir={WORKING_DIR}
        onWorkingDirChange={vi.fn()}
      />
    </IntlTestWrapper>
  );
}

describe('DirSwitcher', () => {
  it('opens the path hint below the toolbar, away from the prompt', async () => {
    const user = userEvent.setup();
    renderDirSwitcher();

    await user.hover(screen.getByRole('button', { name: 'desktop-app' }));

    const hint = (await screen.findByRole('tooltip')).closest('[data-side]');
    expect(hint).toHaveAttribute('data-side', 'bottom');
  });

  it('shows the full path of the current directory in the picker', async () => {
    const user = userEvent.setup();
    renderDirSwitcher();

    await user.click(screen.getByRole('button', { name: 'desktop-app' }));

    expect(await screen.findByRole('menu')).toHaveTextContent(WORKING_DIR);
  });
});
