/**
 * Where the person turned on AI: for this matter folder, on this computer and for this AI service.
 * It is not in the matter, because in a shared folder the yes of one person does not count for
 * another.
 */
const STORAGE_KEY = 'patbeam:basis-ai';

type Consent = Record<string, string[]>;

function readConsent(): Consent {
  try {
    const stored: unknown = JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? '{}');
    if (typeof stored !== 'object' || stored === null) return {};
    return Object.fromEntries(
      Object.entries(stored).filter(
        (entry): entry is [string, string[]] =>
          Array.isArray(entry[1]) && entry[1].every((id) => typeof id === 'string')
      )
    );
  } catch {
    return {};
  }
}

function writeConsent(consent: Consent): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(consent));
  } catch {
    // Without a store, PatBeam asks again the next time.
  }
}

/** The ids of the AI services that the person turned on for this matter. */
export function allowedServices(folder: string): readonly string[] {
  return readConsent()[folder] ?? [];
}

export function allowService(folder: string, serviceId: string): void {
  writeConsent({
    ...readConsent(),
    [folder]: [...new Set([...allowedServices(folder), serviceId])],
  });
}

export function turnOffAi(folder: string): void {
  const { [folder]: _removed, ...others } = readConsent();
  writeConsent(others);
}
