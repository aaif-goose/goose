import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { IntlTestWrapper } from '../i18n/test-utils';
import ImagePreview from './ImagePreview';

const SRC = 'data:image/png;base64,AAAA';

const renderWithIntl = (ui: React.ReactElement) => render(ui, { wrapper: IntlTestWrapper });

describe('ImagePreview', () => {
  it('renders the inline thumbnail at a fixed size', () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    const thumbnail = screen.getByRole('button', { name: 'PatBeam image' });
    expect(thumbnail.className).toContain('max-h-40');
    expect(screen.getByText('Click to expand')).toBeInTheDocument();
  });

  it('opens a viewer at the natural image size on click', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    const thumbnail = screen.getByRole('button', { name: 'PatBeam image' });
    await userEvent.click(thumbnail);

    const viewer = screen.getByRole('dialog');
    const viewerImage = within(viewer).getByRole('img', { name: 'PatBeam image' });
    // Unconstrained so the original resolution is visible.
    expect(viewerImage.className).toContain('max-w-none');
    expect(viewerImage.className).toContain('max-h-none');
    expect(viewerImage).toHaveAttribute('src', SRC);
    // No forced width until the natural size is known from the load event.
    expect(viewerImage.style.width).toBe('');

    // The thumbnail stays collapsed: there is no intermediate inline state.
    expect(thumbnail.className).toContain('max-h-40');
    expect(thumbnail.className).not.toContain('max-h-96');
  });

  it('closes the viewer on Escape and restores focus to the thumbnail', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    const thumbnail = screen.getByRole('button', { name: 'PatBeam image' });
    await userEvent.click(thumbnail);
    expect(screen.getByRole('dialog')).toBeInTheDocument();

    await userEvent.keyboard('{Escape}');

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await waitFor(() => expect(document.activeElement).toBe(thumbnail));
  });

  it('closes the viewer via the close button', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    await userEvent.click(screen.getByRole('button', { name: 'PatBeam image' }));
    const closeButton = within(screen.getByRole('dialog')).getByRole('button', { name: 'Close' });
    await userEvent.click(closeButton);

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('opens the viewer with Enter on a focused thumbnail', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    const thumbnail = screen.getByRole('button', { name: 'PatBeam image' });
    thumbnail.focus();
    await userEvent.keyboard('{Enter}');

    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('makes the scrollable region focusable so keyboard users can scroll it', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    await userEvent.click(screen.getByRole('button', { name: 'PatBeam image' }));

    const viewerImage = within(screen.getByRole('dialog')).getByRole('img', {
      name: 'PatBeam image',
    });
    expect(viewerImage.parentElement).toHaveAttribute('tabindex', '0');
  });

  const loadViewerImage = async () => {
    await userEvent.click(screen.getByRole('button', { name: 'PatBeam image' }));
    const viewerImage = within(screen.getByRole('dialog')).getByRole('img', {
      name: 'PatBeam image',
    });
    Object.defineProperty(viewerImage, 'naturalWidth', { configurable: true, value: 1600 });
    Object.defineProperty(viewerImage, 'naturalHeight', { configurable: true, value: 8000 });
    fireEvent.load(viewerImage);
    await waitFor(() => expect(viewerImage.style.width).toBe('1600px'));
    return viewerImage;
  };

  it('zooms with Ctrl+wheel and resets when reopened', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);
    const viewerImage = await loadViewerImage();

    fireEvent.wheel(viewerImage, { ctrlKey: true, deltaY: -100 });
    expect(parseFloat(viewerImage.style.width)).toBeGreaterThan(1600);

    await userEvent.keyboard('{Escape}');
    await userEvent.click(screen.getByRole('button', { name: 'PatBeam image' }));
    const reopenedImage = within(screen.getByRole('dialog')).getByRole('img', {
      name: 'PatBeam image',
    });
    await waitFor(() => expect(reopenedImage.style.width).toBe('1600px'));
  });

  it('toggles between fitted and natural size on double click', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);
    const viewerImage = await loadViewerImage();

    fireEvent.dblClick(viewerImage);
    expect(parseFloat(viewerImage.style.width)).toBeLessThan(1600);

    fireEvent.dblClick(viewerImage);
    await waitFor(() => expect(viewerImage.style.width).toBe('1600px'));
  });

  it('closes the viewer when the backdrop is clicked', async () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    await userEvent.click(screen.getByRole('button', { name: 'PatBeam image' }));
    fireEvent.click(screen.getByRole('dialog'));

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('shows an error message when the image fails to load', () => {
    renderWithIntl(<ImagePreview src={SRC} />);

    const thumbnail = screen.getByRole('button', { name: 'PatBeam image' });
    fireEvent.error(thumbnail);

    expect(screen.getByText('Unable to load image')).toBeInTheDocument();
  });
});
