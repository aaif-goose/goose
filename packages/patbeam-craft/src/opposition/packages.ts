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
export const DEFENCE_PACKAGES_TOOL = 'offer_defence_packages';

const TEXTS_READ = {
  both: 'The patent as granted and the application as filed were both read',
  granted_only: 'Only the patent as granted was read, so no basis for an amendment was checked',
  filed_only: 'Only the application as filed was read, so the granted scope was not checked',
  neither: 'Neither the patent as granted nor the application as filed was read',
} as const;

const REQUEST_SCOPES = {
  as_granted: 'as granted',
  narrower: 'narrower than granted',
  unclear: 'check whether it is broader than granted',
} as const;

const enumKeys = <T extends object>(words: T) => Object.keys(words) as [keyof T & string, ...(keyof T & string)[]];

const RequestSchema = z.object({
  name: shortText(60).describe('E.g. "Main request" or "Auxiliary request 1".'),
  claims: shortText(300).describe('What the claims are, e.g. "Claim 1 with the feature of granted claim 4".'),
  scope: z
    .enum(enumKeys(REQUEST_SCOPES))
    .describe(
      'Compared with the granted claims. A request that is broader is not allowed (Art. 123(3) EPC, §22 PatG), so it has no value here.'
    ),
  occasioned_by: z
    .array(IdSchema)
    .max(20)
    .default([])
    .describe('IDs of the attacks that the amendment answers (Rule 80 EPC). Empty only for the claims as granted.'),
});

const DefenceAnswerSchema = z.object({
  attack: IdSchema.describe('ID of an attack.'),
  how: shortText(400).describe('How this package answers the attack, and with which request.'),
  strength: z.enum(RESPONSE_STRENGTHS).describe('How well the answer holds on the documents read.'),
});

const DefencePackageSchema = z.object({
  id: IdSchema.describe('"A", "B", "C" or "D".'),
  name: shortText(80).describe('Plain name, e.g. "Defend as granted, with two fallbacks".'),
  summary: shortText(500).describe('What gets filed, in one to three sentences.'),
  requests: z
    .array(RequestSchema)
    .max(12)
    .describe('The requests in the order in which the office decides them. Empty only when the patent is given up.'),
  protection: shortText(300).describe('The protection that remains if this package succeeds.'),
  answers: z.array(DefenceAnswerSchema).min(1).describe('One answer for each attack, none left out.'),
  ...packageParts({
    source: 'the application as filed',
    places: '"claim 4 as filed" or "para. [0031]"',
    whenEmpty: 'No basis found yet',
    risks: 'E.g. added matter, a feature that cannot be taken out again, a clarity objection to the new wording.',
  }),
});

const AttackSchema = z.object({
  id: IdSchema.describe('E.g. "G1".'),
  title: shortText(120).describe('E.g. "Inventive step of claim 1 over D1 with D3 (Art. 100(a))".'),
  finding: shortText(500).describe(
    'Your finding after you checked the cited passages. Name the opponent when there is more than one.'
  ),
});

const DefenceOfferShape = z.object({
  patent: shortText(200).describe('E.g. "EP 3 456 789 B1, opposition of Muster GmbH of 4 May 2026".'),
  response_window: shortText(200).describe(
    'The period to answer the opposition, as you computed it. PatBeam adds that the attorney must confirm it.'
  ),
  texts_read: z.enum(enumKeys(TEXTS_READ)).describe('Which of the two texts you read in full.'),
  parallel_proceedings: shortText(300).describe(
    'Infringement or revocation cases on this patent at the Unified Patent Court or a national court, with the source. If you found none, say where you looked.'
  ),
  not_read: NotReadSchema,
  attacks: z
    .array(AttackSchema)
    .min(1)
    .max(20)
    .describe('Every attack of every opponent, and the weak points that you found and no opponent raised.'),
  packages: z.array(DefencePackageSchema).min(2).max(4),
  extras: ExtrasSchema.describe('Steps that go with any package, e.g. a letter to the client.'),
  recommendation: z.object({
    package: IdSchema.describe('ID of the package that you recommend.'),
    reason: shortText(500),
    unless: shortText(300).describe('What would change the recommendation.'),
  }),
});

type DefenceOfferInput = z.infer<typeof DefenceOfferShape>;

/** An amendment in an opposition must answer an attack. */
function checkRequests(context: z.RefinementCtx, offer: DefenceOfferInput): void {
  const attacks = new Set(offer.attacks.map(({ id }) => id));
  offer.packages.forEach((pack, packIndex) => {
    pack.requests.forEach((request, requestIndex) => {
      const fail = (message: string) =>
        context.addIssue({
          code: 'custom',
          path: ['packages', packIndex, 'requests', requestIndex, 'occasioned_by'],
          message,
        });
      const name = `Package ${pack.id}, ${request.name}`;
      if (request.scope !== 'as_granted' && request.occasioned_by.length === 0) {
        fail(`${name} amends the claims but names no attack that the amendment answers.`);
      }
      for (const id of request.occasioned_by) {
        if (!attacks.has(id)) fail(`${name}: there is no attack ${id}.`);
      }
    });
  });
}

/** The packages that the agent offers to the owner of an opposed patent. No attack can be left out. */
export const DefenceOfferSchema = DefenceOfferShape.superRefine((offer, context) => {
  checkOffer(context, defencePackageOffer(offer), {
    points: 'attacks',
    point: 'attack',
    packages: 'packages',
    package: 'package',
  });
  checkRequests(context, offer);
});

export type DefenceOffer = DefenceOfferInput;

export function defencePackageOffer(offer: DefenceOffer): PackageOffer {
  return {
    kind: 'defence',
    subject: offer.patent,
    dateNote: offer.response_window,
    notes: [`${TEXTS_READ[offer.texts_read]}.`, `Parallel court cases: ${offer.parallel_proceedings}`],
    notRead: offer.not_read,
    points: offer.attacks,
    packages: offer.packages.map(({ requests, ...pack }) => ({
      ...pack,
      requests: requests.map(({ name, claims, scope }) => `${name}: ${claims} (${REQUEST_SCOPES[scope]})`),
      answers: pack.answers.map(({ attack, ...answer }) => ({ point: attack, ...answer })),
    })),
    extras: offer.extras,
    recommendation: offer.recommendation,
  };
}
