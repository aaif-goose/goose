import { RESPONSE_PACKAGES_TOOL, type ResponseOffer, ResponseOfferSchema } from '@patbeam/craft';

/** The offer of an accepted `offer_response_packages` call. Undefined for every other tool call. */
export function offerFromToolCall(
  toolName: string,
  toolArguments: unknown,
  toolResult: unknown
): ResponseOffer | undefined {
  if (toolName.split('__').at(-1) !== RESPONSE_PACKAGES_TOOL) return undefined;
  const result = toolResult as { status?: string; value?: { isError?: boolean } } | undefined;
  if (result?.status !== 'success' || result.value?.isError) return undefined;
  const parsed = ResponseOfferSchema.safeParse(toolArguments);
  return parsed.success ? parsed.data : undefined;
}
