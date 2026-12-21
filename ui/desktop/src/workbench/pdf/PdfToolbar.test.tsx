import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { toolLabelClass } from '../panes/paneStyles';
import { PdfAnnotationTools } from './PdfAnnotationTools';
import type { PdfPageOcrStatus } from './PdfPage';
import { PdfToolbar } from './PdfToolbar';

function renderToolbar(
  options: {
    openCount?: number;
    boxMode?: boolean;
    annotationsOpen?: boolean;
    ocrState?: PdfPageOcrStatus;
  } = {}
) {
  const handlers = {
    onFigures: vi.fn(),
    onToggleBoxMode: vi.fn(),
    onToggleAnnotations: vi.fn(),
    onFitWidth: vi.fn(),
  };
  render(
    <PdfToolbar
      pageCount={248}
      currentPage={3}
      onGoToPage={() => undefined}
      zoomPercent={62}
      isFitWidth={false}
      onFitWidth={handlers.onFitWidth}
      onZoomIn={() => undefined}
      onZoomOut={() => undefined}
      onFigures={handlers.onFigures}
      figuresBusy={false}
      ocrState={options.ocrState}
      endSlot={
        <PdfAnnotationTools
          boxMode={options.boxMode ?? false}
          onToggleBoxMode={handlers.onToggleBoxMode}
          annotationsOpen={options.annotationsOpen ?? false}
          openCount={options.openCount ?? 0}
          onToggleAnnotations={handlers.onToggleAnnotations}
        />
      }
    />
  );
  return handlers;
}

/** The text of the button that is left when its label hides in a narrow toolbar. */
function textWithoutCollapsingLabel(button: HTMLElement): string {
  const copy = button.cloneNode(true) as HTMLElement;
  copy.querySelectorAll('span').forEach((span) => {
    if (span.className.split(' ').includes(toolLabelClass)) span.remove();
  });
  return copy.textContent ?? '';
}

describe('PdfToolbar', () => {
  it('the row is a container that clips nothing by a wrap, so its controls can give way in steps', () => {
    renderToolbar();
    const toolbar = screen.getByRole('toolbar', { name: 'PDF controls' });
    expect(toolbar).toHaveClass('@container', 'overflow-hidden', 'whitespace-nowrap');
  });

  it('Figures, Box and Annotations keep their accessible names when their labels hide', () => {
    renderToolbar();
    for (const name of ['Figures', 'Box', 'Annotations']) {
      const button = screen.getByRole('button', { name });
      expect(button).toHaveAttribute('aria-label', name);
      expect(button).toHaveAttribute('title');
      const label = within(button).getByText(name);
      expect(label).toHaveClass(toolLabelClass);
      // With the label hidden, the icon stays.
      expect(button.querySelector('svg')).not.toBeNull();
      expect(textWithoutCollapsingLabel(button)).toBe('');
    }
  });

  it('the count of open annotations stays in view and in the name when the label hides', () => {
    renderToolbar({ openCount: 12 });
    const button = screen.getByRole('button', { name: 'Annotations (12 open)' });
    expect(within(button).getByText('Annotations')).toHaveClass(toolLabelClass);
    expect(within(button).getByText('12')).not.toHaveClass(toolLabelClass);
    expect(textWithoutCollapsingLabel(button)).toBe('12');
  });

  it('the buttons still work and show their state', async () => {
    const user = userEvent.setup();
    const handlers = renderToolbar({ boxMode: true, annotationsOpen: true, openCount: 2 });
    const box = screen.getByRole('button', { name: 'Box' });
    const annotations = screen.getByRole('button', { name: 'Annotations (2 open)' });
    expect(box).toHaveAttribute('aria-pressed', 'true');
    expect(annotations).toHaveAttribute('aria-pressed', 'true');

    await user.click(box);
    await user.click(annotations);
    await user.click(screen.getByRole('button', { name: 'Figures' }));
    expect(handlers.onToggleBoxMode).toHaveBeenCalledTimes(1);
    expect(handlers.onToggleAnnotations).toHaveBeenCalledTimes(1);
    expect(handlers.onFigures).toHaveBeenCalledTimes(1);
  });

  it('the page field and the zoom controls have names that do not depend on a visible label', async () => {
    const user = userEvent.setup();
    const handlers = renderToolbar();
    expect(screen.getByRole('textbox', { name: 'Page, of 248' })).toHaveValue('3');
    expect(screen.getByRole('button', { name: 'Zoom out' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Zoom in' })).toBeInTheDocument();
    // "Fit width" hides first; the zoom percent does the same and stays longer.
    await user.click(screen.getByRole('button', { name: 'Zoom 62 percent. Fit the width' }));
    expect(handlers.onFitWidth).toHaveBeenCalledTimes(1);
  });

  it('only the page total gives way when the row is full', () => {
    renderToolbar();
    expect(screen.getByText('/ 248')).toHaveClass('min-w-0', 'truncate');
    for (const name of ['Figures', 'Box', 'Annotations', 'Zoom out', 'Zoom in']) {
      expect(screen.getByRole('button', { name })).toHaveClass('flex-none');
    }
  });

  it('renders OCR loading and ready pills cleanly without cluttering idle native pages', () => {
    const { unmount } = render(
      <PdfToolbar
        pageCount={10}
        currentPage={1}
        onGoToPage={() => undefined}
        zoomPercent={100}
        isFitWidth={true}
        onFitWidth={() => undefined}
        onZoomIn={() => undefined}
        onZoomOut={() => undefined}
        figuresBusy={false}
        ocrState="idle"
      />
    );
    expect(screen.queryByText('OCR')).not.toBeInTheDocument();
    expect(screen.queryByText('OCR…')).not.toBeInTheDocument();
    unmount();

    renderToolbar({ ocrState: 'loading' });
    const loadingPill = screen.getByText('OCR…');
    expect(loadingPill).toHaveAttribute(
      'title',
      'Recognizing scanned text locally via Darkline…'
    );
    expect(loadingPill).toHaveClass('@max-[340px]:hidden');
    expect(loadingPill.querySelector('svg')).not.toBeNull();
  });

  it('shows the ready OCR pill with tooltip and 2-pane-friendly breakpoint', () => {
    renderToolbar({ ocrState: 'ready' });
    const readyPill = screen.getByText('OCR');
    expect(readyPill).toHaveAttribute(
      'title',
      'Text recognized locally via Darkline — select, copy, annotate, or ask agent'
    );
    expect(readyPill).toHaveClass('@max-[340px]:hidden');
  });
});
