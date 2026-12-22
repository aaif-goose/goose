import { createContext, useContext } from 'react';

export interface AiProviderState {
  /** `true` when the user works without an AI provider: documents work, chats do not. */
  missing: boolean;
  /** Goes back to the page where the user connects a provider. */
  connect: () => void;
}

export const AiProviderContext = createContext<AiProviderState>({
  missing: false,
  connect: () => undefined,
});

export const useAiProvider = () => useContext(AiProviderContext);
