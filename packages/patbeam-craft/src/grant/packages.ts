import { z } from 'zod';
import {
  checkOffer,
  ExtrasSchema,
  IdSchema,
  NotReadSchema,
  packageParts,
  type PackageOffer,
  RESPONSE_STRENGTHS,
  shortText,
} from '../offer/offer.js';

/** The last part of the MCP tool name. The workbench shows a call of this tool as the chooser. */
export const GRANT_PACKAGES_TOOL = 'offer_grant_packages';

const TEXT_CHECK_STATUSES = ['same', 'changed', 'partly_compared', 'not_compared'] as const;

const TEXT_CHECK_WORDS: Record<(typeof TEXT_CHECK_STATUSES)[number], string> = {
  same: 'No difference found between the office text and the last filed text',
  changed: 'The office text differs from the last filed text',
  partly_compared: 'The office text was only partly compared',
  not_compared: 'The office text was not compared',
};

const GrantAnswerSchema = z.object({
  point: IdSchema.describe('ID of a point.'),
  how: shortText(400).describe('How this package deals with the point.'),
  strength: z
    .enum(RESPONSE_STRENGTHS)
    .describe('How well the package deals with the point, on the documents read.'),
});

const GrantPackageSchema = z.object({
  id: IdSchema.describe('"A", "B", "C" or "D".'),
  name: shortText(80).describe('Plain name, e.g. "Approve, and file a divisional".'),
  summary: shortText(500).describe('What gets filed or paid, and in which order, in one to three sentences.'),
  protection: shortText(300).describe(
    'The protection that the client gets with this package, and what stays unprotected.'
  ),
  answers: z.array(GrantAnswerSchema).min(1).describe('One answer for each point, none left out.'),
  ...packageParts({
    source: 'the application as filed',
    places: '"claim 7 as filed" or "para. [0042]"',
    whenEmpty: 'No basis found yet',
    risks: 'E.g. added matter, double patenting, a restart of examination, cost.',
  }),
});

const PointSchema = z.object({
  id: IdSchema.describe('E.g. "P1".'),
  title: shortText(120).describe('E.g. "The examiner changed “may” to “must” in para. [0012]".'),
  finding: shortText(500).describe('Your finding, with the place in the document that it rests on.'),
});

const GrantOfferShape = z.object({
  application: shortText(200).describe('E.g. "EP 20 712 345.6, Rule 71(3) communication of 4 May 2026".'),
  response_window: shortText(200).describe(
    'The period to approve, correct or pay, as you computed it. PatBeam adds that the attorney must confirm it.'
  ),
  text_check: z
    .object({
      status: z
        .enum(TEXT_CHECK_STATUSES)
        .describe('"same" and "changed" only when you compared the claims, the description and the drawings.'),
      detail: shortText(400).describe('Which two documents you compared, and which parts you could not compare.'),
    })
    .describe('The comparison of the text that the office wants to grant with the last text that the applicant filed.'),
  further_filing: shortText(300).describe(
    'Until which event a divisional or continuation can be filed, and whether the parent is still pending on the documents read.'
  ),
  not_read: NotReadSchema,
  points: z
    .array(PointSchema)
    .min(1)
    .max(20)
    .describe(
      'What decides between the packages: changes of the office, errors in the text, scope that was given up, embodiments that no claim covers, products that the claims miss.'
    ),
  packages: z.array(GrantPackageSchema).min(2).max(4),
  extras: ExtrasSchema.describe('Steps that go with any package, e.g. a letter to the client.'),
  recommendation: z.object({
    package: IdSchema.describe('ID of the package that you recommend.'),
    reason: shortText(500),
    unless: shortText(300).describe('What would change the recommendation.'),
  }),
});

/** The packages that the agent offers before a patent is granted. No point can be left out. */
export const GrantOfferSchema = GrantOfferShape.superRefine((offer, context) =>
  checkOffer(context, grantPackageOffer(offer), {
    points: 'points',
    point: 'point',
    packages: 'packages',
    package: 'package',
  })
);

export type GrantOffer = z.infer<typeof GrantOfferShape>;

export function grantPackageOffer(offer: GrantOffer): PackageOffer {
  const { status, detail } = offer.text_check;
  return {
    kind: 'grant',
    subject: offer.application,
    dateNote: offer.response_window,
    notes: [`${TEXT_CHECK_WORDS[status]}: ${detail}`, `Divisional or continuation: ${offer.further_filing}`],
    notRead: offer.not_read,
    points: offer.points,
    packages: offer.packages,
    extras: offer.extras,
    recommendation: offer.recommendation,
  };
}
