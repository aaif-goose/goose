import { createContext, useContext } from 'react';

export interface ResponseChatContextValue {
  /** The chat takes no new message while the agent works. */
  isAgentWorking: boolean;
  /** The chat of a subagent: the attorney cannot answer in it. */
  isReadOnly: boolean;
  /** The messages of the attorney in this chat, the newest first. */
  sentTexts: readonly string[];
}

export const ResponseChatContext = createContext<ResponseChatContextValue>({
  isAgentWorking: false,
  isReadOnly: false,
  sentTexts: [],
});

export const useResponseChat = () => useContext(ResponseChatContext);
