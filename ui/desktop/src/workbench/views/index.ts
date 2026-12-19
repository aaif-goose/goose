export {
  PATBEAM_VIEW_OPEN_LINK_EVENT,
  buildPatbeamOpenUrl,
  classifyAppLink,
  parsePatbeamOpenUrl,
  routeAppLink,
  type ClassifiedAppLink,
  type ParsePatbeamOpenUrlResult,
  type PatbeamOpenTarget,
  type PatbeamViewOpenLinkDetail,
  type RouteAppLinkHandlers,
} from './patbeamLinkRouter';
export {
  deriveViewTitle,
  extractAgentViewFromToolCall,
  extractAgentViewsFromMessages,
  inferExtensionFromResourceUri,
  viewDescriptorFromGooseApp,
  type AgentViewDescriptor,
} from './agentViewExtractor';
export { ViewTab, type ViewTabProps } from './ViewTab';
export { ViewsMenuButton, type ViewsMenuButtonProps } from './ViewsMenuButton';
