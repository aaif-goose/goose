import { describe, expect, it, vi } from 'vitest';
import type { Message } from '../../types/message';
import { acpPromptSession, messageToAcpPromptContent } from '../prompt';

describe('messageToAcpPromptContent', () => {
  it('converts text and image content into ACP prompt blocks', () => {
    const message: Message = {
      id: 'message-1',
      role: 'user',
      created: 123,
      content: [
        { type: 'text', text: 'Describe this' },
        {
          type: 'image',
          data: 'abc123',
          mimeType: 'image/png',
          _meta: { source: 'acp' },
          annotations: { priority: 0.5 },
        },
      ],
      metadata: { userVisible: true, agentVisible: true },
    };

    expect(messageToAcpPromptContent(message)).toEqual([
      { type: 'text', text: 'Describe this' },
      {
        type: 'image',
        data: 'abc123',
        mimeType: 'image/png',
        _meta: { source: 'acp' },
        annotations: { priority: 0.5 },
      },
    ]);
  });

  it('omits empty text content and unsupported content blocks', () => {
    const message: Message = {
      id: 'message-1',
      role: 'user',
      created: 123,
      content: [
        { type: 'text', text: '   ' },
        {
          type: 'toolResponse',
          id: 'tool-1',
          toolResult: { status: 'success', value: [] },
        },
      ],
      metadata: { userVisible: true, agentVisible: true },
    } as Message;

    expect(messageToAcpPromptContent(message)).toEqual([]);
  });
});

const client = vi.hoisted(() => ({ request: vi.fn(), init: vi.fn() }));
vi.mock('../acpConnection', () => ({
  getAcpInitializeResponse: client.init,
  getAcpClient: async () => ({ connection: { agent: { request: client.request } } }),
}));

describe('document transport', () => {
  const attachment = { name: 'my #1.pdf', mimeType: 'application/pdf', data: 'JVBERg==' };
  const message: Message = {
    role: 'user',
    created: 1,
    content: [{ type: 'text', text: '/client/my #1.pdf' }],
    metadata: { userVisible: true, agentVisible: true },
  };
  it('keeps pasted paths as plain text and sends only the selected file as an ACP resource', () => {
    expect(messageToAcpPromptContent(message)).toEqual(message.content);
    expect(messageToAcpPromptContent(message, attachment)).toEqual([
      ...message.content,
      {
        type: 'resource',
        resource: {
          uri: 'goose-attachment:///my%20%231.pdf',
          mimeType: 'application/pdf',
          blob: 'JVBERg==',
        },
      },
    ]);
  });
  it('does not silently drop a document on a server that only handles embedded text', async () => {
    client.init.mockResolvedValueOnce({
      agentCapabilities: { promptCapabilities: { embeddedContext: true } },
    });
    await expect(acpPromptSession('s', message, attachment)).rejects.toThrow(
      'Update the remote goose server'
    );
    expect(client.request).not.toHaveBeenCalled();
    client.init.mockResolvedValueOnce({
      agentCapabilities: { _meta: { goose: { fileAttachments: {} } } },
    });
    await acpPromptSession('s', message, attachment);
    expect(client.request).toHaveBeenCalledWith(expect.anything(), {
      sessionId: 's',
      prompt: messageToAcpPromptContent(message, attachment),
    });
  });
});
