type Option = { value: string; label: string };

/**
 * The value for the model picker. react-select looks up the selected option by object
 * identity when the menu opens, so a listed model has to be the same object as in `groups`.
 * A model that is not listed, such as a custom model name, gets its own option.
 */
export function selectedModelOption<T extends Option>(
  groups: { options: T[] }[],
  model: string
): T | Option | null {
  if (!model) {
    return null;
  }
  const listed = groups.flatMap((group) => group.options).find((option) => option.value === model);
  return listed ?? { value: model, label: model };
}
