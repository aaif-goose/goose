const CROCKFORD_BASE32 = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
const TIME_LENGTH = 10;
const RANDOM_LENGTH = 16;
const MAX_TIME = 2 ** 48 - 1;

export const ULID_REGEX = /^[0-9A-HJKMNP-TV-Z]{26}$/;

let lastTime = -1;
let lastRandom = new Uint8Array(RANDOM_LENGTH);

function fillRandomChars(target: Uint8Array): void {
  const cryptoObj = globalThis.crypto;
  if (cryptoObj && typeof cryptoObj.getRandomValues === 'function') {
    const bytes = new Uint8Array(target.length);
    cryptoObj.getRandomValues(bytes);
    for (let i = 0; i < target.length; i++) {
      target[i] = bytes[i] & 31;
    }
    return;
  }

  for (let i = 0; i < target.length; i++) {
    target[i] = Math.floor(Math.random() * 32);
  }
}

function incrementRandom(values: Uint8Array): boolean {
  for (let i = values.length - 1; i >= 0; i--) {
    if (values[i] < 31) {
      values[i] += 1;
      return true;
    }
    values[i] = 0;
  }
  return false;
}

function encodeTime(timestampMs: number): string {
  if (!Number.isInteger(timestampMs) || timestampMs < 0 || timestampMs > MAX_TIME) {
    throw new RangeError(`ULID timestamp out of range: ${timestampMs}`);
  }
  let remaining = timestampMs;
  const chars = new Array<string>(TIME_LENGTH);
  for (let i = TIME_LENGTH - 1; i >= 0; i--) {
    chars[i] = CROCKFORD_BASE32[remaining % 32];
    remaining = Math.floor(remaining / 32);
  }
  return chars.join('');
}

/**
 * Generates a monotonically increasing Crockford Base32 ULID (26 chars).
 */
export function generateUlid(nowMs: number = Date.now()): string {
  const timePart = encodeTime(nowMs);
  const randomChars = new Uint8Array(RANDOM_LENGTH);

  if (nowMs === lastTime) {
    randomChars.set(lastRandom);
    if (!incrementRandom(randomChars)) {
      fillRandomChars(randomChars);
    }
  } else {
    fillRandomChars(randomChars);
    lastTime = nowMs;
  }

  lastRandom = randomChars;

  let randomPart = '';
  for (let i = 0; i < RANDOM_LENGTH; i++) {
    randomPart += CROCKFORD_BASE32[randomChars[i]];
  }
  return timePart + randomPart;
}

export function isUlid(value: string): boolean {
  return ULID_REGEX.test(value);
}

/**
 * Normalizes a document path relative to a matter folder.
 * Rejects absolute paths, Windows drive letters, null bytes, traversal (`..`),
 * and internal `.patbeam` metadata paths.
 */
export function normalizeRelativePath(input: string): string {
  if (typeof input !== 'string') {
    throw new Error('Relative path must be a string');
  }

  const trimmed = input.trim();
  if (!trimmed) {
    throw new Error('Relative path must not be empty');
  }
  if (trimmed.includes('\0')) {
    throw new Error('Relative path must not contain null bytes');
  }

  const slashNormalized = trimmed.replace(/\\/g, '/');

  if (slashNormalized.startsWith('/') || /^[a-zA-Z]:/.test(slashNormalized)) {
    throw new Error(`Expected a relative path, got absolute path: ${input}`);
  }

  const rawSegments = slashNormalized.split('/');
  const normalizedSegments: string[] = [];

  for (const segment of rawSegments) {
    if (!segment || segment === '.') {
      continue;
    }
    if (segment === '..') {
      throw new Error(`Relative path must not traverse outside the matter folder: ${input}`);
    }
    normalizedSegments.push(segment);
  }

  if (normalizedSegments.length === 0) {
    throw new Error(`Relative path must refer to a file inside the matter folder: ${input}`);
  }

  if (normalizedSegments[0] === '.patbeam') {
    throw new Error(`Relative path must not reference internal .patbeam metadata: ${input}`);
  }

  return normalizedSegments.join('/');
}

export function isSafeRelativePath(input: string): boolean {
  try {
    normalizeRelativePath(input);
    return true;
  } catch {
    return false;
  }
}
