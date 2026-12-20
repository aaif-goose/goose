import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { Job, Matter } from '@patbeam/craft';
import { MatterJobSelector } from './MatterJobSelector';

const LONG_MATTER = 'EP-2026-0142 Solid-State Battery Electrolyte Composition';
const LONG_JOB = 'Reply to the communication under Article 94(3) EPC of 2026-11-03';
const FOLDER = '/Users/person/Matters/EP-2026-0142';

function renderSelector(matterName: string, jobTitle: string) {
  const matter = { name: matterName } as Matter;
  const job = {
    id: 'job-1',
    title: jobTitle,
    state: 'in_progress',
    documents: [],
  } as unknown as Job;
  render(
    <MatterJobSelector
      matter={matter}
      folderPath={FOLDER}
      jobs={[job]}
      activeJob={job}
      jobStates={{}}
      recentMatters={[]}
      discoveredFolders={[]}
      onChooseFolder={() => undefined}
      onOpenFolderPath={() => undefined}
      onSelectJob={() => undefined}
      onCreateJob={async () => null}
      onRenameJob={async () => null}
      onUpdateJobState={async () => null}
    />
  );
}

describe('MatterJobSelector', () => {
  it('a long matter name and job title are cut with an ellipsis and stay in full in the tooltip', () => {
    renderSelector(LONG_MATTER, LONG_JOB);

    const matterButton = screen.getByTestId('matter-selector-button');
    const jobButton = screen.getByTestId('job-selector-button');

    expect(within(matterButton).getByText(LONG_MATTER)).toHaveClass('truncate');
    expect(within(jobButton).getByText(LONG_JOB)).toHaveClass('truncate');
    expect(matterButton.title).toBe(`${LONG_MATTER}\n${FOLDER}`);
    expect(jobButton.title).toBe(`${LONG_JOB}\nJobs of this matter`);

    // Each button can get narrower than its text and has a largest width, so the top bar holds.
    for (const button of [matterButton, jobButton]) {
      expect(button).toHaveClass('min-w-0');
      expect(button.className).toMatch(/\bmax-w-\[\d+px\]/);
    }
    expect(matterButton.parentElement).toHaveClass('min-w-0');
  });

  it('with no matter it asks for a folder', () => {
    render(
      <MatterJobSelector
        matter={null}
        folderPath={null}
        jobs={[]}
        activeJob={null}
        jobStates={{}}
        recentMatters={[]}
        discoveredFolders={[]}
        onChooseFolder={() => undefined}
        onOpenFolderPath={() => undefined}
        onSelectJob={() => undefined}
        onCreateJob={async () => null}
        onRenameJob={async () => null}
        onUpdateJobState={async () => null}
      />
    );
    const button = screen.getByTestId('matter-selector-button');
    expect(button).toHaveTextContent('Open matter');
    expect(button.title).toBe('Choose a matter folder');
  });
});
