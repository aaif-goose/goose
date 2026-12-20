/** The shared control styles of the document panes, from the v3 mockup (28px round controls). */

const focusRing =
  'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary focus-visible:ring-offset-0';

export const iconButtonClass = `inline-flex h-7 w-7 flex-none items-center justify-center rounded-full text-text-tertiary transition-colors duration-150 hover:bg-background-tertiary hover:text-text-primary disabled:pointer-events-none disabled:opacity-40 ${focusRing}`;

export const smallIconButtonClass = `inline-flex h-6 w-6 flex-none items-center justify-center rounded-full text-text-tertiary transition-colors duration-150 hover:bg-background-tertiary hover:text-text-primary disabled:pointer-events-none disabled:opacity-40 ${focusRing}`;

export const pillButtonClass = `inline-flex h-7 flex-none items-center gap-1.5 whitespace-nowrap rounded-full px-2.5 text-xs font-medium text-text-secondary transition-colors duration-150 hover:bg-background-tertiary hover:text-text-primary disabled:pointer-events-none disabled:opacity-40 ${focusRing}`;

/** The 36px tool row of a pane, below its tab strip. */
export const toolRowClass =
  '@container flex h-9 flex-none items-center gap-1 overflow-hidden whitespace-nowrap border-b border-border-secondary bg-background-primary px-2.5 text-xs text-text-secondary';

/**
 * The label of a secondary button of a tool row. In a narrow row the label hides and the button
 * stays as its icon, so the button must have an `aria-label`. The limit is the width of the row
 * without its padding; see the steps in `PdfToolbar`.
 */
export const toolLabelClass = '@max-[566px]:hidden';

/** The quiet ground behind a page or a sheet. */
export const deskClass = 'bg-background-secondary/50';
