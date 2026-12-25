import { type BasisItem, describeBasisPlace } from '@patbeam/craft';

const FINDINGS: Record<BasisItem['result'], string> = {
  'same-words': 'The application as filed has the same words.',
  'different-context': 'The application as filed has only a part of the phrase.',
  'not-found': 'The application as filed does not have these exact words.',
  chosen: 'I chose this passage as basis.',
  deletion: 'This text was deleted.',
};

function finding(item: BasisItem): string {
  if (item.result === 'same-words') {
    const signs = item.places.flatMap((place) => place.alsoInSentence);
    const parts = [...new Set(signs.map(({ term, sign }) => `${term} (${sign})`))];
    const more = parts.length > 0 ? ` The same sentence also names: ${parts.join(', ')}.` : '';
    return `${FINDINGS[item.result]} Place: ${describeBasisPlace(item.places[0])}.${more}`;
  }
  if (item.result === 'different-context' && item.longest) {
    const { phrase, places } = item.longest;
    return `${FINDINGS[item.result]} Part: “${phrase}”, ${describeBasisPlace(places[0])}.`;
  }
  if (item.result === 'different-context' && item.parts) {
    const parts = item.parts.map(({ text, place }) => `“${text}”, ${describeBasisPlace(place)}`);
    return `The application as filed has this addition only in parts: ${parts.join('; ')}.`;
  }
  if (item.result === 'chosen') {
    const places = item.places.map(describeBasisPlace).join('; ');
    return item.places.length === 1
      ? `${FINDINGS[item.result]} Place: ${places}.`
      : `I chose these passages as basis. Places: ${places}.`;
  }
  return FINDINGS[item.result];
}

/** The message for the agent about one row. The person can change it before it goes. */
export function askAgentAboutBasis(
  document: string,
  sourcePath: string,
  item: BasisItem
): { quote: string; text: string } {
  const isClaimDeleted = item.result === 'deletion' && item.isClaimDeleted;
  const claim =
    item.claim === undefined ? '' : `Claim ${item.claim}${isClaimDeleted ? ' (deleted)' : ''}: `;
  const words = item.result === 'deletion' ? item.text : `${item.before}${item.text}${item.after}`;
  const replaces =
    item.result !== 'deletion' && item.replaces.length > 0
      ? [`Replaces: ${item.replaces.join(' … ')}`]
      : [];
  return {
    quote: [
      `${claim}${words}`,
      ...(item.result === 'deletion' || item.text === words ? [] : [`Amendment: ${item.text}`]),
      ...replaces,
      finding(item),
      `— Basis check of ${document} against ${sourcePath}`,
    ].join('\n'),
    text: 'Audit the basis of this amendment in the application as filed. Is there a risk of added matter?',
  };
}
