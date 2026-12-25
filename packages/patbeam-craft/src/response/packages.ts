import { z } from 'zod';

/** The last part of the MCP tool name. The workbench shows a call of this tool as the chooser. */
export const RESPONSE_PACKAGES_TOOL = 'offer_response_packages';

const IdSchema = z.string().trim().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,23}$/);
const shortText = (max: number) => z.string().trim().min(1).max(max);

export const RESPONSE_STRENGTHS = ['strong', 'fair', 'weak'] as const;

const BasisPassageSchema = z.object({
  quote: shortText(1000).describe('Exact words of the application as filed.'),
  place: shortText(120).describe('Where the words are, e.g. "claim 4 as filed" or "para. [0031]".'),
  link: z
    .string()
    .trim()
    .regex(/^patbeam:\/\/open\?/)
    .optional()
    .describe(
      'The patbeam://open link that find_passage returned for this quote. Leave out when find_passage did not find it.'
    ),
});

const ChoiceOptionSchema = z.object({
  id: IdSchema.describe('Short ID, unique in this choice, e.g. "1".'),
  label: shortText(120).describe('What the option is, e.g. "Add the ceramic coating of claim 4".'),
  claim_wording: shortText(3000)
    .optional()
    .describe('For an amendment: the exact words to put into the claim.'),
  effect: shortText(400).describe('What the option gains and what it costs, in one or two sentences.'),
  basis: z
    .array(BasisPassageSchema)
    .max(6)
    .default([])
    .describe(
      'For an amendment: the basis in the application as filed. Leave empty when none was found; the attorney then sees "No basis found yet".'
    ),
  risks: z
    .array(shortText(300))
    .max(5)
    .default([])
    .describe('E.g. intermediate generalisation, unsearched subject-matter, estoppel.'),
});

const PackageChoiceSchema = z.object({
  id: IdSchema.describe('Short ID, unique in this package, e.g. "feature".'),
  question: shortText(160).describe('E.g. "Which feature goes into claim 1?"'),
  options: z.array(ChoiceOptionSchema).min(2).max(5),
  suggested: IdSchema.describe('ID of the option that you suggest.'),
});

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
  choices: z
    .array(PackageChoiceSchema)
    .max(4)
    .default([])
    .describe('Alternatives inside the package, such as the feature to add or the fallback order.'),
  advantages: z.array(shortText(300)).min(1).max(5),
  risks: z.array(shortText(300)).min(1).max(5),
  drafts: z
    .array(shortText(160))
    .min(1)
    .max(8)
    .describe('What you prepare after the attorney chooses, e.g. "Reply letter (Word)".'),
});

const ObjectionSchema = z.object({
  id: IdSchema.describe('E.g. "O1".'),
  title: shortText(120).describe('E.g. "Novelty of claims 1 to 3 over D1 (Art. 54)".'),
  finding: shortText(500).describe('Your finding after you checked the cited passages.'),
});

const ExtraSchema = z.object({
  id: IdSchema,
  label: shortText(120).describe('E.g. "Letter to the client that explains the options".'),
  why: shortText(300),
  suggested: z.boolean().default(false),
});

const ResponseOfferShape = z.object({
  office_action: shortText(200).describe('E.g. "EP 20 712 345.6, Art. 94(3) communication of 12 March 2026".'),
  response_window: shortText(200)
    .optional()
    .describe('The response period as you computed it. PatBeam adds that the attorney must confirm it.'),
  not_read: z
    .array(shortText(200))
    .max(10)
    .default([])
    .describe('Documents or pages that matter and that you did not read, e.g. "D2 (only the abstract)".'),
  objections: z.array(ObjectionSchema).min(1).max(20),
  packages: z.array(ResponsePackageSchema).min(2).max(4),
  extras: z
    .array(ExtraSchema)
    .max(8)
    .default([])
    .describe('Steps that go with any package, e.g. an interview with the examiner.'),
  recommendation: z.object({
    package: IdSchema.describe('ID of the package that you recommend.'),
    reason: shortText(500),
    unless: shortText(300).describe('What would change the recommendation.'),
  }),
});

function repeated(ids: readonly string[]): string[] {
  return [...new Set(ids.filter((id, index) => ids.indexOf(id) !== index))];
}

/** The packages that the agent offers for one office action. No objection can be left out. */
export const ResponseOfferSchema = ResponseOfferShape.superRefine((offer, context) => {
  const fail = (path: (string | number)[], message: string) =>
    context.addIssue({ code: 'custom', path, message });
  const failRepeated = (path: (string | number)[], items: readonly { id: string }[]) => {
    for (const id of repeated(items.map((item) => item.id))) fail(path, `The ID "${id}" is used twice.`);
  };

  failRepeated(['objections'], offer.objections);
  failRepeated(['packages'], offer.packages);
  failRepeated(['extras'], offer.extras);

  const objections = new Set(offer.objections.map(({ id }) => id));
  offer.packages.forEach((pack, index) => {
    const path = ['packages', index];
    const answered = pack.answers.map(({ objection }) => objection);
    for (const id of objections) {
      if (!answered.includes(id)) {
        fail([...path, 'answers'], `Package ${pack.id} does not answer objection ${id}.`);
      }
    }
    for (const id of answered) {
      if (!objections.has(id)) fail([...path, 'answers'], `There is no objection ${id}.`);
    }
    for (const id of repeated(answered)) {
      fail([...path, 'answers'], `Package ${pack.id} answers objection ${id} twice.`);
    }
    failRepeated([...path, 'choices'], pack.choices);
    pack.choices.forEach((choice, choiceIndex) => {
      const choicePath = [...path, 'choices', choiceIndex];
      failRepeated([...choicePath, 'options'], choice.options);
      if (!choice.options.some(({ id }) => id === choice.suggested)) {
        fail([...choicePath, 'suggested'], `There is no option ${choice.suggested}.`);
      }
    });
  });

  if (!offer.packages.some(({ id }) => id === offer.recommendation.package)) {
    fail(['recommendation', 'package'], `There is no package ${offer.recommendation.package}.`);
  }
});

export type ResponseOffer = z.infer<typeof ResponseOfferSchema>;
export type ResponsePackage = ResponseOffer['packages'][number];
export type ResponseChoice = ResponsePackage['choices'][number];
export type ResponseChoiceOption = ResponseChoice['options'][number];
export type ResponseStrength = (typeof RESPONSE_STRENGTHS)[number];

export interface ResponseSelection {
  packageId: string;
  /** Option ID for each choice ID of the package. */
  options: Readonly<Record<string, string>>;
  extraIds: readonly string[];
  note: string;
}

/** The first line of the message, by which the workbench knows a choice that was already sent. */
export function responseSelectionHeading(offer: ResponseOffer, pack: ResponsePackage): string {
  return `Draft response package ${pack.id}, “${pack.name}”, for ${offer.office_action}.`;
}

/** The message to the agent with everything that the attorney chose. */
export function responseSelectionMessage(offer: ResponseOffer, selection: ResponseSelection): string {
  const pack = offer.packages.find(({ id }) => id === selection.packageId);
  if (!pack) throw new Error(`There is no package ${selection.packageId}.`);

  const lines = [responseSelectionHeading(offer, pack)];
  for (const choice of pack.choices) {
    const chosenId = selection.options[choice.id] ?? choice.suggested;
    const option = choice.options.find(({ id }) => id === chosenId);
    if (!option) throw new Error(`There is no option ${chosenId}.`);
    lines.push('', `${choice.question} ${option.label}`);
    if (option.claim_wording) lines.push(`Claim wording: “${option.claim_wording}”`);
  }
  const extras = offer.extras.filter(({ id }) => selection.extraIds.includes(id));
  if (extras.length > 0) lines.push('', 'Also prepare:', ...extras.map(({ label }) => `- ${label}`));
  const note = selection.note.trim();
  if (note) lines.push('', `My instructions: ${note}`);
  return lines.join('\n');
}
