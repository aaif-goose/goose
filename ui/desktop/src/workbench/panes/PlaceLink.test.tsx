import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { useMemo, useReducer } from 'react';
import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { buildRedlineModel } from '@patbeam/craft';
import {
  locateQuoteInSpans,
  normalizeQuoteText,
  pageTextOfSpans,
} from '../annotations/quoteAnchor';
import type { PDFDocumentProxy } from '../pdf/pdfDocument';
import { PaneContainer, type PaneFileAccess } from './PaneContainer';
import { PlaceLink } from './PlaceLink';
import {
  type PanesState,
  activeTabOf,
  initialPanesState,
  paneActions,
  paneReducer,
} from './paneReducer';
import {
  NO_PLACE_LINK,
  type PlaceLinkAnnotation,
  type PlaceLinkDocument,
  type PlaceLinkTarget,
  describePlaceLink,
  resolvePlaceLink,
  resolvePlaceLinks,
} from './placeLinkResolver';
import { rawTextOfPdfItems, textOfRedline } from './placeLinkText';
import { showQuoteInPaneTab, usePlaceLinkDocuments, visibleParagraphsOf } from './usePlaceLinkDocuments';

// ───── The documents of the tests ─────

function pdf(
  path: string,
  pages: readonly string[],
  place: { page?: number; activeText?: string } = {}
): PlaceLinkDocument {
  return {
    path,
    title: path.slice(path.lastIndexOf('/') + 1),
    kind: 'pdf',
    page: place.page ?? 1,
    ...(place.activeText ? { activeText: place.activeText } : {}),
    pageTexts: new Map(pages.map((text, index) => [index + 1, text])),
  };
}

function sheet(path: string, fullText: string, activeText?: string): PlaceLinkDocument {
  return {
    path,
    title: path.slice(path.lastIndexOf('/') + 1),
    kind: path.endsWith('.docx') ? 'docx' : 'markdown',
    fullText,
    ...(activeText ? { activeText } : {}),
  };
}

/** The communication of the examiner. Page 2 cites D1 and names claim 1. */
const COMMUNICATION_PAGES = [
  'European Patent Office\nCommunication pursuant to Article 94(3) EPC\nThe examination is based on the claims as filed.',
  [
    'Novelty',
    'Feature 1c, a compliant pad on the gripping surface, is known from D1, [0042].',
    'The subject-matter of claim 1 is not new.',
    'The features of claims 2 and 3 are known from D1, [0037].',
  ].join('\n'),
];

/**
 * D1. `[0042]` is on PDF page 4, and page 3 names it in another paragraph. Each page prints its
 * own page number (3, 4, 5) at its top: the printed page 5 is PDF page 4.
 */
const D1_PAGES = [
  'WO 2016/041573 A1\nAbstract\nA gripping device with fingers 4 and an elastomeric layer 6.',
  '3\n[0036] The device has fingers 4.\n[0037] The fingers 4 are driven by an actuator 10.',
  '4\n[0040] The frame 2 holds the actuator 10.\n[0041] As set out in paragraph [0042] below, the layer is soft.',
  '5\n[0042] An elastomeric layer 6 is arranged on the inner face of each finger 4.\n[0043] The layer 6 is compliant.',
  '1/1\nFig. 3\n2\n4\n6\n10',
];
const D1_PATH = 'prior art/D1 WO 2016-041573 A1.pdf';

const DESCRIPTION = [
  'A gripper (10) has two fingers (12) that an actuator (20) moves.',
  'A compliant pad (14) sits on the gripping surface of each finger (12).',
  'The pad 14 is softer than the finger 12.',
].join('\n');

/** The drawings of the application. `14` is in Fig. 2 only. */
const FIGURE_PAGES = ['1/2\nFig. 1\n10\n12\n20', '2/2\nFig. 2\n12\n14\n140'];

const CLAIMS = [
  '1. A gripper (10) comprising two fingers (12) and an actuator (20).',
  '2. The gripper of claim 1, wherein a compliant pad (14) is on each finger (12).',
  '3. The gripper of claim 1 or 2, wherein the pad (14) is an elastomer.',
].join('\n');

describe('a citation goes to the cited passage, and back', () => {
  const d1 = (page: number) => pdf(D1_PATH, D1_PAGES, { page });

  it('goes from "D1, [0042]" to the paragraph on page 4 of D1', () => {
    const link = resolvePlaceLink(
      pdf('Communication.pdf', COMMUNICATION_PAGES, { page: 2 }),
      d1(1)
    );
    // Calibration: a resolver that takes the first "[0042]" in D1 goes to page 3, where
    // another paragraph only names it. That resolver fails here.
    expect(link).toMatchObject({ kind: 'citation', path: D1_PATH, page: 4, label: '[0042]' });
    expect(link?.quote).toMatch(/^\[0042\] An elastomeric layer 6/);
    expect(describePlaceLink(link, 'D1 WO 2016-041573 A1.pdf')).toBe(
      'Go to [0042] in D1 WO 2016-041573 A1.pdf (p. 4)'
    );
  });

  it('goes back from page 4 of D1 to the sentence that cites it', () => {
    const communication = pdf('Communication.pdf', COMMUNICATION_PAGES, { page: 1 });
    expect(resolvePlaceLink(d1(4), communication)).toMatchObject({
      kind: 'citation',
      path: 'Communication.pdf',
      page: 2,
      quote: 'D1, [0042]',
    });
    // Page 2 of D1 has [0037], which the communication cites in another sentence.
    expect(resolvePlaceLink(d1(2), communication)).toMatchObject({ page: 2, quote: 'D1, [0037]' });
    // Calibration: page 1 of D1 has no cited passage. A resolver that gives the first citation
    // of the communication for each page of D1 fails here.
    expect(resolvePlaceLink(d1(1), communication)).toBeNull();
  });

  it('takes the selection as the place in front', () => {
    const selected = pdf('Communication.pdf', COMMUNICATION_PAGES, {
      page: 2,
      activeText: 'are known from D1, [0037]',
    });
    expect(resolvePlaceLink(selected, d1(1))).toMatchObject({ page: 2, label: '[0037]' });
  });

  it('resolves each form of a citation to the place that the text of the document has', () => {
    const cites = (text: string, target: PlaceLinkDocument) =>
      resolvePlaceLink(sheet('notes.md', text), target);

    // A printed page number, not the number of the PDF page: printed page 5 is PDF page 4.
    expect(cites('See D1, p. 5, l. 12–15.', d1(1))).toMatchObject({
      page: 4,
      label: 'p. 5, l. 12–15',
    });
    expect(cites('See D1, Fig. 3.', d1(1))).toMatchObject({ kind: 'figure', page: 5 });

    // A US patent prints its column numbers at the top of each page.
    const us = pdf('D2 US 7 000 000.pdf', [
      '1\n2\nBACKGROUND',
      '3\n4\nThe valve opens.',
      '5\n6\nThe valve shuts.',
    ]);
    expect(cites('See D2, col. 4, l. 18–25.', us)).toMatchObject({
      page: 2,
      label: 'col. 4, l. 18–25',
    });
  });

  it('gives no link when the document or the place is not the cited one', () => {
    const communication = pdf('Communication.pdf', COMMUNICATION_PAGES, { page: 2 });
    // The file is D2: a citation of D1 is not for it, also when it has a paragraph [0042].
    expect(resolvePlaceLink(communication, pdf('D2 EP 1 000 000.pdf', D1_PAGES))).toBeNull();
    // D1, with no paragraph numbers in its text.
    expect(resolvePlaceLink(communication, pdf(D1_PATH, ['A device.', 'More text.']))).toBeNull();
    // No page prints "5" alone at its edge, and two pages print "7": the page is not known.
    const notes = sheet('notes.md', 'See D1, p. 5, l. 1–3 and D1, p. 7, l. 1–3.');
    expect(resolvePlaceLink(notes, pdf(D1_PATH, ['7\nText.', '7\nText.', 'Text.']))).toBeNull();
  });
});

describe('a reference numeral goes to the numeral in a figure, and back', () => {
  const figures = (page: number, activeText?: string) =>
    pdf('Figures.pdf', FIGURE_PAGES, { page, activeText });

  it('goes from "pad (14)" in the description to numeral 14 on the page of Fig. 2', () => {
    const link = resolvePlaceLink(sheet('Description.docx', DESCRIPTION, 'pad (14)'), figures(1));
    // Calibration: a resolver that goes to the first drawing page, or that finds "14" inside
    // "140", fails here.
    expect(link).toMatchObject({ kind: 'numeral', page: 2, quote: '14' });
    expect(describePlaceLink(link, 'Figures.pdf')).toBe(
      'Go to numeral 14 of Fig. 2 in Figures.pdf (p. 2)'
    );
  });

  it('goes back from numeral 14 in the figure to the part in the description', () => {
    const description = sheet('Description.docx', DESCRIPTION);
    expect(resolvePlaceLink(figures(2, '14'), description)).toMatchObject({
      kind: 'numeral',
      quote: 'compliant pad (14)',
    });
    // With no selection, the first numeral of the page that the description names.
    expect(resolvePlaceLink(figures(2), description)).toMatchObject({ quote: 'two fingers (12)' });
  });

  it('gives the place exactly: the text layer finds one "14" and not the "14" in "140"', () => {
    const page = '1/1\nFig. 2\n12\n140\n14';
    const link = resolvePlaceLink(
      sheet('Description.docx', DESCRIPTION, 'pad (14)'),
      pdf('Figures.pdf', [page])
    );
    // The text layer of the same page: one span for each line.
    const spans = page.split('\n').map((text) => ({ text, eol: true }));
    const locate = (context: { prefix?: string; suffix?: string }) =>
      locateQuoteInSpans(spans, { quote: link?.quote ?? '', ...context });

    expect(locate({ prefix: link?.prefix, suffix: link?.suffix })).toMatchObject({
      found: true,
      segments: [{ span: 4, start: 0, end: 2 }],
    });
    // Calibration: with no context, "14" is on this page two times and the pane cannot choose.
    expect(locate({})).toMatchObject({ found: false, reason: 'ambiguous' });
  });

  it('says when the text gives one numeral to two parts', () => {
    const text = 'The pad (14) is soft. The cushion (14) is hard.';
    const link = resolvePlaceLink(sheet('Description.docx', text), figures(1));
    expect(link?.note).toBe('Numeral 14 has more than one term here: pad, cushion');
    // "compliant pad" and "pad" are one part: no note.
    expect(
      resolvePlaceLink(sheet('Description.docx', DESCRIPTION, 'pad (14)'), figures(1))?.note
    ).toBe(undefined);
  });
});

describe('the resolver never guesses', () => {
  const description = sheet('Description.docx', DESCRIPTION, 'pad (14)');

  it('gives no link to a figure whose numerals are only pixels', () => {
    // A scanned drawing: the page is there, and its text layer is empty.
    const scanned = pdf('Figures.pdf', ['', ''], { page: 2 });
    // Calibration: a resolver that falls back to page 1, or to the page in front, fails here.
    expect(resolvePlaceLinks(description, scanned)).toEqual({
      leftToRight: null,
      rightToLeft: null,
    });
  });

  it('does not take a figure label or a sheet counter for a numeral', () => {
    // "14" is on this page only as "Fig. 14", "1/14" and inside "140".
    const drawings = pdf('Figures.pdf', ['1/14\nFig. 14\n10\n140']);
    expect(resolvePlaceLink(description, drawings)).toBeNull();
  });

  it('does not take a number in a sentence for a numeral', () => {
    // A page of text, not a drawing: "14" is a number of days here.
    // Calibration: a resolver that looks for the numeral on each page fails here.
    const report = pdf('Test report.pdf', ['Fig. 2 shows the result.\nThe test ran for 14 days.']);
    expect(resolvePlaceLinks(description, report)).toEqual({
      leftToRight: null,
      rightToLeft: null,
    });
  });

  it('gives no link between the application and a prior art document with no citation', () => {
    const application = pdf('Application.pdf', [DESCRIPTION, CLAIMS], { page: 1 });
    // The names of the files say that the two are different documents.
    const d1 = pdf(D1_PATH, [...D1_PAGES, '1/1\nFig. 4\n10\n12\n14\n20']);
    expect(resolvePlaceLinks(application, d1)).toEqual({ leftToRight: null, rightToLeft: null });

    // A file with no reference in its name, where 14 and 12 are other parts: the numerals of
    // the two texts do not agree, so they are not one part.
    // Calibration: a resolver that links each numeral that the two texts share fails here.
    const other = pdf('WO 2016-041573 A1.pdf', [
      'A frame 12 holds a spring 14 and a lever 10 with a stop 20.',
      '1/1\nFig. 1\n10\n12\n14\n20',
    ]);
    expect(resolvePlaceLinks(application, other)).toEqual({ leftToRight: null, rightToLeft: null });
    expect(resolvePlaceLinks(other, application)).toEqual({ leftToRight: null, rightToLeft: null });
  });

  it('gives no link while the text of a document is not read', () => {
    const unread: PlaceLinkDocument = {
      path: 'Figures.pdf',
      title: 'Figures.pdf',
      kind: 'pdf',
      page: 1,
    };
    expect(resolvePlaceLinks(description, unread)).toEqual({
      leftToRight: null,
      rightToLeft: null,
    });
  });
});

describe('an annotation with two anchors links two documents', () => {
  const application = (page: number) => pdf('Application.pdf', [DESCRIPTION, CLAIMS], { page });
  const d1 = (page: number) => pdf(D1_PATH, D1_PAGES, { page });
  const mapped: PlaceLinkAnnotation = {
    id: 'a_01',
    document: 'Application.pdf',
    anchor: { page: 2, quote: 'a compliant pad (14) is on each finger (12)' },
    thread: [
      {
        body: 'Feature 1c: see [D1, [0042]](patbeam://open?doc=prior%20art%2FD1%20WO%202016-041573%20A1.pdf&page=4&quote=An%20elastomeric%20layer%206)',
      },
    ],
  };

  it('goes from the annotation to the place that its thread links, and back', () => {
    expect(resolvePlaceLink(application(2), d1(1), [mapped])).toMatchObject({
      kind: 'annotation',
      path: D1_PATH,
      page: 4,
      quote: 'An elastomeric layer 6',
    });
    expect(resolvePlaceLink(d1(4), application(1), [mapped])).toMatchObject({
      kind: 'annotation',
      path: 'Application.pdf',
      page: 2,
      annotationId: 'a_01',
    });
  });

  it('links only at the place of the annotation, and only with the annotation', () => {
    expect(resolvePlaceLink(application(1), d1(1), [mapped])).toBeNull();
    expect(resolvePlaceLink(d1(3), application(1), [mapped])).toBeNull();
    // Calibration: the same two documents with no annotation have no link.
    expect(resolvePlaceLink(application(2), d1(1))).toBeNull();
  });
});

describe('a sentence that names a claim goes to the claim, and back', () => {
  const communication = (activeText?: string) =>
    pdf('Communication.pdf', COMMUNICATION_PAGES, { page: 2, activeText });

  it('goes from "the subject-matter of claim 1" to claim 1 of the claims', () => {
    const link = resolvePlaceLink(
      communication('The subject-matter of claim 1 is not new.'),
      sheet('Claims.docx', CLAIMS)
    );
    expect(link).toMatchObject({ kind: 'claim', label: 'claim 1' });
    expect(link?.quote).toMatch(/^A gripper \(10\) comprising two fingers/);
  });

  it('reads "claims 2 and 3" as claim 2 and claim 3', () => {
    const named = communication('The features of claims 2 and 3 are known');
    expect(resolvePlaceLink(named, sheet('Claims.docx', CLAIMS))).toMatchObject({
      label: 'claim 2',
    });
    // Calibration: a reader that takes "claims 2 and 3" as claim 2 only finds no way back
    // from claim 3.
    const claim3 = sheet('Claims.docx', CLAIMS, 'The gripper of claim 1 or 2, wherein the pad');
    const back = resolvePlaceLink(claim3, pdf('Communication.pdf', COMMUNICATION_PAGES));
    expect(back).toMatchObject({ kind: 'claim', page: 2, label: 'the text on claim 3' });
    expect(back?.quote).toMatch(/^The features of claims 2 and 3/);
  });

  it('gives no link for a claim that the claims do not have', () => {
    const text = 'The subject-matter of claim 7 is not new.';
    expect(resolvePlaceLink(sheet('notes.md', text), sheet('Claims.docx', CLAIMS))).toBeNull();
  });
});

describe('a claim number, selected alone, goes to that claim', () => {
  it.each(['claim 1', 'Claim 1', 'of claim 1'])('goes from "%s" to claim 1', (selected) => {
    // Calibration: claim 2 also holds "claim 1". A resolver that takes a claim with this text
    // as the place in front goes to claim 3, which names claim 2.
    expect(
      resolvePlaceLink(sheet('Claims.docx', CLAIMS, selected), sheet('Filed.docx', CLAIMS))
    ).toMatchObject({ kind: 'claim', label: 'claim 1' });
  });

  it('reads German and French', () => {
    const german = '1. Greifer mit zwei Fingern.\n2. Greifer nach Anspruch 1, wobei er weich ist.';
    const french = '1. Pince à deux doigts.\n2. Pince selon la revendication 1, qui est souple.';
    for (const [claims, selected] of [
      [german, 'Anspruch 1'],
      [french, 'revendication 1'],
      [french, 'la revendication 1'],
    ]) {
      expect(
        resolvePlaceLink(sheet('Claims.docx', claims, selected), sheet('Filed.docx', claims))
      ).toMatchObject({ kind: 'claim', label: 'claim 1' });
    }
  });
});

describe('the same words in the two documents', () => {
  const FILED = [
    'Abstract\nA gripper (10) with two fingers (12).',
    '[0001] A gripper is known.\n[0002] The pad 14 is made from an elas-\ntomer with small ribs, and it is soft.',
    'Claims\n1. A gripper (10) comprising two fingers (12).\n2. The gripper of claim 1, wherein the pad (14) has small ribs.',
  ];
  const filed = pdf('Filed.pdf', FILED);
  const amended = (activeText: string) => sheet('Claims, amended.docx', CLAIMS, activeText);

  it('goes to a feature with no reference sign, over a line end', () => {
    expect(resolvePlaceLink(amended('small ribs'), filed)).toMatchObject({
      kind: 'words',
      page: 2,
      quote: 'small ribs',
      label: 'the same words',
      note: 'The first of 2 places',
    });
    expect(
      resolvePlaceLink(amended('a pad (14) is made from the elastomer with small ribs'), filed)
    ).toMatchObject({ kind: 'words', page: 2 });
  });

  it('prefers the words of a sentence to the first reference sign in it', () => {
    // Calibration: the numeral alone goes to page 1.
    expect(resolvePlaceLink(amended('fingers (12)'), filed)).toMatchObject({
      kind: 'numeral',
      page: 1,
    });
    expect(
      resolvePlaceLink(amended('A gripper (10) comprising two fingers (12)'), filed)
    ).toMatchObject({ kind: 'words', page: 3 });
  });

  it('names the part that is the same when the full text is not there', () => {
    const link = resolvePlaceLink(
      amended('wherein a steel pad is made from an elastomer with small ribs at each end'),
      filed
    );
    expect(link).toMatchObject({
      kind: 'words',
      page: 2,
      label: 'the same words “pad is made from an elastomer with small ribs”',
    });
  });

  it('gives no link for different words, or for a prior art document', () => {
    expect(resolvePlaceLink(amended('large ribs'), filed)).toBeNull();
    expect(resolvePlaceLink(amended('rib'), filed)).toBeNull();
    expect(resolvePlaceLink(amended('small ribs'), pdf(D1_PATH, FILED))).toBeNull();
  });

  it('works from the PDF to the Word file', () => {
    const link = resolvePlaceLink(
      pdf('Filed.pdf', FILED, { page: 3, activeText: 'pad (14) is an elastomer' }),
      sheet('Claims.docx', CLAIMS)
    );
    expect(link).toMatchObject({ kind: 'words', quote: 'pad (14) is an elastomer' });
    expect(link?.page).toBeUndefined();
  });

  it('takes the paragraph on the screen when nothing is selected', () => {
    const word = (visibleParagraphs?: string[]) => ({
      ...sheet('Claims.docx', CLAIMS),
      ...(visibleParagraphs ? { visibleParagraphs } : {}),
    });
    const second = '2. The gripper of claim 1, wherein the pad (14) has small ribs.';
    expect(resolvePlaceLink(word([second]), filed)).toMatchObject({ kind: 'words', page: 3 });
    // Calibration: the full document gives the first numeral, on page 1.
    expect(resolvePlaceLink(word(), filed)).toMatchObject({ kind: 'numeral', page: 1 });
    // A paragraph with no link: the next ones on the screen are in front too, as on a PDF page.
    expect(resolvePlaceLink(word(['Heading', second]), filed)).not.toBeNull();
    expect(resolvePlaceLink(word(['Heading']), filed)).toBeNull();
    // The selection comes first.
    expect(
      resolvePlaceLink({ ...word([second]), activeText: 'fingers (12)' }, filed)
    ).toMatchObject({ kind: 'numeral' });
  });
});

describe('the paragraphs on the screen', () => {
  const tab = (tops: readonly number[]) => {
    const { container } = render(
      <div data-pane-tab="t1">
        <div role="region">
          <p>1. First claim.</p>
          <p>
            <del>2</del>
            <ins>3</ins>. Second <del>old</del> claim.
            <span className="select-none">
              Mara <button>Accept</button>
            </span>
          </p>
          <p>4. Third claim.</p>
        </div>
      </div>
    );
    const rect = (top: number, height: number) =>
      ({ top, height, bottom: top + height }) as ReturnType<Element['getBoundingClientRect']>;
    container.querySelector<HTMLElement>('[role="region"]')!.getBoundingClientRect = () =>
      rect(100, 400);
    container.querySelectorAll('p').forEach((block, index) => {
      block.getBoundingClientRect = () => rect(tops[index], 300);
    });
    return visibleParagraphsOf('t1').map(normalizeQuoteText);
  };

  it('starts with the first paragraph that starts in the upper half, without deleted words', () => {
    expect(tab([-150, 150, 450])).toEqual(['3. Second claim.', '4. Third claim.']);
  });

  it('takes the paragraph that fills the screen when the next one starts lower', () => {
    expect(tab([50, 350, 650])).toEqual(['1. First claim.', '3. Second claim.']);
  });

  it('is empty for a tab that shows no text', () => {
    expect(visibleParagraphsOf('none')).toEqual([]);
  });
});

describe('the text of a Word file', () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const fixture = path.resolve(here, '../../../../../packages/patbeam-craft/fixtures/claims.docx');
  /** Real claims. Word numbers them: the numbers are not in the text of the paragraphs. */
  const claims = sheet(
    'drafts/Claims.docx',
    textOfRedline(buildRedlineModel(new Uint8Array(fs.readFileSync(fixture))))
  );

  it('keeps the numbers that Word gives to the claims, in English and in German', () => {
    const english = resolvePlaceLink(
      sheet('notes.md', 'The subject-matter of claim 4 is not new.'),
      claims
    );
    // Calibration: a text with no list numbers has no claims, and this link is null.
    expect(english).toMatchObject({ kind: 'claim', label: 'claim 4' });
    expect(english?.quote).toMatch(/^The sensor assembly \(10\) according to claim 1 or 2/);

    const german = resolvePlaceLink(
      sheet('notes.md', 'Der Gegenstand des Anspruchs 3 ist nicht neu.'),
      claims
    );
    expect(german?.quote).toMatch(/^Sensoranordnung \(10\) nach Anspruch 1/);
  });
});

describe('the text of a PDF page', () => {
  it('is the text of the text layer, so the pane finds each quote of a link', () => {
    // A deterministic stream of text items: words, spaces, soft hyphens, empty items, line ends.
    let seed = 7;
    const next = (limit: number) => {
      seed = (seed * 1103515245 + 12345) % 2147483648;
      return seed % limit;
    };
    const pieces = ['pad', ' ', '(14)', 'hous­ing', '', '  ', 'Fig. 2', '14', '\t', 'finger (12)'];
    for (let round = 0; round < 200; round += 1) {
      const items = Array.from({ length: 1 + next(12) }, () => ({
        str: pieces[next(pieces.length)],
        hasEOL: next(4) === 0,
      }));
      // The text layer has one span for each item with text, and a line end after an item.
      const spans: Array<{ text: string; eol?: boolean }> = [];
      for (const item of items) {
        if (item.str.length > 0) spans.push({ text: item.str });
        if (item.hasEOL && spans.length > 0) spans[spans.length - 1].eol = true;
      }
      // Calibration: a text that joins the items with no space fails here.
      expect(normalizeQuoteText(rawTextOfPdfItems(items))).toBe(pageTextOfSpans(spans));
    }
  });
});

// ───── The arrows on the divider ─────

const NO_FILE = async (): Promise<never> => {
  throw new Error('This tab does not read this');
};
// A PDF tab with no source shows "This PDF cannot show here": the test needs no pdf.js.
const FILES: PaneFileAccess = { loadDocxHtml: NO_FILE, loadText: NO_FILE, loadImageSrc: NO_FILE };

const START = [
  paneActions.openTab({ kind: 'pdf', title: 'Communication.pdf', path: 'Communication.pdf' }),
  paneActions.openBeside({ kind: 'pdf', title: 'D1 WO 2016-041573 A1.pdf', path: D1_PATH }),
  paneActions.setSplit(0.3),
].reduce(paneReducer, initialPanesState);

interface DividerProps {
  left: PlaceLinkDocument;
  right: PlaceLinkDocument;
  onShowPlace?: (tabId: string, link: PlaceLinkTarget) => void;
  onState: (state: PanesState) => void;
}

function Divider({ left, right, onShowPlace, onState }: DividerProps) {
  const [state, dispatch] = useReducer(paneReducer, START);
  onState(state);
  const leftTabId = state.panes[0].activeTabId;
  const rightTabId = state.panes[1].activeTabId;
  const leftSide = useMemo(() => ({ tabId: leftTabId, document: left }), [leftTabId, left]);
  const rightSide = useMemo(() => ({ tabId: rightTabId, document: right }), [rightTabId, right]);
  return (
    <PaneContainer
      state={state}
      dispatch={dispatch}
      files={FILES}
      dividerSlot={
        <PlaceLink
          left={leftSide}
          right={rightSide}
          dispatch={dispatch}
          onShowPlace={onShowPlace}
        />
      }
    />
  );
}

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

describe('the two arrows on the divider', () => {
  const communication = pdf('Communication.pdf', COMMUNICATION_PAGES, { page: 2 });
  const d1 = pdf(D1_PATH, D1_PAGES, { page: 4 });

  function renderDivider(left: PlaceLinkDocument, right: PlaceLinkDocument) {
    let state = START;
    const onShowPlace = vi.fn();
    render(
      <Divider
        left={left}
        right={right}
        onShowPlace={onShowPlace}
        onState={(next) => (state = next)}
      />
    );
    return { state: () => state, onShowPlace };
  }

  it('goes to the cited page in the other pane, in the two directions', () => {
    const { state, onShowPlace } = renderDivider(communication, d1);
    const [leftPane, rightPane] = START.panes;

    fireEvent.click(
      screen.getByRole('button', { name: 'Go to [0042] in D1 WO 2016-041573 A1.pdf (p. 4)' })
    );
    expect(state().jump).toMatchObject({ tabId: rightPane.activeTabId, page: 4 });
    expect(onShowPlace).toHaveBeenLastCalledWith(
      rightPane.activeTabId,
      expect.objectContaining({ page: 4, quote: expect.stringMatching(/^\[0042\]/) })
    );

    fireEvent.click(
      screen.getByRole('button', { name: 'Go to “D1, [0042]” in Communication.pdf (p. 2)' })
    );
    expect(state().jump).toMatchObject({ tabId: leftPane.activeTabId, page: 2 });
    expect(onShowPlace).toHaveBeenLastCalledWith(
      leftPane.activeTabId,
      expect.objectContaining({ page: 2, quote: 'D1, [0042]' })
    );
  });

  it('does not move the divider: a press, a double click and Enter stay on the arrow', () => {
    const { state } = renderDivider(communication, d1);
    const arrow = screen.getByRole('button', { name: /^Go to \[0042\]/ });

    // Calibration: an arrow that lets its events go up to the divider starts a drag on the
    // press, and puts the panes back to equal widths on the double click and on Enter.
    fireEvent.pointerDown(arrow, { button: 0 });
    fireEvent.pointerUp(arrow);
    fireEvent.doubleClick(arrow);
    fireEvent.keyDown(arrow, { key: 'Enter' });
    fireEvent.keyDown(arrow, { key: 'ArrowLeft' });
    expect(state().split).toBe(0.3);

    // The divider itself still takes its keys.
    fireEvent.keyDown(screen.getByRole('separator'), { key: 'Enter' });
    expect(state().split).toBe(0.5);
  });

  it('says "No linked place here" and moves no pane when the texts state no place', () => {
    const unrelated = pdf('WO 2016-041573 A1.pdf', ['A frame 12 holds a spring 14.'], { page: 1 });
    const { state, onShowPlace } = renderDivider(sheet('Description.docx', DESCRIPTION), unrelated);
    const toTheRight = screen.getByRole('button', { name: `${NO_PLACE_LINK} (to the right)` });
    expect(
      screen.getByRole('button', { name: `${NO_PLACE_LINK} (to the left)` })
    ).toBeInTheDocument();
    expect(screen.queryByRole('status')).toBeNull();

    fireEvent.click(toTheRight);

    expect(screen.getByRole('status')).toHaveTextContent(NO_PLACE_LINK);
    // Calibration: an arrow that goes to page 1 when it finds nothing fails here.
    expect(state().jump).toBeNull();
    expect(state()).toBe(START);
    expect(onShowPlace).not.toHaveBeenCalled();
  });
});

describe('the place of a quote in a sheet', () => {
  it('finds a quote in a paragraph with deleted words', () => {
    const scrolled = vi.fn();
    render(
      <div data-pane-tab="t9">
        <p>
          <del>2</del>3. The <del>old </del>gripper of claim 1.
        </p>
      </div>
    );
    document.querySelector<HTMLElement>('[data-pane-tab="t9"] p')!.scrollIntoView = scrolled;
    expect(showQuoteInPaneTab('t9', 'The gripper of claim 1')).toBe(true);
    expect(scrolled).toHaveBeenCalledTimes(1);
  });

  it('brings the paragraph with the quote into view, and does not move for another quote', () => {
    // jsdom has no layout, so it has no `scrollIntoView`.
    const scrolled: Element[] = [];
    Element.prototype.scrollIntoView = function (this: Element) {
      scrolled.push(this);
    };
    render(
      <div data-pane-tab="tab-7">
        <p>1. A gripper (10) comprising two fingers (12).</p>
        <p>2. The gripper of claim 1, wherein a compliant pad (14) is on each finger.</p>
      </div>
    );

    expect(showQuoteInPaneTab('tab-7', 'The gripper of claim 1, wherein')).toBe(true);
    expect(scrolled).toEqual([screen.getByText(/^2\. The gripper/)]);

    // "gripper" is in both paragraphs: the text around them chooses.
    expect(showQuoteInPaneTab('tab-7', 'gripper', 'The gripper of claim')).toBe(true);
    expect(showQuoteInPaneTab('tab-7', 'gripper', 'no such text')).toBe(true);
    expect(scrolled.splice(1)).toEqual([
      screen.getByText(/^2\. The gripper/),
      screen.getByText(/^1\. A gripper/),
    ]);

    expect(showQuoteInPaneTab('tab-7', 'A valve seat that is not in this document')).toBe(false);
    expect(showQuoteInPaneTab('tab-8', 'A gripper (10)')).toBe(false);
    expect(scrolled).toHaveLength(1);
    delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  });
});

// ───── The text that the shell gives to the arrows ─────

describe('the documents of the two tabs in front', () => {
  /** What the hook reads of a pdf.js document. */
  function fakePdf(pages: readonly string[]) {
    const getTextContent = vi.fn(async (pageIndex: number) => ({
      items: pages[pageIndex].split('\n').map((str) => ({ str, hasEOL: true })),
    }));
    const pdfDoc = {
      numPages: pages.length,
      getPage: async (pageNumber: number) => ({
        getTextContent: () => getTextContent(pageNumber - 1),
      }),
    } as unknown as PDFDocumentProxy;
    return { pdfDoc, getTextContent };
  }

  it('reads the pages of a PDF one time, and follows the page in front without a new read', async () => {
    const files: PaneFileAccess = {
      loadDocxHtml: NO_FILE,
      loadText: vi.fn(async () => DESCRIPTION),
      loadImageSrc: NO_FILE,
    };
    const start = [
      paneActions.openTab({ kind: 'markdown', title: 'Description.md', path: 'Description.md' }),
      paneActions.openBeside({ kind: 'pdf', title: 'Figures.pdf', path: 'Figures.pdf' }),
    ].reduce(paneReducer, initialPanesState);
    const { pdfDoc, getTextContent } = fakePdf(FIGURE_PAGES);

    const { result, rerender } = renderHook(
      ({ state }) => usePlaceLinkDocuments({ state, files }),
      { initialProps: { state: start } }
    );
    const figuresTab = activeTabOf(start.panes[1]);
    act(() => result.current.onPdfDocumentReady(figuresTab, pdfDoc));

    await waitFor(() => expect(result.current.right?.document.pageTexts?.size).toBe(2));
    await waitFor(() => expect(result.current.left?.document.fullText).toBe(DESCRIPTION));
    expect(result.current.right?.document.page).toBe(1);
    const { left, right } = result.current;
    const links = () =>
      resolvePlaceLinks(
        result.current.left?.document ?? null,
        result.current.right?.document ?? null
      );
    expect(links().leftToRight).toMatchObject({ kind: 'numeral', page: 1, quote: '10' });

    // A change of the state that is not a place (the width of the panes) gives the same
    // documents, so the arrows do not find their links again.
    rerender({ state: paneReducer(start, paneActions.setSplit(0.4)) });
    expect(result.current.left).toBe(left);
    expect(result.current.right).toBe(right);

    // The scroll of the PDF pane stopped on page 2.
    rerender({ state: paneReducer(start, paneActions.updateTab(figuresTab.id, { page: 2 })) });
    expect(result.current.right?.document.page).toBe(2);
    expect(links().rightToLeft).toMatchObject({ kind: 'numeral', quote: 'two fingers (12)' });
    // Calibration: a hook that reads the text again for each page in front fails here.
    expect(getTextContent).toHaveBeenCalledTimes(2);
    expect(files.loadText).toHaveBeenCalledTimes(1);
  });

  it('reads each of two PDFs one time, and the arrows find the cited page', async () => {
    const files: PaneFileAccess = {
      loadDocxHtml: NO_FILE,
      loadText: NO_FILE,
      loadImageSrc: NO_FILE,
    };
    const start = [
      paneActions.openTab({
        kind: 'pdf',
        title: 'Communication.pdf',
        path: 'Communication.pdf',
        page: 2,
      }),
      paneActions.openBeside({ kind: 'pdf', title: 'D1 WO 2016-041573 A1.pdf', path: D1_PATH }),
    ].reduce(paneReducer, initialPanesState);
    const communication = fakePdf(COMMUNICATION_PAGES);
    const d1 = fakePdf(D1_PAGES);
    const { result } = renderHook(() => usePlaceLinkDocuments({ state: start, files }));

    // The two panes open their files at different times.
    act(() => result.current.onPdfDocumentReady(activeTabOf(start.panes[0]), communication.pdfDoc));
    await waitFor(() => expect(result.current.left?.document.pageTexts?.size).toBe(2));
    act(() => result.current.onPdfDocumentReady(activeTabOf(start.panes[1]), d1.pdfDoc));
    await waitFor(() => expect(result.current.right?.document.pageTexts?.size).toBe(5));

    expect(
      resolvePlaceLinks(
        result.current.left?.document ?? null,
        result.current.right?.document ?? null
      ).leftToRight
    ).toMatchObject({ kind: 'citation', page: 4, label: '[0042]' });
    // Calibration: a hook that reads the first PDF again when the second PDF opens fails here.
    expect(communication.getTextContent).toHaveBeenCalledTimes(2);
    expect(d1.getTextContent).toHaveBeenCalledTimes(5);
  });

  it('gives no document while one pane shows', () => {
    const one = paneReducer(
      initialPanesState,
      paneActions.openTab({ kind: 'markdown', title: 'Description.md', path: 'Description.md' })
    );
    const files: PaneFileAccess = {
      loadDocxHtml: NO_FILE,
      loadText: vi.fn(NO_FILE),
      loadImageSrc: NO_FILE,
    };
    const { result } = renderHook(() => usePlaceLinkDocuments({ state: one, files }));
    expect(result.current.left).toBeNull();
    expect(result.current.right).toBeNull();
    expect(files.loadText).not.toHaveBeenCalled();
  });
});
