import { useEffect, useState } from 'react';
import { AppEvents } from '../constants/events';
import { defaultSettings } from '../utils/settings';

export function useResponseStyle() {
  const [responseStyle, setResponseStyle] = useState(defaultSettings.responseStyle);

  useEffect(() => {
    const loadResponseStyle = () => {
      window.electron.getSetting('responseStyle').then(setResponseStyle);
    };

    loadResponseStyle();
    window.addEventListener(AppEvents.RESPONSE_STYLE_CHANGED, loadResponseStyle);

    return () => {
      window.removeEventListener(AppEvents.RESPONSE_STYLE_CHANGED, loadResponseStyle);
    };
  }, []);

  return responseStyle;
}
