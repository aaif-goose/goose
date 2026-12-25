import { createContext } from 'react';
import type { BasisItem, BasisPlace, BasisPlacePart, BasisTable } from '@patbeam/craft';
import type { MatterBasisAnswer, MatterBasisChoice, MatterBasisSource } from '../../matter/types';
import type { HistoryVersion } from '../../history/historyTypes';
import type { PaneFileAccess } from '../panes/PaneContainer';
import type { BasisAi } from './useBasisAi';

export interface BasisFile {
  path: string;
  name: string;
}

/** The addition that waits for a passage. */
export interface BasisChoosing {
  document: string;
  key: string;
}

/** What the "Basis" list of a Word file needs from the matter. The shell gives it. */
export interface BasisContextValue {
  /** `undefined` while it loads, null when no file is marked as filed. */
  source: MatterBasisSource | null | undefined;
  sourceName: string;
  /** It changes when the marked file changes on disk. */
  sourceRevision: string | number | undefined;
  choices: readonly MatterBasisChoice[];
  /** The last answer of the AI service for each document. */
  answers: readonly MatterBasisAnswer[];
  ai: BasisAi;
  files: PaneFileAccess;
  /** The kept versions of a file. Without them, only a file with tracked changes can be checked. */
  history?: {
    listFileHistory: (path: string) => Promise<HistoryVersion[]>;
    readFileVersion: (versionId: string, path: string) => Promise<Uint8Array>;
  };
  /** The file in the other pane, when it can be marked as filed. */
  candidate: BasisFile | null;
  choosing: BasisChoosing | null;
  refresh: () => void;
  markSource: (path: string) => void;
  chooseFile: () => void;
  showPlace: (part: BasisPlacePart) => void;
  /** Opens the application beside the claims. The next "Use as basis" is for this addition. */
  startChoosing: (choosing: BasisChoosing) => void;
  cancelChoosing: () => void;
  chooseQuote: (quote: string, sheet?: number) => void;
  /** Makes these places the basis of the addition, in this order. */
  choosePlaces: (choosing: BasisChoosing, places: readonly BasisPlace[]) => void;
  removeChoice: (choosing: BasisChoosing) => void;
  /** Makes the Word file and opens it. False when it was not made: the person then sees why. */
  makeTable: (document: string, table: BasisTable) => Promise<boolean>;
  /** Puts the row in the message to the agent. The person sends it. */
  askAgent: (document: string, item: BasisItem) => void;
}

export const BasisContext = createContext<BasisContextValue | null>(null);
