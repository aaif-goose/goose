import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlTestWrapper } from '../../i18n/test-utils';
import AgentLoopSettings from './AgentLoopSettings';

// Two config layers as goose merges them: the user's config.yaml, which writes go to, over a
// lower layer such as /etc/goose/config.yaml.
const userConfig: Record<string, unknown> = {};
const lowerConfig: Record<string, unknown> = {};
let failReads = false;
const failKeys = new Set<string>();

const read = vi.fn(
  async (key: string, _isSecret: boolean, options?: { throwOnError?: boolean }) => {
    if (failReads && options?.throwOnError) throw new Error('read failed');
    if (failKeys.has(key) && options?.throwOnError) throw new Error('read failed');
    return key in userConfig ? userConfig[key] : key in lowerConfig ? lowerConfig[key] : null;
  }
);
const upsert = vi.fn(async (key: string, value: unknown) => {
  userConfig[key] = value;
});
const remove = vi.fn(async (key: string) => {
  delete userConfig[key];
});

vi.mock('../ConfigContext', () => ({
  useConfig: () => ({ read, upsert, remove }),
}));

type Field = {
  label: string;
  key: string;
  userValue: number;
  userShown: number;
  lowerValue: number;
  lowerShown: number;
  defaultShown: number | null;
};

const fields: Field[] = [
  {
    label: 'Turns',
    key: 'GOOSE_MAX_TURNS',
    userValue: 50,
    userShown: 50,
    lowerValue: 200,
    lowerShown: 200,
    defaultShown: 1000,
  },
  {
    label: 'Threshold %',
    key: 'GOOSE_AUTO_COMPACT_THRESHOLD',
    userValue: 0.5,
    userShown: 50,
    lowerValue: 0.7,
    lowerShown: 70,
    defaultShown: 80,
  },
  {
    label: 'Token limit',
    key: 'GOOSE_AUTO_COMPACT_TOKEN_LIMIT',
    userValue: 500000,
    userShown: 500000,
    lowerValue: 1000000,
    lowerShown: 1000000,
    defaultShown: 225000,
  },
  {
    label: 'Cutoff',
    key: 'GOOSE_TOOL_CALL_CUTOFF',
    userValue: 20,
    userShown: 20,
    lowerValue: 30,
    lowerShown: 30,
    defaultShown: null,
  },
  {
    label: 'Retry timeout',
    key: 'GOOSE_RECIPE_RETRY_TIMEOUT_SECONDS',
    userValue: 120,
    userShown: 120,
    lowerValue: 900,
    lowerShown: 900,
    defaultShown: 300,
  },
  {
    label: 'Failure timeout',
    key: 'GOOSE_RECIPE_ON_FAILURE_TIMEOUT_SECONDS',
    userValue: 120,
    userShown: 120,
    lowerValue: 900,
    lowerShown: 900,
    defaultShown: 600,
  },
  {
    label: 'Block limit',
    key: 'GOOSE_STOP_HOOK_BLOCK_CAP',
    userValue: 3,
    userShown: 3,
    lowerValue: 12,
    lowerShown: 12,
    defaultShown: 8,
  },
];

// Saves are queued at module scope, across page instances, so no test may leave one held: it
// would stall the next test's initial read of that field.
const heldPromises: (() => void)[] = [];

function deferred() {
  let resolve: () => void = () => {};
  const promise = new Promise<void>((done) => {
    resolve = done;
  });
  heldPromises.push(resolve);
  return { promise, resolve };
}

function renderPage() {
  return render(
    <IntlTestWrapper>
      <AgentLoopSettings />
    </IntlTestWrapper>
  );
}

async function renderLoaded() {
  const view = renderPage();
  // The load finishes in one batch, so once one setting has arrived they all have.
  await waitFor(() => expect(screen.getByLabelText('Enable Slash commands')).not.toBeChecked());
  return view;
}

function input(label: string) {
  return screen.getByLabelText(label) as HTMLInputElement;
}

// Failed saves reject from the blur handler, as other failed saves on this page do.
async function ignoringUnhandledRejections(run: () => Promise<void>) {
  const ignore = () => {};
  process.on('unhandledRejection', ignore);
  try {
    await run();
  } finally {
    process.off('unhandledRejection', ignore);
  }
}

beforeEach(() => {
  vi.clearAllMocks();
  failReads = false;
  failKeys.clear();
  for (const key of Object.keys(userConfig)) delete userConfig[key];
  for (const key of Object.keys(lowerConfig)) delete lowerConfig[key];
  // Loaded state differs from every default, so renderLoaded can tell when loading is done.
  userConfig.GOOSE_SLASH_COMMANDS_ENABLED = false;
  userConfig.GOOSE_TOOL_PAIR_SUMMARIZATION = true;
});

afterEach(async () => {
  for (const release of heldPromises.splice(0)) release();
  // Let released saves finish before the next test resets the config they write to.
  await new Promise((resolve) => setTimeout(resolve, 0));
});

describe.each(fields)('$label', (field) => {
  it.each([
    ['the built-in default', () => {}, field.defaultShown],
    ['a lower config layer', () => (lowerConfig[field.key] = field.lowerValue), field.lowerShown],
    ['the user config', () => (userConfig[field.key] = field.userValue), field.userShown],
  ] as const)('writes nothing when left unchanged with %s', async (_source, setUp, shown) => {
    setUp();
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input(field.label)).toHaveValue(shown));

    await user.click(input(field.label));
    await user.tab();

    expect(upsert).not.toHaveBeenCalled();
    expect(remove).not.toHaveBeenCalled();
  });

  it('clearing removes the user override and shows the lower layer value', async () => {
    lowerConfig[field.key] = field.lowerValue;
    userConfig[field.key] = field.userValue;
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input(field.label)).toHaveValue(field.userShown));

    await user.clear(input(field.label));
    await user.tab();

    await waitFor(() => expect(input(field.label)).toHaveValue(field.lowerShown));
    expect(remove).toHaveBeenCalledWith(field.key, false);
    expect(upsert).not.toHaveBeenCalled();
    expect(userConfig).not.toHaveProperty(field.key);

    await user.click(input(field.label));
    await user.tab();
    expect(upsert).not.toHaveBeenCalled();
    expect(remove).toHaveBeenCalledTimes(1);
  });

  it('clearing with no lower layer shows the built-in default', async () => {
    userConfig[field.key] = field.userValue;
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input(field.label)).toHaveValue(field.userShown));

    await user.clear(input(field.label));
    await user.tab();

    await waitFor(() => expect(remove).toHaveBeenCalledWith(field.key, false));
    await waitFor(() => expect(input(field.label)).toHaveValue(field.defaultShown));
    expect(upsert).not.toHaveBeenCalled();
    expect(userConfig).not.toHaveProperty(field.key);
  });

  it('saves a changed value once', async () => {
    const user = userEvent.setup();
    await renderLoaded();

    await user.clear(input(field.label));
    await user.type(input(field.label), String(field.userShown));
    await user.tab();
    await user.click(input(field.label));
    await user.tab();

    await waitFor(() => expect(userConfig[field.key]).toBe(field.userValue));
    expect(upsert).toHaveBeenCalledTimes(1);
  });
});

describe('unusual values from config', () => {
  it.each([
    [
      'a threshold of 0 from a lower layer',
      lowerConfig,
      'GOOSE_AUTO_COMPACT_THRESHOLD',
      0,
      'Threshold %',
      0,
    ],
    [
      'a threshold of 0 from the user config',
      userConfig,
      'GOOSE_AUTO_COMPACT_THRESHOLD',
      0,
      'Threshold %',
      0,
    ],
    [
      'a threshold of 1.0 from a lower layer',
      lowerConfig,
      'GOOSE_AUTO_COMPACT_THRESHOLD',
      1.0,
      'Threshold %',
      100,
    ],
    [
      'a threshold of 1.0 from the user config',
      userConfig,
      'GOOSE_AUTO_COMPACT_THRESHOLD',
      1.0,
      'Threshold %',
      100,
    ],
    ['a threshold of 0.57', userConfig, 'GOOSE_AUTO_COMPACT_THRESHOLD', 0.57, 'Threshold %', 57],
    [
      'a threshold of 0.33333',
      userConfig,
      'GOOSE_AUTO_COMPACT_THRESHOLD',
      0.33333,
      'Threshold %',
      33.33,
    ],
    ['max turns above the field maximum', userConfig, 'GOOSE_MAX_TURNS', 20000, 'Turns', 20000],
    [
      'a token limit below the field minimum',
      lowerConfig,
      'GOOSE_AUTO_COMPACT_TOKEN_LIMIT',
      500,
      'Token limit',
      500,
    ],
  ] as const)(
    'writes nothing when %s is left unchanged',
    async (_case, layer, key, value, label, shown) => {
      layer[key] = value;
      const user = userEvent.setup();
      await renderLoaded();
      await waitFor(() => expect(input(label)).toHaveValue(shown));

      await user.click(input(label));
      await user.tab();

      expect(upsert).not.toHaveBeenCalled();
      expect(remove).not.toHaveBeenCalled();
      expect(input(label)).toHaveValue(shown);
    }
  );
});

describe('numbers stored as strings', () => {
  it.each([
    ['Cutoff', 'GOOSE_TOOL_CALL_CUTOFF', '20', 20],
    ['Turns', 'GOOSE_MAX_TURNS', '20', 20],
    ['Threshold %', 'GOOSE_AUTO_COMPACT_THRESHOLD', '0.5', 50],
    ['Retry timeout', 'GOOSE_RECIPE_RETRY_TIMEOUT_SECONDS', ' 120 ', 120],
    ['Turns', 'GOOSE_MAX_TURNS', 'abc', 1000],
  ] as const)(
    '%s (%s) stored as %j shows %s and writes nothing when left unchanged',
    async (label, key, stored, shown) => {
      userConfig[key] = stored;
      const user = userEvent.setup();
      await renderLoaded();
      await waitFor(() => expect(input(label)).toHaveValue(shown));

      await user.click(input(label));
      await user.tab();

      expect(upsert).not.toHaveBeenCalled();
      expect(remove).not.toHaveBeenCalled();
    }
  );

  it('clearing a cutoff stored as a string removes it and shows the value in effect', async () => {
    userConfig.GOOSE_TOOL_CALL_CUTOFF = '20';
    lowerConfig.GOOSE_TOOL_CALL_CUTOFF = 30;
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Cutoff')).toHaveValue(20));

    await user.clear(input('Cutoff'));
    await user.tab();

    await waitFor(() => expect(input('Cutoff')).toHaveValue(30));
    expect(remove).toHaveBeenCalledWith('GOOSE_TOOL_CALL_CUTOFF', false);
    expect(userConfig).not.toHaveProperty('GOOSE_TOOL_CALL_CUTOFF');
    expect(upsert).not.toHaveBeenCalled();
  });

  it('clearing max turns stored as a string removes it and shows the default', async () => {
    userConfig.GOOSE_MAX_TURNS = '20';
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Turns')).toHaveValue(20));

    await user.clear(input('Turns'));
    await user.tab();

    await waitFor(() => expect(input('Turns')).toHaveValue(1000));
    expect(remove).toHaveBeenCalledWith('GOOSE_MAX_TURNS', false);
    expect(userConfig).not.toHaveProperty('GOOSE_MAX_TURNS');
    expect(upsert).not.toHaveBeenCalled();
  });
});

describe('values goose rejects for an integer field', () => {
  it.each([
    ['Retry timeout', 'GOOSE_RECIPE_RETRY_TIMEOUT_SECONDS', '1.5', 300],
    ['Retry timeout', 'GOOSE_RECIPE_RETRY_TIMEOUT_SECONDS', 1.5, 300],
    ['Turns', 'GOOSE_MAX_TURNS', '-1', 1000],
    ['Turns', 'GOOSE_MAX_TURNS', -1, 1000],
    ['Turns', 'GOOSE_MAX_TURNS', '20.0', 1000],
    ['Block limit', 'GOOSE_STOP_HOOK_BLOCK_CAP', 2 ** 32, 8],
    ['Cutoff', 'GOOSE_TOOL_CALL_CUTOFF', '-1', null],
    ['Cutoff', 'GOOSE_TOOL_CALL_CUTOFF', 1.5, null],
  ] as const)(
    '%s (%s) set to %j shows the default goose uses (%s) and writes nothing when left unchanged',
    async (label, key, stored, shown) => {
      userConfig[key] = stored;
      const user = userEvent.setup();
      await renderLoaded();
      await waitFor(() => expect(input(label)).toHaveValue(shown));

      await user.click(input(label));
      await user.tab();

      expect(upsert).not.toHaveBeenCalled();
      expect(remove).not.toHaveBeenCalled();
    }
  );

  it.each([
    ['Retry timeout', 'GOOSE_RECIPE_RETRY_TIMEOUT_SECONDS', '1.5', 900],
    ['Turns', 'GOOSE_MAX_TURNS', '-1', 200],
  ] as const)(
    'clearing %s (%s) set to %j still removes it and shows %s',
    async (label, key, stored, effective) => {
      userConfig[key] = stored;
      lowerConfig[key] = effective;
      const user = userEvent.setup();
      await renderLoaded();

      await user.clear(input(label));
      await user.tab();

      await waitFor(() => expect(input(label)).toHaveValue(effective));
      expect(remove).toHaveBeenCalledWith(key, false);
      expect(userConfig).not.toHaveProperty(key);
      expect(upsert).not.toHaveBeenCalled();
    }
  );
});

describe('a rejected cutoff shown as Auto', () => {
  const key = 'GOOSE_TOOL_CALL_CUTOFF';

  it('is removed when the user types a value, clears it and leaves the field', async () => {
    userConfig[key] = '-1';
    lowerConfig[key] = 30;
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Cutoff')).toHaveValue(null));

    await user.type(input('Cutoff'), '20');
    await user.clear(input('Cutoff'));
    await user.tab();

    await waitFor(() => expect(input('Cutoff')).toHaveValue(30));
    expect(remove).toHaveBeenCalledWith(key, false);
    expect(userConfig).not.toHaveProperty(key);
    expect(upsert).not.toHaveBeenCalled();
  });

  it('is left alone when the field is untouched', async () => {
    userConfig[key] = '-1';
    const user = userEvent.setup();
    await renderLoaded();

    await user.click(input('Cutoff'));
    await user.tab();

    expect(remove).not.toHaveBeenCalled();
    expect(upsert).not.toHaveBeenCalled();
  });
});

describe('before the initial read finishes', () => {
  const defaultRead = read.getMockImplementation();
  afterEach(() => {
    if (defaultRead) read.mockImplementation(defaultRead);
  });

  // Holds every read's result until released, like a slow round trip.
  function holdReads() {
    const gate = deferred();
    read.mockImplementation(
      async (k: string, _s: boolean, options?: { throwOnError?: boolean }) => {
        // The value is read now but delivered when the gate opens, like a slow round trip.
        const value = k in userConfig ? userConfig[k] : k in lowerConfig ? lowerConfig[k] : null;
        if (!options?.throwOnError) await gate.promise;
        return value;
      }
    );
    return gate;
  }

  const labels = [
    'Turns',
    'Threshold %',
    'Token limit',
    'Cutoff',
    'Retry timeout',
    'Failure timeout',
    'Block limit',
  ];
  const toggles = [
    'Enable Slash commands',
    'Enable Automatic thinking effort',
    'Enable Tool pair compaction',
  ];

  it('disables every control until the read finishes, then populates them', async () => {
    userConfig.GOOSE_MAX_TURNS = 50;
    userConfig.GOOSE_SLASH_COMMANDS_ENABLED = false;
    userConfig.GOOSE_AUTO_EFFORT_ENABLED = true;
    userConfig.GOOSE_TOOL_PAIR_SUMMARIZATION = true;
    const gate = holdReads();
    renderPage();

    for (const label of labels) expect(input(label)).toBeDisabled();
    for (const label of toggles) expect(screen.getByLabelText(label)).toBeDisabled();
    gate.resolve();

    await waitFor(() => expect(input('Turns')).toHaveValue(50));
    for (const label of labels) expect(input(label)).toBeEnabled();
    for (const label of toggles) expect(screen.getByLabelText(label)).toBeEnabled();
    expect(screen.getByLabelText('Enable Slash commands')).not.toBeChecked();
    expect(screen.getByLabelText('Enable Automatic thinking effort')).toBeChecked();
    expect(screen.getByLabelText('Enable Tool pair compaction')).toBeChecked();
  });

  it('keeps the API key controls and Cutoff disabled while loading', async () => {
    userConfig.GOOSE_AUTO_EFFORT_ENABLED = true;
    userConfig.GOOSE_TOOL_PAIR_SUMMARIZATION = true;
    userConfig.TYPESAFE_API_KEY = { maskedValue: '****' };
    const gate = holdReads();
    renderPage();

    expect(document.querySelector('input[type="password"]')).toBeDisabled();
    expect(input('Cutoff')).toBeDisabled();
    gate.resolve();

    await waitFor(() => expect(input('Cutoff')).toBeEnabled());
    expect(document.querySelector('input[type="password"]')).toBeEnabled();
    expect(screen.getByRole('button', { name: /remove/i })).toBeEnabled();
  });

  it('enables the page with defaults when the read fails', async () => {
    read.mockImplementation(async () => {
      throw new Error('read failed');
    });
    await ignoringUnhandledRejections(async () => {
      renderPage();

      await waitFor(() => expect(input('Turns')).toBeEnabled());
      expect(input('Turns')).toHaveValue(1000);
    });
  });
});

describe('a number whose initial read failed', () => {
  const key = 'GOOSE_MAX_TURNS';

  it('saves an edit back to the displayed default', async () => {
    userConfig[key] = 50;
    failKeys.add(key);
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Turns')).toHaveValue(1000));

    await user.clear(input('Turns'));
    await user.type(input('Turns'), '1000');
    await user.tab();

    await waitFor(() => expect(userConfig[key]).toBe(1000));
  });

  it('writes nothing when left untouched, and the other fields load normally', async () => {
    userConfig[key] = 50;
    userConfig.GOOSE_RECIPE_RETRY_TIMEOUT_SECONDS = 900;
    failKeys.add(key);
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Retry timeout')).toHaveValue(900));
    expect(input('Turns')).toHaveValue(1000);

    await user.click(input('Turns'));
    await user.tab();
    await user.click(input('Retry timeout'));
    await user.tab();

    expect(upsert).not.toHaveBeenCalled();
    expect(remove).not.toHaveBeenCalled();
  });

  it('still removes the stored value when cleared after an edit', async () => {
    userConfig[key] = 50;
    failKeys.add(key);
    // The connection has recovered by the time the key is removed and read back.
    remove.mockImplementationOnce(async (k: string) => {
      delete userConfig[k];
      failKeys.delete(k);
    });
    const user = userEvent.setup();
    await renderLoaded();

    await user.type(input('Turns'), '1');
    await user.clear(input('Turns'));
    await user.tab();

    await waitFor(() => expect(remove).toHaveBeenCalledWith(key, false));
  });

  it('treats an absent key as before: the default is unchanged on blur', async () => {
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Turns')).toHaveValue(1000));

    await user.clear(input('Turns'));
    await user.type(input('Turns'), '1000');
    await user.tab();

    expect(upsert).not.toHaveBeenCalled();
  });
});

describe('rapid edits', () => {
  const key = 'GOOSE_AUTO_COMPACT_TOKEN_LIMIT';

  beforeEach(() => {
    lowerConfig[key] = 1000000;
  });

  it('keeps the latest value when it returns to the original while a save is pending', async () => {
    const firstSave = deferred();
    upsert.mockImplementationOnce(async (k: string, value: unknown) => {
      await firstSave.promise;
      userConfig[k] = value;
    });
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Token limit')).toHaveValue(1000000));

    await user.clear(input('Token limit'));
    await user.type(input('Token limit'), '500000');
    await user.tab();
    await user.clear(input('Token limit'));
    await user.type(input('Token limit'), '1000000');
    await user.tab();
    firstSave.resolve();

    await waitFor(() => expect(upsert).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(userConfig[key]).toBe(1000000));
    expect(upsert).toHaveBeenLastCalledWith(key, 1000000, false);
  });

  it('keeps the latest value of each field when pending saves interleave across fields', async () => {
    const tokenSave = deferred();
    const turnsSave = deferred();
    upsert
      .mockImplementationOnce(async (k: string, value: unknown) => {
        await tokenSave.promise;
        userConfig[k] = value;
      })
      .mockImplementationOnce(async (k: string, value: unknown) => {
        await turnsSave.promise;
        userConfig[k] = value;
      });
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Token limit')).toHaveValue(1000000));

    await user.clear(input('Token limit'));
    await user.type(input('Token limit'), '500000');
    await user.tab();
    await user.clear(input('Turns'));
    await user.type(input('Turns'), '50');
    await user.tab();
    await user.clear(input('Token limit'));
    await user.type(input('Token limit'), '700000');
    await user.tab();
    await user.clear(input('Turns'));
    await user.type(input('Turns'), '60');
    await user.tab();
    turnsSave.resolve();
    tokenSave.resolve();

    await waitFor(() => expect(upsert).toHaveBeenCalledTimes(4));
    await waitFor(() => {
      expect(userConfig[key]).toBe(700000);
      expect(userConfig.GOOSE_MAX_TURNS).toBe(60);
    });
  });

  it('keeps input typed while a reset is pending and saves it on blur', async () => {
    userConfig[key] = 300000;
    const pendingRemove = deferred();
    remove.mockImplementationOnce(async (k: string) => {
      await pendingRemove.promise;
      delete userConfig[k];
    });
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Token limit')).toHaveValue(300000));

    await user.clear(input('Token limit'));
    await user.tab();
    await user.type(input('Token limit'), '500000');
    pendingRemove.resolve();

    await waitFor(() => expect(read).toHaveBeenLastCalledWith(key, false, { throwOnError: true }));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(input('Token limit')).toHaveValue(500000);

    await user.tab();
    await waitFor(() => expect(userConfig[key]).toBe(500000));
  });

  it('does not let a pending reset overwrite a value saved after it', async () => {
    userConfig[key] = 300000;
    const pendingRemove = deferred();
    remove.mockImplementationOnce(async (k: string) => {
      await pendingRemove.promise;
      delete userConfig[k];
    });
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Token limit')).toHaveValue(300000));

    await user.clear(input('Token limit'));
    await user.tab();
    await user.type(input('Token limit'), '500000');
    await user.tab();
    pendingRemove.resolve();

    await waitFor(() => expect(userConfig[key]).toBe(500000));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(input('Token limit')).toHaveValue(500000);

    await user.clear(input('Token limit'));
    await user.type(input('Token limit'), '1000000');
    await user.tab();
    await waitFor(() => expect(userConfig[key]).toBe(1000000));
  });

  it('retries a failed reset after an earlier reset finishes behind a newer one', async () => {
    userConfig.GOOSE_MAX_TURNS = 50;
    const firstRemove = deferred();
    remove
      .mockImplementationOnce(async (k: string) => {
        await firstRemove.promise;
        delete userConfig[k];
      })
      .mockRejectedValueOnce(new Error('offline'));
    await ignoringUnhandledRejections(async () => {
      const user = userEvent.setup();
      await renderLoaded();
      await waitFor(() => expect(input('Turns')).toHaveValue(50));

      await user.clear(input('Turns'));
      await user.tab();
      await user.type(input('Turns'), '60');
      await user.tab();
      await user.clear(input('Turns'));
      await user.tab();
      firstRemove.resolve();

      await waitFor(() => expect(remove).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(userConfig.GOOSE_MAX_TURNS).toBe(60));
      await new Promise((resolve) => setTimeout(resolve, 0));

      // The failed reset left 60 in config, so blurring the blank field must try again.
      await user.click(input('Turns'));
      await user.tab();
      await waitFor(() => expect(remove).toHaveBeenCalledTimes(3));
      await waitFor(() => expect(userConfig).not.toHaveProperty('GOOSE_MAX_TURNS'));
    });
  });

  it('saves the previous value again after clearing it', async () => {
    userConfig[key] = 500000;
    const user = userEvent.setup();
    await renderLoaded();
    await waitFor(() => expect(input('Token limit')).toHaveValue(500000));

    await user.clear(input('Token limit'));
    await user.tab();
    await waitFor(() => expect(input('Token limit')).toHaveValue(1000000));
    await user.clear(input('Token limit'));
    await user.type(input('Token limit'), '500000');
    await user.tab();

    await waitFor(() => expect(userConfig[key]).toBe(500000));
  });

  it('retries a failed save on the next blur', async () => {
    upsert.mockRejectedValueOnce(new Error('offline'));
    await ignoringUnhandledRejections(async () => {
      const user = userEvent.setup();
      await renderLoaded();
      await waitFor(() => expect(input('Token limit')).toHaveValue(1000000));

      await user.clear(input('Token limit'));
      await user.type(input('Token limit'), '500000');
      await user.tab();
      await waitFor(() => expect(upsert).toHaveBeenCalledTimes(1));
      await user.click(input('Token limit'));
      await user.tab();

      await waitFor(() => expect(userConfig[key]).toBe(500000));
    });
  });

  it('leaves the field blank when the effective value cannot be read after clearing', async () => {
    userConfig[key] = 500000;
    await ignoringUnhandledRejections(async () => {
      const user = userEvent.setup();
      await renderLoaded();
      await waitFor(() => expect(input('Token limit')).toHaveValue(500000));

      failReads = true;
      await user.clear(input('Token limit'));
      await user.tab();
      await waitFor(() =>
        expect(read).toHaveBeenLastCalledWith(key, false, { throwOnError: true })
      );
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(input('Token limit')).toHaveValue(null);
      expect(userConfig).not.toHaveProperty(key);

      // No fallback was adopted as the saved value, so typing the default still saves it.
      await user.type(input('Token limit'), '225000');
      await user.tab();
      await waitFor(() => expect(userConfig[key]).toBe(225000));
    });
  });
});

describe('reopening the page while saves are still running', () => {
  it('waits for saves from the closed page and keeps the edit made after reopening', async () => {
    const firstSave = deferred();
    upsert.mockImplementationOnce(async (k: string, value: unknown) => {
      await firstSave.promise;
      userConfig[k] = value;
    });
    const user = userEvent.setup();
    const closed = await renderLoaded();
    await waitFor(() => expect(input('Turns')).toHaveValue(1000));

    await user.clear(input('Turns'));
    await user.type(input('Turns'), '50');
    await user.tab();
    await user.clear(input('Turns'));
    await user.type(input('Turns'), '60');
    await user.tab();
    // 50 is still saving and 60 is queued behind it when the page closes.
    expect(upsert).toHaveBeenCalledTimes(1);
    closed.unmount();

    renderPage();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(input('Turns')).toBeDisabled();

    firstSave.resolve();
    await waitFor(() => expect(input('Turns')).toBeEnabled());
    expect(input('Turns')).toHaveValue(60);
    expect(userConfig.GOOSE_MAX_TURNS).toBe(60);

    // The reopened page snapshotted the saved 60, so an unchanged blur writes nothing.
    await user.click(input('Turns'));
    await user.tab();
    expect(upsert).toHaveBeenCalledTimes(2);

    await user.clear(input('Turns'));
    await user.type(input('Turns'), '70');
    await user.tab();

    await waitFor(() => expect(userConfig.GOOSE_MAX_TURNS).toBe(70));
    expect(upsert.mock.calls.map(([, value]) => value)).toEqual([50, 60, 70]);
    expect(input('Turns')).toHaveValue(70);
  });

  it('shows the value in effect once a clear from the closed page finishes', async () => {
    const key = 'GOOSE_AUTO_COMPACT_TOKEN_LIMIT';
    userConfig[key] = 300000;
    lowerConfig[key] = 1000000;
    const pendingRemove = deferred();
    remove.mockImplementationOnce(async (k: string) => {
      await pendingRemove.promise;
      delete userConfig[k];
    });
    const user = userEvent.setup();
    const closed = await renderLoaded();
    await waitFor(() => expect(input('Token limit')).toHaveValue(300000));

    await user.clear(input('Token limit'));
    await user.tab();
    closed.unmount();

    renderPage();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(input('Token limit')).toBeDisabled();

    // The closed page's reset finishes now; React drops its update to the unmounted page.
    pendingRemove.resolve();
    await waitFor(() => expect(input('Token limit')).toBeEnabled());
    expect(input('Token limit')).toHaveValue(1000000);
    expect(userConfig).not.toHaveProperty(key);

    await user.click(input('Token limit'));
    await user.tab();
    expect(remove).toHaveBeenCalledTimes(1);
    expect(upsert).not.toHaveBeenCalled();
    expect(console.error).not.toHaveBeenCalled();
  });

  it('loads the stored value when a save from the closed page fails', async () => {
    userConfig.GOOSE_MAX_TURNS = 50;
    const failingSave = deferred();
    upsert.mockImplementationOnce(async () => {
      await failingSave.promise;
      throw new Error('offline');
    });
    await ignoringUnhandledRejections(async () => {
      const user = userEvent.setup();
      const closed = await renderLoaded();
      await waitFor(() => expect(input('Turns')).toHaveValue(50));

      await user.clear(input('Turns'));
      await user.type(input('Turns'), '60');
      await user.tab();
      closed.unmount();

      renderPage();
      failingSave.resolve();
      await waitFor(() => expect(input('Turns')).toBeEnabled());
      expect(input('Turns')).toHaveValue(50);
      expect(screen.getByLabelText('Enable Slash commands')).not.toBeChecked();
    });
  });
});
