import { render, screen } from '@testing-library/react';
import { createElement } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import ElicitationRequest from '../../components/ElicitationRequest';
import {
  GOOSE_SERVE_EXITED_USER_MESSAGE,
  GooseServeLeaseRegistry,
} from '../../gooseServeLeaseRegistry';
import { IntlTestWrapper } from '../../i18n/test-utils';
import type { GooseAcpCallbacks } from '../gooseAcpClient';

const mockClientFactory = vi.hoisted(() => {
  const initialize = vi.fn();
  type MockStream = object;
  type MockClient = {
    connection: {
      agent: { request: typeof initialize };
      closed: Promise<void>;
      close: ReturnType<typeof vi.fn>;
    };
    goose: Record<string, never>;
  };
  const instances: Array<{ client: MockClient; resolveClosed: () => void }> = [];
  const connectGooseAcpClient = vi.fn(
    (_stream: MockStream, _callbacks: GooseAcpCallbacks): MockClient => {
      let resolveClosed: () => void = () => undefined;
      const closed = new Promise<void>((resolve) => {
        resolveClosed = resolve;
      });
      const client: MockClient = {
        connection: {
          agent: { request: initialize },
          closed,
          close: vi.fn(),
        },
        goose: {},
      };
      instances.push({ client, resolveClosed });
      return client;
    }
  );

  return { connectGooseAcpClient, initialize, instances };
});

const transport = vi.hoisted(() => ({
  createWebSocketStream: vi.fn(),
}));

vi.mock('@aaif/goose-acp-client', () => ({
  DEFAULT_GOOSE_MCP_HOST_CAPABILITIES: {},
}));

vi.mock('../gooseAcpClient', () => ({
  connectGooseAcpClient: mockClientFactory.connectGooseAcpClient,
}));

vi.mock('@agentclientprotocol/sdk/experimental/ws-client', () => ({
  createWebSocketStream: transport.createWebSocketStream,
}));

describe('ACP connection ownership', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.resetModules();
    vi.spyOn(Math, 'random').mockReturnValue(0.5);
    mockClientFactory.initialize.mockReset().mockResolvedValue({});
    mockClientFactory.connectGooseAcpClient.mockClear();
    mockClientFactory.instances.length = 0;
    transport.createWebSocketStream.mockReset().mockImplementation(() => ({
      readable: {},
      writable: {},
    }));
    window.electron.getAcpConnectionInfo = vi.fn().mockResolvedValue({
      acpUrl: 'ws://localhost/acp',
      isManagedBackend: true,
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('shares one initialization between concurrent callers', async () => {
    const { getAcpClient } = await import('../acpConnection');

    const [first, second] = await Promise.all([getAcpClient(), getAcpClient()]);

    expect(first).toBe(second);
    expect(mockClientFactory.instances).toHaveLength(1);
    expect(mockClientFactory.initialize).toHaveBeenCalledTimes(1);
    expect(mockClientFactory.initialize).toHaveBeenCalledWith(
      expect.anything(),
      expect.objectContaining({ protocolVersion: 1 })
    );
    expect(transport.createWebSocketStream).toHaveBeenCalledWith('ws://localhost/acp', {
      protocols: [],
    });
  });

  it('keeps requester identity unknown for a window that inherits an external lease', async () => {
    const registry = new GooseServeLeaseRegistry({ info: vi.fn(), error: vi.fn() });
    const lease = registry.createExternal('ws://localhost/acp', 'external-secret');
    registry.attachWindow(1, lease);
    registry.attachWindow(2, lease);
    window.electron.getAcpConnectionInfo = vi.fn(async () => registry.getAcpConnectionInfo(2));
    vi.stubGlobal('appConfig', {
      get: (key: string) => (key === 'GOOSE_EXTERNAL_BACKEND' ? false : undefined),
    });

    const { getAcpClient } = await import('../acpConnection');
    const { acpChatSessionStore } = await import('../chatSessionStore');
    const { cancelAcpElicitationRequestsForSession } = await import('../elicitationRequests');
    await getAcpClient();

    const sessionId = 'inherited-external-session';
    const callbacks = mockClientFactory.connectGooseAcpClient.mock.calls[0][1];
    const response = callbacks.createElicitation({
      mode: 'form',
      sessionId,
      message: 'Choose a project',
      requestedSchema: { type: 'object', properties: {} },
      _meta: { goose: { elicitationRequester: 'Calendar' } },
    });

    try {
      const content = acpChatSessionStore.getSnapshot(sessionId)?.messages[0]?.content[0];
      if (content?.type !== 'actionRequired') {
        throw new Error('Expected a form request');
      }
      render(
        createElement(ElicitationRequest, {
          actionRequiredContent: content,
          isCancelledMessage: false,
          isClicked: false,
          onSubmit: vi.fn(),
        }),
        { wrapper: IntlTestWrapper }
      );

      expect(screen.getByText('Requested by:')).toHaveTextContent(
        'Requested by: Unknown ACP server'
      );
    } finally {
      cancelAcpElicitationRequestsForSession(sessionId);
    }
    await expect(response).resolves.toEqual({ action: 'cancel' });
  });

  it('automatically reconnects after close and shares the result between callers', async () => {
    const { getAcpClient } = await import('../acpConnection');
    const firstClient = await getAcpClient();
    mockClientFactory.instances[0].resolveClosed();
    await Promise.resolve();
    const firstCaller = getAcpClient();
    const secondCaller = getAcpClient();

    await vi.advanceTimersByTimeAsync(249);
    expect(mockClientFactory.instances).toHaveLength(1);

    await vi.advanceTimersByTimeAsync(1);
    const [firstResult, secondResult] = await Promise.all([firstCaller, secondCaller]);

    expect(mockClientFactory.instances[0].client.connection.close).toHaveBeenCalledOnce();
    expect(firstResult).toBe(secondResult);
    expect(firstResult).not.toBe(firstClient);
    expect(mockClientFactory.instances).toHaveLength(2);
    expect(transport.createWebSocketStream).toHaveBeenCalledTimes(2);
  });

  it('keeps captured initialization metadata paired with its client across reconnects', async () => {
    const supported = { agentCapabilities: { _meta: { goose: { emptyExtensionSelection: {} } } } };
    const unsupported = { agentCapabilities: { _meta: { goose: {} } } };
    mockClientFactory.initialize.mockResolvedValueOnce(supported).mockResolvedValue(unsupported);
    const { getAcpConnection, reconnectAcpAfterSystemResume } = await import('../acpConnection');
    const captured = await getAcpConnection();
    reconnectAcpAfterSystemResume();
    const replacement = await getAcpConnection();
    expect(captured.initializeResponse).toBe(supported);
    expect(captured.client).toBe(mockClientFactory.instances[0].client);
    expect(replacement.initializeResponse).toBe(unsupported);
    expect(replacement.client).toBe(mockClientFactory.instances[1].client);
    expect(captured.client.connection.close).toHaveBeenCalledOnce();
  });

  it('increases the backoff after a failed reconnect attempt', async () => {
    mockClientFactory.initialize
      .mockResolvedValueOnce({})
      .mockRejectedValueOnce(new Error('server unavailable'))
      .mockResolvedValueOnce({});
    const { getAcpClient } = await import('../acpConnection');
    await getAcpClient();

    mockClientFactory.instances[0].resolveClosed();
    await Promise.resolve();
    const reconnected = getAcpClient();

    await vi.advanceTimersByTimeAsync(250);
    expect(mockClientFactory.instances).toHaveLength(2);

    await vi.advanceTimersByTimeAsync(499);
    expect(mockClientFactory.instances).toHaveLength(2);

    await vi.advanceTimersByTimeAsync(1);
    await reconnected;

    expect(mockClientFactory.instances).toHaveLength(3);
  });

  it('stops reconnecting when the Goose backend has exited', async () => {
    const { getAcpClient, subscribeToAcpRecovery } = await import('../acpConnection');
    const listener = vi.fn();
    subscribeToAcpRecovery(listener);
    await getAcpClient();

    const getAcpConnectionInfo = vi
      .fn()
      .mockRejectedValue(
        new Error(
          `Error invoking remote method 'get-acp-connection-info': ${GOOSE_SERVE_EXITED_USER_MESSAGE}`
        )
      );
    window.electron.getAcpConnectionInfo = getAcpConnectionInfo;
    mockClientFactory.instances[0].resolveClosed();
    await Promise.resolve();

    const connection = expect(getAcpClient()).rejects.toThrow(GOOSE_SERVE_EXITED_USER_MESSAGE);
    await vi.advanceTimersByTimeAsync(250);
    await connection;

    expect(listener.mock.calls).toEqual([[true], [false]]);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(getAcpConnectionInfo).toHaveBeenCalledOnce();
  });

  it('does not cache terminal recovery failures across caller retries', async () => {
    const { getAcpClient } = await import('../acpConnection');
    await getAcpClient();

    const getAcpConnectionInfo = vi
      .fn()
      .mockRejectedValue(
        new Error(
          `Error invoking remote method 'get-acp-connection-info': ${GOOSE_SERVE_EXITED_USER_MESSAGE}`
        )
      );
    window.electron.getAcpConnectionInfo = getAcpConnectionInfo;
    mockClientFactory.instances[0].resolveClosed();
    await Promise.resolve();

    const failedRecovery = expect(getAcpClient()).rejects.toThrow(GOOSE_SERVE_EXITED_USER_MESSAGE);
    await vi.advanceTimersByTimeAsync(250);
    await failedRecovery;

    await expect(getAcpClient()).rejects.toThrow(GOOSE_SERVE_EXITED_USER_MESSAGE);

    expect(getAcpConnectionInfo).toHaveBeenCalledTimes(2);
    expect(mockClientFactory.instances).toHaveLength(1);
  });

  it('reconnects immediately after system resume', async () => {
    const { getAcpClient, reconnectAcpAfterSystemResume } = await import('../acpConnection');
    await getAcpClient();
    reconnectAcpAfterSystemResume();
    const reconnected = getAcpClient();
    await reconnected;

    expect(mockClientFactory.instances[0].client.connection.close).toHaveBeenCalledOnce();
    expect(mockClientFactory.instances).toHaveLength(2);
  });

  it('does nothing on system resume before ACP has been used', async () => {
    const { reconnectAcpAfterSystemResume } = await import('../acpConnection');

    reconnectAcpAfterSystemResume();
    await Promise.resolve();

    expect(mockClientFactory.instances).toHaveLength(0);
    expect(transport.createWebSocketStream).not.toHaveBeenCalled();
  });

  it('uses normal backoff when the immediate resume attempt fails', async () => {
    mockClientFactory.initialize
      .mockResolvedValueOnce({})
      .mockRejectedValueOnce(new Error('network is not ready'))
      .mockResolvedValueOnce({});
    const { getAcpClient, reconnectAcpAfterSystemResume } = await import('../acpConnection');
    await getAcpClient();

    reconnectAcpAfterSystemResume();
    const reconnected = getAcpClient();
    await Promise.resolve();
    expect(mockClientFactory.instances).toHaveLength(2);

    await vi.advanceTimersByTimeAsync(249);
    expect(mockClientFactory.instances).toHaveLength(2);

    await vi.advanceTimersByTimeAsync(1);
    await reconnected;

    expect(mockClientFactory.instances).toHaveLength(3);
  });

  it('supersedes an older retry loop after system resume', async () => {
    const { getAcpClient, reconnectAcpAfterSystemResume } = await import('../acpConnection');
    await getAcpClient();

    mockClientFactory.instances[0].resolveClosed();
    await Promise.resolve();
    reconnectAcpAfterSystemResume();
    await getAcpClient();
    expect(mockClientFactory.instances).toHaveLength(2);

    await vi.advanceTimersByTimeAsync(250);

    expect(mockClientFactory.instances).toHaveLength(2);
  });

  it('notifies subscribers while reconnecting and after recovery', async () => {
    const { getAcpClient, subscribeToAcpRecovery } = await import('../acpConnection');
    const listener = vi.fn();
    subscribeToAcpRecovery(listener);
    await getAcpClient();

    mockClientFactory.instances[0].resolveClosed();
    await Promise.resolve();
    expect(listener).toHaveBeenCalledWith(true);

    await vi.advanceTimersByTimeAsync(250);
    await getAcpClient();

    expect(listener).toHaveBeenLastCalledWith(false);
  });
});
