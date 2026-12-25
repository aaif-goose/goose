import type { z } from 'zod';
import type { DefenceOfferSchema } from './packages.js';

/** An invented opposition, for tests. */
export const EXAMPLE_DEFENCE_OFFER: z.input<typeof DefenceOfferSchema> = {
  patent: 'EP 3 456 789 B1, opposition of Muster GmbH of 4 May 2026',
  response_window: '4 months, to 2 October 2026',
  texts_read: 'both',
  parallel_proceedings: 'none named in the opposition or in the matter folder. The court registers were not searched.',
  not_read: ['D4 (only the abstract)'],
  attacks: [
    {
      id: 'G1',
      title: 'Novelty of claim 1 over D1 (Art. 100(a))',
      finding: 'D1 shows a coated sealing face, but no passage says that the coating is ceramic.',
    },
    {
      id: 'G2',
      title: 'Inventive step of claim 1 over D1 with D3 (Art. 100(a))',
      finding: 'D3 names ceramic coatings for valves. It gives wear as the reason, which is also our effect.',
    },
    {
      id: 'G3',
      title: 'Added matter in claim 1 (Art. 100(c))',
      finding: 'Para. [0031] as filed discloses the coating only together with a thickness of 5 to 20 µm.',
    },
  ],
  packages: [
    {
      id: 'A',
      name: 'Defend the patent as granted',
      summary: 'Ask for the opposition to be rejected. No fallback is filed.',
      requests: [{ name: 'Main request', claims: 'Claims 1 to 9', scope: 'as_granted' }],
      protection: 'Everything that was granted.',
      answers: [
        { attack: 'G1', how: 'D1 does not disclose a ceramic coating.', strength: 'strong' },
        { attack: 'G2', how: 'Argues that D3 concerns another type of valve.', strength: 'weak' },
        { attack: 'G3', how: 'Argues that the thickness is only an example.', strength: 'weak' },
      ],
      advantages: ['Gives nothing up.'],
      risks: ['If one attack succeeds, the patent is revoked.'],
      drafts: ['Reply to the opposition (Word)'],
    },
    {
      id: 'B',
      name: 'Defend as granted, with fallbacks',
      summary: 'Ask for the opposition to be rejected, and file two auxiliary requests with the reply.',
      requests: [
        { name: 'Main request', claims: 'Claims 1 to 9', scope: 'as_granted' },
        {
          name: 'Auxiliary request 1',
          claims: 'Claim 1 with the thickness of the coating',
          scope: 'narrower',
          occasioned_by: ['G3'],
        },
        {
          name: 'Auxiliary request 2',
          claims: 'Auxiliary request 1 with the feature that you choose below',
          scope: 'narrower',
          occasioned_by: ['G2', 'G3'],
        },
      ],
      protection: 'Everything that was granted, or at least valves with a coating of 5 to 20 µm.',
      answers: [
        { attack: 'G1', how: 'D1 does not disclose a ceramic coating.', strength: 'strong' },
        { attack: 'G2', how: 'Auxiliary request 2 adds a feature that D1 and D3 do not show.', strength: 'fair' },
        { attack: 'G3', how: 'Auxiliary request 1 adds the thickness.', strength: 'strong' },
      ],
      choices: [
        {
          id: 'feature',
          question: 'Which feature goes into auxiliary request 2?',
          suggested: '1',
          options: [
            {
              id: '1',
              label: 'The bonding layer of claim 4',
              claim_wording: 'wherein a bonding layer lies between the sealing face (12) and the coating',
              effect: 'Not shown in D1 or D3. The client uses it in every product.',
              basis: [{ quote: 'a bonding layer can lie below the coating', place: 'para. [0035] as filed' }],
            },
            {
              id: '2',
              label: 'The pressure range of the description',
              claim_wording: 'for an operating pressure of more than 200 bar',
              effect: 'Leaves the low-pressure valves free.',
              risks: ['The opponent can attack the clarity of wording that comes from the description.'],
            },
          ],
        },
      ],
      advantages: ['The fallbacks are filed in time, so they can also be used in an appeal.'],
      risks: ['The fallbacks show the opponent where we expect trouble.'],
      drafts: ['Reply to the opposition (Word)', 'Auxiliary requests 1 and 2 with tracked changes', 'Basis table'],
    },
    {
      id: 'C',
      name: 'Limit the claims now',
      summary: 'Make the claim with the thickness the main request, and drop the claims as granted.',
      requests: [
        {
          name: 'Main request',
          claims: 'Claim 1 with the thickness of the coating',
          scope: 'narrower',
          occasioned_by: ['G3'],
        },
      ],
      protection: 'Valves with a ceramic coating of 5 to 20 µm.',
      answers: [
        { attack: 'G1', how: 'D1 names neither the ceramic nor the thickness.', strength: 'strong' },
        { attack: 'G2', how: 'D3 gives no thickness, but could make it obvious.', strength: 'fair' },
        { attack: 'G3', how: 'The thickness is now in the claim.', strength: 'strong' },
      ],
      advantages: ['A shorter case with fewer open questions.'],
      risks: ['Thicker coatings are free, and it is hard to go back to the granted claims later.'],
      drafts: ['Reply to the opposition (Word)', 'Amended claims with tracked changes'],
    },
  ],
  extras: [
    {
      id: 'client',
      label: 'Letter to the client that explains the options',
      why: 'The client decides which scope it can give up.',
      suggested: true,
    },
    {
      id: 'evidence',
      label: 'List of tests that would support the wear effect',
      why: 'Evidence is safest when it is filed with the reply.',
    },
  ],
  recommendation: {
    package: 'B',
    reason: 'The added-matter attack is serious, and a fallback that is filed late may not be admitted.',
    unless: 'The client sells no valves with a coating of 5 to 20 µm.',
  },
};
