import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DarklineDetectionResult } from '../../matter/types';
import PatentExtensionsCatalogDialog from './PatentExtensionsCatalogDialog';

type MutableElectron = Record<string, unknown> & {
  matter?: Record<string, unknown>;
  openExternal?: ReturnType<typeof vi.fn>;
};

describe('PatentExtensionsCatalogDialog Darkline status', () => {
  const originalElectron = window.electron;

  const setMockElectron = (overrides: {
    getDarklineStatus?: () => Promise<DarklineDetectionResult>;
    omitMatter?: boolean;
    openExternal?: ReturnType<typeof vi.fn>;
  }) => {
    const nextElectron: MutableElectron = {
      ...(originalElectron as unknown as Record<string, unknown>),
      openExternal: overrides.openExternal ?? vi.fn().mockResolvedValue({ ok: true }),
    };
    if (overrides.omitMatter) {
      delete nextElectron.matter;
    } else {
      nextElectron.matter = overrides.getDarklineStatus
        ? { getDarklineStatus: overrides.getDarklineStatus }
        : {};
    }
    window.electron = nextElectron as unknown as typeof window.electron;
  };

  const renderDialog = (open = true) =>
    render(
      <IntlProvider locale="en">
        <PatentExtensionsCatalogDialog
          open={open}
          onOpenChange={vi.fn()}
          installedExtensions={[]}
          onSelectTemplate={vi.fn()}
          onOpenPatentDataSettings={vi.fn()}
          onOpenCustomExtension={vi.fn()}
        />
      </IntlProvider>
    );

  beforeEach(() => {
    vi.clearAllMocks();
  });

  afterEach(() => {
    window.electron = originalElectron;
  });

  it('shows Installed (v1.2.0) with binaryPath tooltip when Darkline is detected', async () => {
    const getDarklineStatus = vi.fn<() => Promise<DarklineDetectionResult>>().mockResolvedValue({
      available: true,
      binaryPath: '/Users/test/.local/bin/darkline',
      version: '1.2.0',
      rawVersionOutput: 'darkline 1.2.0',
    });
    setMockElectron({ getDarklineStatus });

    renderDialog(true);

    const statusPill = await screen.findByText('Installed (v1.2.0)');
    expect(statusPill).toBeInTheDocument();
    expect(statusPill).toHaveAttribute('title', '/Users/test/.local/bin/darkline');
    expect(getDarklineStatus).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('button', { name: /recheck/i })).not.toBeInTheDocument();
    expect(screen.queryByText('Not installed')).not.toBeInTheDocument();
  });

  it('shows calm Not installed status and updates to Installed (v1.2.0) after clicking Recheck', async () => {
    const user = userEvent.setup();
    const openExternal = vi.fn().mockResolvedValue({ ok: true });
    const getDarklineStatus = vi
      .fn<() => Promise<DarklineDetectionResult>>()
      .mockResolvedValueOnce({
        available: false,
        fallbackReason: 'not-installed',
      })
      .mockResolvedValueOnce({
        available: true,
        binaryPath: '/Users/test/.local/bin/darkline',
        version: '1.2.0',
        rawVersionOutput: 'darkline 1.2.0',
      });
    setMockElectron({ getDarklineStatus, openExternal });

    renderDialog(true);

    const notInstalledPill = await screen.findByText('Not installed');
    expect(notInstalledPill).toBeInTheDocument();
    expect(notInstalledPill.className).not.toMatch(/red|destructive/i);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    const installGuideButton = screen.getByRole('button', { name: /install guide/i });
    await user.click(installGuideButton);
    expect(openExternal).toHaveBeenCalledWith('https://github.com/anomalyco/darkline#install');

    const recheckButton = screen.getByRole('button', { name: /recheck/i });
    await user.click(recheckButton);

    const installedPill = await screen.findByText('Installed (v1.2.0)');
    expect(installedPill).toBeInTheDocument();
    expect(installedPill).toHaveAttribute('title', '/Users/test/.local/bin/darkline');
    expect(getDarklineStatus).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('button', { name: /recheck/i })).not.toBeInTheDocument();
  });

  it('renders cleanly without crashing when getDarklineStatus is absent', () => {
    setMockElectron({ omitMatter: true });

    renderDialog(true);

    expect(
      screen.getByText('Darkline — PDF tools: OCR, compare, redaction, forms')
    ).toBeInTheDocument();
    expect(screen.queryByText(/Installed \(v/)).not.toBeInTheDocument();
    expect(screen.queryByText('Not installed')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /recheck/i })).not.toBeInTheDocument();
  });

  it('does not query getDarklineStatus while closed and ignores late responses after unmount', async () => {
    let resolveStatus!: (value: DarklineDetectionResult) => void;
    const pendingPromise = new Promise<DarklineDetectionResult>((resolve) => {
      resolveStatus = resolve;
    });
    const getDarklineStatus = vi
      .fn<() => Promise<DarklineDetectionResult>>()
      .mockReturnValue(pendingPromise);
    setMockElectron({ getDarklineStatus });

    const { rerender, unmount } = renderDialog(false);
    expect(getDarklineStatus).not.toHaveBeenCalled();

    rerender(
      <IntlProvider locale="en">
        <PatentExtensionsCatalogDialog
          open={true}
          onOpenChange={vi.fn()}
          installedExtensions={[]}
          onSelectTemplate={vi.fn()}
          onOpenPatentDataSettings={vi.fn()}
          onOpenCustomExtension={vi.fn()}
        />
      </IntlProvider>
    );
    await waitFor(() => {
      expect(getDarklineStatus).toHaveBeenCalledTimes(1);
    });

    unmount();
    resolveStatus({
      available: true,
      binaryPath: '/Users/test/.local/bin/darkline',
      version: '1.2.0',
      rawVersionOutput: 'darkline 1.2.0',
    });
    await pendingPromise;
  });
});
