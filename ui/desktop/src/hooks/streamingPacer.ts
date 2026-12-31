const ARRIVAL_WINDOW_MS = 2000;
export const MAX_REVEAL_LAG_MS = 600;

interface Arrival {
  time: number;
  length: number;
}

/**
 * Turns bursty text arrival into a steady reveal. Text is revealed at the rate it has been
 * arriving over the last couple of seconds, so a provider that delivers a paragraph every 500ms
 * reads the same as one that delivers a token every 20ms. The reveal never trails what has been
 * received by much more than MAX_REVEAL_LAG_MS.
 */
export class StreamingPacer {
  private arrivals: Arrival[];
  private revealed: number;
  private lastAdvance: number;

  constructor(length: number, now: number) {
    this.arrivals = [{ time: now, length }];
    this.revealed = length;
    this.lastAdvance = now;
  }

  private get received(): number {
    return this.arrivals[this.arrivals.length - 1].length;
  }

  push(length: number, now: number): void {
    if (this.revealed >= this.received) {
      this.lastAdvance = now;
    }
    this.arrivals.push({ time: now, length });
    while (this.arrivals.length > 2 && this.arrivals[1].time <= now - ARRIVAL_WINDOW_MS) {
      this.arrivals.shift();
    }
    this.revealed = Math.min(this.revealed, length);
  }

  advance(now: number): number {
    const backlog = this.received - this.revealed;
    if (backlog <= 0) {
      return this.received;
    }

    const oldest = this.arrivals[0];
    // A window shorter than the lag bound would read the first burst as a very fast stream.
    const windowMs = Math.max(now - oldest.time, MAX_REVEAL_LAG_MS);
    const arrivalRate = (this.received - oldest.length) / windowMs;
    const charsPerMs = Math.max(arrivalRate, backlog / MAX_REVEAL_LAG_MS);
    const step = Math.max(charsPerMs * (now - this.lastAdvance), 1);

    this.revealed = Math.min(this.received, this.revealed + step);
    this.lastAdvance = now;
    return Math.floor(this.revealed);
  }
}

export function sliceWithoutSplittingSurrogates(text: string, length: number): string {
  if (length >= text.length) {
    return text;
  }
  const lastUnit = text.charCodeAt(length - 1);
  const endsOnHighSurrogate = lastUnit >= 0xd800 && lastUnit <= 0xdbff;
  return text.slice(0, endsOnHighSurrogate ? length - 1 : length);
}
