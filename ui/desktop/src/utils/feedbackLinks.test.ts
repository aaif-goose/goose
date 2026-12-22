import { describe, expect, it } from 'vitest';
import { reportBugUrl, requestFeatureUrl } from './feedbackLinks';

describe('feedback links', () => {
  it.each([reportBugUrl(), requestFeatureUrl()])('open PatBeam and warn that the page is public', (link) => {
    const url = new URL(link);
    expect(url.origin + url.pathname).toBe('https://github.com/flowleap-ai/patbeam/issues/new');
    expect(url.searchParams.get('body')).toMatch(/^⚠️ \*\*This page is public\.\*\*/);
  });

  it('gives only the system in a bug report', () => {
    const body = new URL(
      reportBugUrl({ os: 'macOS 26 arm64', version: '1.0', extensions: 'patbeam', model: 'a - b' })
    ).searchParams.get('body');
    expect(body).toContain('macOS 26 arm64');
    expect(body).toContain('**Provider & Model:** a - b');
  });
});
