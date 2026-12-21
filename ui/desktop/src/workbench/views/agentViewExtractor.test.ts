import { describe, expect, it } from 'vitest';
import type {
  Message,
  ToolRequestMessageContent,
  ToolResponseMessageContent,
} from '../../types/message';
import {
  deriveViewTitle,
  extractAgentViewFromToolCall,
  extractAgentViewsFromMessages,
  inferExtensionFromResourceUri,
  viewDescriptorFromGooseApp,
} from './agentViewExtractor';

describe('agentViewExtractor', () => {
  it('derives clean human-readable titles from ui:// URIs and fallback names', () => {
    expect(deriveViewTitle('ui://apps/claim-chart')).toBe('Claim Chart');
    expect(deriveViewTitle('ui://apps/d1_prior_art_matrix.html')).toBe('D1 Prior Art Matrix');
    expect(deriveViewTitle('ui://autovisualiser/barChart')).toBe('Bar Chart');
    expect(deriveViewTitle('not-a-url', 'claim_comparison')).toBe('Claim Comparison');
  });

  it('infers extension names from ui:// resource URIs', () => {
    expect(inferExtensionFromResourceUri('ui://apps/claim-chart')).toBe('apps');
    expect(inferExtensionFromResourceUri('ui://autovisualiser/chart')).toBe('autovisualiser');
    expect(inferExtensionFromResourceUri('invalid')).toBe('apps');
  });

  it('extracts MCP App views carrying _meta.ui.resourceUri', () => {
    const request = {
      type: 'toolRequest',
      id: 'call_1',
      toolCall: {
        status: 'success',
        value: {
          name: 'autovisualiser__show_chart',
          arguments: { title: 'Claim Coverage' },
        },
      },
    } as unknown as ToolRequestMessageContent;

    const response = {
      type: 'toolResponse',
      id: 'call_1',
      toolResult: {
        status: 'success',
        value: {
          content: [{ type: 'text', text: 'Chart ready' }],
          isError: false,
          _meta: {
            ui: { resourceUri: 'ui://autovisualiser/claim-chart' },
            extensionName: 'autovisualiser',
            toolName: 'autovisualiser__show_chart',
          },
        },
      },
    } as unknown as ToolResponseMessageContent;

    const view = extractAgentViewFromToolCall(request, response, 'sess-1');
    expect(view).toMatchObject({
      toolCallId: 'call_1',
      resourceUri: 'ui://autovisualiser/claim-chart',
      extensionName: 'autovisualiser',
      sessionId: 'sess-1',
      toolName: 'show_chart',
      toolInput: { arguments: { title: 'Claim Coverage' } },
      title: 'Claim Chart',
    });
  });

  it('extracts Goose App views from apps__create_app and apps__iterate_app responses', () => {
    const createReq = {
      type: 'toolRequest',
      id: 'call_create',
      toolCall: {
        status: 'success',
        value: {
          name: 'apps__create_app',
          arguments: { prd: 'Build a claim chart' },
        },
      },
    } as unknown as ToolRequestMessageContent;

    const createRes = {
      type: 'toolResponse',
      id: 'call_create',
      toolResult: {
        status: 'success',
        value: {
          content: [
            {
              type: 'text',
              text: "Created app 'claim-1-vs-d1'! It should have automatically opened in a new window.",
            },
          ],
          isError: false,
        },
      },
    } as unknown as ToolResponseMessageContent;

    const created = extractAgentViewFromToolCall(createReq, createRes, 'sess-2');
    expect(created).toMatchObject({
      toolCallId: 'call_create',
      resourceUri: 'ui://apps/claim-1-vs-d1',
      extensionName: 'apps',
      sessionId: 'sess-2',
      toolName: 'create_app',
      title: 'Claim 1 Vs D1',
    });

    const iterateReq = {
      type: 'toolRequest',
      id: 'call_iterate',
      toolCall: {
        status: 'success',
        value: {
          name: 'apps__iterate_app',
          arguments: { name: 'claim-1-vs-d1', feedback: 'Add D2 column' },
        },
      },
    } as unknown as ToolRequestMessageContent;

    const iterateRes = {
      type: 'toolResponse',
      id: 'call_iterate',
      toolResult: {
        status: 'success',
        value: {
          content: [{ type: 'text', text: 'App refreshed successfully.' }],
          isError: false,
        },
      },
    } as unknown as ToolResponseMessageContent;

    const updated = extractAgentViewFromToolCall(iterateReq, iterateRes, 'sess-2');
    expect(updated).toMatchObject({
      toolCallId: 'call_iterate',
      resourceUri: 'ui://apps/claim-1-vs-d1',
      extensionName: 'apps',
      toolName: 'iterate_app',
    });
  });

  it('ignores errored or incomplete tool responses', () => {
    const req = {
      type: 'toolRequest',
      id: 'call_err',
      toolCall: {
        status: 'success',
        value: { name: 'apps__create_app', arguments: {} },
      },
    } as unknown as ToolRequestMessageContent;

    const errRes = {
      type: 'toolResponse',
      id: 'call_err',
      toolResult: {
        status: 'success',
        value: {
          content: [{ type: 'text', text: "Created app 'broken'" }],
          isError: true,
        },
      },
    } as unknown as ToolResponseMessageContent;

    expect(extractAgentViewFromToolCall(req, undefined, 'sess-1')).toBeNull();
    expect(extractAgentViewFromToolCall(req, errRes, 'sess-1')).toBeNull();
  });

  it('pairs tool requests and responses across messages in chronological order', () => {
    const messages = [
      {
        id: 'm1',
        role: 'assistant',
        created: 1,
        metadata: { userVisible: true, agentVisible: true },
        content: [
          {
            type: 'toolRequest',
            id: 'tc-1',
            toolCall: {
              status: 'success',
              value: { name: 'apps__create_app', arguments: {} },
            },
          },
        ],
      },
      {
        id: 'm2',
        role: 'user',
        created: 2,
        metadata: { userVisible: true, agentVisible: true },
        content: [
          {
            type: 'toolResponse',
            id: 'tc-1',
            toolResult: {
              status: 'success',
              value: {
                content: [{ type: 'text', text: "Created app 'feature-matrix'!" }],
                isError: false,
              },
            },
          },
        ],
      },
    ] as unknown as Message[];

    const views = extractAgentViewsFromMessages(messages, 'sess-3');
    expect(views).toHaveLength(1);
    expect(views[0].resourceUri).toBe('ui://apps/feature-matrix');
    expect(views[0].toolCallId).toBe('tc-1');
  });

  it('converts a GooseApp into an AgentViewDescriptor', () => {
    const descriptor = viewDescriptorFromGooseApp(
      {
        uri: 'ui://apps/claim-matrix',
        name: 'claim-matrix',
        description: 'Feature comparison across D1-D3',
        mimeType: 'text/html;profile=mcp-app',
        text: '<html><body>Chart</body></html>',
        mcpServers: ['apps'],
      },
      'sess-9'
    );

    expect(descriptor).toEqual({
      resourceUri: 'ui://apps/claim-matrix',
      extensionName: 'apps',
      sessionId: 'sess-9',
      cachedHtml: '<html><body>Chart</body></html>',
      title: 'Claim Matrix',
      description: 'Feature comparison across D1-D3',
      gooseApp: {
        uri: 'ui://apps/claim-matrix',
        name: 'claim-matrix',
        description: 'Feature comparison across D1-D3',
        mimeType: 'text/html;profile=mcp-app',
        text: '<html><body>Chart</body></html>',
        mcpServers: ['apps'],
      },
    });
  });
});
