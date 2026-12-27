import { useEffect, useState } from 'react';
import { AppEvents } from '../../constants/events';
import type { ShowThinking } from '../../utils/settings';

export interface WorkLogSettings {
  responseStyle: string;
  showThinking: ShowThinking | null;
}

export function useWorkLogSettings(): WorkLogSettings {
  const [responseStyle, setResponseStyle] = useState<string>('concise');
  const [showThinking, setShowThinking] = useState<ShowThinking | null>(null);

  useEffect(() => {
    let active = true;

    const loadResponseStyle = () => {
      window.electron.getSetting('responseStyle').then((value) => {
        if (active && typeof value === 'string') {
          setResponseStyle(value);
        }
      });
    };

    const loadShowThinking = () => {
      window.electron.getSetting('showThinking').then((value) => {
        if (active) {
          setShowThinking((value as ShowThinking) ?? 'collapsed');
        }
      });
    };

    loadResponseStyle();
    loadShowThinking();

    window.addEventListener(AppEvents.RESPONSE_STYLE_CHANGED, loadResponseStyle);
    window.addEventListener(AppEvents.SHOW_THINKING_CHANGED, loadShowThinking);

    return () => {
      active = false;
      window.removeEventListener(AppEvents.RESPONSE_STYLE_CHANGED, loadResponseStyle);
      window.removeEventListener(AppEvents.SHOW_THINKING_CHANGED, loadShowThinking);
    };
  }, []);

  return { responseStyle, showThinking };
}
