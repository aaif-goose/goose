import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  acceptDocxChanges,
  buildRedlineModel,
  proposeDocxChanges,
  readDocxParagraphs,
} from '@patbeam/craft';

const here = path.dirname(fileURLToPath(import.meta.url));
const ORIGINAL = new Uint8Array(
  fs.readFileSync(
    path.resolve(here, '../../../../../packages/patbeam-craft/fixtures/claims-with-comments.docx')
  )
);

export function acceptAll(docx: Uint8Array): Uint8Array {
  const ids = buildRedlineModel(docx).changes.flatMap((change) => change.revisionIds);
  const accepted = acceptDocxChanges(docx, ids, { removeAttachedComments: true });
  if (!accepted.ok) throw new Error(JSON.stringify(accepted.refusals));
  return accepted.docx;
}

/** No claim has "wired". */
export const FILED = acceptAll(ORIGINAL);

export function stage(
  edits: { start: string; targetText: string; newText: string; kind: 'insert' | 'replace' }[]
): Uint8Array {
  const paragraphs = readDocxParagraphs(ORIGINAL);
  const staged = proposeDocxChanges(
    ORIGINAL,
    edits.map(({ start, ...operation }) => {
      const found = paragraphs.find((paragraph) => paragraph.baseText.startsWith(start));
      if (!found) throw new Error(`No paragraph starts with "${start}"`);
      return { paraId: found.paraId, baseTextHash: found.baseTextHash, operations: [operation] };
    }),
    'Claude',
    '2026-12-20T10:00:00Z'
  );
  if (!staged.ok) throw new Error(JSON.stringify(staged.refusals));
  return staged.docx;
}

export const CLAIMS = stage([
  {
    kind: 'insert',
    start: 'a temperature sensor',
    targetText: 'a temperature sensor (18)',
    newText: ' arranged in the housing (12)',
  },
  {
    kind: 'replace',
    start: 'a wireless transmitter',
    targetText: 'wireless',
    newText: 'wired',
  },
]);
