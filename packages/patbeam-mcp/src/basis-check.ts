import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import {
  BASIS_DIR_NAME,
  BASIS_SOURCE_FILE,
  BasisChoiceFileSchema,
  BasisSourceFileSchema,
  basisSourceFromDocx,
  buildRedlineModel,
  checkBasis,
  coverPageNote,
  describeBasisPlace,
  laterClaimsNote,
  renumberingNote,
  uncomparedTexts,
  type BasisCheckRefusal,
  type BasisItem,
  type BasisPlace,
  type BasisSourceText,
} from '@patbeam/craft';
import type { z } from 'zod';
import { resolveConfinedDocxFile } from './docx-staged.js';
import { buildPatbeamOpenLink, resolveConfinedExistingFile } from './passage-links.js';
import { computeSha256, getPdfTexts, UNTRUSTED_CONTENT_NOTICE } from './pdf-passages.js';

const MAX_PLACES = 5;

const WORDS_ONLY_NOTICE =
  'This check compares words only. "same-words" does not mean that the amendment is allowed: added matter, intermediate generalisation and deletions need a legal assessment. "not-found" does not mean that there is no basis: the application can say it in other words or in a drawing.';

export type BasisReadErrorCode = 'no-source-marked' | 'source-unreadable' | 'source-has-tracked-changes' | 'not-a-docx' | BasisCheckRefusal;

export class BasisReadError extends Error {
  constructor(
    readonly code: BasisReadErrorCode,
    message: string
  ) {
    super(message);
    this.name = 'BasisReadError';
  }
}

const REFUSALS: Record<BasisCheckRefusal, string> = {
  'source-changed': 'The file changed after the attorney marked it as filed. Ask the attorney to check it and to mark it again.',
  'source-has-no-text': 'The application as filed has no text. It can be a scan. The attorney can read it with OCR in the "Basis" list of the workbench.',
  'different-languages': 'The claims and the application as filed are in different languages, so their words cannot be compared.',
  'no-tracked-changes': 'The claims have no tracked changes, so this tool has nothing to check. The attorney can choose an earlier version to compare with in the "Basis" list of the workbench.',
};

async function readJson<T>(file: string, schema: z.ZodType<T>): Promise<T | undefined> {
  try {
    return schema.safeParse(JSON.parse(await readFile(file, 'utf8'))).data;
  } catch {
    return undefined;
  }
}

async function readSource(
  root: string,
  document: string
): Promise<{ sha256: string; text: BasisSourceText }> {
  let realPath: string;
  let bytes: Uint8Array;
  try {
    ({ realPath } = await resolveConfinedExistingFile(root, document));
    bytes = await readFile(realPath);
  } catch {
    throw new BasisReadError('source-unreadable', `The application as filed cannot be read: ${document}`);
  }
  const sha256 = computeSha256(bytes);
  if (/\.docx$/i.test(document)) {
    const text = basisSourceFromDocx(bytes);
    if (!text) {
      throw new BasisReadError('source-has-tracked-changes', `${document} has tracked changes, so it is not clear which text was filed.`);
    }
    return { sha256, text };
  }
  const pages = await getPdfTexts(realPath, bytes, sha256);
  return { sha256, text: { kind: 'pdf', pages: pages.map((text, index) => ({ sheet: index + 1, text })) } };
}

/** The result of `checkBasis` with links, and without what only the workbench needs. */
function rowFor(item: BasisItem, linkOf: (place: BasisPlace) => string | undefined) {
  const placeOf = (place: BasisPlace) => {
    const link = linkOf(place);
    return {
      place: describeBasisPlace(place),
      quote: place.parts.map((part) => part.quote).join(' '),
      ...(link ? { link } : {}),
    };
  };
  const row = {
    result: item.result,
    ...(item.claim === undefined ? {} : { claim: item.claim }),
    text: item.text,
    authors: item.authors,
  };
  if (item.result === 'deletion') return { ...row, ...(item.isClaimDeleted ? { claim_is_deleted: true } : {}) };
  const addition = { ...row, compared_phrase: item.phrase, ...(item.replaces.length > 0 ? { replaces: item.replaces } : {}) };
  switch (item.result) {
    case 'same-words':
      return {
        ...addition,
        place_count: item.places.length,
        places: item.places.slice(0, MAX_PLACES).map((place) => ({
          ...placeOf(place),
          ...(place.alsoInSentence.length > 0
            ? { also_in_sentence: place.alsoInSentence.map(({ term, sign }) => `${term} (${sign})`) }
            : {}),
        })),
      };
    case 'chosen':
      return { ...addition, chosen_by_attorney: item.places.map(placeOf) };
    case 'not-found':
      return { ...addition, words_not_in_application: item.missingWords };
    case 'different-context':
      return {
        ...addition,
        ...(item.longest
          ? { longest_part_found: item.longest.phrase, places: item.longest.places.slice(0, MAX_PLACES).map(placeOf) }
          : { parts_found: (item.parts ?? []).map(({ text, place }) => ({ text, ...placeOf(place) })) }),
      };
  }
}

/** Runs the basis check of the workbench on the saved files of a matter. It writes nothing. */
export async function checkBasisInMatter({ root, file }: { root: string; file: string }) {
  const claims = await resolveConfinedDocxFile(root, file);
  if (!/\.docx$/i.test(claims.realPath)) {
    throw new BasisReadError('not-a-docx', `Expected a .docx file, got: ${claims.relativePath}`);
  }

  const directory = path.join(root, '.patbeam', BASIS_DIR_NAME);
  const marked = await readJson(path.join(directory, BASIS_SOURCE_FILE), BasisSourceFileSchema);
  if (!marked) {
    throw new BasisReadError(
      'no-source-marked',
      'No file is marked as the application as filed. Ask the attorney to choose "Mark as filed" on it in the files menu. Do not choose a file for them.'
    );
  }
  const names = await readdir(directory);
  const choices = await Promise.all(
    names
      .filter((name) => name.endsWith('.json') && name !== BASIS_SOURCE_FILE)
      .map((name) => readJson(path.join(directory, name), BasisChoiceFileSchema))
  );

  const source = await readSource(root, marked.document);
  const result = checkBasis(
    buildRedlineModel(await readFile(claims.realPath)),
    { markedSha256: marked.sha256, ...source },
    choices.flatMap((choice) => (choice?.document === claims.relativePath ? [choice] : []))
  );
  if (!result.ok) throw new BasisReadError(result.reason, REFUSALS[result.reason]);

  const linkOf = ({ parts: [part] }: BasisPlace) =>
    part.sheet === undefined
      ? undefined
      : buildPatbeamOpenLink({ doc: marked.document, sha: source.sha256, page: part.sheet, quote: part.quote });
  return {
    file: claims.relativePath,
    application_as_filed: marked.document,
    rows: result.items.map((item) => rowFor(item, linkOf)),
    ...(result.uncompared.length > 0 ? { not_compared: uncomparedTexts(result.uncompared) } : {}),
    ...(result.renumbering ? { renumbered_claims_note: renumberingNote(result.renumbering) } : {}),
    ...(result.unreadSheets.length > 0
      ? {
          pages_without_text: result.unreadSheets,
          pages_without_text_note: 'These pages were not checked. "not-found" is not reliable until they are read.',
        }
      : {}),
    ...(result.laterClaimsSheet === undefined ? {} : { later_claims_note: laterClaimsNote(result.laterClaimsSheet) }),
    ...(result.coverSheet === undefined ? {} : { cover_page_note: coverPageNote(result.coverSheet) }),
    notice: WORDS_ONLY_NOTICE,
    untrusted_content: UNTRUSTED_CONTENT_NOTICE,
  };
}
