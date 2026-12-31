import { describe, expect, it } from 'vitest';
import {
  MAX_REVEAL_LAG_MS,
  sliceWithoutSplittingSurrogates,
  StreamingPacer,
} from './streamingPacer';

const TICK_MS = 50;

function simulate({
  burstChars,
  burstEveryMs,
  durationMs,
}: {
  burstChars: number;
  burstEveryMs: number;
  durationMs: number;
}) {
  const pacer = new StreamingPacer(0, 0);
  const steps: { time: number; revealed: number; received: number }[] = [];
  let received = 0;
  for (let time = TICK_MS; time <= durationMs; time += TICK_MS) {
    if (time % burstEveryMs === 0) {
      received += burstChars;
      pacer.push(received, time);
    }
    steps.push({ time, revealed: pacer.advance(time), received });
  }
  return steps;
}

describe('StreamingPacer', () => {
  it('reveals bursty arrivals at a steady rate', () => {
    const steps = simulate({ burstChars: 100, burstEveryMs: 500, durationMs: 8000 });
    const settled = steps.filter((step) => step.time > 3000);
    const perTick = settled.slice(1).map((step, i) => step.revealed - settled[i].revealed);

    expect(Math.min(...perTick)).toBeGreaterThanOrEqual(7);
    expect(Math.max(...perTick)).toBeLessThanOrEqual(14);
  });

  it('adds under 300ms of delay to a stream that already arrives steadily', () => {
    const steps = simulate({ burstChars: 5, burstEveryMs: 50, durationMs: 4000 });

    const charsPerMs = 5 / TICK_MS;
    for (const step of steps) {
      expect(step.received - step.revealed).toBeLessThanOrEqual(charsPerMs * 300);
    }
  });

  it('never trails received text by much more than the lag bound', () => {
    const steps = simulate({ burstChars: 400, burstEveryMs: 1500, durationMs: 9000 });
    const charsPerMs = 400 / 1500;

    for (const step of steps) {
      expect(step.received - step.revealed).toBeLessThanOrEqual(
        charsPerMs * MAX_REVEAL_LAG_MS + 400
      );
    }
  });

  it('finishes revealing shortly after the stream goes quiet', () => {
    const pacer = new StreamingPacer(0, 0);
    pacer.push(300, 100);

    let revealed = 0;
    for (let time = 150; time <= 100 + 5 * MAX_REVEAL_LAG_MS; time += TICK_MS) {
      revealed = pacer.advance(time);
    }

    expect(revealed).toBe(300);
  });

  it('does not count time spent caught up towards the next reveal', () => {
    const pacer = new StreamingPacer(10, 0);
    expect(pacer.advance(60_000)).toBe(10);

    pacer.push(310, 60_000);

    expect(pacer.advance(60_000 + TICK_MS)).toBeLessThan(60);
  });
});

describe('sliceWithoutSplittingSurrogates', () => {
  it('backs off instead of cutting an emoji in half', () => {
    expect(sliceWithoutSplittingSurrogates('ab😀cd', 3)).toBe('ab');
    expect(sliceWithoutSplittingSurrogates('ab😀cd', 4)).toBe('ab😀');
  });

  it('returns the whole text when the length covers it', () => {
    expect(sliceWithoutSplittingSurrogates('abc', 3)).toBe('abc');
  });
});
