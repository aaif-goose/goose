import { type KeyboardEvent, useEffect, useReducer, useState } from 'react';
import { createEvent, fireEvent, render, screen, within } from '@testing-library/react';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { type CustomTabContext, PaneContainer, type PaneFileAccess } from './PaneContainer';
import { type PaneTab, paneActions } from './paneReducer';
import {
  type WorkbenchPanesState,
  initialWorkbenchPanesState,
  workbenchPanesReducer,
} from './paneZoom';
import { useWorkbenchZoom } from './useWorkbenchZoom';

const unused = async (): Promise<never> => {
  throw new Error('A view tab does not read a file');
};
const FILES: PaneFileAccess = { loadDocxHtml: unused, loadText: unused, loadImageSrc: unused };

const CHART_A = { kind: 'view' as const, title: 'Chart A', url: 'ui://apps/a' };
const CHART_B = { kind: 'view' as const, title: 'Chart B', url: 'ui://apps/b' };
const CHART_C = { kind: 'view' as const, title: 'Chart C', url: 'ui://apps/c' };

/** Pane 1 shows Chart A (and has the focus), pane 2 shows Chart B. */
const TWO_PANES: WorkbenchPanesState = [
  paneActions.openTab(CHART_A),
  paneActions.openBeside(CHART_B),
].reduce(workbenchPanesReducer, initialWorkbenchPanesState);

const lifecycle = new Map<string, { mounts: number; unmounts: number }>();

function lifecycleOf(title: string) {
  let entry = lifecycle.get(title);
  if (!entry) {
    entry = { mounts: 0, unmounts: 0 };
    lifecycle.set(title, entry);
  }
  return entry;
}

/** Stands for a view, a web page or a PDF: it has state in React and state in the DOM. */
function Probe({ title, hidden }: { title: string; hidden: boolean }) {
  const [count, setCount] = useState(0);
  useEffect(() => {
    lifecycleOf(title).mounts += 1;
    return () => {
      lifecycleOf(title).unmounts += 1;
    };
  }, [title]);
  return (
    <div data-testid={`probe ${title}`} data-hidden={String(hidden)}>
      <button type="button" onClick={() => setCount((value) => value + 1)}>
        {title} count {count}
      </button>
      <input aria-label={`Note in ${title}`} />
    </div>
  );
}

const renderCustomTab = (tab: PaneTab, context: CustomTabContext) => (
  <Probe title={tab.title} hidden={context.hidden} />
);

const pane = (number: 1 | 2) =>
  screen.getByRole('region', { name: `Pane ${number}`, hidden: true });
const probe = (title: string) => screen.getByTestId(`probe ${title}`);
const divider = () =>
  screen.getByRole('separator', { name: 'Width of the two panes', hidden: true }).parentElement!;
const zoomButton = (number: 1 | 2, name: 'Zoom pane' | 'Restore layout') =>
  within(pane(number)).getByRole('button', { name });

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  lifecycle.clear();
});

describe('PaneContainer with a zoomed pane', () => {
  function renderPanes(zoomedPaneIndex: number | null, hidden = false) {
    return (
      <PaneContainer
        state={TWO_PANES.panes}
        dispatch={() => undefined}
        files={FILES}
        renderCustomTab={renderCustomTab}
        zoomedPaneIndex={zoomedPaneIndex}
        onToggleZoomPane={() => undefined}
        hidden={hidden}
      />
    );
  }

  it('hides the other pane and the divider, and mounts nothing again', () => {
    const { rerender } = render(renderPanes(null));

    // State in React and state in the DOM, in the two panes.
    fireEvent.click(screen.getByRole('button', { name: 'Chart A count 0' }));
    fireEvent.click(screen.getByRole('button', { name: 'Chart B count 0' }));
    fireEvent.click(screen.getByRole('button', { name: 'Chart B count 1' }));
    fireEvent.change(screen.getByLabelText('Note in Chart A'), { target: { value: 'claim 1' } });
    fireEvent.change(screen.getByLabelText('Note in Chart B'), { target: { value: 'D1, page 4' } });
    const nodes = {
      a: probe('Chart A'),
      b: probe('Chart B'),
      pane1: pane(1),
      pane2: pane(2),
      divider: divider(),
    };

    expect(pane(1)).not.toHaveClass('hidden');
    expect(pane(2)).not.toHaveClass('hidden');
    expect(divider()).not.toHaveClass('hidden');
    expect(pane(1).getAttribute('style')).toContain('--pane-split');
    expect(probe('Chart A')).toHaveAttribute('data-hidden', 'false');
    expect(probe('Chart B')).toHaveAttribute('data-hidden', 'false');

    rerender(renderPanes(0));

    expect(pane(1)).not.toHaveClass('hidden');
    expect(pane(1)).not.toHaveAttribute('inert');
    // The zoomed pane takes the full width: its width does not come from the divider now.
    expect(pane(1).getAttribute('style')).not.toContain('--pane-split');
    expect(pane(1).style.flex).toBe('1 1 0%');
    expect(pane(2)).toHaveClass('hidden');
    expect(pane(2)).toHaveAttribute('inert');
    expect(divider()).toHaveClass('hidden');
    expect(probe('Chart A')).toHaveAttribute('data-hidden', 'false');
    expect(probe('Chart B')).toHaveAttribute('data-hidden', 'true');

    rerender(renderPanes(null));

    expect(pane(1)).not.toHaveClass('hidden');
    expect(pane(2)).not.toHaveClass('hidden');
    expect(pane(2)).not.toHaveAttribute('inert');
    expect(divider()).not.toHaveClass('hidden');
    expect(pane(1).getAttribute('style')).toContain('--pane-split');
    expect(probe('Chart B')).toHaveAttribute('data-hidden', 'false');

    // Nothing was mounted again, and each node is the node from before the zoom.
    expect(lifecycle.get('Chart A')).toEqual({ mounts: 1, unmounts: 0 });
    expect(lifecycle.get('Chart B')).toEqual({ mounts: 1, unmounts: 0 });
    expect(probe('Chart A')).toBe(nodes.a);
    expect(probe('Chart B')).toBe(nodes.b);
    expect(pane(1)).toBe(nodes.pane1);
    expect(pane(2)).toBe(nodes.pane2);
    expect(divider()).toBe(nodes.divider);
    expect(screen.getByRole('button', { name: 'Chart A count 1' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Chart B count 2' })).toBeInTheDocument();
    expect(screen.getByLabelText('Note in Chart A')).toHaveValue('claim 1');
    expect(screen.getByLabelText('Note in Chart B')).toHaveValue('D1, page 4');
  });

  it('zooms the second pane in the same way', () => {
    render(renderPanes(1));
    expect(pane(1)).toHaveClass('hidden');
    expect(pane(2)).not.toHaveClass('hidden');
    expect(pane(2).style.flex).toBe('1 1 0%');
    expect(probe('Chart A')).toHaveAttribute('data-hidden', 'true');
    expect(probe('Chart B')).toHaveAttribute('data-hidden', 'false');
  });

  it('gives each tab `hidden` while the shell hides the documents area', () => {
    const { rerender } = render(renderPanes(null, true));
    expect(probe('Chart A')).toHaveAttribute('data-hidden', 'true');
    expect(probe('Chart B')).toHaveAttribute('data-hidden', 'true');
    rerender(renderPanes(null, false));
    expect(probe('Chart A')).toHaveAttribute('data-hidden', 'false');
    expect(probe('Chart B')).toHaveAttribute('data-hidden', 'false');
    expect(lifecycle.get('Chart A')).toEqual({ mounts: 1, unmounts: 0 });
    expect(lifecycle.get('Chart B')).toEqual({ mounts: 1, unmounts: 0 });
  });

  it('shows a zoom button on each pane, with its state for assistive technology', () => {
    const onToggleZoomPane = vi.fn();
    const { rerender } = render(
      <PaneContainer
        state={TWO_PANES.panes}
        dispatch={() => undefined}
        files={FILES}
        renderCustomTab={renderCustomTab}
        onToggleZoomPane={onToggleZoomPane}
      />
    );
    expect(zoomButton(1, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    expect(zoomButton(1, 'Zoom pane')).toHaveAttribute('title', 'Zoom pane (⌘⇧↩)');
    expect(zoomButton(2, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    const button = zoomButton(2, 'Zoom pane');

    fireEvent.click(button);
    expect(onToggleZoomPane).toHaveBeenCalledExactlyOnceWith(1);

    rerender(
      <PaneContainer
        state={TWO_PANES.panes}
        dispatch={() => undefined}
        files={FILES}
        renderCustomTab={renderCustomTab}
        zoomedPaneIndex={1}
        onToggleZoomPane={onToggleZoomPane}
      />
    );
    // The same button: the focus stays on it through the zoom.
    expect(zoomButton(2, 'Restore layout')).toBe(button);
    expect(button).toHaveAttribute('aria-pressed', 'true');
    expect(button).toHaveAttribute('title', 'Restore layout (⌘⇧↩)');
    expect(button).toHaveClass('bg-background-tertiary', 'text-text-primary');
  });

  it('shows no zoom button without `onToggleZoomPane`', () => {
    render(
      <PaneContainer
        state={TWO_PANES.panes}
        dispatch={() => undefined}
        files={FILES}
        renderCustomTab={renderCustomTab}
      />
    );
    expect(screen.queryByRole('button', { name: 'Zoom pane' })).not.toBeInTheDocument();
  });
});

/** The shell in small: the real reducer, the real zoom hook, the real panes, and a composer. */
function Workbench({
  agentShown = true,
  shortcutEnabled = true,
  onComposerKeyDown,
}: {
  agentShown?: boolean;
  shortcutEnabled?: boolean;
  onComposerKeyDown?: (event: KeyboardEvent) => void;
}) {
  const [state, dispatch] = useReducer(workbenchPanesReducer, TWO_PANES);
  const zoom = useWorkbenchZoom({
    zoom: state.zoom,
    panes: state.panes,
    dispatch,
    agentShown,
    documentsShown: true,
    shortcutEnabled,
  });
  return (
    <div>
      <header>
        <button type="button">Files</button>
        <button type="button" onClick={() => dispatch(paneActions.openTab(CHART_C))}>
          Open Chart C
        </button>
      </header>
      {agentShown && (
        <section
          aria-label="Agent"
          data-testid="agent"
          data-zoom-surface="agent"
          data-zoomed={zoom.agentZoomed}
          hidden={zoom.zoomedPaneIndex !== null}
        >
          <textarea aria-label="Composer" onKeyDown={onComposerKeyDown} />
        </section>
      )}
      <div data-testid="documents" hidden={zoom.agentZoomed}>
        <PaneContainer
          state={state.panes}
          dispatch={dispatch}
          files={FILES}
          renderCustomTab={renderCustomTab}
          hidden={zoom.agentZoomed}
          zoomedPaneIndex={zoom.zoomedPaneIndex}
          onToggleZoomPane={zoom.canZoomDocuments ? zoom.toggleDocumentZoom : undefined}
        />
      </div>
      <div role="dialog" aria-label="Files menu">
        <input aria-label="Search files" />
      </div>
    </div>
  );
}

const agent = () => screen.getByTestId('agent');
const composer = () => within(agent()).getByLabelText('Composer');
const zoomKey = { key: 'Enter', metaKey: true, shiftKey: true };

describe('the zoom of the workbench', () => {
  it('zooms a pane with its button, and one more click goes back', () => {
    render(<Workbench />);
    fireEvent.click(zoomButton(2, 'Zoom pane'));

    expect(pane(2)).not.toHaveClass('hidden');
    expect(pane(1)).toHaveClass('hidden');
    expect(divider()).toHaveClass('hidden');
    expect(agent()).not.toBeVisible();
    expect(zoomButton(2, 'Restore layout')).toHaveAttribute('aria-pressed', 'true');

    fireEvent.click(zoomButton(2, 'Restore layout'));

    expect(pane(1)).not.toHaveClass('hidden');
    expect(pane(2)).not.toHaveClass('hidden');
    expect(divider()).not.toHaveClass('hidden');
    expect(agent()).toBeVisible();
    expect(lifecycle.get('Chart A')).toEqual({ mounts: 1, unmounts: 0 });
    expect(lifecycle.get('Chart B')).toEqual({ mounts: 1, unmounts: 0 });
  });

  it('ends the zoom when the last tab of the zoomed pane closes', () => {
    render(<Workbench />);
    fireEvent.click(zoomButton(2, 'Zoom pane'));
    fireEvent.click(within(pane(2)).getByRole('button', { name: 'Close Chart B' }));

    // Chart A is the one pane now, and it shows. It is not zoomed: the agent is beside it again.
    expect(screen.queryByRole('region', { name: 'Pane 2', hidden: true })).not.toBeInTheDocument();
    expect(pane(1)).not.toHaveClass('hidden');
    expect(probe('Chart A')).toHaveAttribute('data-hidden', 'false');
    expect(agent()).toBeVisible();
    expect(zoomButton(1, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    expect(lifecycle.get('Chart A')).toEqual({ mounts: 1, unmounts: 0 });
  });

  it('shows no zoom button on the one pane that has nothing beside it', () => {
    render(<Workbench agentShown={false} />);
    expect(zoomButton(1, 'Zoom pane')).toBeInTheDocument();
    fireEvent.click(within(pane(2)).getByRole('button', { name: 'Close Chart B' }));
    expect(screen.queryByRole('button', { name: 'Zoom pane' })).not.toBeInTheDocument();
  });

  it('ends the zoom on "Open beside", so that the two documents show', () => {
    render(<Workbench />);
    fireEvent.click(zoomButton(1, 'Zoom pane'));
    expect(pane(2)).toHaveClass('hidden');

    fireEvent.click(within(pane(1)).getByRole('button', { name: 'Open this document beside' }));

    expect(pane(1)).not.toHaveClass('hidden');
    expect(pane(2)).not.toHaveClass('hidden');
    expect(divider()).not.toHaveClass('hidden');
    expect(within(pane(2)).getByRole('tab', { name: 'Chart A' })).toHaveAttribute(
      'aria-selected',
      'true'
    );
  });

  it('keeps the zoom when a new document opens in the zoomed pane', () => {
    render(<Workbench />);
    fireEvent.click(zoomButton(1, 'Zoom pane'));
    fireEvent.click(screen.getByRole('button', { name: 'Open Chart C' }));
    expect(within(pane(1)).getByRole('tab', { name: 'Chart C' })).toBeInTheDocument();
    expect(pane(2)).toHaveClass('hidden');
    expect(zoomButton(1, 'Restore layout')).toHaveAttribute('aria-pressed', 'true');
  });

  it('does not bring a zoom back that the layout could not show', () => {
    const { rerender } = render(<Workbench />);
    fireEvent.keyDown(composer(), zoomKey);
    expect(agent()).toHaveAttribute('data-zoomed', 'true');

    // The agent leaves the layout and comes back, by a way that does not end the zoom itself.
    rerender(<Workbench agentShown={false} />);
    expect(screen.getByTestId('documents')).toBeVisible();
    rerender(<Workbench />);

    expect(agent()).toHaveAttribute('data-zoomed', 'false');
    expect(screen.getByTestId('documents')).toBeVisible();
  });

  describe('⌘ ⇧ Enter', () => {
    it('zooms the document pane that has the focus, and goes back', () => {
      render(<Workbench />);
      fireEvent.keyDown(within(pane(2)).getByRole('tab', { name: 'Chart B' }), zoomKey);

      expect(pane(2)).not.toHaveClass('hidden');
      expect(pane(1)).toHaveClass('hidden');
      expect(agent()).not.toBeVisible();

      fireEvent.keyDown(within(pane(2)).getByRole('tab', { name: 'Chart B' }), zoomKey);

      expect(pane(1)).not.toHaveClass('hidden');
      expect(agent()).toBeVisible();
      expect(lifecycle.get('Chart A')).toEqual({ mounts: 1, unmounts: 0 });
      expect(lifecycle.get('Chart B')).toEqual({ mounts: 1, unmounts: 0 });
    });

    it('zooms the Agent panel when the focus is in it, with Ctrl too', () => {
      render(<Workbench />);
      fireEvent.keyDown(composer(), { key: 'Enter', ctrlKey: true, shiftKey: true });

      expect(agent()).toHaveAttribute('data-zoomed', 'true');
      expect(screen.getByTestId('documents')).not.toBeVisible();
      expect(probe('Chart A')).toHaveAttribute('data-hidden', 'true');
      expect(probe('Chart B')).toHaveAttribute('data-hidden', 'true');

      fireEvent.keyDown(composer(), zoomKey);

      expect(agent()).toHaveAttribute('data-zoomed', 'false');
      expect(screen.getByTestId('documents')).toBeVisible();
      expect(probe('Chart A')).toHaveAttribute('data-hidden', 'false');
      expect(lifecycle.get('Chart A')).toEqual({ mounts: 1, unmounts: 0 });
      expect(lifecycle.get('Chart B')).toEqual({ mounts: 1, unmounts: 0 });
    });

    it('zooms the pane in use when the focus is elsewhere in the shell', () => {
      render(<Workbench />);
      fireEvent.keyDown(screen.getByRole('button', { name: 'Files' }), zoomKey);
      expect(pane(1)).not.toHaveClass('hidden');
      expect(pane(2)).toHaveClass('hidden');
      expect(agent()).not.toBeVisible();
    });

    it('takes the key from the composer, so that it adds no line', () => {
      const onComposerKeyDown = vi.fn();
      render(<Workbench onComposerKeyDown={onComposerKeyDown} />);
      const event = createEvent.keyDown(composer(), zoomKey);
      fireEvent(composer(), event);
      expect(event.defaultPrevented).toBe(true);
      expect(onComposerKeyDown).not.toHaveBeenCalled();
      expect(agent()).toHaveAttribute('data-zoomed', 'true');
    });

    it.each([
      ['Enter', { key: 'Enter' }],
      ['⌘ Enter', { key: 'Enter', metaKey: true }],
      ['Ctrl Enter', { key: 'Enter', ctrlKey: true }],
      ['Shift Enter', { key: 'Enter', shiftKey: true }],
      ['Escape', { key: 'Escape' }],
      ['⌘ ⇧ Escape', { key: 'Escape', metaKey: true, shiftKey: true }],
    ])('leaves %s to the composer', (_name, init) => {
      const onComposerKeyDown = vi.fn();
      render(<Workbench onComposerKeyDown={onComposerKeyDown} />);
      const event = createEvent.keyDown(composer(), init);
      fireEvent(composer(), event);
      expect(event.defaultPrevented).toBe(false);
      expect(onComposerKeyDown).toHaveBeenCalledTimes(1);
      expect(agent()).toHaveAttribute('data-zoomed', 'false');
      expect(pane(1)).not.toHaveClass('hidden');
      expect(pane(2)).not.toHaveClass('hidden');
    });

    it('does not toggle again while the key repeats', () => {
      render(<Workbench />);
      fireEvent.keyDown(composer(), zoomKey);
      const repeated = createEvent.keyDown(composer(), { ...zoomKey, repeat: true });
      fireEvent(composer(), repeated);
      expect(repeated.defaultPrevented).toBe(true);
      expect(agent()).toHaveAttribute('data-zoomed', 'true');
    });

    it('leaves the key to a dialog (the Files menu opens a file beside with it)', () => {
      render(<Workbench />);
      const event = createEvent.keyDown(screen.getByLabelText('Search files'), zoomKey);
      fireEvent(screen.getByLabelText('Search files'), event);
      expect(event.defaultPrevented).toBe(false);
      expect(pane(2)).not.toHaveClass('hidden');
      expect(agent()).toHaveAttribute('data-zoomed', 'false');
    });

    it('does nothing while a control view is in front', () => {
      render(<Workbench shortcutEnabled={false} />);
      const event = createEvent.keyDown(composer(), zoomKey);
      fireEvent(composer(), event);
      expect(event.defaultPrevented).toBe(false);
      expect(agent()).toHaveAttribute('data-zoomed', 'false');
    });

    it('does nothing when no surface can get more room', () => {
      render(<Workbench agentShown={false} />);
      fireEvent.click(within(pane(2)).getByRole('button', { name: 'Close Chart B' }));
      const tab = within(pane(1)).getByRole('tab', { name: 'Chart A' });
      const event = createEvent.keyDown(tab, zoomKey);
      fireEvent(tab, event);
      expect(event.defaultPrevented).toBe(false);
      expect(pane(1)).not.toHaveClass('hidden');
    });
  });
});
