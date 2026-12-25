import { z } from 'zod';

export const IdSchema = z.string().trim().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,23}$/);
export const shortText = (max: number) => z.string().trim().min(1).max(max);

export const RESPONSE_STRENGTHS = ['strong', 'fair', 'weak'] as const;
export type ResponseStrength = (typeof RESPONSE_STRENGTHS)[number];

/** The document that must carry the claim wording: the words for the agent. */
interface BasisWords {
  source: string;
  places: string;
  whenEmpty: string;
  risks: string;
}

function choicesSchema(words: BasisWords) {
  const passage = z.object({
    quote: shortText(1000).describe(`Exact words of ${words.source}.`),
    place: shortText(120).describe(`Where the words are, e.g. ${words.places}.`),
    link: z
      .string()
      .trim()
      .regex(/^patbeam:\/\/open\?/)
      .optional()
      .describe(
        'The patbeam://open link that find_passage returned for this quote. Leave out when find_passage did not find it.'
      ),
  });
  const option = z.object({
    id: IdSchema.describe('Short ID, unique in this choice, e.g. "1".'),
    label: shortText(120).describe('What the option is, e.g. "Add the ceramic coating of claim 4".'),
    claim_wording: shortText(3000)
      .optional()
      .describe('When the option words a claim: the exact words to put into the claim.'),
    effect: shortText(400).describe('What the option gains and what it costs, in one or two sentences.'),
    basis: z
      .array(passage)
      .max(6)
      .default([])
      .describe(
        `When the option words a claim: the basis in ${words.source}. Leave empty when none was found; the attorney then sees "${words.whenEmpty}".`
      ),
    risks: z.array(shortText(300)).max(5).default([]).describe(words.risks),
  });
  return z.array(
    z.object({
      id: IdSchema.describe('Short ID, unique in this package, e.g. "feature".'),
      question: shortText(160).describe('E.g. "Which feature goes into claim 1?"'),
      options: z.array(option).min(2).max(5),
      suggested: IdSchema.describe('ID of the option that you suggest.'),
    })
  );
}

/** The parts that a package has in every offer. */
export function packageParts(words: BasisWords) {
  return {
    choices: choicesSchema(words).max(4).default([]),
    advantages: z.array(shortText(300)).min(1).max(5),
    risks: z.array(shortText(300)).min(1).max(5),
    drafts: z
      .array(shortText(160))
      .min(1)
      .max(8)
      .describe('What you prepare after the attorney chooses, e.g. "Reply letter (Word)".'),
  };
}

export const NotReadSchema = z
  .array(shortText(200))
  .max(10)
  .default([])
  .describe('Documents or pages that matter and that you did not read, e.g. "D2 (only the abstract)".');

export const ExtrasSchema = z
  .array(
    z.object({
      id: IdSchema,
      label: shortText(120).describe('E.g. "Letter to the client that explains the options".'),
      why: shortText(300),
      suggested: z.boolean().default(false),
    })
  )
  .max(8)
  .default([]);

export type ResponseChoice = z.infer<ReturnType<typeof choicesSchema>>[number];
export type ResponseChoiceOption = ResponseChoice['options'][number];

export interface OfferedPackage {
  id: string;
  name: string;
  summary: string;
  protection: string;
  /** What gets decided, in this order. Only where the order is part of the choice. */
  requests?: string[];
  /** One answer for each point of the offer. */
  answers: { point: string; how: string; strength: ResponseStrength }[];
  choices: ResponseChoice[];
  advantages: string[];
  risks: string[];
  drafts: string[];
}

/** What the chooser shows, whatever tool the agent called. */
export interface PackageOffer {
  kind: 'response' | 'filing' | 'grant' | 'defence';
  subject: string;
  /** The date or the fact that the attorney has to confirm first. */
  dateNote?: string;
  /** Other facts that the attorney has to know before the choice. */
  notes?: string[];
  notRead: string[];
  /** The objections or questions that every package has to answer. */
  points: { id: string; title: string; finding: string }[];
  packages: OfferedPackage[];
  extras: z.infer<typeof ExtrasSchema>;
  recommendation: { package: string; reason: string; unless: string };
}

/** How the tool input names the parts of an offer, so that an error names the right field. */
export interface OfferNames {
  points: string;
  point: string;
  packages: string;
  package: string;
}

const capital = (word: string) => word.charAt(0).toUpperCase() + word.slice(1);

function repeated(ids: readonly string[]): string[] {
  return [...new Set(ids.filter((id, index) => ids.indexOf(id) !== index))];
}

/** No point can be left out, and every ID must be on offer. */
export function checkOffer(context: z.RefinementCtx, offer: PackageOffer, names: OfferNames): void {
  const fail = (path: (string | number)[], message: string) =>
    context.addIssue({ code: 'custom', path, message });
  const failRepeated = (path: (string | number)[], items: readonly { id: string }[]) => {
    for (const id of repeated(items.map((item) => item.id))) fail(path, `The ID "${id}" is used twice.`);
  };

  failRepeated([names.points], offer.points);
  failRepeated([names.packages], offer.packages);
  failRepeated(['extras'], offer.extras);

  const points = new Set(offer.points.map(({ id }) => id));
  offer.packages.forEach((pack, index) => {
    const path = [names.packages, index];
    const name = `${capital(names.package)} ${pack.id}`;
    const answered = pack.answers.map(({ point }) => point);
    for (const id of points) {
      if (!answered.includes(id)) fail([...path, 'answers'], `${name} does not answer ${names.point} ${id}.`);
    }
    for (const id of answered) {
      if (!points.has(id)) fail([...path, 'answers'], `There is no ${names.point} ${id}.`);
    }
    for (const id of repeated(answered)) {
      fail([...path, 'answers'], `${name} answers ${names.point} ${id} twice.`);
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
    fail(['recommendation', names.package], `There is no ${names.package} ${offer.recommendation.package}.`);
  }
}

export interface OfferSelection {
  packageId: string;
  /** Option ID for each choice ID of the package. */
  options: Readonly<Record<string, string>>;
  extraIds: readonly string[];
  note: string;
}

const HEADING: Record<PackageOffer['kind'], string> = {
  response: 'Draft response package',
  filing: 'Prepare filing plan',
  grant: 'Prepare grant package',
  defence: 'Prepare defence package',
};

/** The first line of the message, by which the workbench knows a choice that was already sent. */
export function selectionHeading(offer: PackageOffer, pack: OfferedPackage): string {
  return `${HEADING[offer.kind]} ${pack.id}, “${pack.name}”, for ${offer.subject.replace(/\.$/, '')}.`;
}

/** The message to the agent with everything that the attorney chose. */
export function selectionMessage(offer: PackageOffer, selection: OfferSelection): string {
  const pack = offer.packages.find(({ id }) => id === selection.packageId);
  if (!pack) throw new Error(`There is no package ${selection.packageId}.`);

  const lines = [selectionHeading(offer, pack)];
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
