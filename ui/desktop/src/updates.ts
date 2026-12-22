export const UPDATES_ENABLED = !['1', 'true'].includes(process.env.GOOSE_DISABLE_UPDATES ?? '');
export const COST_TRACKING_ENABLED = true;
export const ANNOUNCEMENTS_ENABLED = false;
export const CONFIGURATION_ENABLED = true;
export const TELEMETRY_UI_ENABLED = false;
export const DICTATION_ALLOWED_PROVIDERS: string[] | null = null;
