import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { buildRedlineModel } from '@patbeam/craft';
import { docxRedlineOf } from '../../matter/docxReview';
import type { DocxReviewOutcome } from '../../matter/types';
import { PaneContainer, type PaneFileAccess } from './PaneContainer';
import { initialPanesState, paneActions, paneReducer } from './paneReducer';

const here = path.dirname(fileURLToPath(import.meta.url));
/** Real claims with one tracked change of the attorney that waits. */
const REDLINE = docxRedlineOf(
  buildRedlineModel(
    new Uint8Array(
      fs.readFileSync(
        path.resolve(here, '../../../../../packages/patbeam-craft/fixtures/claims.docx')
      )
    )
  )
);

const STATE = paneReducer(
  initialPanesState,
  paneActions.openTab({ kind: 'docx', title: 'Claims.docx', path: 'drafts/Claims.docx' })
);

const unused = async (): Promise<never> => {
  throw new Error('This tab does not read this');
};

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

describe('a .docx tab', () => {
  it('opens the review of the file, and Accept names the file of the tab', async () => {
    const acceptDocxChanges = vi.fn(async (): Promise<DocxReviewOutcome> => ({
      ok: true,
      resolvedCount: 1,
      redline: REDLINE,
    }));
    const files: PaneFileAccess = {
      loadDocxHtml: unused,
      loadText: unused,
      loadImageSrc: unused,
      loadDocxRedline: vi.fn(async () => REDLINE),
      acceptDocxChanges,
      rejectDocxChanges: vi.fn(unused),
    };
    render(<PaneContainer state={STATE} dispatch={() => undefined} files={files} />);

    expect(await screen.findByText('1 tracked change')).toBeInTheDocument();
    expect(files.loadDocxRedline).toHaveBeenCalledWith('drafts/Claims.docx');
    fireEvent.click(screen.getByRole('button', { name: /^Accept the change of Mara Keller/ }));
    expect(acceptDocxChanges).toHaveBeenCalledWith(
      'drafts/Claims.docx',
      REDLINE.model.changes[0].revisionIds
    );
  });

  it('shows the read-only preview when the matter gives no review', async () => {
    const files: PaneFileAccess = {
      loadDocxHtml: vi.fn(async () => ({ html: '<p>A sensor assembly (10).</p>' })),
      loadText: unused,
      loadImageSrc: unused,
    };
    render(<PaneContainer state={STATE} dispatch={() => undefined} files={files} />);

    expect(await screen.findByText('A sensor assembly (10).')).toBeInTheDocument();
    expect(screen.getByText('Read only')).toBeInTheDocument();
    expect(files.loadDocxHtml).toHaveBeenCalledWith('drafts/Claims.docx');
  });
});
