import type { z } from 'zod';
import type { GrantOfferSchema } from './packages.js';

/** An invented intention to grant, for tests. */
export const EXAMPLE_GRANT_OFFER: z.input<typeof GrantOfferSchema> = {
  application: 'EP 20 712 345.6, Rule 71(3) communication of 4 May 2026',
  response_window: '4 months, to 4 September 2026',
  text_check: {
    status: 'changed',
    detail: 'Text of 4 May 2026 against the claims, description and drawings filed on 9 January 2026. One change, in the description.',
  },
  further_filing: 'possible until the day before the grant is mentioned in the Bulletin. The application is pending.',
  points: [
    {
      id: 'P1',
      title: 'The examiner deleted the polymer coating in para. [0033]',
      finding: 'The paragraph now names only the ceramic coating, in line with claim 1.',
    },
    {
      id: 'P2',
      title: 'Claim 6 refers to claim 7',
      finding: 'The reference was right before claim 5 was deleted. It should be claim 5.',
    },
    {
      id: 'P3',
      title: 'Valves with a polymer coating are not protected',
      finding: 'Claim 1 was limited to a ceramic coating in the reply of 9 January 2026.',
    },
  ],
  packages: [
    {
      id: 'A',
      name: 'Approve the text',
      summary: 'Pay the fees and file the translations of the claims. The error in claim 6 stays.',
      protection: 'Valves with a ceramic coating. Other coatings are free.',
      answers: [
        { point: 'P1', how: 'Accepts the deletion.', strength: 'fair' },
        { point: 'P2', how: 'Leaves the wrong reference.', strength: 'weak' },
        { point: 'P3', how: 'Gives the other coatings up.', strength: 'weak' },
      ],
      advantages: ['The fastest way to a patent.'],
      risks: ['A wrong reference in a granted claim is hard to correct.'],
      drafts: ['Translations of the claims for review'],
    },
    {
      id: 'B',
      name: 'Correct claim 6, then approve',
      summary: 'Ask for the correction in the period. The office then sends a new text for approval.',
      protection: 'Valves with a ceramic coating. Other coatings are free.',
      answers: [
        { point: 'P1', how: 'Accepts the deletion.', strength: 'fair' },
        { point: 'P2', how: 'Corrects the reference.', strength: 'strong' },
        { point: 'P3', how: 'Gives the other coatings up.', strength: 'weak' },
      ],
      advantages: ['Clean claims without a second application.'],
      risks: ['Takes one more round with the office.'],
      drafts: ['Request for correction (Word)', 'Tracked change in claim 6'],
    },
    {
      id: 'C',
      name: 'Correct claim 6, and file a divisional',
      summary: 'As package B, and a divisional for the scope that was given up, before the grant.',
      protection: 'Valves with a ceramic coating now, and other coatings if the divisional is granted.',
      answers: [
        { point: 'P1', how: 'The divisional keeps the full paragraph.', strength: 'strong' },
        { point: 'P2', how: 'Corrects the reference.', strength: 'strong' },
        { point: 'P3', how: 'Claims the other coatings in the divisional.', strength: 'fair' },
      ],
      choices: [
        {
          id: 'subject',
          question: 'What does the divisional claim?',
          suggested: '1',
          options: [
            {
              id: '1',
              label: 'The polymer coating',
              claim_wording: 'wherein the sealing face (12) has a polymer coating',
              effect: 'Covers the product of the competitor. No overlap with the granted claim.',
              basis: [{ quote: 'the sealing face can have a polymer coating', place: 'para. [0033] as filed' }],
            },
            {
              id: '2',
              label: 'Any coating',
              claim_wording: 'wherein the sealing face (12) has a coating',
              effect: 'Broader, but D1 was cited against this wording.',
              risks: ['The same objection as in the first application is likely.'],
            },
          ],
        },
      ],
      advantages: ['Keeps the protection open that the limitation gave up.'],
      risks: ['Fees for a second application, with the renewal fees that are already due.'],
      drafts: ['Request for correction (Word)', 'Claims of the divisional (Word)', 'Basis table'],
    },
  ],
  extras: [
    {
      id: 'client',
      label: 'Letter to the client that explains the options',
      why: 'The client decides on the second application.',
      suggested: true,
    },
    {
      id: 'countries',
      label: 'List of the decisions after the grant',
      why: 'The request for unitary effect is due one month after the grant is mentioned.',
    },
  ],
  recommendation: {
    package: 'C',
    reason: 'A competitor sells a valve with a polymer coating, and the granted claim does not cover it.',
    unless: 'The client has no interest in other coatings.',
  },
};
