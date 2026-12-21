import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

/** Bundled default Goose app; lives in global scope and cannot be kept from a matter. */
export const BUNDLED_CLOCK_VIEW_NAME = 'clock';

const MATTER_VIEWS_SEGMENTS = ['.patbeam', 'views'] as const;
const APPS_URI_PREFIX = 'ui://apps/';
const WINDOWS_DRIVE_PREFIX_RE = /^[A-Za-z]:/;

export interface ResolveGooseGlobalAppsDirOptions {
  /** Explicit global apps directory override (primarily for tests). */
  globalAppsDir?: string;
  /** Environment variables override (defaults to `process.env`). */
  env?: Record<string, string | undefined>;
  /** Platform override (defaults to `process.platform`). */
  platform?: typeof process.platform;
  /** Home directory override (defaults to `os.homedir()`). */
  homedir?: string;
}

export interface KeepMatterViewParams {
  matterFolder: string;
  name: string;
  globalAppsDir?: string;
}

export interface KeepMatterViewResult {
  ok: true;
  name: string;
  keptPath: string;
}

function errorCode(error: unknown): string | undefined {
  return typeof error === 'object' && error !== null && 'code' in error
    ? String((error as { code?: unknown }).code)
    : undefined;
}

function isAbsoluteForPlatform(filePath: string, platform: typeof process.platform): boolean {
  if (platform === 'win32') {
    const root = path.win32.parse(filePath).root;
    return path.win32.isAbsolute(filePath) && root.length > 1;
  }
  return path.posix.isAbsolute(filePath);
}

/**
 * Resolves Goose's global apps directory, matching Rust `Paths::in_data_dir("apps")`
 * in `crates/goose/src/config/paths.rs` (`etcetera 0.11` `choose_app_strategy`):
 *
 * - If `GOOSE_PATH_ROOT` is set to an absolute path: `<GOOSE_PATH_ROOT>/data/apps`
 * - On Windows (`etcetera::app_strategy::Windows`):
 *   `<APPDATA or %USERPROFILE%\AppData\Roaming>\Block\goose\data\apps`
 * - On macOS & Linux (`etcetera::app_strategy::Xdg`, used by `choose_app_strategy`
 *   on all non-Windows targets):
 *   `<XDG_DATA_HOME (if absolute) or ~/.local/share>/goose/apps`
 */
export function resolveGooseGlobalAppsDir(
  options: ResolveGooseGlobalAppsDirOptions = {}
): string {
  const override = options.globalAppsDir?.trim();
  if (override) {
    return override;
  }

  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const home = options.homedir ?? os.homedir();
  const pathApi = platform === 'win32' ? path.win32 : path.posix;

  const pathRoot = env.GOOSE_PATH_ROOT;
  if (pathRoot && isAbsoluteForPlatform(pathRoot, platform)) {
    return pathApi.join(pathRoot, 'data', 'apps');
  }

  if (platform === 'win32') {
    const appData =
      env.APPDATA && env.APPDATA.length > 0
        ? env.APPDATA
        : path.win32.join(home, 'AppData', 'Roaming');
    return path.win32.join(appData, 'Block', 'goose', 'data', 'apps');
  }

  const xdgDataHome = env.XDG_DATA_HOME;
  const dataBase =
    xdgDataHome && path.posix.isAbsolute(xdgDataHome)
      ? xdgDataHome
      : path.posix.join(home, '.local', 'share');
  return path.posix.join(dataBase, 'goose', 'apps');
}

/**
 * Validates that `name` is a safe single filename stem (no slashes, traversal,
 * NUL bytes, Windows drive prefixes, or leading/trailing whitespace).
 */
export function isSafeViewName(name: string): boolean {
  if (typeof name !== 'string' || name.length === 0 || name.trim() !== name) {
    return false;
  }
  if (
    name === '.' ||
    name.includes('..') ||
    name.includes('/') ||
    name.includes('\\') ||
    name.includes('\0') ||
    WINDOWS_DRIVE_PREFIX_RE.test(name)
  ) {
    return false;
  }
  return true;
}

/**
 * Extracts `<name>` from a `ui://apps/<name>` resource URI, returning `null`
 * for non-`ui://apps/` URIs or unsafe names.
 */
export function extractAppNameFromUri(resourceUri: string): string | null {
  if (typeof resourceUri !== 'string' || !resourceUri.startsWith(APPS_URI_PREFIX)) {
    return null;
  }
  const rawName = resourceUri.slice(APPS_URI_PREFIX.length);
  if (rawName.includes('?') || rawName.includes('#') || rawName.includes('%')) {
    return null;
  }
  if (!isSafeViewName(rawName)) {
    return null;
  }
  return rawName;
}

function isPathWithin(parentReal: string, childReal: string): boolean {
  const rel = path.relative(parentReal, childReal);
  return (
    rel.length > 0 &&
    rel !== '..' &&
    !rel.startsWith(`..${path.sep}`) &&
    !path.isAbsolute(rel)
  );
}

/**
 * Copies a matter-scoped view (`<matterFolder>/.patbeam/views/<name>.html`)
 * atomically into Goose's global apps directory so it is available in other matters.
 * Never modifies or deletes the matter's own copy.
 */
export async function keepMatterView({
  matterFolder,
  name,
  globalAppsDir,
}: KeepMatterViewParams): Promise<KeepMatterViewResult> {
  if (typeof matterFolder !== 'string' || matterFolder.trim().length === 0) {
    throw new Error('Invalid matter folder.');
  }
  if (name === BUNDLED_CLOCK_VIEW_NAME) {
    throw new Error("The bundled 'clock' view cannot be kept as a matter view.");
  }
  if (!isSafeViewName(name)) {
    throw new Error('Invalid view name: expected a single file name.');
  }

  let matterReal: string;
  try {
    matterReal = await fs.realpath(matterFolder);
  } catch {
    throw new Error('Matter folder could not be found.');
  }

  const viewsDir = path.join(matterFolder, ...MATTER_VIEWS_SEGMENTS);
  let viewsDirReal: string;
  try {
    viewsDirReal = await fs.realpath(viewsDir);
  } catch {
    throw new Error(`View "${name}" was not found in this matter.`);
  }

  if (!isPathWithin(matterReal, viewsDirReal)) {
    throw new Error(`View "${name}" points outside this matter's views folder.`);
  }

  const sourceCandidate = path.join(viewsDir, `${name}.html`);
  let sourceReal: string;
  try {
    sourceReal = await fs.realpath(sourceCandidate);
  } catch (error) {
    if (errorCode(error) === 'ENOENT') {
      throw new Error(`View "${name}" was not found in this matter.`, { cause: error });
    }
    throw new Error(`Could not read view "${name}" in this matter.`, { cause: error });
  }

  if (!isPathWithin(viewsDirReal, sourceReal)) {
    throw new Error(`View "${name}" points outside this matter's views folder.`);
  }

  let sourceStat;
  try {
    sourceStat = await fs.stat(sourceReal);
  } catch {
    throw new Error(`Could not read view "${name}" in this matter.`);
  }
  if (!sourceStat.isFile()) {
    throw new Error(`View "${name}" is not a readable file.`);
  }

  const contents = await fs.readFile(sourceReal);

  const targetDir = resolveGooseGlobalAppsDir({ globalAppsDir });
  await fs.mkdir(targetDir, { recursive: true });

  const keptPath = path.join(targetDir, `${name}.html`);
  const suffix = `${process.pid}.${Date.now()}.${crypto.randomBytes(6).toString('hex')}`;
  const tmpPath = path.join(targetDir, `.${name}.${suffix}.tmp`);

  let tmpCreated = false;
  try {
    const handle = await fs.open(tmpPath, 'wx', 0o644);
    tmpCreated = true;
    try {
      await handle.writeFile(contents);
      await handle.sync();
    } finally {
      await handle.close();
    }
    await fs.rename(tmpPath, keptPath);
    tmpCreated = false;
  } catch (error) {
    if (tmpCreated) {
      await fs.unlink(tmpPath).catch(() => {});
    }
    throw new Error(
      `Could not save view "${name}" for other matters: ${
        error instanceof Error ? error.message : String(error)
      }`,
      { cause: error }
    );
  }

  return {
    ok: true,
    name,
    keptPath,
  };
}

/**
 * Lists sorted view names (`.html` stems) currently stored in Goose's global apps
 * directory, ignoring `.tmp` files and returning `[]` if the directory does not exist.
 */
export async function listKeptViewNames(globalAppsDir?: string): Promise<string[]> {
  const targetDir = resolveGooseGlobalAppsDir({ globalAppsDir });
  let entries;
  try {
    entries = await fs.readdir(targetDir, { withFileTypes: true });
  } catch (error) {
    if (errorCode(error) === 'ENOENT') {
      return [];
    }
    throw error;
  }

  const names: string[] = [];
  for (const entry of entries) {
    if (entry.name.endsWith('.tmp') || !entry.name.endsWith('.html')) {
      continue;
    }

    let isRegularFile = entry.isFile();
    if (!isRegularFile && entry.isSymbolicLink()) {
      try {
        isRegularFile = (await fs.stat(path.join(targetDir, entry.name))).isFile();
      } catch {
        isRegularFile = false;
      }
    }
    if (!isRegularFile) {
      continue;
    }

    const stem = entry.name.slice(0, -'.html'.length);
    if (isSafeViewName(stem)) {
      names.push(stem);
    }
  }

  names.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  return names;
}

/**
 * Returns `true` if `<globalAppsDir>/<name>.html` exists as a regular file.
 */
export async function isMatterViewKept(
  name: string,
  globalAppsDir?: string
): Promise<boolean> {
  if (!isSafeViewName(name)) {
    return false;
  }

  const targetDir = resolveGooseGlobalAppsDir({ globalAppsDir });
  const candidate = path.join(targetDir, `${name}.html`);
  try {
    const stat = await fs.stat(candidate);
    return stat.isFile();
  } catch {
    return false;
  }
}
