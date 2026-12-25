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
export const RESPONSE_PACKAGES_TOOL = 'offer_response_packages';

const PackageAnswerSchema = z.object({
  objection: IdSchema.describe('ID of an objection.'),
  how: shortText(400).describe('How this package answers the objection.'),
  strength: z.enum(RESPONSE_STRENGTHS).describe('How well the answer holds on the documents read.'),
});

const ResponsePackageSchema = z.object({
  id: IdSchema.describe('"A", "B", "C" or "D".'),
  name: shortText(80).describe('Plain name, e.g. "Defend claim 1 as filed".'),
  summary: shortText(500).describe('What gets filed, in one to three sentences.'),
  protection: shortText(300).describe('The protection that remains if this package succeeds.'),
  answers: z.array(PackageAnswerSchema).min(1).describe('One answer for each objection, none left out.'),
  ...packageParts({
    source: 'the application as filed',
    places: '"claim 4 as filed" or "para. [0031]"',
    whenEmpty: 'No basis found yet',
    risks: 'E.g. intermediate generalisation, unsearched subject-matter, estoppel.',
  }),
});

const ObjectionSchema = z.object({
  id: IdSchema.describe('E.g. "O1".'),
  title: shortText(120).describe('E.g. "Novelty of claims 1 to 3 over D1 (Art. 54)".'),
  finding: shortText(500).describe('Your finding after you checked the cited passages.'),
});

const ResponseOfferShape = z.object({
  office_action: shortText(200).describe('E.g. "EP 20 712 345.6, Art. 94(3) communication of 12 March 2026".'),
  response_window: shortText(200)
    .optional()
    .describe('The response period as you computed it. PatBeam adds that the attorney must confirm it.'),
  not_read: NotReadSchema,
  objections: z.array(ObjectionSchema).min(1).max(20),
  packages: z.array(ResponsePackageSchema).min(2).max(4),
  extras: ExtrasSchema.describe('Steps that go with any package, e.g. an interview with the examiner.'),
  recommendation: z.object({
    package: IdSchema.describe('ID of the package that you recommend.'),
    reason: shortText(500),
    unless: shortText(300).describe('What would change the recommendation.'),
  }),
});

/** The packages that the agent offers for one office action. No objection can be left out. */
export const ResponseOfferSchema = ResponseOfferShape.superRefine((offer, context) =>
  checkOffer(context, responsePackageOffer(offer), {
    points: 'objections',
    point: 'objection',
    packages: 'packages',
    package: 'package',
  })
);

export type ResponseOffer = z.infer<typeof ResponseOfferShape>;

export function responsePackageOffer(offer: ResponseOffer): PackageOffer {
  return {
    kind: 'response',
    subject: offer.office_action,
    dateNote: offer.response_window,
    notRead: offer.not_read,
    points: offer.objections,
    packages: offer.packages.map((pack) => ({
      ...pack,
      answers: pack.answers.map(({ objection, ...answer }) => ({ point: objection, ...answer })),
    })),
    extras: offer.extras,
    recommendation: offer.recommendation,
  };
}
