import { OFFER_READERS, type PackageOffer } from '@patbeam/craft';

/** The offer of an accepted call of an offer tool. Undefined for every other tool call. */
export function offerFromToolCall(
  toolName: string,
  toolArguments: unknown,
  toolResult: unknown
): PackageOffer | undefined {
  const read = OFFER_READERS.get(toolName.split('__').at(-1) ?? '');
  if (!read) return undefined;
  const result = toolResult as { status?: string; value?: { isError?: boolean } } | undefined;
  if (result?.status !== 'success' || result.value?.isError) return undefined;
  const parsed = read(toolArguments);
  return 'offer' in parsed ? parsed.offer : undefined;
}
