export {
  DEFAULT_PATLEAP_URL,
  PATBEAM_WEB_PARTITION,
  PATENT_WEB_PRESETS,
  createPatentWebPresets,
  normalizeWebUrl,
  type NormalizeWebUrlResult,
  type WebPreset,
} from './webUrlPolicy';
export { WebPane, type WebPaneProps } from './WebPane';
export type {
  ElectronWebViewElement,
  WebViewDidFailLoadEvent,
  WebViewDidNavigateEvent,
  WebViewDidNavigateInPageEvent,
  WebViewPageTitleUpdatedEvent,
} from './webviewTypes';
