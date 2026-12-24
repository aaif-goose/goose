import { useEffect, useState } from 'react';
import { type RedlineModel, type VersionRedline, redlineBetween } from '@patbeam/craft';
import type { HistoryVersion } from '../../history/historyTypes';
import type { BasisContextValue } from './basisContext';

interface VersionChoice {
  /** Undefined while they load. The newest is first. */
  versions: readonly HistoryVersion[] | 'unavailable' | undefined;
  reload: () => void;
  choose: (versionId: string) => void;
}

export type VersionComparison = VersionChoice &
  (
    | { status: 'not-chosen' }
    | { status: 'comparing' | 'failed'; version: HistoryVersion }
    | { status: 'done'; version: HistoryVersion; redline: VersionRedline }
  );

interface Compared {
  model: RedlineModel;
  versionId: string;
  redline: VersionRedline | null;
}

/**
 * The changes since a kept version, for a Word file with no tracked changes. The person chooses
 * the version. Null when it is off. It compares again when `model`, the text of the file, changes.
 */
export function useVersionComparison(
  basis: BasisContextValue | null,
  documentPath: string | undefined,
  model: RedlineModel | null,
  isOn: boolean
): VersionComparison | null {
  const history = basis?.history;
  const loadBytes = basis?.files.loadBytes;
  const [versions, setVersions] = useState<VersionChoice['versions']>();
  const [reloads, setReloads] = useState(0);
  const [chosenId, choose] = useState('');
  const [compared, setCompared] = useState<Compared | null>(null);

  useEffect(() => {
    if (!isOn || !history || !documentPath) return undefined;
    let isCurrent = true;
    const show = (next: VersionChoice['versions']) => {
      if (isCurrent) setVersions(next);
    };
    history.listFileHistory(documentPath).then(show, () => show('unavailable'));
    return () => {
      isCurrent = false;
    };
  }, [isOn, history, documentPath, model, reloads]);

  const version =
    versions === 'unavailable' ? undefined : versions?.find(({ id }) => id === chosenId);
  const versionId = version?.id;
  // The amendments that were open in a version count as amendments, unless that version was filed.
  const earlierChanges = version?.kind === 'filing-pair' ? 'accepted' : 'rejected';
  useEffect(() => {
    if (!isOn || !history || !loadBytes || !documentPath || !model || !versionId) return undefined;
    let isCurrent = true;
    const show = (redline: VersionRedline | null) => {
      if (isCurrent) setCompared({ model, versionId, redline });
    };
    Promise.all([history.readFileVersion(versionId, documentPath), loadBytes(documentPath)])
      .then(([earlier, now]) => redlineBetween(earlier, now, { earlierChanges }))
      .then(show, () => show(null));
    return () => {
      isCurrent = false;
    };
  }, [isOn, history, loadBytes, documentPath, model, versionId, earlierChanges]);

  if (!isOn) return null;
  const reload = () => setReloads((count) => count + 1);
  const choice = { versions, reload, choose };
  if (!version) return { ...choice, status: 'not-chosen' };
  if (compared?.model !== model || compared?.versionId !== versionId) {
    return { ...choice, status: 'comparing', version };
  }
  return compared.redline
    ? { ...choice, status: 'done', version, redline: compared.redline }
    : { ...choice, status: 'failed', version };
}
