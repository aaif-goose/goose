import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./logger', () => ({ default: { info: vi.fn(), error: vi.fn() } }));

import log from './logger';
import { appendToWindowsPath, ensureWinShims } from './winShims';

const shims = 'C:\\Users\\me\\AppData\\Local\\Goose\\bin';

describe('appendToWindowsPath', () => {
  it.each([
    [
      'puts the shims after the user PATH',
      'C:\\nodejs;C:\\Windows',
      `C:\\nodejs;C:\\Windows;${shims}`,
    ],
    ['handles an empty PATH', '', shims],
    [
      'leaves the shims where they are when already present',
      `${shims};C:\\nodejs`,
      `${shims};C:\\nodejs`,
    ],
    [
      'matches case-insensitively',
      `C:\\nodejs;${shims.toUpperCase()}`,
      `C:\\nodejs;${shims.toUpperCase()}`,
    ],
    ['does not mistake a longer entry for the shims', `${shims}2`, `${shims}2;${shims}`],
  ])('%s', (_name, currentPath, expected) => {
    expect(appendToWindowsPath(currentPath, shims)).toBe(expected);
  });
});

describe('ensureWinShims', () => {
  const originalPlatform = Object.getOwnPropertyDescriptor(process, 'platform')!;
  const originalResourcesPath = Object.getOwnPropertyDescriptor(process, 'resourcesPath');
  const originalLocalAppData = process.env.LOCALAPPDATA;
  const originalPath = process.env.PATH;
  let tmp: string;
  let shimDir: string;

  beforeEach(() => {
    vi.clearAllMocks();
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'goose-win-shims-'));
    const resourcesBin = path.join(tmp, 'resources', 'bin');
    fs.mkdirSync(resourcesBin, { recursive: true });
    for (const shim of ['uvx.exe', 'uv.exe', 'npx.cmd']) {
      fs.writeFileSync(path.join(resourcesBin, shim), shim);
    }
    shimDir = path.join(tmp, 'localappdata', 'Goose', 'bin');

    Object.defineProperty(process, 'platform', { value: 'win32' });
    Object.defineProperty(process, 'resourcesPath', {
      value: path.join(tmp, 'resources'),
      configurable: true,
    });
    process.env.LOCALAPPDATA = path.join(tmp, 'localappdata');
    process.env.PATH = 'C:\\nodejs';
  });

  afterEach(() => {
    Object.defineProperty(process, 'platform', originalPlatform);
    if (originalResourcesPath) {
      Object.defineProperty(process, 'resourcesPath', originalResourcesPath);
    } else {
      delete (process as { resourcesPath?: string }).resourcesPath;
    }
    process.env.LOCALAPPDATA = originalLocalAppData;
    process.env.PATH = originalPath;
    fs.rmSync(tmp, { recursive: true, force: true });
  });

  it('copies the shims and adds their folder to PATH in a packaged build', async () => {
    await ensureWinShims({ isPackaged: true });

    expect(fs.readdirSync(shimDir).sort()).toEqual(['npx.cmd', 'uv.exe', 'uvx.exe']);
    expect(process.env.PATH).toBe(`C:\\nodejs;${shimDir}`);
    expect(log.error).not.toHaveBeenCalled();
  });

  it('leaves the shims and PATH alone in an unpackaged build', async () => {
    await ensureWinShims({ isPackaged: false });

    expect(fs.existsSync(shimDir)).toBe(false);
    expect(process.env.PATH).toBe('C:\\nodejs');
    expect(log.error).not.toHaveBeenCalled();
  });
});
