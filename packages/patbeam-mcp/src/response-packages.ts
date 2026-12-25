import {
  FilingOfferSchema,
  filingPlanOffer,
  type PackageOffer,
  ResponseOfferSchema,
  responsePackageOffer,
} from '@patbeam/craft';
import type { z } from 'zod';
import { parsePatbeamOpenLink } from './passage-links.js';
import { findPassageInPdf } from './pdf-passages.js';

/** The offer breaks a rule. The message tells the agent what to correct. */
export class PackageOfferError extends Error {
  constructor(readonly problems: readonly string[]) {
    super(`Nothing is shown to the attorney yet. Correct this and call the tool again:\n${problems.map((problem) => `- ${problem}`).join('\n')}`);
  }
}

export interface OfferPackagesResult {
  offered: string[];
  recommended: string;
  /** Claim wordings that the attorney sees with a warning that no basis was found. */
  options_without_basis: string[];
  next: string;
}

const nextStep = (packages: string, name: string) =>
  `PatBeam shows the ${packages} as a chooser. Now stop: draft nothing and change no document until the attorney chooses. In two or three sentences, name the ${name} that you recommend and why. In a terminal the chooser is not visible, so there also list the ${packages} with their choices. The attorney can choose another option, combine ${packages} or give other instructions.`;

function claimWordings(offer: PackageOffer) {
  return offer.packages.flatMap((pack) =>
    pack.choices.flatMap((choice) =>
      choice.options.map((option) => ({
        name: `${offer.kind === 'filing' ? 'Plan' : 'Package'} ${pack.id}, option “${option.label}”`,
        option,
      }))
    )
  );
}

/** A basis passage with a link must be in the linked document, word for word. */
async function basisProblems(root: string, offer: PackageOffer): Promise<string[]> {
  const problems: string[] = [];
  for (const { name, option } of claimWordings(offer)) {
    for (const { quote, link } of option.basis) {
      if (!link) continue;
      const target = parsePatbeamOpenLink(link);
      if (!target) {
        problems.push(`${name}: the basis link is not valid. Use the link that find_passage returns.`);
        continue;
      }
      if (!/\.pdf$/i.test(target.doc)) continue;
      try {
        const passage = await findPassageInPdf({ root, file: target.doc, quote, page: target.page });
        if (!passage.found) {
          problems.push(`${name}: “${quote}” is not in ${target.doc}. Quote the exact words, or leave out the link.`);
        } else if (target.page !== undefined && passage.page !== target.page) {
          problems.push(`${name}: “${quote}” is on page ${passage.page} of ${target.doc}, not on page ${target.page}.`);
        }
      } catch (err) {
        problems.push(`${name}: ${target.doc} cannot be read (${err instanceof Error ? err.message : String(err)}).`);
      }
    }
  }
  return problems;
}

async function offerPackages<T>(
  root: string,
  schema: z.ZodType<T>,
  toOffer: (parsed: T) => PackageOffer,
  input: unknown,
  next: string
): Promise<OfferPackagesResult> {
  const parsed = schema.safeParse(input);
  if (!parsed.success) {
    throw new PackageOfferError(
      parsed.error.issues.map(({ path, message }) => (path.length > 0 ? `${path.join('.')}: ${message}` : message))
    );
  }
  const offer = toOffer(parsed.data);
  const problems = await basisProblems(root, offer);
  if (problems.length > 0) throw new PackageOfferError(problems);

  return {
    offered: offer.packages.map(({ id, name }) => `${id}: ${name}`),
    recommended: offer.recommendation.package,
    options_without_basis: claimWordings(offer)
      .filter(({ option }) => option.claim_wording && option.basis.length === 0)
      .map(({ name }) => name),
    next,
  };
}

export const offerResponsePackages = (root: string, input: unknown) =>
  offerPackages(root, ResponseOfferSchema, responsePackageOffer, input, nextStep('packages', 'package'));

export const offerFilingPlans = (root: string, input: unknown) =>
  offerPackages(root, FilingOfferSchema, filingPlanOffer, input, nextStep('plans', 'plan'));
