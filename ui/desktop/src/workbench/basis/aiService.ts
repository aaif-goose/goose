import type { BasisSuggestionRequest } from '@patbeam/craft';
import { getAcpClient } from '../../acp/acpConnection';
import { acpGetProviderDetails, acpReadDefaults } from '../../acp/providers';
import { errorMessage } from '../../utils/conversionUtils';

export interface AiService {
  id: string;
  name: string;
  modelId: string | null;
  /** It has its own tools, so it cannot answer one plain question. */
  runsOwnAgent: boolean;
}

/** `codex` starts the Codex CLI, but it does not say that it runs an agent. */
const CLI_AGENT_IDS: readonly string[] = ['codex'];

/** The AI service that the person uses now, or null when none is connected. */
export async function findAiService(): Promise<AiService | null> {
  const { providerId, modelId } = await acpReadDefaults();
  if (!providerId) return null;
  const { metadata, uses_acp } = await acpGetProviderDetails(providerId);
  return {
    id: providerId,
    name: metadata.display_name || providerId,
    modelId,
    runsOwnAgent: uses_acp || CLI_AGENT_IDS.includes(providerId),
  };
}

/** One question with no tools and no chat. */
export async function askAiService(
  service: AiService,
  { instructions, text }: Pick<BasisSuggestionRequest, 'instructions' | 'text'>
): Promise<{ answer: string; modelId: string }> {
  const client = await getAcpClient();
  return client.goose.providersQuestionAsk_unstable({
    providerId: service.id,
    ...(service.modelId ? { modelId: service.modelId } : {}),
    instructions,
    text,
  });
}

/** The server knows more services with an own agent than the list of services says. */
export function isOwnAgentError(error: unknown): boolean {
  return errorMessage(error).includes('runs its own agent');
}
