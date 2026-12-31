import { describe, expect, it, vi } from 'vitest';
import { getEditableContent, withAttachmentLabel, type Message } from '../../types/message';
import { acpPromptSession, messageToAcpPromptContent } from '../prompt';

it('recalls only editable text from a command sent with a document', () => {
  const message: Message = {
    id: 'command',
    role: 'user',
    created: 123,
    content: [{ type: 'text', text: '/clear' }],
    metadata: { userVisible: true, agentVisible: true },
  };
  const doc = { id: 'file', name: 'report.pdf', mimeType: 'application/pdf' };
  const sent = withAttachmentLabel(message, doc);
  expect(getEditableContent(sent).textContent).toBe('/clear');
  expect(
    getEditableContent(withAttachmentLabel({ ...message, content: [] }, doc)).textContent
  ).toBe('');
  expect(
    getEditableContent({
      ...message,
      content: [{ type: 'text', text: 'Attached file: report.pdf' }],
    }).textContent
  ).toBe('Attached file: report.pdf');
});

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
  const attachment = {
    id: '55fbc75a-76e9-4bb2-a7f9-607cd6d67dd1',
    name: 'my #1.pdf',
    mimeType: 'application/pdf',
    data: 'JVBERg==',
  };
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
          uri: 'goose-attachment:///my%20%231.pdf?id=55fbc75a-76e9-4bb2-a7f9-607cd6d67dd1',
          mimeType: 'application/pdf',
          blob: 'JVBERg==',
        },
      },
    ]);
  });
  it('sends a reference instead of uploading again on edit', () => {
    const { id, name, mimeType } = attachment;
    expect(messageToAcpPromptContent(message, { id, name, mimeType })[1]).toEqual({
      type: 'resource',
      resource: { uri: `goose-attachment:///my%20%231.pdf?ref=${id}`, mimeType, blob: '' },
    });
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
