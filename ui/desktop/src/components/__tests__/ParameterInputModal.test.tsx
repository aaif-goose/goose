import { useState } from 'react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { fireEvent, render, type RenderOptions, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import ParameterInputModal from '../ParameterInputModal';
import { IntlTestWrapper } from '../../i18n/test-utils';
import type { Parameter } from '../../recipe';

const renderWithIntl = (ui: React.ReactElement, options?: RenderOptions) =>
  render(ui, { wrapper: IntlTestWrapper, ...options });

const mockParameters: Parameter[] = [
  {
    key: 'param1',
    description: 'Test parameter 1',
    input_type: 'string',
    requirement: 'required',
  },
  {
    key: 'param2',
    description: 'Test parameter 2',
    input_type: 'select',
    requirement: 'optional',
    options: ['option1', 'option2'],
    default: 'option1',
  },
  {
    key: 'param3',
    description: 'Boolean parameter',
    input_type: 'boolean',
    requirement: 'optional',
    default: 'true',
  },
];

describe('ParameterInputModal', () => {
  const defaultProps = {
    parameters: mockParameters,
    onSubmit: vi.fn(),
    onClose: vi.fn(),
    initialValues: {},
  };

  beforeEach(() => {
    vi.clearAllMocks();
    // jsdom has no layout, so say which element is on top: here a part of the form.
    document.elementFromPoint = () => screen.queryByText('Recipe Parameters');
    Element.prototype.scrollIntoView = vi.fn();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  describe('Rendering', () => {
    it('renders modal with parameters', () => {
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      expect(screen.getByText('Recipe Parameters')).toBeInTheDocument();
      expect(screen.getByText('Test parameter 1')).toBeInTheDocument();
      expect(screen.getByText('Test parameter 2')).toBeInTheDocument();
      expect(screen.getByText('Boolean parameter')).toBeInTheDocument();
    });

    it('shows required indicator for required parameters', () => {
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      const requiredParam = screen.getByText('Test parameter 1');
      expect(requiredParam.parentElement?.querySelector('.text-red-500')).toBeInTheDocument();
    });
  });

  describe('Form Submission', () => {
    it('calls onSubmit with parameter values when submitted', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      await user.type(screen.getByLabelText(/test parameter 1/i), 'test value');
      await user.selectOptions(screen.getByLabelText(/test parameter 2/i), 'option2');

      const submitButton = screen.getByText('Start Recipe');
      await user.click(submitButton);

      expect(defaultProps.onSubmit).toHaveBeenCalledWith({
        param1: 'test value',
        param2: 'option2',
        param3: 'true',
      });
    });

    it('prevents the default form submission when Enter is pressed in a parameter field', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      let submitFired = false;
      let defaultPrevented: boolean | undefined;
      const captureSubmit = (event: Event) => {
        submitFired = true;
        // Read before suppressing, otherwise this listener would mask the result
        defaultPrevented = event.defaultPrevented;
        event.preventDefault();
      };
      document.addEventListener('submit', captureSubmit);

      try {
        await user.type(screen.getByLabelText(/test parameter 1/i), 'test value{Enter}');
      } finally {
        document.removeEventListener('submit', captureSubmit);
      }

      expect(submitFired).toBe(true);
      expect(defaultPrevented).toBe(true);
    });

    it('shows validation errors for required parameters', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      const submitButton = screen.getByText('Start Recipe');
      await user.click(submitButton);

      await waitFor(() => {
        expect(screen.getByText(/is required/)).toBeInTheDocument();
      });
      expect(defaultProps.onSubmit).not.toHaveBeenCalled();
    });

    it('shows validation errors for user-prompt parameters', async () => {
      const user = userEvent.setup();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          parameters={[
            {
              key: 'topic',
              description: 'Topic',
              input_type: 'string',
              requirement: 'user_prompt',
            },
          ]}
        />
      );

      const submitButton = screen.getByText('Start Recipe');
      await user.click(submitButton);

      await waitFor(() => {
        expect(screen.getByText('Topic is required')).toBeInTheDocument();
      });
      expect(defaultProps.onSubmit).not.toHaveBeenCalled();
    });

    it.each([
      {
        name: 'select value outside its options',
        parameter: {
          key: 'mode',
          description: 'Mode',
          input_type: 'select',
          requirement: 'required',
          options: ['safe'],
        } as Parameter,
        initialValue: 'hidden instruction',
        visibleValue: '',
      },
      {
        name: 'invalid boolean',
        parameter: {
          key: 'enabled',
          description: 'Enabled',
          input_type: 'boolean',
          requirement: 'required',
        } as Parameter,
        initialValue: 'hidden instruction',
        visibleValue: '',
      },
      {
        name: 'nonnumeric value',
        parameter: {
          key: 'iterations',
          description: 'Iterations',
          input_type: 'number',
          requirement: 'required',
        } as Parameter,
        initialValue: 'hidden instruction',
        visibleValue: null,
      },
      {
        name: 'number the browser cannot represent',
        parameter: {
          key: 'iterations',
          description: 'Iterations',
          input_type: 'number',
          requirement: 'required',
        } as Parameter,
        initialValue: '1.',
        visibleValue: null,
      },
    ])(
      'does not submit an invalid $name prefill',
      async ({ parameter, initialValue, visibleValue }) => {
        const user = userEvent.setup();
        const onSubmit = vi.fn();
        renderWithIntl(
          <ParameterInputModal
            {...defaultProps}
            onSubmit={onSubmit}
            parameters={[parameter]}
            initialValues={{ [parameter.key]: initialValue }}
          />
        );

        expect(screen.getByLabelText(new RegExp(`^${parameter.description}`))).toHaveValue(
          visibleValue
        );
        await user.click(screen.getByText('Start Recipe'));

        expect(onSubmit).not.toHaveBeenCalled();
      }
    );

    it('preserves free-text input for select parameters without options', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: 'mode',
              description: 'Mode',
              input_type: 'select',
              requirement: 'required',
            },
          ]}
        />
      );

      await user.type(screen.getByLabelText(/^Mode/), 'custom value');
      await user.click(screen.getByText('Start Recipe'));

      expect(onSubmit).toHaveBeenCalledWith({ mode: 'custom value' });
    });

    it('submits only declared parameter keys', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: 'topic',
              description: 'Topic',
              input_type: 'string',
              requirement: 'required',
            },
          ]}
          initialValues={{ topic: 'declared value', undeclared: 'hidden instruction' }}
        />
      );

      await user.click(screen.getByText('Start Recipe'));

      expect(onSubmit).toHaveBeenCalledWith({ topic: 'declared value' });
    });

    it.each([
      {
        name: 'select',
        parameter: {
          key: 'mode',
          description: 'Mode',
          input_type: 'select',
          requirement: 'optional',
          options: ['safe'],
          default: 'hidden instruction',
        } as Parameter,
      },
      {
        name: 'boolean',
        parameter: {
          key: 'enabled',
          description: 'Enabled',
          input_type: 'boolean',
          requirement: 'optional',
          default: 'TRUE',
        } as Parameter,
      },
      {
        name: 'number',
        parameter: {
          key: 'iterations',
          description: 'Iterations',
          input_type: 'number',
          requirement: 'optional',
          default: '1.',
        } as Parameter,
      },
    ])('blocks submission when an optional $name default is invalid', async ({ parameter }) => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal {...defaultProps} onSubmit={onSubmit} parameters={[parameter]} />
      );

      await user.click(screen.getByText('Start Recipe'));

      expect(screen.getByText(`${parameter.description} has an invalid value`)).toBeInTheDocument();
      expect(onSubmit).not.toHaveBeenCalled();
    });

    it('allows a valid user value to replace an invalid optional default', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: 'mode',
              description: 'Mode',
              input_type: 'select',
              requirement: 'optional',
              options: ['safe'],
              default: 'hidden instruction',
            },
          ]}
        />
      );

      await user.selectOptions(screen.getByLabelText('Mode'), 'safe');
      await user.click(screen.getByText('Start Recipe'));

      expect(onSubmit).toHaveBeenCalledWith({ mode: 'safe' });
    });

    it.each(['string', 'date'] as const)(
      'submits an explicitly cleared optional %s value',
      async (inputType) => {
        const user = userEvent.setup();
        const onSubmit = vi.fn();
        renderWithIntl(
          <ParameterInputModal
            {...defaultProps}
            onSubmit={onSubmit}
            parameters={[
              {
                key: 'topic',
                description: 'Topic',
                input_type: inputType,
                requirement: 'optional',
                default: 'default topic',
              },
            ]}
          />
        );

        await user.clear(screen.getByLabelText('Topic'));
        await user.click(screen.getByText('Start Recipe'));

        expect(onSubmit).toHaveBeenCalledWith({ topic: '' });
      }
    );

    it('rejects an explicitly cleared optional controlled value', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: 'mode',
              description: 'Mode',
              input_type: 'select',
              requirement: 'optional',
              options: ['safe'],
              default: 'safe',
            },
          ]}
        />
      );

      await user.selectOptions(screen.getByLabelText('Mode'), '');
      await user.click(screen.getByText('Start Recipe'));

      expect(screen.getByText('Mode has an invalid value')).toBeInTheDocument();
      expect(onSubmit).not.toHaveBeenCalled();
    });

    it.each(['__proto__', 'constructor', 'toString'])(
      'submits the reserved %s prefill as an own property',
      async (key) => {
        const user = userEvent.setup();
        const onSubmit = vi.fn();
        const initialValues = Object.fromEntries([[key, 'safe']]);
        renderWithIntl(
          <ParameterInputModal
            {...defaultProps}
            onSubmit={onSubmit}
            parameters={[
              {
                key,
                description: 'Reserved parameter',
                input_type: 'string',
                requirement: 'required',
              },
            ]}
            initialValues={initialValues}
          />
        );

        expect(screen.getByLabelText(/^Reserved parameter/)).toHaveValue('safe');
        await user.click(screen.getByText('Start Recipe'));

        const submittedValues = onSubmit.mock.calls[0][0];
        expect(Object.prototype.hasOwnProperty.call(submittedValues, key)).toBe(true);
        expect(submittedValues[key]).toBe('safe');
      }
    );

    it('submits an entered __proto__ value as an own property', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: '__proto__',
              description: 'Prototype parameter',
              input_type: 'string',
              requirement: 'required',
            },
          ]}
        />
      );

      await user.type(screen.getByLabelText(/^Prototype parameter/), 'safe');
      await user.click(screen.getByText('Start Recipe'));

      const submittedValues = onSubmit.mock.calls[0][0];
      expect(Object.prototype.hasOwnProperty.call(submittedValues, '__proto__')).toBe(true);
      expect(submittedValues.__proto__).toBe('safe');
    });
  });

  describe('Cancel Behavior', () => {
    it('shows cancel options when cancel is clicked and parameters exist', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      const cancelButton = screen.getByText('Cancel');
      await user.click(cancelButton);

      expect(screen.getByText('Cancel Recipe Setup')).toBeInTheDocument();
      expect(screen.getByText('What would you like to do?')).toBeInTheDocument();
    });

    it('calls onClose directly when cancel is clicked and no parameters exist', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} parameters={[]} />);

      const cancelButton = screen.getByText('Cancel');
      await user.click(cancelButton);

      expect(defaultProps.onClose).toHaveBeenCalled();
    });

    it('calls onClose when "Start New Chat" option is selected', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      await user.click(screen.getByText('Cancel'));
      await user.click(screen.getByText('Start New Chat (No Recipe)'));

      expect(defaultProps.onClose).toHaveBeenCalledTimes(1);
    });

    it('returns to parameter form when "Back to Parameter Form" is clicked', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      const cancelButton = screen.getByText('Cancel');
      await user.click(cancelButton);

      const backButton = screen.getByText('Back to Parameter Form');
      await user.click(backButton);

      expect(screen.getByText('Recipe Parameters')).toBeInTheDocument();
      expect(defaultProps.onClose).not.toHaveBeenCalled();
    });
  });

  describe('Initial Values', () => {
    it('pre-fills form with initial values', () => {
      renderWithIntl(
        <ParameterInputModal {...defaultProps} initialValues={{ param1: 'initial value' }} />
      );

      expect((screen.getByLabelText(/test parameter 1/i) as HTMLInputElement).value).toBe(
        'initial value'
      );
    });

    it('pre-fills form with default values from parameters', () => {
      renderWithIntl(<ParameterInputModal {...defaultProps} />);

      expect((screen.getByLabelText(/boolean parameter/i) as HTMLSelectElement).value).toBe('true');
    });

    it('does not initialize file parameters from prefills or defaults', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: 'document',
              description: 'Document',
              input_type: 'file',
              requirement: 'required',
              default: '/tmp/default.txt',
            },
            {
              key: 'topic',
              description: 'Topic',
              input_type: 'string',
              requirement: 'required',
            },
          ]}
          initialValues={{ document: '/tmp/private.txt', topic: 'release notes' }}
        />
      );

      expect(screen.getByLabelText(/^Document/)).toHaveValue('');
      expect(screen.getByLabelText(/^Topic/)).toHaveValue('release notes');

      await user.type(screen.getByLabelText(/^Document/), '/tmp/selected.txt');
      await user.click(screen.getByText('Start Recipe'));

      expect(onSubmit).toHaveBeenCalledWith({
        document: '/tmp/selected.txt',
        topic: 'release notes',
      });
    });

    it('keeps a valid default when an invalid prefill is supplied', () => {
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          parameters={[
            {
              key: 'mode',
              description: 'Mode',
              input_type: 'select',
              requirement: 'optional',
              options: ['safe'],
              default: 'safe',
            },
          ]}
          initialValues={{ mode: 'hidden instruction' }}
        />
      );

      expect(screen.getByLabelText('Mode')).toHaveValue('safe');
    });

    it('submits valid select, boolean, and number prefills', async () => {
      const user = userEvent.setup();
      const onSubmit = vi.fn();
      renderWithIntl(
        <ParameterInputModal
          {...defaultProps}
          onSubmit={onSubmit}
          parameters={[
            {
              key: 'mode',
              description: 'Mode',
              input_type: 'select',
              requirement: 'required',
              options: ['safe'],
            },
            {
              key: 'enabled',
              description: 'Enabled',
              input_type: 'boolean',
              requirement: 'required',
            },
            {
              key: 'iterations',
              description: 'Iterations',
              input_type: 'number',
              requirement: 'required',
            },
          ]}
          initialValues={{ mode: 'safe', enabled: 'false', iterations: '1.5e2' }}
        />
      );

      expect(screen.getByLabelText(/^Mode/)).toHaveValue('safe');
      expect(screen.getByLabelText(/^Enabled/)).toHaveValue('false');
      expect(screen.getByLabelText(/^Iterations/)).toHaveValue(150);

      await user.click(screen.getByText('Start Recipe'));

      expect(onSubmit).toHaveBeenCalledWith({
        mode: 'safe',
        enabled: 'false',
        iterations: '1.5e2',
      });
    });
  });

  describe('Initial Focus', () => {
    const [textParam, selectParam, booleanParam] = mockParameters;
    const fileParam: Parameter = {
      key: 'document',
      description: 'Document',
      input_type: 'file',
      requirement: 'required',
    };
    const singleFieldProps = {
      ...defaultProps,
      parameters: [textParam],
      initialValues: { param1: 'from a link' },
    };

    it.each([
      { name: 'fills an empty text field', parameter: textParam, prefill: '', typed: 'hello' },
      { name: 'replaces a prefilled text', parameter: textParam, prefill: 'old', typed: 'hello' },
      {
        name: 'replaces a prefilled number',
        parameter: { ...textParam, input_type: 'number' } as Parameter,
        prefill: '5',
        typed: '42',
      },
    ])('typing $name when the chat box had the focus', async ({ parameter, prefill, typed }) => {
      const user = userEvent.setup();
      renderWithIntl(
        <>
          <textarea autoFocus />
          <ParameterInputModal
            {...defaultProps}
            parameters={[parameter]}
            initialValues={{ param1: prefill }}
          />
        </>
      );

      await user.keyboard(typed);

      expect(screen.getByLabelText(/test parameter 1/i)).toHaveDisplayValue(typed);
    });

    it.each([
      { name: 'a leading select', parameters: [selectParam, textParam], focused: selectParam },
      { name: 'a leading boolean', parameters: [booleanParam, textParam], focused: booleanParam },
      { name: 'the first non-file field', parameters: [fileParam, textParam], focused: textParam },
      { name: 'a file field if there is no other', parameters: [fileParam], focused: fileParam },
    ])('focuses $name', ({ parameters, focused }) => {
      renderWithIntl(<ParameterInputModal {...defaultProps} parameters={parameters} />);

      expect(screen.getByLabelText(new RegExp(`^${focused.description}`))).toHaveFocus();
    });

    // The positions of the field and of the layers above it are those in a window of 940x800.
    const renderBelow = (layer: { left: number; top: number; right: number; bottom: number }) => {
      vi.spyOn(Element.prototype, 'getBoundingClientRect').mockReturnValue(
        new window.DOMRect(247, 344, 446, 50)
      );
      document.elementFromPoint = (x, y) =>
        x >= layer.left && x < layer.right && y >= layer.top && y < layer.bottom
          ? screen.getByLabelText('Other layer')
          : screen.getByText('Recipe Parameters');
      renderWithIntl(
        <>
          <input autoFocus aria-label="Other layer" />
          <ParameterInputModal {...singleFieldProps} />
        </>
      );
    };

    it.each([
      { name: 'the recipe editor', layer: { left: 0, top: 0, right: 940, bottom: 800 } },
      { name: 'an enlarged app', layer: { left: 12, top: 44, right: 928, bottom: 788 } },
      {
        name: 'an app over the start of the field',
        layer: { left: 140, top: 360, right: 540, bottom: 660 },
      },
    ])('leaves the focus to $name', async ({ layer }) => {
      const user = userEvent.setup();
      renderBelow(layer);

      await user.keyboard('hi{Enter}');

      expect(screen.getByLabelText('Other layer')).toHaveValue('hi');
      expect(defaultProps.onSubmit).not.toHaveBeenCalled();
    });

    it('focuses the first field if an app lies only over the end of it', () => {
      renderBelow({ left: 428, top: 360, right: 828, bottom: 660 });

      expect(screen.getByLabelText(/test parameter 1/i)).toHaveFocus();
    });

    it('focuses the first field if it is below the visible part of the form', () => {
      let top = 900;
      Element.prototype.scrollIntoView = () => {
        top = 344;
      };
      vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(
        () => new window.DOMRect(247, top, 446, 50)
      );
      document.elementFromPoint = (_x, y) =>
        y < 800 ? screen.getByText('Recipe Parameters') : null;

      renderWithIntl(<ParameterInputModal {...defaultProps} parameters={[fileParam, textParam]} />);

      expect(screen.getByLabelText(/test parameter 1/i)).toHaveFocus();
    });

    it('ignores an Enter that has been held down since before the form opened', async () => {
      const user = userEvent.setup();
      const ConsentThenForm = () => {
        const [trusted, setTrusted] = useState(false);
        return trusted ? (
          <ParameterInputModal {...singleFieldProps} />
        ) : (
          <button autoFocus onClick={() => setTrusted(true)}>
            Trust and Execute
          </button>
        );
      };
      renderWithIntl(<ConsentThenForm />);

      await user.keyboard('{Enter>3/}');

      expect(screen.getByLabelText(/test parameter 1/i)).toHaveFocus();
      expect(defaultProps.onSubmit).not.toHaveBeenCalled();
    });

    it('ignores Enter until the user types or clicks in the form', async () => {
      const user = userEvent.setup();
      const { unmount } = renderWithIntl(<ParameterInputModal {...singleFieldProps} />);
      await user.keyboard('{Enter}{Shift>}{Enter}{/Shift}');
      expect(defaultProps.onSubmit).not.toHaveBeenCalled();
      await user.keyboard('hello{Enter}');
      expect(defaultProps.onSubmit).toHaveBeenLastCalledWith({ param1: 'hello' });
      unmount();

      renderWithIntl(<ParameterInputModal {...singleFieldProps} />);
      await user.click(screen.getByLabelText(/test parameter 1/i));
      await user.keyboard('{Enter}');
      expect(defaultProps.onSubmit).toHaveBeenLastCalledWith({ param1: 'from a link' });
    });

    it('accepts Enter after the prefilled value is typed again', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...singleFieldProps} initialValues={{ param1: '5' }} />);

      await user.keyboard('5{Enter}');

      expect(defaultProps.onSubmit).toHaveBeenCalledWith({ param1: '5' });
    });

    it('leaves Enter to a leading dropdown', () => {
      renderWithIntl(<ParameterInputModal {...defaultProps} parameters={[selectParam]} />);

      expect(fireEvent.keyDown(screen.getByLabelText(/test parameter 2/i), { key: 'Enter' })).toBe(
        true
      );
    });

    it('starts over when "Back to Parameter Form" is clicked', async () => {
      const user = userEvent.setup();
      renderWithIntl(<ParameterInputModal {...singleFieldProps} />);

      await user.keyboard('my text');
      await user.click(screen.getByText('Cancel'));
      await user.click(screen.getByText('Back to Parameter Form'));
      await user.keyboard('{Enter}');
      expect(defaultProps.onSubmit).not.toHaveBeenCalled();

      await user.keyboard('hello');
      expect(screen.getByLabelText(/test parameter 1/i)).toHaveValue('hello');
    });

    it('does not move the focus when the values are filled in again', async () => {
      const user = userEvent.setup();
      const { rerender } = renderWithIntl(
        <ParameterInputModal {...defaultProps} initialValues={{ param1: 'initial value' }} />
      );

      await user.tab();
      rerender(<ParameterInputModal {...defaultProps} parameters={[...mockParameters]} />);

      expect(screen.getByLabelText(/test parameter 1/i)).toHaveValue('');
      expect(screen.getByLabelText(/test parameter 2/i)).toHaveFocus();
    });
  });
});
