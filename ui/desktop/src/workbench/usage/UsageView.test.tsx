import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '../../components/ui/Tooltip';
import type { UsageLimitsSnapshot, UsageSummary } from '../../usage/types';
import { UsageView } from './UsageView';

const mockSummary: UsageSummary = {
  window: {
    sinceDay: '2026-12-21',
    untilDay: '2026-12-27',
    timeZone: 'UTC',
    resolution: 'day',
  },
  generatedAt: '2026-12-27T10:00:00Z',
  sessions: 12,
  costUsd: 4.25,
  totalTokens: 1_500_000,
  uncachedInputTokens: 400_000,
  cachedInputTokens: 900_000,
  cacheWriteTokens: 50_000,
  outputTokens: 150_000,
  unpricedTokens: 0,
  unpricedShare: 0,
  estimatedCacheSavingsUsd: 2.1,
  categoryCost: { input: 1.5, cacheRead: 0.4, cacheWrite: 0.35, output: 2.0, unsplit: 0 },
  providers: [
    {
      provider: 'claude',
      sessions: 7,
      costUsd: 3.0,
      totalTokens: 1_000_000,
      costShare: 3.0 / 4.25,
      tokenShare: 1_000_000 / 1_500_000,
    },
    {
      provider: 'antigravity',
      sessions: 5,
      costUsd: 1.25,
      totalTokens: 500_000,
      costShare: 1.25 / 4.25,
      tokenShare: 500_000 / 1_500_000,
    },
  ],
  models: [
    {
      provider: 'claude',
      model: 'claude-sonnet-4',
      costUsd: 3.0,
      totalTokens: 1_000_000,
      unpricedTokens: 0,
      costShare: 3.0 / 4.25,
      tokenShare: 1_000_000 / 1_500_000,
      tokens: {
        uncachedInputTokens: 250_000,
        cachedInputTokens: 600_000,
        cacheWriteTokens: 50_000,
        outputTokens: 100_000,
        totalTokens: 1_000_000,
      },
      daily: { '2026-12-27': { costUsd: 3.0, totalTokens: 1_000_000 } },
      hourly: {},
    },
  ],
  daily: [
    {
      day: '2026-12-27',
      costUsd: 4.25,
      totalTokens: 1_500_000,
      byProvider: {
        claude: { provider: 'claude', costUsd: 3.0, totalTokens: 1_000_000 },
        antigravity: { provider: 'antigravity', costUsd: 1.25, totalTokens: 500_000 },
      },
    },
  ],
  hourly: [],
};

const mockLimits: UsageLimitsSnapshot = {
  checkedAt: '2026-12-27T10:00:00Z',
  providers: [
    {
      provider: 'claude',
      displayName: 'Claude',
      checkedAt: '2026-12-27T10:00:00Z',
      installed: true,
      email: 'dev@example.com',
      plan: 'Max',
      windows: [
        {
          id: 'seven_day',
          kind: 'weekly',
          label: 'Weekly',
          usedPercent: 97,
          windowDurationMins: 7 * 24 * 60,
          resetsAt: '2026-12-31T14:00:00Z',
        },
        {
          id: 'seven_day_fable',
          kind: 'weekly',
          label: 'Fable',
          usedPercent: 14,
          windowDurationMins: 7 * 24 * 60,
          resetsAt: '2026-12-31T14:00:00Z',
        },
      ],
    },
    {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt: '2026-12-27T10:00:00Z',
      installed: true,
      windows: [
        {
          id: 'gemini-5h',
          kind: 'session',
          label: 'Session',
          usedPercent: 23,
          windowDurationMins: 5 * 60,
          resetsAt: '2026-12-27T10:05:00Z',
        },
        {
          id: '3p-5h',
          kind: 'session',
          label: 'Claude and GPT session',
          usedPercent: 0,
        },
      ],
    },
  ],
};

function renderUsageView(onClose = vi.fn()) {
  return render(
    <TooltipProvider>
      <UsageView onClose={onClose} />
    </TooltipProvider>
  );
}

describe('UsageView', () => {
  beforeEach(() => {
    window.localStorage.clear();
    vi.mocked(window.electron.usage.getSummary).mockResolvedValue(mockSummary);
    vi.mocked(window.electron.usage.getLimits).mockResolvedValue(mockLimits);
  });

  it('renders Limits tab matching T3 Code cards and toggles Left/Used', async () => {
    renderUsageView();

    await waitFor(() => {
      expect(screen.getByTestId('limit-provider-claude')).toBeInTheDocument();
    });

    expect(screen.getByTestId('limit-provider-antigravity')).toBeInTheDocument();
    expect(screen.getByText('3%')).toBeInTheDocument();
    expect(screen.getByText('86%')).toBeInTheDocument();
    expect(screen.getByText('77%')).toBeInTheDocument();
    expect(screen.getByText('100%')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Used' }));
    expect(screen.getByText('97%')).toBeInTheDocument();
    expect(screen.getByText('14%')).toBeInTheDocument();
  });

  it('switches between Cost, Tokens, and Limits tabs and opens model detail dialog', async () => {
    renderUsageView();

    await waitFor(() => {
      expect(window.electron.usage.getSummary).toHaveBeenCalled();
    });

    fireEvent.click(screen.getByTestId('usage-tab-cost'));
    expect(screen.getByTestId('usage-hero-value')).toHaveTextContent('$4.25');
    expect(screen.getByText('12 sessions · API estimate')).toBeInTheDocument();
    expect(screen.getByText('claude-sonnet-4')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('usage-tab-tokens'));
    expect(screen.getByTestId('usage-hero-value')).toHaveTextContent('1.5M');

    fireEvent.click(screen.getByRole('button', { name: /claude-sonnet-4/i }));
    expect(screen.getByText('Per 1M tokens')).toBeInTheDocument();
    expect(screen.getByText('Cache hit')).toBeInTheDocument();
  });

  it('triggers fresh limits refresh when clicking Refresh on Limits tab', async () => {
    renderUsageView();

    await waitFor(() => {
      expect(window.electron.usage.getLimits).toHaveBeenCalledWith({ fresh: false });
    });

    fireEvent.click(screen.getByRole('button', { name: 'Refresh limits' }));
    await waitFor(() => {
      expect(window.electron.usage.getLimits).toHaveBeenCalledWith({ fresh: true });
    });
  });
});
