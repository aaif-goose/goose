import { describe, expect, it } from 'vitest';
import { EXAMPLE_OFFER } from './fixture.js';
import { selectionHeading, selectionMessage } from '../offer/offer.js';
import { ResponseOfferSchema, responsePackageOffer } from './packages.js';

const offer = responsePackageOffer(ResponseOfferSchema.parse(EXAMPLE_OFFER));

function messagesFor(change: (draft: typeof EXAMPLE_OFFER) => void): string[] {
  const draft = structuredClone(EXAMPLE_OFFER);
  change(draft);
  const result = ResponseOfferSchema.safeParse(draft);
  return result.success ? [] : result.error.issues.map(({ message }) => message);
}

describe('ResponseOfferSchema', () => {
  it('refuses a package that leaves an objection out', () => {
    expect(messagesFor((draft) => draft.packages[0].answers.pop())).toEqual([
      'Package A does not answer objection O3.',
    ]);
  });

  it('refuses an answer to an objection that does not exist, and a double answer', () => {
    expect(
      messagesFor((draft) =>
        draft.packages[0].answers.push(
          { objection: 'O9', how: 'x', strength: 'weak' },
          { objection: 'O1', how: 'x', strength: 'weak' }
        )
      )
    ).toEqual(['There is no objection O9.', 'Package A answers objection O1 twice.']);
  });

  it('refuses a recommendation or a suggestion that is not on offer', () => {
    expect(
      messagesFor((draft) => {
        draft.recommendation.package = 'D';
        draft.packages[1].choices![0].suggested = '3';
      })
    ).toEqual(['There is no option 3.', 'There is no package D.']);
  });

  it('refuses one ID for two packages, and a single package', () => {
    expect(messagesFor((draft) => (draft.packages[1].id = 'A'))).toContain(
      'The ID "A" is used twice.'
    );
    expect(messagesFor((draft) => draft.packages.splice(1))).not.toEqual([]);
  });

  it('refuses a basis link that does not open a document of the matter', () => {
    expect(
      messagesFor(
        (draft) =>
          (draft.packages[1].choices![0].options[0].basis![0].link = 'https://example.com/a.pdf')
      )
    ).not.toEqual([]);
  });
});

describe('selectionMessage', () => {
  it('gives the package, the chosen wording, the extras and the instructions', () => {
    const message = selectionMessage(offer, {
      packageId: 'B',
      options: { feature: '2' },
      extraIds: ['client'],
      note: '  Keep claim 7.  ',
    });
    expect(message).toBe(
      [
        'Draft response package B, “Narrow claim 1 with one feature”, for EP 20 712 345.6, Art. 94(3) communication of 12 March 2026.',
        '',
        'Which feature goes into claim 1? The coating thickness of para. [0031]',
        'Claim wording: “wherein the sealing face (12) has a coating of 5 to 20 µm”',
        '',
        'Also prepare:',
        '- Letter to the client that explains the options',
        '',
        'My instructions: Keep claim 7.',
      ].join('\n')
    );
    expect(message.startsWith(selectionHeading(offer, offer.packages[1]))).toBe(true);
  });

  it('uses the suggested option when the attorney did not change it', () => {
    expect(
      selectionMessage(offer, { packageId: 'B', options: {}, extraIds: [], note: '' })
    ).toContain('ceramic coating');
  });
});
