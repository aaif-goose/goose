import { useRef } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { PanelResizeHandle } from './PanelResizeHandle';
import {
  PANEL_BOUNDS,
  PANEL_WIDTHS_STORAGE_KEY,
  PANEL_WIDTH_VARIABLES,
  clampPanelWidth,
  readPanelWidths,
  usePanelWidths,
} from './panelWidths';

interface HostProps {
  /** The width that the Agent panel shares with the documents. */
  available?: number;
  agentEdge?: 'left' | 'right';
}

function Host({ available, agentEdge = 'right' }: HostProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const [widths, setPanelWidth] = usePanelWidths();
  return (
    <div ref={containerRef} data-testid="container">
      <PanelResizeHandle
        label="Width of the Agent panel"
        edge={agentEdge}
        width={widths.agent}
        bounds={PANEL_BOUNDS.agent}
        variable={PANEL_WIDTH_VARIABLES.agent}
        containerRef={containerRef}
        getAvailableWidth={() => available}
        onWidthChange={(width) => setPanelWidth('agent', width)}
      />
      <PanelResizeHandle
        label="Width of the side drawer"
        edge="left"
        width={widths.drawer}
        bounds={PANEL_BOUNDS.drawer}
        variable={PANEL_WIDTH_VARIABLES.drawer}
        containerRef={containerRef}
        onWidthChange={(width) => setPanelWidth('drawer', width)}
      />
    </div>
  );
}

const agentHandle = () => screen.getByRole('separator', { name: 'Width of the Agent panel' });
const drawerHandle = () => screen.getByRole('separator', { name: 'Width of the side drawer' });
const widthOf = (handle: HTMLElement) => Number(handle.getAttribute('aria-valuenow'));
const kept = () => JSON.parse(window.localStorage.getItem(PANEL_WIDTHS_STORAGE_KEY) ?? 'null');

function drag(handle: HTMLElement, from: number, to: number) {
  fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: from });
  fireEvent.pointerMove(handle, { pointerId: 1, clientX: to });
  fireEvent.pointerUp(handle, { pointerId: 1, clientX: to });
}

beforeEach(() => {
  window.localStorage.clear();
  // jsdom has no pointer capture.
  Element.prototype.setPointerCapture = vi.fn();
});

describe('PanelResizeHandle', () => {
  it('starts at the default widths and keeps nothing until the person changes a width', () => {
    render(<Host />);
    expect(widthOf(agentHandle())).toBe(372);
    expect(widthOf(drawerHandle())).toBe(300);
    expect(agentHandle()).toHaveAttribute('aria-valuemin', '280');
    expect(agentHandle()).toHaveAttribute('aria-valuemax', '620');
    expect(kept()).toBeNull();
  });

  it('a drag of the right edge makes the panel wider, and the width is kept', () => {
    render(<Host />);
    drag(agentHandle(), 500, 560);
    expect(widthOf(agentHandle())).toBe(432);
    expect(kept()).toEqual({ agent: 432, drawer: 300 });
  });

  it('a drag of the left edge to the left makes the panel wider', () => {
    render(<Host />);
    drag(drawerHandle(), 900, 820);
    expect(widthOf(drawerHandle())).toBe(380);
    expect(kept()).toEqual({ agent: 372, drawer: 380 });
  });

  it('stops at the smallest and the largest width', () => {
    render(<Host />);
    drag(agentHandle(), 500, 5000);
    expect(widthOf(agentHandle())).toBe(620);
    drag(agentHandle(), 500, -5000);
    expect(widthOf(agentHandle())).toBe(280);
    drag(drawerHandle(), 900, -5000);
    expect(widthOf(drawerHandle())).toBe(520);
    drag(drawerHandle(), 900, 5000);
    expect(widthOf(drawerHandle())).toBe(260);
  });

  it('does not let the panel take more than half of the width it shares with the documents', () => {
    render(<Host available={900} />);
    drag(agentHandle(), 500, 5000);
    expect(widthOf(agentHandle())).toBe(450);
  });

  it('writes the CSS variable and guards the container during a drag, with no change of state', () => {
    render(<Host />);
    const container = screen.getByTestId('container');
    const handle = agentHandle();

    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: 500 });
    expect(container).toHaveAttribute('data-resizing', 'true');
    expect(handle).toHaveAttribute('data-dragging', 'true');
    fireEvent.pointerMove(handle, { pointerId: 1, clientX: 540 });
    expect(widthOf(handle)).toBe(372);
    expect(kept()).toBeNull();

    fireEvent.pointerUp(handle, { pointerId: 1, clientX: 540 });
    expect(container).not.toHaveAttribute('data-resizing');
    expect(handle).not.toHaveAttribute('data-dragging');
    expect(container.style.getPropertyValue(PANEL_WIDTH_VARIABLES.agent)).toBe('412px');
    expect(widthOf(handle)).toBe(412);
  });

  it('a click with no move changes nothing', () => {
    window.localStorage.setItem(PANEL_WIDTHS_STORAGE_KEY, '{"agent":600,"drawer":300}');
    render(<Host available={900} />);
    const handle = agentHandle();
    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: 500 });
    fireEvent.pointerUp(handle, { pointerId: 1, clientX: 500 });
    expect(widthOf(handle)).toBe(600);
    expect(kept()).toEqual({ agent: 600, drawer: 300 });
  });

  it('a double click gives the default width again', () => {
    render(<Host />);
    drag(agentHandle(), 500, 600);
    drag(drawerHandle(), 900, 800);
    fireEvent.doubleClick(agentHandle());
    fireEvent.doubleClick(drawerHandle());
    expect(widthOf(agentHandle())).toBe(372);
    expect(widthOf(drawerHandle())).toBe(300);
    expect(kept()).toEqual({ agent: 372, drawer: 300 });
  });

  it('the arrow keys move the edge, Home and End go to the limits, Enter gives the default', () => {
    render(<Host />);
    const agent = agentHandle();
    fireEvent.keyDown(agent, { key: 'ArrowRight' });
    expect(widthOf(agent)).toBe(388);
    fireEvent.keyDown(agent, { key: 'ArrowLeft' });
    fireEvent.keyDown(agent, { key: 'ArrowLeft' });
    expect(widthOf(agent)).toBe(356);
    fireEvent.keyDown(agent, { key: 'Home' });
    expect(widthOf(agent)).toBe(280);
    fireEvent.keyDown(agent, { key: 'ArrowLeft' });
    expect(widthOf(agent)).toBe(280);
    fireEvent.keyDown(agent, { key: 'End' });
    expect(widthOf(agent)).toBe(620);
    fireEvent.keyDown(agent, { key: 'Enter' });
    expect(widthOf(agent)).toBe(372);

    // The drawer has its handle on the left edge: ArrowLeft makes it wider.
    const drawer = drawerHandle();
    fireEvent.keyDown(drawer, { key: 'ArrowLeft' });
    expect(widthOf(drawer)).toBe(316);
    fireEvent.keyDown(drawer, { key: 'ArrowRight' });
    expect(widthOf(drawer)).toBe(300);
    expect(kept()).toEqual({ agent: 372, drawer: 300 });
  });

  it('opens with the widths that were kept', () => {
    window.localStorage.setItem(PANEL_WIDTHS_STORAGE_KEY, '{"agent":480,"drawer":420}');
    render(<Host />);
    expect(widthOf(agentHandle())).toBe(480);
    expect(widthOf(drawerHandle())).toBe(420);
  });

  it.each([
    ['text that is not JSON', '{oops', 372, 300],
    ['values that are not numbers', '{"agent":"wide","drawer":null}', 372, 300],
    ['a list', '[480,420]', 372, 300],
    ['widths out of bounds', '{"agent":99999,"drawer":-5}', 620, 260],
    ['one good value', '{"agent":440}', 440, 300],
  ])('opens safely with %s in the store', (_label, raw, agent, drawer) => {
    window.localStorage.setItem(PANEL_WIDTHS_STORAGE_KEY, raw);
    render(<Host />);
    expect(widthOf(agentHandle())).toBe(agent);
    expect(widthOf(drawerHandle())).toBe(drawer);
  });

  it('still resizes when the store refuses to read or write', () => {
    const storePrototype = Object.getPrototypeOf(window.localStorage);
    const getItem = vi.spyOn(storePrototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    const setItem = vi.spyOn(storePrototype, 'setItem').mockImplementation(() => {
      throw new Error('full');
    });
    try {
      render(<Host />);
      drag(agentHandle(), 500, 560);
      expect(widthOf(agentHandle())).toBe(432);
    } finally {
      getItem.mockRestore();
      setItem.mockRestore();
    }
  });
});

describe('panel widths', () => {
  it('clamps to the bounds and to the share of the available width', () => {
    const bounds = PANEL_BOUNDS.agent;
    expect(clampPanelWidth(bounds, 100)).toBe(280);
    expect(clampPanelWidth(bounds, 900)).toBe(620);
    expect(clampPanelWidth(bounds, 431.6)).toBe(432);
    expect(clampPanelWidth(bounds, 900, 1000)).toBe(500);
    // A very narrow workspace never pushes the panel below its smallest width.
    expect(clampPanelWidth(bounds, 900, 400)).toBe(280);
    expect(clampPanelWidth(bounds, 900, 0)).toBe(620);
  });

  it('reads defaults when there is no store', () => {
    expect(readPanelWidths(undefined)).toEqual({ agent: 372, drawer: 300 });
  });
});
