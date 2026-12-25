import type { BasisPlace } from '@patbeam/craft';
import type { MatterBasisChoice, MatterBasisPassage } from '../../matter/types';

/** The places as passages of one choice. A place that goes on to the next page gives two. */
export function passagesOfPlaces(
  places: readonly BasisPlace[]
): Pick<MatterBasisChoice, keyof MatterBasisPassage | 'more'> {
  const [first, ...more] = places.flatMap(({ parts, documentParagraph }) =>
    parts.map(({ sheet, quote }, at) => ({
      quote,
      ...(sheet === undefined ? {} : { sheet }),
      ...(documentParagraph === undefined ? {} : { documentParagraph: documentParagraph + at }),
    }))
  );
  return { ...first, ...(more.length > 0 ? { more } : {}) };
}
