import { methods, type ContentBlock, type PromptResponse } from '@agentclientprotocol/sdk/unstable';
import type {
  SteerSessionRequest_unstable,
  SteerSessionResponse_unstable,
} from '@aaif/goose-acp-client';
import type { FileAttachment, Message } from '../types/message';
import { getAcpClient, getAcpInitializeResponse } from './acpConnection';

async function checkAttachmentSupport() {
  const { agentCapabilities } = await getAcpInitializeResponse();
  const goose = agentCapabilities?._meta?.goose;
  if (!goose || typeof goose !== 'object' || !('fileAttachments' in goose)) {
    throw new Error('Update the remote goose server to attach documents');
  }
}

export async function acpPromptSession(
  sessionId: string,
  message: Message,
  attachment?: FileAttachment
): Promise<PromptResponse> {
  const client = await getAcpClient();
  if (attachment) await checkAttachmentSupport();
  return client.connection.agent.request(methods.agent.session.prompt, {
    sessionId,
    prompt: messageToAcpPromptContent(message, attachment),
  });
}

export async function acpCancelPrompt(sessionId: string): Promise<void> {
  const client = await getAcpClient();
  await client.connection.agent.notify(methods.agent.session.cancel, { sessionId });
}

export async function acpSteerSession(
  sessionId: string,
  message: Message,
  expectedRunId: string,
  attachment?: FileAttachment
): Promise<SteerSessionResponse_unstable> {
  const client = await getAcpClient();
  if (attachment) await checkAttachmentSupport();
  return client.goose.sessionSteer_unstable({
    sessionId,
    expectedRunId,
    prompt: messageToAcpPromptContent(
      message,
      attachment
    ) as unknown as SteerSessionRequest_unstable['prompt'],
  });
}

export function messageToAcpPromptContent(
  message: Message,
  attachment?: FileAttachment
): ContentBlock[] {
  const prompt: ContentBlock[] = [];

  for (const content of message.content) {
    switch (content.type) {
      case 'text':
        if (content.text.trim()) {
          prompt.push({
            type: 'text',
            text: content.text,
          });
        }
        break;
      case 'image':
        prompt.push({
          type: 'image',
          data: content.data,
          mimeType: content.mimeType,
          ...(content._meta ? { _meta: content._meta } : {}),
          ...(content.annotations ? { annotations: content.annotations } : {}),
        });
        break;
    }
  }

  if (attachment) {
    prompt.push({
      type: 'resource',
      resource: {
        uri: `goose-attachment:///${encodeURIComponent(attachment.name)}?${attachment.data === undefined ? 'ref' : 'id'}=${attachment.id}`,
        mimeType: attachment.mimeType,
        blob: attachment.data ?? '',
      },
    });
  }
  return prompt;
}
