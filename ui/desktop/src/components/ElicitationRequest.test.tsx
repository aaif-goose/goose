import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type { ActionRequired } from '../types/message';
import { IntlTestWrapper } from '../i18n/test-utils';
import ElicitationRequest from './ElicitationRequest';

const actionRequiredContent = {
  type: 'actionRequired',
  data: {
    actionType: 'elicitation',
    id: 'elicitation-1',
    message: 'Need more information',
    requested_schema: {
      type: 'object',
      properties: {},
    },
  },
} satisfies ActionRequired & { type: 'actionRequired' };

type ElicitationData = Extract<ActionRequired['data'], { actionType: 'elicitation' }>;

type SubmitElicitationResponse = (
  elicitationId: string,
  userData: Record<string, unknown>
) => Promise<boolean>;

function renderElicitationRequest(
  onSubmit: SubmitElicitationResponse,
  data: Partial<ElicitationData> = {},
  isCancelledMessage = false
) {
  return render(
    <ElicitationRequest
      isCancelledMessage={isCancelledMessage}
      isClicked={false}
      actionRequiredContent={{
        ...actionRequiredContent,
        data: { ...actionRequiredContent.data, ...data },
      }}
      onSubmit={onSubmit}
    />,
    { wrapper: IntlTestWrapper }
  );
}

describe('ElicitationRequest', () => {
  it('shows the requester separately from the form message and supports keyboard submission', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);

    renderElicitationRequest(onSubmit, {
      requester: 'Calendar',
      message: 'Requested by: Issues',
      requested_schema: {
        type: 'object',
        properties: { name: { type: 'string' } },
        required: ['name'],
      },
    });

    const requester = screen.getByText('Requested by:');
    expect(requester).toHaveTextContent('Requested by: Calendar');
    expect(screen.getByText('Requested by: Issues')).toBeInTheDocument();

    await userEvent.type(screen.getByRole('textbox', { name: /name/i }), 'Ada{Enter}');

    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', { name: 'Ada' });
    expect(await screen.findByText('Information submitted')).toBeInTheDocument();
    expect(screen.getByText('Requested by:')).toHaveTextContent('Requested by: Calendar');
  });

  it('keeps the unknown requester visible on a cancelled card', () => {
    renderElicitationRequest(vi.fn<SubmitElicitationResponse>(), {}, true);

    expect(screen.getByText('Requested by:')).toHaveTextContent('Requested by: Unknown ACP server');
    expect(screen.getByText('Information request was cancelled.')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('keeps the requester visible when the form expires', () => {
    vi.useFakeTimers();
    try {
      renderElicitationRequest(vi.fn<SubmitElicitationResponse>(), { requester: 'Calendar' });

      act(() => vi.advanceTimersByTime(300_000));

      expect(screen.getByText('Requested by:')).toHaveTextContent('Requested by: Calendar');
      expect(screen.getByText(/This request has expired/)).toBeInTheDocument();
      expect(screen.queryByRole('button')).not.toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('shows submitted state when the response is accepted', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);

    renderElicitationRequest(onSubmit);

    await userEvent.click(screen.getByRole('button', { name: 'Accept' }));

    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', {});
    expect(await screen.findByText('Information submitted')).toBeInTheDocument();
  });

  it('shows submitted state while the response is pending', async () => {
    let resolveSubmission: (value: boolean) => void = () => {};
    const submission = new Promise<boolean>((resolve) => {
      resolveSubmission = resolve;
    });
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockReturnValue(submission);

    renderElicitationRequest(onSubmit);

    await userEvent.click(screen.getByRole('button', { name: 'Accept' }));

    expect(screen.getByText('Information submitted')).toBeInTheDocument();

    await act(async () => {
      resolveSubmission(true);
      await submission;
    });
  });

  it('keeps the request actionable when no ACP request is pending', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(false);

    renderElicitationRequest(onSubmit);

    await userEvent.click(screen.getByRole('button', { name: 'Accept' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This request is no longer active. The requester will need to ask again.'
    );
    expect(screen.queryByText('Information submitted')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Accept' })).toBeEnabled();
  });
});
