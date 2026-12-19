import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';
import {
  type AnnotationAction,
  annotationsReducer,
  createAnnotation,
  parseAnnotationRecord,
  serializeAnnotation,
  toAnnotationFile,
} from './annotationOps';
import type { AnnotationRecord } from './annotationTypes';
import { formatAskAgentPrompt, parseAnnotationPointer } from './askAgentFormat';
import {
  type PageTextSpan,
  type TextSegment,
  anchorFromSegments,
  anchorFromSelection,
  canvasRegionOfRect,
  cropCanvasRegionToPng,
  locateQuoteInSpans,
  matchQuoteInSpans,
  pageTextOfSpans,
  quadsFromSegments,
  readTextLayer,
} from './quoteAnchor';

// ───── A page as pdf.js gives it: one or more text items for each line ─────

/** A description page of a D1. The phrase "pressure sensor 8" is on it three times. */
const D1_PAGE: string[][] = [
  ['[0041]', 'The gripping device 1 comprises a base 2 and two gripping fingers 3.'],
  ['Each gripping finger 3 carries an elastomeric layer 6 on its inner face.'],
  ['[0042]', 'A plurality of pressure sensors 8 is embedded in the elastomeric'],
  ['layer 6, one in each cavity 7. Each', 'pressure sensor 8', 'is a piezoresistive'],
  ['element whose resistance changes with the normal force on the layer.'],
  ['[0043]', 'The controller 12 reads the signal of each pressure sensor 8 and'],
  ['compares it with a threshold value. When the signal of a pressure sensor 8'],
  ['exceeds the threshold value, the controller 12 stops the gripping fingers 3.'],
  ['[0044]', 'The controller 12 reads the signals of all pressure sensors 8 at'],
  ['intervals of 10 ms and determines a shear force from the difference of'],
  ['the signals of adjacent pressure sensors 8.'],
];

const CHAR_WIDTH = 5;
const LEFT = 72;
const TOP = 80;
const LINE_STEP = 14;
const LINE_HEIGHT = 10;

/** Lays the lines out as a text layer does: a box for each item, a line end after the last. */
function layOut(lines: readonly string[][], top = TOP): PageTextSpan[] {
  const spans: PageTextSpan[] = [];
  lines.forEach((line, lineIndex) => {
    let column = 0;
    line.forEach((text, itemIndex) => {
      spans.push({
        text,
        x: LEFT + column * CHAR_WIDTH,
        y: top + lineIndex * LINE_STEP,
        width: text.length * CHAR_WIDTH,
        height: LINE_HEIGHT,
        ...(itemIndex === line.length - 1 ? { eol: true } : {}),
      });
      column += text.length + 1;
    });
  });
  return spans;
}

/** The index of the span that has the text, and the offset of the text in it. */
function find(spans: readonly PageTextSpan[], text: string, occurrence = 1) {
  let seen = 0;
  for (let span = 0; span < spans.length; span += 1) {
    for (
      let offset = spans[span].text.indexOf(text);
      offset !== -1;
      offset = spans[span].text.indexOf(text, offset + 1)
    ) {
      seen += 1;
      if (seen === occurrence) return { span, offset };
    }
  }
  throw new Error(`"${text}" is not on the page ${occurrence} times`);
}

function segmentOf(spans: readonly PageTextSpan[], text: string, occurrence = 1): TextSegment {
  const { span, offset } = find(spans, text, occurrence);
  return { span, start: offset, end: offset + text.length };
}

/** A small generator with a seed, so that a failure shows again. */
function randomFrom(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe('a quote is found again on the page', () => {
  const spans = layOut(D1_PAGE);

  it('finds a quote inside one line and gives its exact quad', () => {
    const quote = 'whose resistance changes';
    const { span, offset } = find(spans, quote);

    const match = matchQuoteInSpans(spans, { quote });

    expect(match).toMatchObject({ found: true, mode: 'exact' });
    if (!match.found) return;
    expect(match.quads).toEqual([
      [spans[span].x + offset * CHAR_WIDTH, spans[span].y, quote.length * CHAR_WIDTH, LINE_HEIGHT],
    ]);
  });

  it('finds a quote that goes over a line wrap, with one quad for each line', () => {
    // On the page a line ends after "elastomeric". The person, or the agent, writes one space,
    // or pastes the text with its line feed and two spaces.
    const firstLine = find(spans, 'embedded in the elastomeric');
    const secondLine = find(spans, 'layer 6, one in each cavity 7.');
    const expected = [
      [
        spans[firstLine.span].x + firstLine.offset * CHAR_WIDTH,
        spans[firstLine.span].y,
        'embedded in the elastomeric'.length * CHAR_WIDTH,
        LINE_HEIGHT,
      ],
      [
        spans[secondLine.span].x,
        spans[secondLine.span].y,
        'layer 6, one in each cavity 7.'.length * CHAR_WIDTH,
        LINE_HEIGHT,
      ],
    ];

    for (const quote of [
      'embedded in the elastomeric layer 6, one in each cavity 7.',
      'embedded in the elastomeric\nlayer 6,  one in each cavity 7.',
    ]) {
      const match = matchQuoteInSpans(spans, { quote });
      expect(match.found).toBe(true);
      if (match.found) expect(match.quads).toEqual(expected);
    }
  });

  it('tells a repeated phrase apart by the text before and after it', () => {
    const phrase = 'pressure sensor 8';
    const first = quadsFromSegments(spans, [segmentOf(spans, phrase, 1)]);
    const second = quadsFromSegments(spans, [segmentOf(spans, phrase, 2)]);
    const third = quadsFromSegments(spans, [segmentOf(spans, phrase, 3)]);
    expect(new Set([first, second, third].map((quads) => JSON.stringify(quads))).size).toBe(3);

    // The annotation is on the second place: "the signal of each pressure sensor 8 and".
    const anchor = anchorFromSegments(spans, [segmentOf(spans, phrase, 2)]);
    expect(anchor?.quote).toBe(phrase);

    const match = matchQuoteInSpans(spans, anchor!);
    expect(match.found).toBe(true);
    if (match.found) expect(match.quads).toEqual(second);

    // Calibration: a matcher that uses the quote only (the first place it finds) gives the
    // quad of another passage. With no context, the answer here is "not found", not a guess.
    expect(matchQuoteInSpans(spans, { quote: phrase })).toEqual({
      found: false,
      reason: 'ambiguous',
    });
    expect(matchQuoteInSpans(spans, { quote: phrase, prefix: anchor!.prefix })).toMatchObject({
      found: true,
      quads: second,
    });
    expect(matchQuoteInSpans(spans, { quote: phrase, suffix: anchor!.suffix })).toMatchObject({
      found: true,
      quads: second,
    });
  });

  it('gives each generated selection back at the same place', () => {
    const random = randomFrom(20261219);
    let checked = 0;
    let neededContext = 0;

    for (let round = 0; round < 600; round += 1) {
      const firstSpan = Math.floor(random() * spans.length);
      const lastSpan = Math.min(spans.length - 1, firstSpan + Math.floor(random() * 4));
      const start = Math.floor(random() * spans[firstSpan].text.length);
      const endMin = firstSpan === lastSpan ? start + 1 : 1;
      const end = endMin + Math.floor(random() * (spans[lastSpan].text.length - endMin + 1));
      const selected: TextSegment[] = [];
      for (let span = firstSpan; span <= lastSpan; span += 1) {
        selected.push({
          span,
          start: span === firstSpan ? start : 0,
          end: span === lastSpan ? end : spans[span].text.length,
        });
      }

      const anchor = anchorFromSegments(spans, selected);
      if (!anchor) continue; // The selection is white space only.
      checked += 1;

      const match = matchQuoteInSpans(spans, anchor);
      expect(match.found, `"${anchor.quote}" is found`).toBe(true);
      if (!match.found) continue;
      expect(match.segments).toEqual(anchor.segments);
      expect(match.quads).toEqual(quadsFromSegments(spans, anchor.segments));

      if (!locateQuoteInSpans(spans, { quote: anchor.quote }).found) neededContext += 1;
    }

    expect(checked).toBeGreaterThan(500);
    // Calibration: on this page a matcher with no prefix and suffix cannot place these.
    expect(neededContext).toBeGreaterThan(20);
  });

  it('says "not found" when the quote is no longer in the document', () => {
    const anchor = anchorFromSegments(spans, [
      segmentOf(spans, 'compares it with a threshold value.'),
    ])!;
    expect(matchQuoteInSpans(spans, anchor).found).toBe(true);

    // The new version has no paragraph [0043].
    const changed = layOut(D1_PAGE.filter((_, line) => line < 5 || line > 7));

    expect(matchQuoteInSpans(changed, anchor)).toEqual({ found: false, reason: 'not-found' });
    // Also a quote of which only a part stays is not moved to that part.
    expect(matchQuoteInSpans(changed, { quote: 'pressure sensor 8 and compares it' })).toEqual({
      found: false,
      reason: 'not-found',
    });
  });

  it('finds a passage at its new place when the text above it grew', () => {
    const quote = 'determines a shear force from the difference';
    const before = matchQuoteInSpans(spans, { quote });
    const moved = matchQuoteInSpans(
      layOut([['A new paragraph was added above.'], ['It has two lines.'], ...D1_PAGE]),
      { quote }
    );

    expect(before.found && moved.found).toBe(true);
    if (!before.found || !moved.found) return;
    expect(moved.quads[0][1]).toBe(before.quads[0][1] + 2 * LINE_STEP);
    expect(moved.quads[0][0]).toBe(before.quads[0][0]);
  });

  it('reads the same quote from a selection in the text layer of pdf.js', () => {
    // The text layer: one <span> for each text item, a <br> at each line end.
    const layer = document.createElement('div');
    layer.className = 'textLayer';
    for (const span of spans) {
      const element = document.createElement('span');
      element.textContent = span.text;
      layer.append(element);
      if (span.eol) layer.append(document.createElement('br'));
    }
    document.body.append(layer);

    const from = find(spans, 'embedded in');
    const to = find(spans, 'cavity 7.');
    const elements = layer.querySelectorAll('span');
    const range = document.createRange();
    range.setStart(elements[from.span].firstChild!, from.offset);
    range.setEnd(elements[to.span].firstChild!, to.offset + 'cavity 7.'.length);

    const anchor = anchorFromSelection(range, layer, 1);
    layer.remove();

    expect(anchor?.quote).toBe('embedded in the elastomeric layer 6, one in each cavity 7.');
    expect(anchor?.prefix.endsWith('A plurality of pressure sensors 8 is')).toBe(true);
    expect(anchor?.suffix.startsWith('Each pressure sensor 8 is a piezoresistive')).toBe(true);
    // The anchor of the selection is found at the same characters of the same spans.
    const located = locateQuoteInSpans(readTextLayer(layer).spans, anchor!);
    expect(located).toMatchObject({ found: true, segments: anchor!.segments });
  });
});

describe('a figure box is cropped inside the page', () => {
  it('keeps the region inside the canvas and refuses a box with no size', () => {
    // A page of 600 × 800 points, drawn at 2 pixels for one point.
    expect(canvasRegionOfRect(1200, 1600, { x: 100, y: 50, width: 200, height: 100 }, 2)).toEqual({
      sx: 200,
      sy: 100,
      sw: 400,
      sh: 200,
    });
    // The box goes over the right and the bottom edge of the page.
    expect(canvasRegionOfRect(1200, 1600, { x: 500, y: 700, width: 400, height: 400 }, 2)).toEqual({
      sx: 1000,
      sy: 1400,
      sw: 200,
      sh: 200,
    });
    // The person drew from the bottom right to the top left.
    expect(
      canvasRegionOfRect(1200, 1600, { x: 300, y: 150, width: -200, height: -100 }, 2)
    ).toEqual({ sx: 200, sy: 100, sw: 400, sh: 200 });
    expect(canvasRegionOfRect(1200, 1600, { x: 100, y: 50, width: 0, height: 100 }, 2)).toBeNull();
    expect(canvasRegionOfRect(1200, 1600, { x: 700, y: 50, width: 80, height: 80 }, 2)).toBeNull();
    expect(canvasRegionOfRect(1200, 1600, { x: 1, y: 1, width: NaN, height: 5 }, 2)).toBeNull();

    const canvas = document.createElement('canvas');
    canvas.width = 1200;
    canvas.height = 1600;
    expect(cropCanvasRegionToPng(canvas, { x: 10, y: 10, width: 0, height: 0 }, 2)).toBeNull();
  });
});

// ───── The thread of an annotation ─────

type Reducer = (
  list: readonly AnnotationRecord[],
  action: AnnotationAction
) => readonly AnnotationRecord[];

function at(step: number): string {
  return new Date(Date.UTC(2026, 11, 19, 9, 0, step)).toISOString();
}

function passageAnchor(page: number) {
  return {
    kind: 'passage' as const,
    page,
    quads: [[72, 80 + page, 120, 10]],
    quote: 'pressure sensor 8',
    prefix: 'the signal of each',
    suffix: 'and compares it',
  };
}

/** Comment, reply, resolve, reopen and a reload of an old copy from disk, in a random order. */
function generateActions(seed: number, count: number): AnnotationAction[] {
  const random = randomFrom(seed);
  const actions: AnnotationAction[] = [];
  const ids: string[] = [];
  const copies: AnnotationRecord[] = [];
  let list: readonly AnnotationRecord[] = [];

  for (let step = 0; step < count; step += 1) {
    const roll = ids.length === 0 ? 0 : random();
    const id = ids[Math.floor(random() * ids.length)];
    let action: AnnotationAction;
    if (roll < 0.2) {
      const annotation = createAnnotation({
        id: `a_test${step}`,
        document: 'D1 WO 2016-041573 A1.pdf',
        sha256: 'ab'.repeat(32),
        anchor: passageAnchor(1 + (step % 9)),
        now: at(step),
        // "Comment" starts with a comment. "Ask the agent" starts with an empty thread.
        ...(random() < 0.7
          ? {
              firstEntry: {
                id: `e_${step}`,
                author: 'Mara Lind',
                role: 'attorney' as const,
                body: `Comment ${step}`,
              },
            }
          : {}),
      });
      ids.push(annotation.id);
      action = { type: 'create', annotation };
    } else if (roll < 0.6) {
      const isAgent = random() < 0.4;
      action = {
        type: 'reply',
        id,
        now: at(step),
        entry: {
          id: `e_${step}`,
          author: isAgent ? 'PatBeam agent' : 'Mara Lind',
          role: isAgent ? 'agent' : 'attorney',
          body: `Reply ${step}`,
        },
      };
    } else if (roll < 0.78) {
      action = { type: 'resolve', id, by: 'Mara Lind', now: at(step) };
    } else if (roll < 0.92) {
      action = { type: 'reopen', id, now: at(step) };
    } else {
      // Another person's app wrote an older copy of a file: the watcher reads it.
      const old = copies[Math.floor(random() * copies.length)];
      action = { type: 'load', annotations: old ? [old] : [] };
    }
    actions.push(action);
    list = annotationsReducer(list, action);
    if (list.length > 0) copies.push(list[Math.floor(random() * list.length)]);
  }
  return actions;
}

/** The first thing that an attorney would lose, or null. */
function firstLoss(reducer: Reducer, actions: readonly AnnotationAction[]): string | null {
  let list: readonly AnnotationRecord[] = [];
  for (const [step, action] of actions.entries()) {
    const next = reducer(list, action);
    const nextIds = next.map((annotation) => annotation.id);
    const previousIds = list.map((annotation) => annotation.id);
    if (previousIds.some((id, index) => nextIds[index] !== id)) {
      return `step ${step} (${action.type}): an annotation went away or moved`;
    }
    for (const [index, before] of list.entries()) {
      const beforeThread = before.thread.map((entry) => `${entry.id}|${entry.role}|${entry.body}`);
      const afterThread = next[index].thread.map(
        (entry) => `${entry.id}|${entry.role}|${entry.body}`
      );
      if (beforeThread.some((entry, entryIndex) => afterThread[entryIndex] !== entry)) {
        return `step ${step} (${action.type}): a thread entry went away or moved`;
      }
    }
    // The file of each annotation keeps all of it.
    for (const annotation of next) {
      const read = parseAnnotationRecord(JSON.parse(serializeAnnotation(annotation)));
      if (JSON.stringify(read) !== JSON.stringify(toAnnotationFile(annotation))) {
        return `step ${step} (${action.type}): the file of ${annotation.id} lost data`;
      }
    }
    list = next;
  }
  return null;
}

describe('the discussion of a matter stays complete', () => {
  const sequences = [1, 2, 3, 4, 5, 6, 7, 8].map((seed) => generateActions(seed, 250));

  it('keeps each annotation and each thread entry, in order, over any sequence', () => {
    for (const actions of sequences) {
      expect(firstLoss(annotationsReducer, actions)).toBeNull();
    }
    // The sequences do resolve and reopen annotations that have a thread.
    const final = sequences[0].reduce(annotationsReducer, [] as readonly AnnotationRecord[]);
    expect(final.some((annotation) => annotation.state === 'resolved')).toBe(true);
    expect(final.some((annotation) => annotation.thread.length > 3)).toBe(true);
  });

  it('rejects a store that deletes on resolve, drops a thread, or puts a reply first', () => {
    const deletesOnResolve: Reducer = (list, action) =>
      action.type === 'resolve'
        ? list.filter((annotation) => annotation.id !== action.id)
        : annotationsReducer(list, action);
    const clearsThreadOnReopen: Reducer = (list, action) =>
      action.type === 'reopen'
        ? annotationsReducer(list, action).map((annotation) =>
            annotation.id === action.id ? { ...annotation, thread: [] } : annotation
          )
        : annotationsReducer(list, action);
    const putsReplyFirst: Reducer = (list, action) => {
      const next = annotationsReducer(list, action);
      if (action.type !== 'reply') return next;
      return next.map((annotation) =>
        annotation.id === action.id
          ? { ...annotation, thread: [...annotation.thread].reverse() }
          : annotation
      );
    };
    const takesOldCopyFromDisk: Reducer = (list, action) =>
      action.type === 'load'
        ? list.map(
            (annotation) =>
              action.annotations.find((loaded) => loaded.id === annotation.id) ?? annotation
          )
        : annotationsReducer(list, action);

    for (const wrong of [
      deletesOnResolve,
      clearsThreadOnReopen,
      putsReplyFirst,
      takesOldCopyFromDisk,
    ]) {
      expect(sequences.some((actions) => firstLoss(wrong, actions) !== null)).toBe(true);
    }
  });

  it('keeps who resolved an annotation and when, and brings the thread back on reopen', () => {
    let list = annotationsReducer([], {
      type: 'create',
      annotation: createAnnotation({
        id: 'a_one',
        document: 'D1.pdf',
        anchor: passageAnchor(4),
        now: at(1),
        firstEntry: { author: 'Mara Lind', role: 'attorney', body: 'Is this the shear sensor?' },
      }),
    });
    list = annotationsReducer(list, {
      type: 'reply',
      id: 'a_one',
      now: at(2),
      entry: { author: 'PatBeam agent', role: 'agent', body: 'No. It measures normal force.' },
    });
    list = annotationsReducer(list, { type: 'resolve', id: 'a_one', by: 'Mara Lind', now: at(3) });

    expect(list[0]).toMatchObject({
      state: 'resolved',
      resolvedBy: 'Mara Lind',
      resolvedAt: at(3),
    });
    expect(list[0].thread.map((entry) => entry.role)).toEqual(['attorney', 'agent']);

    list = annotationsReducer(list, { type: 'reopen', id: 'a_one', now: at(4) });

    expect(list[0].state).toBe('open');
    expect(list[0].resolvedAt).toBeUndefined();
    expect(list[0].thread.map((entry) => entry.body)).toEqual([
      'Is this the shear sensor?',
      'No. It measures normal force.',
    ]);
  });
});

// ───── The agent reads what the workbench writes ─────

describe('patbeam-mcp reads the annotations of the workbench', () => {
  // The real module of `read_annotation` and `find_passage`. Loaded via Node's `createRequire`
  // from the built package so it resolves `patbeam-mcp`'s own `node_modules` (`pdfjs-dist@5`)
  // and stays outside the desktop TypeScript compilation graph.
  const modulePath = resolve(__dirname, '../../../../../packages/patbeam-mcp/dist/pdf-passages.js');
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let mcp: any;

  beforeAll(() => {
    const requireFromHere = createRequire(import.meta.url);
    mcp = requireFromHere(modulePath);
  });

  it('writes files that AnnotationFileSchema accepts with every field kept', () => {
    const spans = layOut(D1_PAGE);
    const anchor = anchorFromSegments(spans, [segmentOf(spans, 'pressure sensor 8', 2)])!;
    let list = annotationsReducer([], {
      type: 'create',
      annotation: createAnnotation({
        document: 'prior art\\D1 WO 2016-041573 A1.pdf',
        sha256: 'c0ffee'.repeat(10) + 'abcd',
        jobId: '01JFM2Z3K4N5P6Q7R8S9T0V1W2',
        anchor: {
          kind: 'passage',
          page: 4,
          quads: quadsFromSegments(spans, anchor.segments),
          quote: anchor.quote,
          prefix: anchor.prefix,
          suffix: anchor.suffix,
        },
        firstEntry: { author: 'Mara Lind', role: 'attorney', body: 'Is this the shear sensor?' },
      }),
    });
    const id = list[0].id;
    list = annotationsReducer(list, {
      type: 'reply',
      id,
      entry: { author: 'PatBeam agent', role: 'agent', body: 'No. It measures normal force.' },
    });
    const figure = createAnnotation({
      document: 'D1 WO 2016-041573 A1.pdf',
      anchor: { kind: 'figure', page: 9, quads: [[120.5, 210, 180, 140.25]] },
    });
    list = annotationsReducer(list, { type: 'create', annotation: figure });
    list = annotationsReducer(list, { type: 'resolve', id, by: 'Mara Lind' });

    for (const annotation of list) {
      const file = JSON.parse(serializeAnnotation(annotation));
      const parsed = mcp.AnnotationFileSchema.safeParse(file);
      expect(parsed.success, JSON.stringify(parsed.error?.issues)).toBe(true);
      // The schema keeps each field with its value: nothing is in a form that the agent drops.
      expect(parsed.data).toEqual(file);
    }
    expect(list[0].document).toBe('prior art/D1 WO 2016-041573 A1.pdf');
    expect(list[0]).toMatchObject({ state: 'resolved', resolvedBy: 'Mara Lind' });
  });

  it('builds the same page text, so each side finds the quote of the other', () => {
    const spans = layOut(D1_PAGE);
    // The items of pdf.js for the same page.
    const items = spans.map((span) => ({ str: span.text, hasEOL: Boolean(span.eol) }));
    const mcpPageText: string = mcp.buildPageTextFromPdfItems(items);

    expect(pageTextOfSpans(spans)).toBe(mcpPageText.replace(/\s+/gu, ' ').trim());

    // A quote of an annotation of the workbench: `read_annotation` finds it on the page.
    const anchor = anchorFromSegments(spans, [
      segmentOf(spans, 'embedded in the elastomeric'),
      segmentOf(spans, 'layer 6, one in each cavity 7.'),
    ])!;
    expect(mcp.matchQuoteInText(mcpPageText, anchor.quote)?.quote).toBe(anchor.quote);

    // A quote that `find_passage` gives to a source chip: the pane finds it on the page.
    const fromAgent = mcp.matchQuoteInText(mcpPageText, 'intervals of 10 ms and determines');
    expect(matchQuoteInSpans(spans, { quote: fromAgent.quote }).found).toBe(true);
  });
});

// ───── "Ask the agent" ─────

describe('"Ask the agent" gives the agent a pointer that it can read back', () => {
  /** What `ChatInput` does with `appendQuote`: "> " before each line. */
  const asChatInputWritesIt = (appendQuote: string) =>
    appendQuote
      .split('\n')
      .map((line) => `> ${line}`)
      .join('\n');

  it('writes the readable block and the pointer line of ADR 0002', () => {
    const prompt = formatAskAgentPrompt({
      annotationId: 'a_01JFM2Z3K4N5P6Q7R8S9T0V1W2',
      document: 'D1 WO 2016-041573 A1.pdf',
      page: 4,
      quote: 'A plurality of pressure sensors 8 is embedded\nin the elastomeric layer 6',
    });

    expect(prompt.pointer).toBe(
      '[annotation a_01JFM2Z3K4N5P6Q7R8S9T0V1W2 in D1 WO 2016-041573 A1.pdf, p. 4]'
    );
    expect(asChatInputWritesIt(prompt.appendQuote)).toBe(
      [
        '> A plurality of pressure sensors 8 is embedded in the elastomeric layer 6',
        '> — D1, p. 4',
        '> [annotation a_01JFM2Z3K4N5P6Q7R8S9T0V1W2 in D1 WO 2016-041573 A1.pdf, p. 4]',
      ].join('\n')
    );
    expect(prompt.image).toBeUndefined();
  });

  it('reads the pointer back from the message, for any document name and page', () => {
    const documents = [
      'D1 WO 2016-041573 A1.pdf',
      'prior art/D2 [final], p. 3] copy.pdf',
      'Anmeldung, geändert (2).pdf',
      '出願 明細書.pdf',
      'a in b, p. x.pdf',
    ];
    const random = randomFrom(4);
    for (let round = 0; round < 200; round += 1) {
      const docPath = documents[round % documents.length];
      const page = 1 + Math.floor(random() * 400);
      const annotationId = `a_${Math.floor(random() * 1e9).toString(36)}-${round}`;
      // A quote can have the form of a pointer (a document that cites a chat). It must not
      // send the agent to another annotation.
      const quotes = [
        undefined,
        `claim ${round}, [annotation x in y, p. 1]`,
        '[annotation a_other in other.pdf, p. 1]',
      ];
      const prompt = formatAskAgentPrompt({
        annotationId,
        document: docPath,
        page,
        quote: quotes[round % quotes.length],
      });
      const question = 'Is this the same sensor as in claim 1?';

      const fromChatInput = `${asChatInputWritesIt(prompt.appendQuote)}\n\n${question}`;
      const fromMarkdown = `${prompt.markdown}\n\n${question}`;

      for (const message of [fromChatInput, fromMarkdown]) {
        expect(parseAnnotationPointer(message)).toEqual({ annotationId, document: docPath, page });
      }
    }
  });

  it('sends the crop of a figure box as a PNG image, and no other kind of data', () => {
    const cropDataUrl =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==';
    const prompt = formatAskAgentPrompt({
      annotationId: 'a_fig',
      document: 'D1 WO 2016-041573 A1.pdf',
      page: 9,
      kind: 'figure',
      cropDataUrl,
    });

    expect(prompt.appendQuote.split('\n')).toEqual([
      'Figure region',
      '— D1, p. 9',
      '[annotation a_fig in D1 WO 2016-041573 A1.pdf, p. 9]',
    ]);
    expect(prompt.image).toEqual({
      dataUrl: cropDataUrl,
      mimeType: 'image/png',
      base64: cropDataUrl.slice('data:image/png;base64,'.length),
    });
    expect(
      formatAskAgentPrompt({
        annotationId: 'a_fig',
        document: 'D1.pdf',
        page: 9,
        cropDataUrl: 'data:text/html;base64,PHNjcmlwdD4=',
      }).image
    ).toBeUndefined();
  });
});
