import { z } from 'zod';
import { IsoTimestampSchema, RelativePathSchema } from '../matter/schema.js';

/**
 * The files of the basis check in a matter: `.patbeam/basis/source.json` for the file that is
 * marked as filed, and `<name>.json` for each passage that a person chose. PatBeam writes them,
 * and `patbeam-mcp` reads them. `.patbeam/basis/suggestions/` has the last answer of an AI service
 * for each document. Only PatBeam reads it.
 */
export const BASIS_DIR_NAME = 'basis';
export const BASIS_SOURCE_FILE = 'source.json';

const Sha256Schema = z.string().regex(/^[0-9a-f]{64}$/);

export const BasisSourceFileSchema = z.object({
  document: RelativePathSchema,
  sha256: Sha256Schema,
  markedAt: IsoTimestampSchema,
});

const PassageSchema = z.object({
  sheet: z.number().int().positive().optional(),
  documentParagraph: z.number().int().positive().optional(),
  quote: z.string().trim().min(1).max(4000),
});

export const BasisChoiceFileSchema = PassageSchema.extend({
  document: RelativePathSchema,
  key: z.string().regex(/^[0-9a-f]{32}$/),
  sha256: Sha256Schema,
  more: z.array(PassageSchema).max(9).optional(),
  chosenAt: IsoTimestampSchema,
});

export const BasisAnswerFileSchema = z.object({
  document: RelativePathSchema,
  sha256: Sha256Schema,
  keys: z.array(BasisChoiceFileSchema.shape.key).min(1).max(5000),
  /** The pages that had no text in the question. */
  unreadSheets: z.array(z.number().int().positive()).max(10_000),
  /** The answer as it came. Nothing of it shows before `readBasisAnswer` checks it. */
  answer: z.string().min(1).max(2_000_000),
  modelId: z.string().max(200),
  answeredAt: IsoTimestampSchema,
});
