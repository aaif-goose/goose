import { useState } from 'react';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { Select } from '../../../ui/Select';
import { selectedModelOption } from './selectedModelOption';

const modelName = (index: number) => `test-model-${String(index).padStart(3, '0')}`;

const groups = [
  {
    options: Array.from({ length: 100 }, (_, index) => ({
      value: modelName(index),
      label: modelName(index),
      provider: 'test-provider',
    })),
  },
];

function ModelPicker({ initialModel }: { initialModel: string }) {
  const [model, setModel] = useState(initialModel);
  return (
    <Select
      aria-label="Model"
      options={groups}
      value={selectedModelOption(groups, model)}
      onChange={(option) => setModel((option as { value: string }).value)}
    />
  );
}

function focusedOptionText() {
  const id = screen.getByRole('combobox').getAttribute('aria-activedescendant');
  return id ? document.getElementById(id)?.textContent : undefined;
}

describe('selectedModelOption', () => {
  it('returns the listed option object for a listed model', () => {
    expect(selectedModelOption(groups, modelName(80))).toBe(groups[0].options[80]);
  });

  it('keeps a model that is not listed', () => {
    expect(selectedModelOption(groups, 'my-custom-model')).toEqual({
      value: 'my-custom-model',
      label: 'my-custom-model',
    });
    expect(selectedModelOption(groups, '')).toBeNull();
  });

  it('opens the menu on the selected model, also after changing it', async () => {
    const user = userEvent.setup();
    render(<ModelPicker initialModel={modelName(80)} />);

    await user.click(screen.getByRole('combobox'));
    expect(focusedOptionText()).toBe(modelName(80));

    await user.click(screen.getByText(modelName(90)));
    await user.click(screen.getByRole('combobox'));
    expect(focusedOptionText()).toBe(modelName(90));
  });
});
