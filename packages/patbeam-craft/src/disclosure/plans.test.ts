import { describe, expect, it } from 'vitest';
import { selectionMessage } from '../offer/offer.js';
import { EXAMPLE_FILING_OFFER } from './fixture.js';
import { FilingOfferSchema, filingPlanOffer } from './plans.js';

function issuesFor(change: (draft: typeof EXAMPLE_FILING_OFFER) => void) {
  const draft = structuredClone(EXAMPLE_FILING_OFFER);
  change(draft);
  const result = FilingOfferSchema.safeParse(draft);
  return result.success
    ? []
    : result.error.issues.map(({ path, message }) => `${path.join('.')}: ${message}`);
}

describe('FilingOfferSchema', () => {
  it('names the field of the tool input when a plan leaves a question out', () => {
    expect(issuesFor((draft) => draft.plans[1].answers.pop())).toEqual([
      'plans.1.answers: Plan B does not answer question Q3.',
    ]);
  });

  it('refuses a recommendation that is not on offer', () => {
    expect(issuesFor((draft) => (draft.recommendation.plan = 'D'))).toEqual([
      'recommendation.plan: There is no plan D.',
    ]);
  });

  it('refuses an offer that does not say whether the invention is public', () => {
    expect(
      issuesFor((draft) => delete (draft as Partial<typeof EXAMPLE_FILING_OFFER>).publication)
    ).toHaveLength(1);
  });
});

describe('filingPlanOffer', () => {
  const offer = filingPlanOffer(FilingOfferSchema.parse(EXAMPLE_FILING_OFFER));

  it('puts the publication status in front of its detail', () => {
    expect(offer.dateNote).toMatch(/^Already public: The inventors showed a prototype/);
  });

  it('gives the plan and the chosen claim to the agent', () => {
    expect(
      selectionMessage(offer, {
        packageId: 'A',
        options: { scope: '3' },
        extraIds: ['inventors'],
        note: '',
      })
    ).toBe(
      [
        'Prepare filing plan A, “German utility model and US application now”, for Self-locking valve seal, disclosure of 3 March 2026.',
        '',
        'How broad should claim 1 start? Narrow: a slotted steel spring ring',
        'Claim wording: “a slotted spring ring (12) of steel in a groove (14) of the seal (10)”',
        '',
        'Also prepare:',
        '- Questions for the inventors',
      ].join('\n')
    );
  });
});
