import type { z } from 'zod';
import { FILING_PLANS_TOOL, FilingOfferSchema, filingPlanOffer } from '../disclosure/plans.js';
import { GRANT_PACKAGES_TOOL, GrantOfferSchema, grantPackageOffer } from '../grant/packages.js';
import {
  DEFENCE_PACKAGES_TOOL,
  DefenceOfferSchema,
  defencePackageOffer,
} from '../opposition/packages.js';
import {
  RESPONSE_PACKAGES_TOOL,
  ResponseOfferSchema,
  responsePackageOffer,
} from '../response/packages.js';
import type { PackageOffer } from './offer.js';

export type OfferReadResult = { offer: PackageOffer } | { problems: string[] };

function reader<T>(schema: z.ZodType<T>, toOffer: (parsed: T) => PackageOffer) {
  return (input: unknown): OfferReadResult => {
    const parsed = schema.safeParse(input);
    if (parsed.success) return { offer: toOffer(parsed.data) };
    return {
      problems: parsed.error.issues.map(({ path, message }) =>
        path.length > 0 ? `${path.join('.')}: ${message}` : message
      ),
    };
  };
}

/** Reads the input of each tool that the workbench shows as a chooser, by the tool name. */
export const OFFER_READERS: ReadonlyMap<string, (input: unknown) => OfferReadResult> = new Map([
  [RESPONSE_PACKAGES_TOOL, reader(ResponseOfferSchema, responsePackageOffer)],
  [FILING_PLANS_TOOL, reader(FilingOfferSchema, filingPlanOffer)],
  [GRANT_PACKAGES_TOOL, reader(GrantOfferSchema, grantPackageOffer)],
  [DEFENCE_PACKAGES_TOOL, reader(DefenceOfferSchema, defencePackageOffer)],
]);
