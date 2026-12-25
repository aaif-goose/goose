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
export const FILING_PLANS_TOOL = 'offer_filing_plans';

const PUBLICATION_STATUSES = ['published', 'planned', 'none', 'unknown'] as const;

const PUBLICATION_WORDS: Record<(typeof PUBLICATION_STATUSES)[number], string> = {
  published: 'Already public',
  planned: 'Publication planned',
  none: 'No publication known',
  unknown: 'Publication not clear',
};

const PlanAnswerSchema = z.object({
  question: IdSchema.describe('ID of a question.'),
  how: shortText(400).describe('How this plan deals with the question.'),
  strength: z
    .enum(RESPONSE_STRENGTHS)
    .describe('How well the plan deals with the question, on the documents read.'),
});

const FilingPlanSchema = z.object({
  id: IdSchema.describe('"A", "B", "C" or "D".'),
  name: shortText(80).describe('Plain name, e.g. "File a European application now".'),
  summary: shortText(500).describe('What happens, where and in which order, in one to three sentences.'),
  protection: shortText(300).describe(
    'The protection that the client can get with this plan, and where. For a trade secret, say what it does not protect against.'
  ),
  answers: z.array(PlanAnswerSchema).min(1).describe('One answer for each question, none left out.'),
  ...packageParts({
    source: 'the invention disclosure',
    places: '"section 3" or "page 2"',
    whenEmpty: 'Not found in the disclosure yet',
    risks: 'E.g. close to the prior art, no example for the full range, easy to design around.',
  }),
});

const QuestionSchema = z.object({
  id: IdSchema.describe('E.g. "Q1".'),
  title: shortText(120).describe('E.g. "Is the talk of 4 May a problem for novelty?"'),
  finding: shortText(500).describe('Your finding, with the document or the search that it rests on.'),
});

const FilingOfferShape = z.object({
  invention: shortText(200).describe('E.g. "Self-locking valve seal, disclosure of 3 March 2026".'),
  publication: z
    .object({
      status: z.enum(PUBLICATION_STATUSES).describe('"unknown" when the disclosure does not say it.'),
      detail: shortText(300).describe(
        'What was or will be made public, when and by whom, or what the inventors still have to say.'
      ),
    })
    .describe('Whether the invention is or will be public. PatBeam shows it first and asks the attorney to confirm it.'),
  not_read: NotReadSchema,
  questions: z
    .array(QuestionSchema)
    .min(1)
    .max(12)
    .describe('What decides between the plans: publication, closest prior art, eligibility, detectability, missing facts.'),
  plans: z.array(FilingPlanSchema).min(2).max(4),
  extras: ExtrasSchema.describe('Steps that go with any plan, e.g. a list of questions for the inventors.'),
  recommendation: z.object({
    plan: IdSchema.describe('ID of the plan that you recommend.'),
    reason: shortText(500),
    unless: shortText(300).describe('What would change the recommendation.'),
  }),
});

/** The filing plans that the agent offers for one invention disclosure. No question can be left out. */
export const FilingOfferSchema = FilingOfferShape.superRefine((offer, context) =>
  checkOffer(context, filingPlanOffer(offer), {
    points: 'questions',
    point: 'question',
    packages: 'plans',
    package: 'plan',
  })
);

export type FilingOffer = z.infer<typeof FilingOfferShape>;

export function filingPlanOffer(offer: FilingOffer): PackageOffer {
  const { status, detail } = offer.publication;
  const { plan, ...recommendation } = offer.recommendation;
  return {
    kind: 'filing',
    subject: offer.invention,
    dateNote: `${PUBLICATION_WORDS[status]}: ${detail}`,
    notRead: offer.not_read,
    points: offer.questions,
    packages: offer.plans.map((item) => ({
      ...item,
      answers: item.answers.map(({ question, ...answer }) => ({ point: question, ...answer })),
    })),
    extras: offer.extras,
    recommendation: { package: plan, ...recommendation },
  };
}
