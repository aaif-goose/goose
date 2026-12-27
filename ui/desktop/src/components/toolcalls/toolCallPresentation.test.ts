import { describe, expect, it } from 'vitest';
import type { ToolRequestMessageContent } from '../../types/message';
import {
  extractToolCallInfo,
  formatToolCallLabel,
  formatWorkspacePath,
  prettyPrintToolText,
  summarizeWorkGroup,
} from './toolCallPresentation';

function makeRequest(
  name: string,
  args: Record<string, unknown> = {},
  metadata?: Record<string, unknown>
): ToolRequestMessageContent {
  return {
    type: 'toolRequest',
    id: 'req-1',
    toolCall: { status: 'success', value: { name, arguments: args } },
    ...(metadata ? { metadata } : {}),
  };
}

describe('formatWorkspacePath', () => {
  it('shortens paths relative to workingDir', () => {
    expect(formatWorkspacePath('/repo/matter/src/claims.md', '/repo/matter')).toBe('src/claims.md');
    expect(formatWorkspacePath('/repo/matter', '/repo/matter')).toBe('.');
  });

  it('shortens home directory paths outside workingDir', () => {
    expect(
      formatWorkspacePath('/Users/alice/.gemini/antigravity-cli/mcp/patbeam.json', '/repo/matter')
    ).toBe('~/.gemini/antigravity-cli/mcp/patbeam.json');
  });
});

describe('formatToolCallLabel', () => {
  it('formats file reads with semantic verb and workspace-relative path', () => {
    const info = extractToolCallInfo(
      makeRequest(
        'File .gemini/antigravity-cli/mcp/patbeam.json',
        { Path: '/Users/alice/.gemini/antigravity-cli/mcp/patbeam.json' },
        { kind: 'read', title: 'File .gemini/antigravity-cli/mcp/patbeam.json' }
      )
    )!;

    const done = formatToolCallLabel(info, 'success');
    expect(done.action).toBe('read');
    expect(done.verb).toBe('Read');
    expect(done.filePath).toBe('~/.gemini/antigravity-cli/mcp/patbeam.json');

    const loading = formatToolCallLabel(info, 'loading');
    expect(loading.verb).toBe('Reading');
  });

  it('formats MCP calls with clean action and server secondary label', () => {
    const info = extractToolCallInfo(
      makeRequest(
        'list_resources',
        { ServerName: 'patbeam-patent-data' },
        { title: 'Run list Resources' }
      )
    )!;

    const label = formatToolCallLabel(info, 'success');
    expect(label.action).toBe('mcp');
    expect(label.subject).toBe('List resources');
    expect(label.secondary).toBe('patbeam-patent-data');
    expect(label.fullText).toBe('List resources · patbeam-patent-data');
  });

  it('formats shell commands cleanly without redundant key prefix', () => {
    const info = extractToolCallInfo(
      makeRequest('developer__shell', { command: 'pnpm run typecheck' })
    )!;

    const label = formatToolCallLabel(info, 'success');
    expect(label.action).toBe('command');
    expect(label.fullText).toBe('Ran pnpm run typecheck');
  });
});

describe('summarizeWorkGroup', () => {
  it('combines file reads and MCP servers into a natural summary', () => {
    const result = summarizeWorkGroup([
      { kind: 'thinking', action: 'thinking', status: 'success' },
      { kind: 'tool', action: 'read', status: 'success', filePath: 'a.json' },
      { kind: 'tool', action: 'mcp', status: 'success', serverName: 'patbeam-patent-data' },
      { kind: 'thinking', action: 'thinking', status: 'success' },
    ]);

    expect(result.summary).toBe('Read 1 file and used patbeam-patent-data');
    expect(result.hasFailure).toBe(false);
    expect(result.isRunning).toBe(false);
  });

  it('deduplicates repeated reads of the same file and tracks failure', () => {
    const result = summarizeWorkGroup([
      { kind: 'tool', action: 'read', status: 'success', filePath: 'claims.md' },
      { kind: 'tool', action: 'read', status: 'success', filePath: 'claims.md' },
      { kind: 'tool', action: 'command', status: 'error' },
    ]);

    expect(result.summary).toBe('Read 1 file and ran 1 command');
    expect(result.hasFailure).toBe(true);
  });
});

describe('prettyPrintToolText', () => {
  it('pretty-prints JSON text and preserves plain text', () => {
    expect(prettyPrintToolText('{"a":1,"b":2}')).toBe('{\n  "a": 1,\n  "b": 2\n}');
    expect(prettyPrintToolText('plain text')).toBe('plain text');
  });
});
