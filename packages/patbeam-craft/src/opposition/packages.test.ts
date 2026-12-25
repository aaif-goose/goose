import { describe, expect, it } from 'vitest';
import { selectionMessage } from '../offer/offer.js';
import { EXAMPLE_DEFENCE_OFFER } from './fixture.js';
import { DefenceOfferSchema, defencePackageOffer } from './packages.js';

function issuesFor(change: (draft: typeof EXAMPLE_DEFENCE_OFFER) => void) {
  const draft = structuredClone(EXAMPLE_DEFENCE_OFFER);
  change(draft);
  const result = DefenceOfferSchema.safeParse(draft);
  return result.success
    ? []
    : result.error.issues.map(({ path, message }) => `${path.join('.')}: ${message}`);
}

describe('DefenceOfferSchema', () => {
  it('refuses a package that is silent about an attack', () => {
    expect(issuesFor((draft) => draft.packages[0].answers.pop())).toEqual([
      'packages.0.answers: Package A does not answer attack G3.',
    ]);
  });

  it('refuses an amendment that answers no attack, or one that does not exist', () => {
    expect(issuesFor((draft) => delete draft.packages[2].requests[0].occasioned_by)).toEqual([
      'packages.2.requests.0.occasioned_by: Package C, Main request amends the claims but names no attack that the amendment answers.',
    ]);
    expect(issuesFor((draft) => (draft.packages[2].requests[0].occasioned_by = ['G9']))).toEqual([
      'packages.2.requests.0.occasioned_by: Package C, Main request: there is no attack G9.',
    ]);
  });

  it('refuses an offer without the period, the texts read or the parallel court cases', () => {
    for (const field of ['response_window', 'texts_read', 'parallel_proceedings'] as const) {
      expect(
        issuesFor((draft) => delete (draft as Partial<typeof EXAMPLE_DEFENCE_OFFER>)[field])
      ).toHaveLength(1);
    }
  });

  it('accepts a package that gives the patent up without any request', () => {
    expect(issuesFor((draft) => (draft.packages[0].requests = []))).toEqual([]);
  });
});

describe('defencePackageOffer', () => {
  const offer = defencePackageOffer(DefenceOfferSchema.parse(EXAMPLE_DEFENCE_OFFER));

  it('lists the requests in order, and says how each one compares with the granted claims', () => {
    expect(offer.packages[1].requests).toEqual([
      'Main request: Claims 1 to 9 (as granted)',
      'Auxiliary request 1: Claim 1 with the thickness of the coating (narrower than granted)',
      'Auxiliary request 2: Auxiliary request 1 with the feature that you choose below (narrower than granted)',
    ]);
  });

  it('gives the package and the fallback wording to the agent', () => {
    const message = selectionMessage(offer, { packageId: 'B', options: {}, extraIds: [], note: '' });
    expect(message).toMatch(/^Prepare defence package B, “Defend as granted, with fallbacks”, for EP 3 456 789 B1/);
    expect(message).toContain('Claim wording: “wherein a bonding layer lies between');
  });
});
