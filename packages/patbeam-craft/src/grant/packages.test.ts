import { describe, expect, it } from 'vitest';
import { selectionMessage } from '../offer/offer.js';
import { EXAMPLE_GRANT_OFFER } from './fixture.js';
import { GrantOfferSchema, grantPackageOffer } from './packages.js';

function issuesFor(change: (draft: typeof EXAMPLE_GRANT_OFFER) => void) {
  const draft = structuredClone(EXAMPLE_GRANT_OFFER);
  change(draft);
  const result = GrantOfferSchema.safeParse(draft);
  return result.success
    ? []
    : result.error.issues.map(({ path, message }) => `${path.join('.')}: ${message}`);
}

describe('GrantOfferSchema', () => {
  it('refuses a package that is silent about a change of the office', () => {
    expect(issuesFor((draft) => draft.packages[0].answers.shift())).toEqual([
      'packages.0.answers: Package A does not answer point P1.',
    ]);
  });

  it('refuses an offer without the text check, the period or the end of the divisional option', () => {
    for (const field of ['text_check', 'response_window', 'further_filing'] as const) {
      expect(
        issuesFor((draft) => delete (draft as Partial<typeof EXAMPLE_GRANT_OFFER>)[field])
      ).toHaveLength(1);
    }
  });
});

describe('grantPackageOffer', () => {
  it('says first whether the office text was compared', () => {
    const draft = structuredClone(EXAMPLE_GRANT_OFFER);
    draft.text_check = { status: 'not_compared', detail: 'The last filed description is not in the folder.' };
    expect(grantPackageOffer(GrantOfferSchema.parse(draft)).notes?.[0]).toBe(
      'The office text was not compared: The last filed description is not in the folder.'
    );
  });

  it('gives the package and the claim of the divisional to the agent', () => {
    const offer = grantPackageOffer(GrantOfferSchema.parse(EXAMPLE_GRANT_OFFER));
    const message = selectionMessage(offer, { packageId: 'C', options: {}, extraIds: [], note: '' });
    expect(message).toMatch(/^Prepare grant package C, “Correct claim 6, and file a divisional”, for EP/);
    expect(message).toContain('Claim wording: “wherein the sealing face (12) has a polymer coating”');
  });
});
