import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { IsoTimestampSchema, RelativePathSchema } from '@patbeam/craft';
import { computeMatterFileSha256 } from './annotationStore';
import { readJsonFile, writeJsonAtomic } from './atomicFile';
import { PATBEAM_DIR_NAME } from './matterStore';
import type { MatterBasis, MatterBasisChoice, SaveBasisChoicePayload } from './types';

/**
 * What the basis check keeps in the matter: `.patbeam/basis/source.json` (the file that the person
 * marked as filed) and one file for each passage that the person chose, so that two people in a
 * shared folder do not write over each other. No document of the matter changes here.
 */

const SOURCE_FILE = 'source.json';
const Sha256Schema = z.string().regex(/^[0-9a-f]{64}$/);
const KeySchema = z.string().regex(/^[0-9a-f]{32}$/);

const BasisSourceSchema = z.object({
  document: RelativePathSchema,
  sha256: Sha256Schema,
  markedAt: IsoTimestampSchema,
});

const BasisChoiceSchema = z.object({
  document: RelativePathSchema,
  key: KeySchema,
  sha256: Sha256Schema,
  sheet: z.number().int().positive().optional(),
  quote: z.string().trim().min(1).max(4000),
  chosenAt: IsoTimestampSchema,
});

const SaveChoiceSchema = BasisChoiceSchema.omit({ chosenAt: true });

export function canBeMarkedAsFiled(relativePath: string): boolean {
  return /\.(pdf|docx)$/i.test(relativePath);
}

export class BasisStore {
  private readonly directory: string;

  constructor(private readonly folderPath: string) {
    this.directory = path.join(path.resolve(folderPath), PATBEAM_DIR_NAME, 'basis');
  }

  async read(): Promise<MatterBasis> {
    const names = await fs.readdir(this.directory).catch((error: { code?: string }) => {
      if (error.code === 'ENOENT') return [];
      throw error;
    });
    const choices = await Promise.all(
      names
        .filter((name) => name.endsWith('.json') && name !== SOURCE_FILE)
        .map((name) => readJsonFile(path.join(this.directory, name), BasisChoiceSchema))
    );
    return {
      source: await readJsonFile(path.join(this.directory, SOURCE_FILE), BasisSourceSchema),
      choices: choices.filter((choice): choice is MatterBasisChoice => choice !== null),
    };
  }

  /** The mark keeps the SHA-256 of the file as it is now. */
  async markSource(relativePath: unknown): Promise<MatterBasis> {
    const document = RelativePathSchema.parse(relativePath);
    if (!canBeMarkedAsFiled(document)) {
      throw new Error('Only a PDF or a Word file can be marked as filed.');
    }
    const sha256 = await computeMatterFileSha256(this.folderPath, document);
    await writeJsonAtomic(path.join(this.directory, SOURCE_FILE), {
      document,
      sha256,
      markedAt: new Date().toISOString(),
    });
    return this.read();
  }

  async clearSource(): Promise<MatterBasis> {
    await fs.rm(path.join(this.directory, SOURCE_FILE), { force: true });
    return this.read();
  }

  async saveChoice(input: unknown): Promise<MatterBasis> {
    const choice: SaveBasisChoicePayload = SaveChoiceSchema.parse(input);
    await writeJsonAtomic(this.choicePath(choice.document, choice.key), {
      ...choice,
      chosenAt: new Date().toISOString(),
    });
    return this.read();
  }

  async removeChoice(document: unknown, key: unknown): Promise<MatterBasis> {
    const file = this.choicePath(RelativePathSchema.parse(document), KeySchema.parse(key));
    await fs.rm(file, { force: true });
    return this.read();
  }

  private choicePath(document: string, key: string): string {
    const documentId = crypto.createHash('sha256').update(document).digest('hex').slice(0, 16);
    return path.join(this.directory, `${documentId}-${key}.json`);
  }
}
