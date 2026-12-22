import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { basisTableDocx, basisWords } from '@patbeam/craft';
import { writeBasisTable } from './basisTable';

const TABLE = basisTableDocx(
  { words: basisWords('en'), rows: [], notes: [] },
  { sourceName: 'Application.pdf', claimsName: 'Claims.docx' }
);

describe('writeBasisTable', () => {
  let folder: string;

  beforeEach(async () => {
    folder = await fs.mkdtemp(path.join(os.tmpdir(), 'patbeam-basis-table-'));
    await fs.mkdir(path.join(folder, 'reply'));
    await fs.writeFile(path.join(folder, 'reply', 'Claims.docx'), 'claims');
  });
  afterEach(() => fs.rm(folder, { recursive: true, force: true }));

  it('makes a new file each time and never writes over one', async () => {
    expect(await writeBasisTable(folder, 'reply/Claims.docx', TABLE)).toBe(
      'reply/Claims - Basis table.docx'
    );
    const first = path.join(folder, 'reply', 'Claims - Basis table.docx');
    await fs.writeFile(first, 'changed by the attorney');
    expect(await writeBasisTable(folder, 'reply/Claims.docx', TABLE)).toBe(
      'reply/Claims - Basis table (2).docx'
    );
    expect(await fs.readFile(first, 'utf8')).toBe('changed by the attorney');
    expect(await fs.readFile(path.join(folder, 'reply', 'Claims.docx'), 'utf8')).toBe('claims');
  });

  it('refuses a path outside the matter and bytes that are not a Word file', async () => {
    await expect(writeBasisTable(folder, '../Claims.docx', TABLE)).rejects.toThrow();
    await expect(
      writeBasisTable(folder, 'reply/Claims.docx', new Uint8Array([1, 2, 3]))
    ).rejects.toThrow();
    expect(await fs.readdir(path.join(folder, 'reply'))).toEqual(['Claims.docx']);
  });
});
