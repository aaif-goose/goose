import { useEffect } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { PATBEAM_VIEW_OPEN_LINK_EVENT } from './patbeamLinkRouter';
import { ViewTab } from './ViewTab';

const rendererLifecycle = {
  mounts: 0,
  unmounts: 0,
  lastProps: null as Record<string, unknown> | null,
};

vi.mock('../../components/McpApps/McpAppRenderer', () => ({
  default: function MockMcpAppRenderer(props: Record<string, unknown>) {
    rendererLifecycle.lastProps = props;
    useEffect(() => {
      rendererLifecycle.mounts += 1;
      return () => {
        rendererLifecycle.unmounts += 1;
      };
    }, []);
    return (
      <div
        data-testid="mcp-app-renderer"
        data-resource-uri={String(props.resourceUri ?? '')}
        data-display-mode={String(props.displayMode ?? '')}
      />
    );
  },
}));

beforeEach(() => {
  rendererLifecycle.mounts = 0;
  rendererLifecycle.unmounts = 0;
  rendererLifecycle.lastProps = null;
});

describe('ViewTab', () => {
  it('renders neither Keep nor Kept when onKeep is omitted and isKept is not true', () => {
    render(
      <ViewTab
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        title="Claim Chart"
        onAskAgent={vi.fn()}
      />
    );

    expect(screen.queryByRole('button', { name: /keep/i })).not.toBeInTheDocument();
    expect(screen.queryByText('Kept')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /ask agent/i })).toBeInTheDocument();
    expect(screen.getByTestId('mcp-app-renderer')).toHaveAttribute('data-display-mode', 'inline');
  });

  it('renders a static Kept badge when isKept is true', () => {
    const onKeep = vi.fn();
    render(
      <ViewTab
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        title="Claim Chart"
        isKept
        onKeep={onKeep}
      />
    );

    expect(screen.queryByRole('button', { name: /^keep$/i })).not.toBeInTheDocument();
    expect(screen.getByText('Kept')).toBeInTheDocument();
    expect(onKeep).not.toHaveBeenCalled();
  });

  it('shows Keeping… while in flight and transitions to Kept on success without unmounting the view', async () => {
    let resolveKeep!: () => void;
    const onKeep = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveKeep = resolve;
        })
    );

    render(
      <ViewTab
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        title="Claim Chart"
        isKept={false}
        onKeep={onKeep}
        onAskAgent={vi.fn()}
      />
    );

    const keepButton = screen.getByRole('button', { name: 'Keep' });
    expect(keepButton).toHaveAttribute(
      'title',
      'Save this view so you can use it in other matters'
    );

    const rendererNodeBefore = screen.getByTestId('mcp-app-renderer');
    expect(rendererLifecycle.mounts).toBe(1);
    expect(rendererLifecycle.unmounts).toBe(0);

    fireEvent.click(keepButton);

    const keepingButton = await screen.findByRole('button', { name: 'Keeping…' });
    expect(keepingButton).toBeDisabled();
    // Clicking again while in flight does not fire a duplicate call
    fireEvent.click(keepingButton);
    expect(onKeep).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveKeep();
    });

    await waitFor(() => {
      expect(screen.getByText('Kept')).toBeInTheDocument();
    });
    expect(screen.queryByRole('button', { name: /keep/i })).not.toBeInTheDocument();

    // McpAppRenderer was never unmounted or replaced
    expect(screen.getByTestId('mcp-app-renderer')).toBe(rendererNodeBefore);
    expect(rendererLifecycle.mounts).toBe(1);
    expect(rendererLifecycle.unmounts).toBe(0);
  });

  it('shows a calm inline error on failure without unmounting McpAppRenderer and allows retry', async () => {
    const onKeep = vi
      .fn<() => Promise<void>>()
      .mockRejectedValueOnce(new Error('Could not write to kept views folder.'))
      .mockResolvedValueOnce(undefined);

    render(
      <ViewTab
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        title="Claim Chart"
        isKept={false}
        onKeep={onKeep}
      />
    );

    const rendererNodeBefore = screen.getByTestId('mcp-app-renderer');

    fireEvent.click(screen.getByRole('button', { name: 'Keep' }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Could not write to kept views folder.');
    expect(screen.queryByText('Kept')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Keep' })).toBeEnabled();

    // McpAppRenderer remained mounted and untouched
    expect(screen.getByTestId('mcp-app-renderer')).toBe(rendererNodeBefore);
    expect(rendererLifecycle.mounts).toBe(1);
    expect(rendererLifecycle.unmounts).toBe(0);

    // Retry succeeds and clears the error
    fireEvent.click(screen.getByRole('button', { name: 'Keep' }));

    await waitFor(() => {
      expect(screen.getByText('Kept')).toBeInTheDocument();
    });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(onKeep).toHaveBeenCalledTimes(2);
    expect(rendererLifecycle.mounts).toBe(1);
    expect(rendererLifecycle.unmounts).toBe(0);
  });

  it('resets local kept state when switching to a different resourceUri and preserves patbeam://open routing', async () => {
    const onKeep = vi.fn(async () => undefined);
    const onOpenPassage = vi.fn();

    const { rerender } = render(
      <ViewTab
        resourceUri="ui://apps/view-one"
        extensionName="apps"
        title="View One"
        isKept={false}
        onKeep={onKeep}
        onOpenPassage={onOpenPassage}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'Keep' }));
    await waitFor(() => {
      expect(screen.getByText('Kept')).toBeInTheDocument();
    });

    // patbeam://open bubbling event still routes to onOpenPassage
    const renderer = screen.getByTestId('mcp-app-renderer');
    act(() => {
      renderer.dispatchEvent(
        new CustomEvent(PATBEAM_VIEW_OPEN_LINK_EVENT, {
          bubbles: true,
          cancelable: true,
          detail: { url: 'patbeam://open?doc=prior-art%2FD1.pdf&page=3' },
        })
      );
    });
    expect(onOpenPassage).toHaveBeenCalledWith(
      expect.objectContaining({ doc: 'prior-art/D1.pdf', page: 3 })
    );

    // Switching to another unkept view restores the Keep button
    rerender(
      <ViewTab
        resourceUri="ui://apps/view-two"
        extensionName="apps"
        title="View Two"
        isKept={false}
        onKeep={onKeep}
        onOpenPassage={onOpenPassage}
      />
    );

    expect(screen.getByRole('button', { name: 'Keep' })).toBeInTheDocument();
    expect(screen.queryByText('Kept')).not.toBeInTheDocument();
  });

  it('renders an Open in separate window button when onPopOut is provided and invokes it without unmounting McpAppRenderer', () => {
    const onPopOut = vi.fn();

    render(
      <ViewTab
        resourceUri="ui://apps/dental-claim-chart"
        extensionName="apps"
        title="Dental Claim Chart"
        onPopOut={onPopOut}
      />
    );

    const button = screen.getByRole('button', { name: 'Open in separate window' });
    fireEvent.click(button);

    expect(onPopOut).toHaveBeenCalledTimes(1);
    expect(rendererLifecycle.mounts).toBe(1);
    expect(rendererLifecycle.unmounts).toBe(0);
  });
});
