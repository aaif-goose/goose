import { useEffect, useRef, useState } from 'react';
import { sliceWithoutSplittingSurrogates, StreamingPacer } from './streamingPacer';

export const STREAMING_RENDER_COOLDOWN_MS = 50;

export function usePacedStreamingText(
  content: string,
  enabled: boolean,
  cooldownMs = STREAMING_RENDER_COOLDOWN_MS
): string {
  const [renderedText, setRenderedText] = useState(content);
  const renderedTextRef = useRef(content);
  const latestTextRef = useRef(content);
  const pacerRef = useRef<StreamingPacer | null>(null);

  latestTextRef.current = content;

  useEffect(() => {
    const now = window.performance.now();
    if (enabled && pacerRef.current && content.startsWith(renderedTextRef.current)) {
      pacerRef.current.push(content.length, now);
      return;
    }

    pacerRef.current = enabled ? new StreamingPacer(content.length, now) : null;
    renderedTextRef.current = content;
    setRenderedText(content);
  }, [content, enabled]);

  useEffect(() => {
    if (!enabled) return;

    const timer = window.setInterval(() => {
      const pacer = pacerRef.current;
      if (!pacer) return;

      const nextText = sliceWithoutSplittingSurrogates(
        latestTextRef.current,
        pacer.advance(window.performance.now())
      );
      if (nextText !== renderedTextRef.current) {
        renderedTextRef.current = nextText;
        setRenderedText(nextText);
      }
    }, cooldownMs);

    return () => window.clearInterval(timer);
  }, [cooldownMs, enabled]);

  return enabled ? renderedText : content;
}
