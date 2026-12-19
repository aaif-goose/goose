import { render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import McpAppRenderer from '../McpAppRenderer';
import {
  PATBEAM_VIEW_OPEN_LINK_EVENT,
  type PatbeamViewOpenLinkDetail,
} from '../../../workbench/views/patbeamLinkRouter';
import { ViewTab } from '../../../workbench/views/ViewTab';

type OpenLinkHandler = (params: {
  url: string;
}) => Promise<{ status: 'success' | 'error'; message?: string }>;

let latestOpenLink: OpenLinkHandler | null = null;

vi.mock('@mcp-ui/client', () => ({
  AppBridge: class {
    onmessage = null;
    private _onopenlink: OpenLinkHandler | null = null;
    get onopenlink(): OpenLinkHandler | null {
      return this._onopenlink;
    }
    set onopenlink(handler: OpenLinkHandler | null) {
      this._onopenlink = handler;
      latestOpenLink = handler;
    }
    onloggingmessage = null;
    oncalltool = null;
    onreadresource = null;
    connect = vi.fn(() => new Promise(() => {}));
    close = vi.fn();
  },
  PostMessageTransport: class {},
}));

vi.mock('../../../acp/mcp-apps', () => ({
  readMcpAppResource: vi.fn(async () => ({ text: '<html></html>', _meta: {} })),
  callMcpAppTool: vi.fn(),
}));

vi.mock('../../../contexts/ThemeContext', () => ({
  useTheme: () => ({ resolvedTheme: 'light', mcpHostStyles: {} }),
}));

vi.mock('../../settings/extensions/subcomponents/ExtensionList', () => ({
  formatExtensionName: (name: string) => name,
}));

describe('McpAppRenderer handleOpenLink routing', () => {
  const electron = window.electron as unknown as Record<string, unknown>;
  const openExternal = vi.fn();

  beforeEach(() => {
    latestOpenLink = null;
    openExternal.mockReset().mockResolvedValue('opened');
    electron.getAcpUrl = vi.fn(async () => 'ws://127.0.0.1:3000/acp');
    electron.getSecretKey = vi.fn(async () => 'secret');
    electron.openExternal = openExternal;
    window.matchMedia = vi
      .fn()
      .mockReturnValue({ matches: false }) as unknown as typeof window.matchMedia;
    window.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  });

  afterEach(() => {
    delete electron.getAcpUrl;
    delete electron.getSecretKey;
    delete electron.openExternal;
  });

  it('dispatches bubbling PATBEAM_VIEW_OPEN_LINK_EVENT for patbeam://open without calling openExternal', async () => {
    const receivedUrls: string[] = [];
    const { container } = render(
      <McpAppRenderer
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        sessionId="session-1"
        displayMode="inline"
      />,
      { wrapper: IntlTestWrapper }
    );

    const listener = (event: Event) => {
      const detail = (event as CustomEvent<PatbeamViewOpenLinkDetail>).detail;
      receivedUrls.push(detail.url);
    };
    container.addEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, listener);

    await waitFor(() => {
      expect(container.querySelector('iframe')).not.toBeNull();
      expect(latestOpenLink).toBeTypeOf('function');
    });

    const url = 'patbeam://open?doc=Prior%20Art%2FD1.pdf&page=7&quote=ceramic%20carrier';
    const result = await latestOpenLink!({ url });

    expect(result).toEqual({ status: 'success' });
    expect(receivedUrls).toEqual([url]);
    expect(openExternal).not.toHaveBeenCalled();

    container.removeEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, listener);
  });

  it('forwards https:// URLs to window.electron.openExternal without dispatching view link events', async () => {
    const receivedUrls: string[] = [];
    const { container } = render(
      <McpAppRenderer
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        sessionId="session-1"
        displayMode="inline"
      />,
      { wrapper: IntlTestWrapper }
    );

    const listener = (event: Event) => {
      const detail = (event as CustomEvent<PatbeamViewOpenLinkDetail>).detail;
      receivedUrls.push(detail.url);
    };
    container.addEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, listener);

    await waitFor(() => {
      expect(container.querySelector('iframe')).not.toBeNull();
      expect(latestOpenLink).toBeTypeOf('function');
    });

    const externalUrl = 'https://register.epo.org/application?number=EP21123456';
    const result = await latestOpenLink!({ url: externalUrl });

    expect(result).toEqual({ status: 'success' });
    expect(openExternal).toHaveBeenCalledTimes(1);
    expect(openExternal).toHaveBeenCalledWith(externalUrl);
    expect(receivedUrls).toEqual([]);

    container.removeEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, listener);
  });

  it('blocks unsafe schemes and traversal patbeam://open links without calling openExternal', async () => {
    const receivedUrls: string[] = [];
    const { container } = render(
      <McpAppRenderer
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        sessionId="session-1"
        displayMode="inline"
      />,
      { wrapper: IntlTestWrapper }
    );

    const listener = (event: Event) => {
      const detail = (event as CustomEvent<PatbeamViewOpenLinkDetail>).detail;
      receivedUrls.push(detail.url);
    };
    container.addEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, listener);

    await waitFor(() => {
      expect(container.querySelector('iframe')).not.toBeNull();
      expect(latestOpenLink).toBeTypeOf('function');
    });

    for (const blockedUrl of [
      'javascript:alert(1)',
      'file:///etc/passwd',
      'data:text/html,<script>alert(1)</script>',
      'patbeam://open?doc=../secret.pdf',
      'patbeam://open?doc=.patbeam/matter.json',
    ]) {
      const result = await latestOpenLink!({ url: blockedUrl });
      expect(result.status).toBe('error');
    }

    expect(openExternal).not.toHaveBeenCalled();
    expect(receivedUrls).toEqual([]);

    container.removeEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, listener);
  });

  it('routes patbeam://open clicks end-to-end through enclosing ViewTab to onOpenPassage', async () => {
    const onOpenPassage = vi.fn();
    const { container } = render(
      <ViewTab
        resourceUri="ui://apps/claim-chart"
        extensionName="apps"
        sessionId="session-1"
        title="Claim Chart"
        onOpenPassage={onOpenPassage}
      />,
      { wrapper: IntlTestWrapper }
    );

    await waitFor(() => {
      expect(container.querySelector('iframe')).not.toBeNull();
      expect(latestOpenLink).toBeTypeOf('function');
    });

    const result = await latestOpenLink!({
      url: 'patbeam://open?doc=Prior%20Art%2FD1.pdf&page=4&quote=slit&anchor=ann_01',
    });

    expect(result).toEqual({ status: 'success' });
    expect(onOpenPassage).toHaveBeenCalledTimes(1);
    expect(onOpenPassage).toHaveBeenCalledWith({
      doc: 'Prior Art/D1.pdf',
      page: 4,
      quote: 'slit',
      anchor: 'ann_01',
    });
    expect(openExternal).not.toHaveBeenCalled();
  });
});
