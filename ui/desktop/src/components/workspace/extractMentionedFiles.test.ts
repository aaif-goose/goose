import { describe, expect, it } from 'vitest';
import type { Message } from '../../types/message';
import type { WorkspaceDocumentSummary } from '../../utils/workspaceDocuments';
import {
  extractMentionedWorkspaceDocuments,
  extractSourceChips,
} from './extractMentionedFiles';

describe('extractSourceChips', () => {
  it('extracts Markdown links with nested brackets and percent-encoded parentheses in quotes', () => {
    const markdown = [
      'Feature (b) is disclosed in [D1, [0042]](patbeam://open?doc=D1.pdf&page=4&quote=sensor%20%28optical%29%20assembly&sha=abc123def456&para=%5B0042%5D&anchor=a_01ARZ3NDEKTSV4RRFFQ69G5FAV).',
      'Compare with [Prior art D2, [0018]-[0020]](patbeam://open?doc=prior_art/D2.pdf&page=7&quote=threshold%20%28T%20%3E%2010%29).',
    ].join('\n\n');

    const chips = extractSourceChips(markdown);

    expect(chips).toEqual([
      {
        rawUrl:
          'patbeam://open?doc=D1.pdf&page=4&quote=sensor%20%28optical%29%20assembly&sha=abc123def456&para=%5B0042%5D&anchor=a_01ARZ3NDEKTSV4RRFFQ69G5FAV',
        label: 'D1, [0042]',
        doc: 'D1.pdf',
        sha: 'abc123def456',
        page: 4,
        quote: 'sensor (optical) assembly',
        para: '[0042]',
        anchor: 'a_01ARZ3NDEKTSV4RRFFQ69G5FAV',
      },
      {
        rawUrl: 'patbeam://open?doc=prior_art/D2.pdf&page=7&quote=threshold%20%28T%20%3E%2010%29',
        label: 'Prior art D2, [0018]-[0020]',
        doc: 'prior_art/D2.pdf',
        page: 7,
        quote: 'threshold (T > 10)',
      },
    ]);
  });

  it('extracts bare patbeam://open?... URLs and strips surrounding prose punctuation', () => {
    const markdown = [
      'See patbeam://open?doc=prior_art/D1.pdf&page=4&quote=valve%20%28primary%29.',
      'Also referenced in (patbeam://open?doc=claims/ClaimSet.docx&para=%5B0012%5D).',
      'And inline code: `patbeam://open?doc=Communication.pdf&page=2`.',
    ].join('\n');

    const chips = extractSourceChips(markdown);

    expect(chips).toEqual([
      {
        rawUrl: 'patbeam://open?doc=prior_art/D1.pdf&page=4&quote=valve%20%28primary%29',
        label: 'D1.pdf, p. 4',
        doc: 'prior_art/D1.pdf',
        page: 4,
        quote: 'valve (primary)',
      },
      {
        rawUrl: 'patbeam://open?doc=claims/ClaimSet.docx&para=%5B0012%5D',
        label: 'ClaimSet.docx, [0012]',
        doc: 'claims/ClaimSet.docx',
        para: '[0012]',
      },
      {
        rawUrl: 'patbeam://open?doc=Communication.pdf&page=2',
        label: 'Communication.pdf, p. 2',
        doc: 'Communication.pdf',
        page: 2,
      },
    ]);
  });

  it('deduplicates identical targets and upgrades bare fallback labels when a Markdown label appears', () => {
    const markdown = [
      'Bare first: patbeam://open?doc=D1.pdf&page=4&quote=optical%20sensor.',
      'Repeated with label: [D1, [0042]](patbeam://open?doc=D1.pdf&page=4&quote=optical%20sensor).',
      'Exact duplicate label: [D1 again](patbeam://open?doc=D1.pdf&page=4&quote=optical%20sensor).',
      'Different page stays separate: [D1, p. 5](patbeam://open?doc=D1.pdf&page=5).',
    ].join('\n');

    const chips = extractSourceChips(markdown);

    expect(chips).toHaveLength(2);
    expect(chips[0]).toEqual({
      rawUrl: 'patbeam://open?doc=D1.pdf&page=4&quote=optical%20sensor',
      label: 'D1, [0042]',
      doc: 'D1.pdf',
      page: 4,
      quote: 'optical sensor',
    });
    expect(chips[1]).toEqual({
      rawUrl: 'patbeam://open?doc=D1.pdf&page=5',
      label: 'D1, p. 5',
      doc: 'D1.pdf',
      page: 5,
    });
  });

  it('strictly rejects traversal, absolute, .patbeam, and malformed patbeam://open links', () => {
    const markdown = [
      '[Escape](patbeam://open?doc=../../etc/passwd&page=1)',
      'Bare escape: patbeam://open?doc=../../etc/passwd',
      'Encoded escape: patbeam://open?doc=%2e%2e%2f%2e%2e%2fetc%2fpasswd',
      'Absolute POSIX: [Root](patbeam://open?doc=/etc/passwd)',
      'Absolute Windows: [Win](patbeam://open?doc=C:%5CWindows%5Cwin.ini)',
      'Internal metadata: [Matter](patbeam://open?doc=.patbeam/matter.json)',
      'Internal metadata uppercase: [Matter](patbeam://open?doc=.PATBEAM/annotations/a_1.json)',
      'Bad anchor traversal: [Anchor](patbeam://open?doc=D1.pdf&anchor=../matter)',
      'Invalid page zero: [Zero](patbeam://open?doc=D1.pdf&page=0)',
      'Invalid page text: [NaN](patbeam://open?doc=D1.pdf&page=abc)',
      'Missing doc: [NoDoc](patbeam://open?page=3)',
      'Valid link survives: [D1, p. 3](patbeam://open?doc=./D1.pdf&page=3)',
    ].join('\n');

    const chips = extractSourceChips(markdown);

    expect(chips).toEqual([
      {
        rawUrl: 'patbeam://open?doc=./D1.pdf&page=3',
        label: 'D1, p. 3',
        doc: 'D1.pdf',
        page: 3,
      },
    ]);
  });

  it('keeps existing extractMentionedWorkspaceDocuments behavior intact', () => {
    const workspaceFiles: WorkspaceDocumentSummary[] = [
      {
        path: '/matter/D1.pdf',
        relativePath: 'D1.pdf',
        name: 'D1.pdf',
        ext: '.pdf',
        kind: 'pdf',
        size: 1024,
        mtimeMs: 1_700_000_000_000,
      },
    ];
    const message = {
      id: 'msg-1',
      role: 'assistant',
      created: 1_700_000_000,
      content: [{ type: 'text', text: 'Please inspect `D1.pdf` for claim 1.' }],
    } as unknown as Message;

    const mentioned = extractMentionedWorkspaceDocuments(message, workspaceFiles, '/matter');
    expect(mentioned).toEqual(workspaceFiles);
  });
});
