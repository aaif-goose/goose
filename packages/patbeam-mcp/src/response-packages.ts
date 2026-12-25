import { OFFER_READERS, type PackageOffer } from '@patbeam/craft';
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

function nextStep(kind: PackageOffer['kind']): string {
  const [packages, name] = kind === 'filing' ? ['plans', 'plan'] : ['packages', 'package'];
  return `PatBeam shows the ${packages} as a chooser. Now stop: draft nothing and change no document until the attorney chooses. In two or three sentences, name the ${name} that you recommend and why. In a terminal the chooser is not visible, so there also list the ${packages} with their choices. The attorney can choose another option, combine ${packages} or give other instructions.`;
}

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

/** Checks what the agent passed to one of the offer tools. An accepted offer is shown as a chooser. */
export async function offerPackages(
  root: string,
  toolName: string,
  input: unknown
): Promise<OfferPackagesResult> {
  const read = OFFER_READERS.get(toolName);
  if (!read) throw new Error(`${toolName} is not an offer tool.`);
  const result = read(input);
  if ('problems' in result) throw new PackageOfferError(result.problems);
  const { offer } = result;
  const problems = await basisProblems(root, offer);
  if (problems.length > 0) throw new PackageOfferError(problems);

  return {
    offered: offer.packages.map(({ id, name }) => `${id}: ${name}`),
    recommended: offer.recommendation.package,
    options_without_basis: claimWordings(offer)
      .filter(({ option }) => option.claim_wording && option.basis.length === 0)
      .map(({ name }) => name),
    next: nextStep(offer.kind),
  };
}
