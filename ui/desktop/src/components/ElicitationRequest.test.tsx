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

  it('requires explicit choices for required fields without defaults', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);
    renderElicitationRequest(onSubmit, {
      requested_schema: {
        type: 'object',
        properties: {
          color: { type: 'string', enum: ['blue', 'green'] },
          count: { type: 'integer', minimum: 0 },
          compact: { type: 'boolean', description: 'Use compact layout' },
        },
        required: ['color', 'count', 'compact'],
      },
    });

    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getAllByText('This field is required')).toHaveLength(3);

    const color = screen.getByRole('combobox', { name: /color/i });
    const count = screen.getByRole('spinbutton', { name: /count/i });
    const compact = screen.getByRole('combobox', { name: /compact/i });
    expect(color).toHaveValue('');
    expect(count).toHaveValue(null);
    expect(compact).toHaveValue('');
    expect(compact).toHaveAccessibleDescription('Use compact layout');

    await userEvent.selectOptions(color, 'green');
    await userEvent.type(count, '0');
    await userEvent.selectOptions(compact, 'False');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', {
      color: 'green',
      count: 0,
      compact: false,
    });
  });

  it('omits unanswered optional fields and preserves explicit defaults', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);
    renderElicitationRequest(onSubmit, {
      requested_schema: {
        type: 'object',
        properties: {
          note: { type: 'string' },
          amount: { type: 'number' },
          compact: { type: 'boolean' },
          color: { type: 'string', enum: ['blue', 'green'] },
          defaultCount: { type: 'integer', default: 0 },
          defaultCompact: { type: 'boolean', default: false },
          defaultColor: { type: 'string', enum: ['blue', 'green'], default: 'blue' },
        },
        required: ['defaultCount', 'defaultCompact', 'defaultColor'],
      },
    });

    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', {
      defaultCount: 0,
      defaultCompact: false,
      defaultColor: 'blue',
    });
  });

  it('omits optional selections that the user clears', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);
    renderElicitationRequest(onSubmit, {
      requested_schema: {
        type: 'object',
        properties: {
          amount: { type: 'number' },
          compact: { type: 'boolean' },
          color: { type: 'string', enum: ['blue', 'green'] },
        },
      },
    });

    const amount = screen.getByRole('spinbutton', { name: 'amount' });
    const compact = screen.getByRole('combobox', { name: 'compact' });
    const color = screen.getByRole('combobox', { name: 'color' });
    await userEvent.type(amount, '2.5');
    await userEvent.selectOptions(compact, 'True');
    await userEvent.selectOptions(color, 'blue');
    await userEvent.clear(amount);
    await userEvent.selectOptions(compact, '');
    await userEvent.selectOptions(color, '');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', {});
  });

  it('distinguishes an empty enum value from an unanswered required field', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);
    renderElicitationRequest(onSubmit, {
      requested_schema: {
        type: 'object',
        properties: { color: { type: 'string', enum: ['', 'blue'] } },
        required: ['color'],
      },
    });

    const color = screen.getByRole('combobox', { name: /color/i });
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).not.toHaveBeenCalled();
    await userEvent.selectOptions(color, screen.getByRole('option', { name: '' }));
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', { color: '' });
  });

  it('requires explicit answers for fields with inherited object names', async () => {
    const onSubmit = vi.fn<SubmitElicitationResponse>().mockResolvedValue(true);
    renderElicitationRequest(onSubmit, {
      requested_schema: {
        type: 'object',
        properties: {
          constructor: { type: 'number' },
          toString: { type: 'string' },
        },
        required: ['constructor', 'toString'],
      },
    });

    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getAllByText('This field is required')).toHaveLength(2);

    const count = screen.getByRole('spinbutton', { name: /constructor/i });
    const note = screen.getByRole('textbox', { name: /toString/i });
    expect(count).toHaveValue(null);
    expect(note).toHaveValue('');
    await userEvent.type(count, '0');
    await userEvent.type(note, 'Example');
    await userEvent.clear(count);
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getAllByText('This field is required')).toHaveLength(1);

    await userEvent.type(count, '0');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(onSubmit).toHaveBeenCalledWith('elicitation-1', { constructor: 0, toString: 'Example' });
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
