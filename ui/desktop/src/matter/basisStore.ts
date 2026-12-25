import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';
import {
  BASIS_DIR_NAME,
  BASIS_SOURCE_FILE,
  BasisAnswerFileSchema,
  BasisChoiceFileSchema,
  BasisSourceFileSchema,
  RelativePathSchema,
} from '@patbeam/craft';
import type { z } from 'zod';
import { computeMatterFileSha256 } from './annotationStore';
import { readJsonFile, writeJsonAtomic } from './atomicFile';
import { PATBEAM_DIR_NAME } from './matterStore';
import type {
  MatterBasis,
  MatterBasisAnswer,
  SaveBasisAnswerPayload,
  SaveBasisChoicePayload,
} from './types';

/**
 * What the basis check keeps in the matter: `.patbeam/basis/source.json` (the file that the person
 * marked as filed) and one file for each passage that the person chose, so that two people in a
 * shared folder do not write over each other. `.patbeam/basis/suggestions/` has the last answer of
 * the AI service for each document, so nobody pays two times. No document of the matter changes here.
 */

const SaveChoiceSchema = BasisChoiceFileSchema.omit({ chosenAt: true });
const SaveAnswerSchema = BasisAnswerFileSchema.omit({ answeredAt: true });

/** Each file of the folder with this form. A damaged file is left out. */
async function readAll<T>(directory: string, schema: z.ZodType<T>): Promise<T[]> {
  const names = await fs.readdir(directory).catch((error: { code?: string }) => {
    if (error.code === 'ENOENT') return [];
    throw error;
  });
  const files = await Promise.all(
    names
      .filter((name) => name.endsWith('.json') && name !== BASIS_SOURCE_FILE)
      .map((name) => readJsonFile(path.join(directory, name), schema))
  );
  return files.filter((file): file is Awaited<T> => file !== null);
}

export function canBeMarkedAsFiled(relativePath: string): boolean {
  return /\.(pdf|docx)$/i.test(relativePath);
}

/** A shared folder can add a copy of a file when two people save at the same time. */
function latestAnswers(answers: readonly MatterBasisAnswer[]): MatterBasisAnswer[] {
  const oldestFirst = [...answers].sort(
    (a, b) => Date.parse(a.answeredAt) - Date.parse(b.answeredAt)
  );
  return [...new Map(oldestFirst.map((answer) => [answer.document, answer])).values()];
}

function documentId(document: string): string {
  return crypto.createHash('sha256').update(document).digest('hex').slice(0, 16);
}

export class BasisStore {
  private readonly directory: string;
  private readonly answersDirectory: string;

  constructor(private readonly folderPath: string) {
    this.directory = path.join(path.resolve(folderPath), PATBEAM_DIR_NAME, BASIS_DIR_NAME);
    this.answersDirectory = path.join(this.directory, 'suggestions');
  }

  async read(): Promise<MatterBasis> {
    return {
      source: await readJsonFile(
        path.join(this.directory, BASIS_SOURCE_FILE),
        BasisSourceFileSchema
      ),
      choices: await readAll(this.directory, BasisChoiceFileSchema),
      answers: latestAnswers(await readAll(this.answersDirectory, BasisAnswerFileSchema)),
    };
  }

  /** The mark keeps the SHA-256 of the file as it is now. */
  async markSource(relativePath: unknown): Promise<MatterBasis> {
    const document = RelativePathSchema.parse(relativePath);
    if (!canBeMarkedAsFiled(document)) {
      throw new Error('Only a PDF or a Word file can be marked as filed.');
    }
    const sha256 = await computeMatterFileSha256(this.folderPath, document);
    await writeJsonAtomic(path.join(this.directory, BASIS_SOURCE_FILE), {
      document,
      sha256,
      markedAt: new Date().toISOString(),
    });
    return this.read();
  }

  async clearSource(): Promise<MatterBasis> {
    await fs.rm(path.join(this.directory, BASIS_SOURCE_FILE), { force: true });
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
    const file = this.choicePath(
      RelativePathSchema.parse(document),
      BasisChoiceFileSchema.shape.key.parse(key)
    );
    await fs.rm(file, { force: true });
    return this.read();
  }

  async saveAnswer(input: unknown): Promise<MatterBasis> {
    const answer: SaveBasisAnswerPayload = SaveAnswerSchema.parse(input);
    await writeJsonAtomic(path.join(this.answersDirectory, `${documentId(answer.document)}.json`), {
      ...answer,
      answeredAt: new Date().toISOString(),
    });
    return this.read();
  }

  private choicePath(document: string, key: string): string {
    return path.join(this.directory, `${documentId(document)}-${key}.json`);
  }
}
