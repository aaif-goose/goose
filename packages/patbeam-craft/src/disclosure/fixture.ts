import type { z } from 'zod';
import type { FilingOfferSchema } from './plans.js';

/** An invented invention disclosure, for tests. */
export const EXAMPLE_FILING_OFFER: z.input<typeof FilingOfferSchema> = {
  invention: 'Self-locking valve seal, disclosure of 3 March 2026',
  publication: {
    status: 'published',
    detail: 'The inventors showed a prototype at a trade fair on 9 February 2026.',
  },
  not_read: ['Test report (named in the disclosure, not in the folder)'],
  questions: [
    {
      id: 'Q1',
      title: 'What does the trade fair leave open?',
      finding: 'The prototype was open to visitors. Nobody signed a confidentiality agreement.',
    },
    {
      id: 'Q2',
      title: 'How far away is the closest prior art?',
      finding: 'The best hit shows a locking seal without the spring ring. Only one office was searched.',
    },
    {
      id: 'Q3',
      title: 'Can the client see a copy in a competing product?',
      finding: 'Yes. The ring is visible when the valve is opened.',
    },
  ],
  plans: [
    {
      id: 'A',
      name: 'German utility model and US application now',
      summary: 'File both before the grace periods end. No European patent for what was shown.',
      protection: 'Germany for up to 10 years, and the US if the application is granted.',
      answers: [
        { question: 'Q1', how: 'Both laws disregard the own disclosure for a time.', strength: 'strong' },
        { question: 'Q2', how: 'The claim names the spring ring.', strength: 'fair' },
        { question: 'Q3', how: 'The claim covers the visible ring.', strength: 'strong' },
      ],
      choices: [
        {
          id: 'scope',
          question: 'How broad should claim 1 start?',
          suggested: '2',
          options: [
            {
              id: '1',
              label: 'Broad: any elastic locking element',
              claim_wording: 'an elastic element that locks the seal (10) in the closed position',
              effect: 'Covers other locking parts too, but it is close to the best hit.',
              risks: ['The disclosure describes only a ring.'],
            },
            {
              id: '2',
              label: 'Middle: a spring ring in a groove',
              claim_wording: 'a spring ring (12) that sits in a groove (14) of the seal (10)',
              effect: 'Clear distance from the best hit. A locking part without a groove is free.',
              basis: [{ quote: 'the spring ring sits in a groove of the seal', place: 'section 3' }],
            },
            {
              id: '3',
              label: 'Narrow: a slotted steel spring ring',
              claim_wording: 'a slotted spring ring (12) of steel in a groove (14) of the seal (10)',
              effect: 'The safest wording, but a plastic ring is free.',
              basis: [{ quote: 'a slotted ring of spring steel', place: 'section 4' }],
            },
          ],
        },
      ],
      advantages: ['Saves protection in two markets after the trade fair.'],
      risks: ['The utility model is registered without a check of novelty.'],
      drafts: ['Claims for Germany and the US (Word)', 'Questions for the inventors'],
    },
    {
      id: 'B',
      name: 'Search first, then decide',
      summary: 'Two more offices and the literature are searched before anything is drafted.',
      protection: 'None until an application is filed.',
      answers: [
        { question: 'Q1', how: 'The grace periods keep running during the search.', strength: 'weak' },
        { question: 'Q2', how: 'Closes the gap in the search.', strength: 'strong' },
        { question: 'Q3', how: 'Changes nothing.', strength: 'fair' },
      ],
      advantages: ['The client spends nothing on a claim that is already known.'],
      risks: ['A competitor can file or publish in the meantime.'],
      drafts: ['Search report with a feature table'],
    },
  ],
  extras: [
    {
      id: 'inventors',
      label: 'Questions for the inventors',
      why: 'Who saw the prototype, and what could they see?',
      suggested: true,
    },
  ],
  recommendation: {
    plan: 'A',
    reason: 'The trade fair started the grace periods, and the ring is easy to see in a copy.',
    unless: 'The visitors of the trade fair could not see the ring.',
  },
};
