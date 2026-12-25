import {
  FILING_PLANS_TOOL,
  FilingOfferSchema,
  filingPlanOffer,
  type PackageOffer,
  RESPONSE_PACKAGES_TOOL,
  ResponseOfferSchema,
  responsePackageOffer,
} from '@patbeam/craft';

/** The offer of an accepted call of an offer tool. Undefined for every other tool call. */
export function offerFromToolCall(
  toolName: string,
  toolArguments: unknown,
  toolResult: unknown
): PackageOffer | undefined {
  const tool = toolName.split('__').at(-1);
  if (tool !== RESPONSE_PACKAGES_TOOL && tool !== FILING_PLANS_TOOL) return undefined;
  const result = toolResult as { status?: string; value?: { isError?: boolean } } | undefined;
  if (result?.status !== 'success' || result.value?.isError) return undefined;
  if (tool === FILING_PLANS_TOOL) {
    const filing = FilingOfferSchema.safeParse(toolArguments);
    return filing.success ? filingPlanOffer(filing.data) : undefined;
  }
  const response = ResponseOfferSchema.safeParse(toolArguments);
  return response.success ? responsePackageOffer(response.data) : undefined;
}
