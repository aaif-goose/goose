import type { z } from 'zod';
import type { ResponseOfferSchema } from './packages.js';

/** An invented office action, for tests. */
export const EXAMPLE_OFFER: z.input<typeof ResponseOfferSchema> = {
  office_action: 'EP 20 712 345.6, Art. 94(3) communication of 12 March 2026',
  response_window: '4 months, to 13 July 2026 (12 July is a Sunday)',
  not_read: ['D2 (only the abstract)'],
  objections: [
    {
      id: 'O1',
      title: 'Novelty of claims 1 to 3 over D1 (Art. 54)',
      finding: 'D1 shows the housing and the seal, but in two different embodiments.',
    },
    {
      id: 'O2',
      title: 'Inventive step of claims 4 to 8 over D1 and D2 (Art. 56)',
      finding: 'D2 names a coating, but for a different purpose.',
    },
    {
      id: 'O3',
      title: 'Clarity of “substantially flat” in claim 2 (Art. 84)',
      finding: 'The objection is correct. The description gives a measurable limit.',
    },
  ],
  packages: [
    {
      id: 'A',
      name: 'Defend claim 1 as filed',
      summary: 'No change to claim 1. The reply shows that D1 does not combine the two embodiments.',
      protection: 'The full scope of claim 1 as filed.',
      answers: [
        { objection: 'O1', how: 'D1 does not show the features together.', strength: 'fair' },
        { objection: 'O2', how: 'D2 solves a different problem.', strength: 'fair' },
        { objection: 'O3', how: 'Claim 2 gets the limit from para. [0018].', strength: 'strong' },
      ],
      advantages: ['Keeps the broadest scope.'],
      risks: ['If the division does not agree, a summons can follow.'],
      drafts: ['Reply letter (Word)', 'Tracked change in claim 2'],
    },
    {
      id: 'B',
      name: 'Narrow claim 1 with one feature',
      summary: 'Claim 1 gets one more feature that D1 does not show. The reply argues from there.',
      protection: 'Valves with the added feature. A product without it is no longer covered.',
      answers: [
        { objection: 'O1', how: 'The added feature is not in D1.', strength: 'strong' },
        { objection: 'O2', how: 'D2 leads away from the feature.', strength: 'fair' },
        { objection: 'O3', how: 'Claim 2 gets the limit from para. [0018].', strength: 'strong' },
      ],
      choices: [
        {
          id: 'feature',
          question: 'Which feature goes into claim 1?',
          suggested: '1',
          options: [
            {
              id: '1',
              label: 'The ceramic coating of claim 4',
              claim_wording: 'wherein the sealing face (12) has a ceramic coating',
              effect: 'Clear distance from D1. Competitors with a polymer coating are free.',
              basis: [
                {
                  quote: 'the sealing face has a ceramic coating',
                  place: 'claim 4 as filed',
                  link: 'patbeam://open?doc=Application%20as%20filed.pdf&page=14&quote=the%20sealing%20face%20has%20a%20ceramic%20coating',
                },
              ],
            },
            {
              id: '2',
              label: 'The coating thickness of para. [0031]',
              claim_wording: 'wherein the sealing face (12) has a coating of 5 to 20 µm',
              effect: 'Covers every coating material, but only in this range.',
              risks: ['The description gives the range only for ceramic: intermediate generalisation.'],
            },
          ],
        },
      ],
      advantages: ['Answers the novelty objection on the claim itself.'],
      risks: ['The scope that is given up does not come back in this application.'],
      drafts: ['Reply letter (Word)', 'Tracked changes in the claims', 'Basis table'],
    },
    {
      id: 'C',
      name: 'Main request with two fallbacks',
      summary: 'Claim 1 stays as main request. Two auxiliary requests narrow it step by step.',
      protection: 'The full scope if the main request succeeds, otherwise the scope of a fallback.',
      answers: [
        { objection: 'O1', how: 'Arguments first, then the coating.', strength: 'strong' },
        { objection: 'O2', how: 'Each request has its own reasoning.', strength: 'fair' },
        { objection: 'O3', how: 'Claim 2 gets the limit in each request.', strength: 'strong' },
      ],
      advantages: ['Keeps the broad claim alive and shows a way to grant.'],
      risks: ['The division can go directly to the narrow request.'],
      drafts: ['Reply letter (Word)', 'Three claim sets'],
    },
  ],
  extras: [
    {
      id: 'client',
      label: 'Letter to the client that explains the options',
      why: 'The client decides on scope and cost.',
      suggested: true,
    },
    {
      id: 'oral',
      label: 'Precautionary request for oral proceedings (Art. 116 EPC)',
      why: 'Prevents a refusal without a hearing.',
    },
  ],
  recommendation: {
    package: 'B',
    reason: 'The ceramic coating has literal basis and answers the strongest objection.',
    unless: 'The client sells a product without a ceramic coating.',
  },
};
