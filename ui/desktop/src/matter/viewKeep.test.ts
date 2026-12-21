import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  extractAppNameFromUri,
  isMatterViewKept,
  isSafeViewName,
  keepMatterView,
  listKeptViewNames,
  resolveGooseGlobalAppsDir,
} from './viewKeep';

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createMatterWithView(
  matterName: string,
  viewName: string,
  html: string | Buffer
): Promise<{ matterFolder: string; viewPath: string }> {
  const root = await makeTempDir('patbeam-viewkeep-');
  const matterFolder = path.join(root, matterName);
  const viewsDir = path.join(matterFolder, '.patbeam', 'views');
  await fs.mkdir(viewsDir, { recursive: true });
  await fs.writeFile(path.join(matterFolder, '.patbeam', 'matter.json'), '{}\n', 'utf8');
  const viewPath = path.join(viewsDir, `${viewName}.html`);
  await fs.writeFile(viewPath, html);
  return { matterFolder, viewPath };
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('resolveGooseGlobalAppsDir', () => {
  it('honors an explicit globalAppsDir override first', () => {
    expect(
      resolveGooseGlobalAppsDir({
        globalAppsDir: '/custom/apps',
        env: { GOOSE_PATH_ROOT: '/other/root' },
        platform: 'darwin',
        homedir: '/Users/alice',
      })
    ).toBe('/custom/apps');
  });

  it('honors an absolute GOOSE_PATH_ROOT and ignores relative values', () => {
    expect(
      resolveGooseGlobalAppsDir({
        env: { GOOSE_PATH_ROOT: '/srv/goose-root' },
        platform: 'darwin',
        homedir: '/Users/alice',
      })
    ).toBe('/srv/goose-root/data/apps');

    expect(
      resolveGooseGlobalAppsDir({
        env: { GOOSE_PATH_ROOT: 'C:\\goose-root' },
        platform: 'win32',
        homedir: 'C:\\Users\\alice',
      })
    ).toBe('C:\\goose-root\\data\\apps');

    expect(
      resolveGooseGlobalAppsDir({
        env: { GOOSE_PATH_ROOT: 'relative/root' },
        platform: 'darwin',
        homedir: '/Users/alice',
      })
    ).toBe('/Users/alice/.local/share/goose/apps');
  });

  it('matches etcetera choose_app_strategy on macOS, Linux, and Windows', () => {
    // macOS and Linux both use Xdg under etcetera::choose_app_strategy
    expect(
      resolveGooseGlobalAppsDir({
        env: {},
        platform: 'darwin',
        homedir: '/Users/alice',
      })
    ).toBe('/Users/alice/.local/share/goose/apps');

    expect(
      resolveGooseGlobalAppsDir({
        env: {},
        platform: 'linux',
        homedir: '/home/alice',
      })
    ).toBe('/home/alice/.local/share/goose/apps');

    expect(
      resolveGooseGlobalAppsDir({
        env: { XDG_DATA_HOME: '/data/xdg' },
        platform: 'darwin',
        homedir: '/Users/alice',
      })
    ).toBe('/data/xdg/goose/apps');

    // Relative XDG_DATA_HOME is ignored per XDG spec / etcetera
    expect(
      resolveGooseGlobalAppsDir({
        env: { XDG_DATA_HOME: 'relative/xdg' },
        platform: 'linux',
        homedir: '/home/alice',
      })
    ).toBe('/home/alice/.local/share/goose/apps');

    // Windows uses etcetera::app_strategy::Windows (<APPDATA>\Block\goose\data\apps)
    expect(
      resolveGooseGlobalAppsDir({
        env: { APPDATA: 'C:\\Users\\alice\\AppData\\Roaming' },
        platform: 'win32',
        homedir: 'C:\\Users\\alice',
      })
    ).toBe('C:\\Users\\alice\\AppData\\Roaming\\Block\\goose\\data\\apps');

    expect(
      resolveGooseGlobalAppsDir({
        env: {},
        platform: 'win32',
        homedir: 'C:\\Users\\alice',
      })
    ).toBe('C:\\Users\\alice\\AppData\\Roaming\\Block\\goose\\data\\apps');
  });
});

describe('extractAppNameFromUri and isSafeViewName', () => {
  it('extracts valid app names from ui://apps/<name> URIs', () => {
    expect(extractAppNameFromUri('ui://apps/claim-chart')).toBe('claim-chart');
    expect(extractAppNameFromUri('ui://apps/d1_prior_art.v2')).toBe('d1_prior_art.v2');
  });

  it('rejects non-apps URIs, traversal, encoded segments, and unsafe names', () => {
    expect(extractAppNameFromUri('ui://apps/../evil')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/nested/evil')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/nested\\evil')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/C:evil')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/.')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/..')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/%2e%2e/evil')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/claim-chart?foo=1')).toBeNull();
    expect(extractAppNameFromUri('ui://apps/claim-chart#hash')).toBeNull();
    expect(extractAppNameFromUri('ui://autovisualiser/claim-chart')).toBeNull();
    expect(extractAppNameFromUri('https://example.com')).toBeNull();
    expect(extractAppNameFromUri('')).toBeNull();

    expect(isSafeViewName('claim-chart')).toBe(true);
    expect(isSafeViewName('bad\0name')).toBe(false);
    expect(isSafeViewName(' leadingspace')).toBe(false);
    expect(isSafeViewName('')).toBe(false);
  });
});

describe('keepMatterView, isMatterViewKept, and listKeptViewNames', () => {
  it('copies a matter view byte-identically into global apps dir without modifying the matter file', async () => {
    const htmlBytes = Buffer.from(
      '<!doctype html><html><body><h1>Claim 1 vs D1 — §103</h1></body></html>\n',
      'utf8'
    );
    const { matterFolder, viewPath } = await createMatterWithView(
      'matter-a',
      'claim-chart',
      htmlBytes
    );
    const globalRoot = await makeTempDir('patbeam-global-');
    const globalAppsDir = path.join(globalRoot, 'apps');

    expect(await isMatterViewKept('claim-chart', globalAppsDir)).toBe(false);
    expect(await listKeptViewNames(globalAppsDir)).toEqual([]);

    const result = await keepMatterView({
      matterFolder,
      name: 'claim-chart',
      globalAppsDir,
    });

    expect(result).toEqual({
      ok: true,
      name: 'claim-chart',
      keptPath: path.join(globalAppsDir, 'claim-chart.html'),
    });

    // Global copy is byte-identical
    const copiedBytes = await fs.readFile(result.keptPath);
    expect(Buffer.compare(copiedBytes, htmlBytes)).toBe(0);

    // Matter's own copy is untouched
    const originalBytes = await fs.readFile(viewPath);
    expect(Buffer.compare(originalBytes, htmlBytes)).toBe(0);

    // No stray .tmp files left behind
    const entries = await fs.readdir(globalAppsDir);
    expect(entries).toEqual(['claim-chart.html']);

    // Query helpers reflect kept state
    expect(await isMatterViewKept('claim-chart', globalAppsDir)).toBe(true);
    expect(await listKeptViewNames(globalAppsDir)).toEqual(['claim-chart']);
  });

  it('atomically overwrites an existing kept view when kept again', async () => {
    const { matterFolder, viewPath } = await createMatterWithView(
      'matter-a',
      'claim-chart',
      '<html>v1</html>'
    );
    const globalAppsDir = await makeTempDir('patbeam-global-');

    await keepMatterView({ matterFolder, name: 'claim-chart', globalAppsDir });
    await fs.writeFile(viewPath, '<html>v2 updated</html>', 'utf8');
    await keepMatterView({ matterFolder, name: 'claim-chart', globalAppsDir });

    const content = await fs.readFile(path.join(globalAppsDir, 'claim-chart.html'), 'utf8');
    expect(content).toBe('<html>v2 updated</html>');
    expect(await fs.readdir(globalAppsDir)).toEqual(['claim-chart.html']);
  });

  it('lists sorted kept view names while ignoring .tmp files, non-html files, and directories', async () => {
    const globalAppsDir = await makeTempDir('patbeam-global-');
    await fs.writeFile(path.join(globalAppsDir, 'zeta.html'), '<html>z</html>');
    await fs.writeFile(path.join(globalAppsDir, 'alpha.html'), '<html>a</html>');
    await fs.writeFile(path.join(globalAppsDir, '.alpha.123.tmp'), 'partial');
    await fs.writeFile(path.join(globalAppsDir, 'notes.txt'), 'not html');
    await fs.mkdir(path.join(globalAppsDir, 'folder.html'));

    expect(await listKeptViewNames(globalAppsDir)).toEqual(['alpha', 'zeta']);
    expect(await isMatterViewKept('folder', globalAppsDir)).toBe(false);
    expect(await isMatterViewKept('../alpha', globalAppsDir)).toBe(false);
  });

  it('rejects path traversal, nested paths, Windows drive prefixes, NUL bytes, and bundled clock', async () => {
    const { matterFolder } = await createMatterWithView('matter-a', 'claim-chart', '<html>ok</html>');
    const globalRoot = await makeTempDir('patbeam-global-');
    const globalAppsDir = path.join(globalRoot, 'apps-uncreated');

    // Create a secret file outside views and a clock file inside views to prove rejection happens first
    await fs.writeFile(path.join(matterFolder, '.patbeam', 'secret.html'), '<html>secret</html>');
    await fs.writeFile(
      path.join(matterFolder, '.patbeam', 'views', 'clock.html'),
      '<html>fake clock</html>'
    );

    const invalidNames = [
      '../secret',
      'nested/view',
      'nested\\view',
      'clock',
      'C:claim-chart',
      'bad\0name',
      '',
      '.',
      '..',
    ];

    for (const badName of invalidNames) {
      await expect(
        keepMatterView({ matterFolder, name: badName, globalAppsDir })
      ).rejects.toThrow();
    }

    // Global directory was never even created
    await expect(fs.stat(globalAppsDir)).rejects.toThrow();
  });

  it('rejects symlinks escaping .patbeam/views and leaves global dir untouched', async () => {
    const { matterFolder } = await createMatterWithView('matter-a', 'claim-chart', '<html>ok</html>');
    const outsideDir = await makeTempDir('patbeam-outside-');
    const outsideSecret = path.join(outsideDir, 'secret.html');
    await fs.writeFile(outsideSecret, '<html>outside secret</html>', 'utf8');

    // Symlink escaping outside matter folder
    const outsideLink = path.join(matterFolder, '.patbeam', 'views', 'escape-outside.html');
    await fs.symlink(outsideSecret, outsideLink);

    // Symlink pointing to .patbeam/matter.json (inside matter, but outside .patbeam/views)
    const siblingLink = path.join(matterFolder, '.patbeam', 'views', 'escape-sibling.html');
    await fs.symlink(path.join(matterFolder, '.patbeam', 'matter.json'), siblingLink);

    const globalRoot = await makeTempDir('patbeam-global-');
    const globalAppsDir = path.join(globalRoot, 'apps');

    await expect(
      keepMatterView({ matterFolder, name: 'escape-outside', globalAppsDir })
    ).rejects.toThrow(/outside/i);

    await expect(
      keepMatterView({ matterFolder, name: 'escape-sibling', globalAppsDir })
    ).rejects.toThrow(/outside/i);

    await expect(fs.stat(globalAppsDir)).rejects.toThrow();
  });

  it('rejects missing view files with a plain error and cleans up temp files on rename failure', async () => {
    const { matterFolder } = await createMatterWithView('matter-a', 'blocked', '<html>v</html>');
    const globalAppsDir = await makeTempDir('patbeam-global-');

    await expect(
      keepMatterView({ matterFolder, name: 'does-not-exist', globalAppsDir })
    ).rejects.toThrow(/not found/i);

    // Non-empty directory at target path forces atomic rename to fail
    await fs.mkdir(path.join(globalAppsDir, 'blocked.html', 'child'), { recursive: true });
    await expect(
      keepMatterView({ matterFolder, name: 'blocked', globalAppsDir })
    ).rejects.toThrow();

    const remaining = await fs.readdir(globalAppsDir);
    expect(remaining.filter((entry) => entry.endsWith('.tmp'))).toEqual([]);
  });
});
