import { createContext, useContext } from 'react';
import type { UserInput } from '../types/message';

export interface WorkbenchControlContextValue {
  /** Active matter folder path, if a matter is currently open in the workbench. */
  workingDir?: string;
  /**
   * Opens a newly created session inside the active matter/job's Agent panel,
   * reveals the Agent panel if hidden, and returns to the workbench from the control view.
   */
  onSessionCreated?: (
    sessionId: string,
    recipeTitle: string,
    initialMessage?: UserInput
  ) => void | Promise<void>;
}

const WorkbenchControlContext = createContext<WorkbenchControlContextValue | null>(null);

export const WorkbenchControlProvider = WorkbenchControlContext.Provider;

export function useWorkbenchControl(): WorkbenchControlContextValue | null {
  return useContext(WorkbenchControlContext);
}
