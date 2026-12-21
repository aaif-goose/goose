import { describe, expect, it, vi } from 'vitest';
import {
  buildPatbeamOpenUrl,
  classifyAppLink,
  parsePatbeamOpenUrl,
  routeAppLink,
} from './patbeamLinkRouter';

describe('parsePatbeamOpenUrl', () => {
  it('parses a complete patbeam://open URL with spaces, parentheses, page, quote, para, and anchor', () => {
    const sha = 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90';
    const raw =
      'patbeam://open?doc=Prior%20Art%2FD1%20(WO%202016-041573%20A1).pdf' +
      `&sha=${sha}` +
      '&page=7' +
      '&quote=ceramic%20carrier%20(12)%20with%20a%20slit' +
      '&para=1A2B3C4D' +
      '&anchor=a_01J9XYZABC123';

    const result = parsePatbeamOpenUrl(raw);
    expect(result).toEqual({
      ok: true,
      target: {
        doc: 'Prior Art/D1 (WO 2016-041573 A1).pdf',
        sha,
        page: 7,
        quote: 'ceramic carrier (12) with a slit',
        para: '1A2B3C4D',
        anchor: 'a_01J9XYZABC123',
      },
    });
  });

  it('parses minimal URLs with only doc and handles + encoded spaces', () => {
    const result = parsePatbeamOpenUrl('patbeam://open?doc=Art.+94(3)+communication.pdf');
    expect(result).toEqual({
      ok: true,
      target: {
        doc: 'Art. 94(3) communication.pdf',
      },
    });
  });

  it('round-trips cleanly via buildPatbeamOpenUrl', () => {
    const target = {
      doc: 'Prior Art/D1 (EP 1234567 B1).pdf',
      sha: 'deadbeef01234567',
      page: 12,
      quote: 'the sensing element (14)',
      para: '[0042]',
      anchor: 'ann-01J9K8',
    };
    const url = buildPatbeamOpenUrl(target);
    expect(parsePatbeamOpenUrl(url)).toEqual({ ok: true, target });
  });

  it('rejects path traversal attempts (raw and percent-encoded)', () => {
    expect(parsePatbeamOpenUrl('patbeam://open?doc=../secret.pdf').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=prior-art/../../etc/passwd').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=%2e%2e%2fsecret.pdf').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=./claims.docx').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=folder\\..\\secret.pdf').ok).toBe(false);
  });

  it('rejects absolute paths on POSIX and Windows', () => {
    expect(parsePatbeamOpenUrl('patbeam://open?doc=/etc/passwd').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=%2FUsers%2Fattorney%2Ffile.pdf').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=C:/Users/attorney/claims.docx').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=C:\\Users\\attorney\\claims.docx').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=\\\\server\\share\\file.pdf').ok).toBe(false);
  });

  it('rejects internal .patbeam paths regardless of casing or nesting', () => {
    expect(parsePatbeamOpenUrl('patbeam://open?doc=.patbeam/matter.json').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=.patbeam/annotations/a_1.json').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=sub/.patbeam/jobs/j1.json').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=.PATBEAM/matter.json').ok).toBe(false);
  });

  it('rejects invalid page numbers', () => {
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&page=0').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&page=-3').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&page=2.5').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&page=abc').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&page=').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&page=1abc').ok).toBe(false);
  });

  it('rejects invalid annotation IDs and malformed SHAs', () => {
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&anchor=../evil').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&anchor=a/b').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&anchor=.hidden').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&anchor=').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&anchor=<script>').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&sha=not-hex!').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?doc=D1.pdf&sha=abc').ok).toBe(false);
  });

  it('rejects non-open patbeam actions and missing doc parameter', () => {
    expect(parsePatbeamOpenUrl('patbeam://exec?doc=D1.pdf').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open?page=3').ok).toBe(false);
    expect(parsePatbeamOpenUrl('patbeam://open/extra?doc=D1.pdf').ok).toBe(false);
  });
});

describe('classifyAppLink', () => {
  it('routes valid patbeam://open URLs to patbeam-open', () => {
    const classified = classifyAppLink('patbeam://open?doc=D1%20WO%202016.pdf&page=4');
    expect(classified).toEqual({
      kind: 'patbeam-open',
      target: {
        doc: 'D1 WO 2016.pdf',
        page: 4,
      },
    });
  });

  it('routes https:// and http:// URLs to external-web', () => {
    expect(classifyAppLink('https://worldwide.espacenet.com/patent/search?q=EP1234567')).toEqual({
      kind: 'external-web',
      url: 'https://worldwide.espacenet.com/patent/search?q=EP1234567',
    });
    expect(classifyAppLink('http://localhost:3000/matters')).toEqual({
      kind: 'external-web',
      url: 'http://localhost:3000/matters',
    });
  });

  it('blocks javascript:, file:, data:, vbscript:, and unknown schemes', () => {
    expect(classifyAppLink('javascript:alert(1)').kind).toBe('blocked');
    expect(classifyAppLink('JAVASCRIPT:void(0)').kind).toBe('blocked');
    expect(classifyAppLink('file:///etc/passwd').kind).toBe('blocked');
    expect(classifyAppLink('data:text/html,<script>alert(1)</script>').kind).toBe('blocked');
    expect(classifyAppLink('vbscript:msgbox(1)').kind).toBe('blocked');
    expect(classifyAppLink('ftp://example.com/file.pdf').kind).toBe('blocked');
    expect(classifyAppLink('chrome://settings').kind).toBe('blocked');
    expect(classifyAppLink('not-a-valid-url').kind).toBe('blocked');
  });

  it('blocks invalid patbeam://open URLs with the validation reason', () => {
    const classified = classifyAppLink('patbeam://open?doc=../secret.pdf');
    expect(classified.kind).toBe('blocked');
    if (classified.kind === 'blocked') {
      expect(classified.reason).toContain('traversal');
    }
  });
});

describe('routeAppLink', () => {
  it('dispatches patbeam://open links to onOpenPassage and external links to onOpenExternal', async () => {
    const onOpenPassage = vi.fn();
    const onOpenExternal = vi.fn().mockResolvedValue('opened');

    const passageRes = await routeAppLink('patbeam://open?doc=Claims.docx&para=1A2B3C4D', {
      onOpenPassage,
      onOpenExternal,
    });
    expect(passageRes).toEqual({ status: 'success' });
    expect(onOpenPassage).toHaveBeenCalledWith({ doc: 'Claims.docx', para: '1A2B3C4D' });
    expect(onOpenExternal).not.toHaveBeenCalled();

    const webRes = await routeAppLink('https://register.epo.org/', {
      onOpenPassage,
      onOpenExternal,
    });
    expect(webRes).toEqual({ status: 'success' });
    expect(onOpenExternal).toHaveBeenCalledWith('https://register.epo.org/');

    const blockedRes = await routeAppLink('javascript:alert(1)', {
      onOpenPassage,
      onOpenExternal,
    });
    expect(blockedRes.status).toBe('error');
  });
});
