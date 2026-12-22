import fs from 'node:fs/promises';
import path from 'node:path';
import { RelativePathSchema, readDocxParagraphs } from '@patbeam/craft';
import { resolveConfinedMatterFile } from './matterFiles';

const MAX_TABLE_BYTES = 10 * 1024 * 1024;
const MAX_NAMES = 1000;

/**
 * Writes the basis table as a new Word file beside the claims: `Claims - Basis table.docx`, then
 * `Claims - Basis table (2).docx`. The attorney can have changed the first one, so no file is
 * replaced.
 */
export async function writeBasisTable(
  matterFolder: string,
  claimsPath: unknown,
  docx: unknown
): Promise<string> {
  if (!(docx instanceof Uint8Array) || docx.byteLength > MAX_TABLE_BYTES) {
    throw new Error('The basis table is not a Word file.');
  }
  readDocxParagraphs(docx);
  const claims = await resolveConfinedMatterFile(
    matterFolder,
    RelativePathSchema.parse(claimsPath)
  );
  const stem = path.basename(claims.fileReal, path.extname(claims.fileReal));
  for (let number = 1; number <= MAX_NAMES; number += 1) {
    const name = `${stem} - Basis table${number === 1 ? '' : ` (${number})`}.docx`;
    try {
      await fs.writeFile(path.join(path.dirname(claims.fileReal), name), docx, { flag: 'wx' });
      return path.posix.join(path.posix.dirname(claims.relativePath), name);
    } catch (error) {
      if ((error as { code?: string }).code !== 'EEXIST') throw error;
    }
  }
  throw new Error('This folder has too many basis tables. Move some of them, then try again.');
}
