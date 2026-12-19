import { describe, expect, it } from 'vitest';
import {
  DEFAULT_PATLEAP_URL,
  PATBEAM_WEB_PARTITION,
  PATENT_WEB_PRESETS,
  createPatentWebPresets,
  normalizeWebUrl,
} from './webUrlPolicy';

describe('normalizeWebUrl', () => {
  it('auto-prefixes http:// for localhost and 127.0.0.1 loopback addresses', () => {
    expect(normalizeWebUrl('localhost:3000')).toEqual({
      ok: true,
      url: 'http://localhost:3000/',
    });
    expect(normalizeWebUrl('localhost:3000/matters/HAL-012-EP')).toEqual({
      ok: true,
      url: 'http://localhost:3000/matters/HAL-012-EP',
    });
    expect(normalizeWebUrl('127.0.0.1:8080/login?next=%2F')).toEqual({
      ok: true,
      url: 'http://127.0.0.1:8080/login?next=%2F',
    });
    expect(normalizeWebUrl('localhost')).toEqual({
      ok: true,
      url: 'http://localhost/',
    });
  });

  it('auto-prefixes https:// for bare domains and preserves paths, queries, and ports', () => {
    expect(normalizeWebUrl('patleap.com')).toEqual({
      ok: true,
      url: 'https://patleap.com/',
    });
    expect(normalizeWebUrl('app.patleap.com')).toEqual({
      ok: true,
      url: 'https://app.patleap.com/',
    });
    expect(normalizeWebUrl('  worldwide.espacenet.com/patent/search?q=EP1234567  ')).toEqual({
      ok: true,
      url: 'https://worldwide.espacenet.com/patent/search?q=EP1234567',
    });
    expect(normalizeWebUrl('app.patleap.com:8443/jobs')).toEqual({
      ok: true,
      url: 'https://app.patleap.com:8443/jobs',
    });
  });

  it('accepts explicit http:// and https:// URLs', () => {
    expect(normalizeWebUrl('https://register.epo.org/regviewer')).toEqual({
      ok: true,
      url: 'https://register.epo.org/regviewer',
    });
    expect(normalizeWebUrl('http://localhost:5173/')).toEqual({
      ok: true,
      url: 'http://localhost:5173/',
    });
  });

  it('strictly blocks dangerous and non-web schemes', () => {
    const blockedCases = [
      'file:///etc/passwd',
      'FILE:///C:/Windows/System32/drivers/etc/hosts',
      'javascript:alert(1)',
      'JAVASCRIPT:void(0)',
      'data:text/html,<script>alert(1)</script>',
      'vbscript:msgbox(1)',
      'chrome://settings',
      'chrome-extension://abcdef/popup.html',
      'about:blank',
      'blob:https://example.com/1234',
      'ftp://files.example.com/doc.pdf',
      'mailto:attorney@firm.eu',
    ];

    for (const raw of blockedCases) {
      const result = normalizeWebUrl(raw);
      expect(result.ok, `expected "${raw}" to be blocked`).toBe(false);
    }
  });

  it('rejects empty strings, spaces, control characters, and non-hostname inputs', () => {
    expect(normalizeWebUrl('').ok).toBe(false);
    expect(normalizeWebUrl('   ').ok).toBe(false);
    expect(normalizeWebUrl('not a url').ok).toBe(false);
    expect(normalizeWebUrl('foobar').ok).toBe(false);
    expect(normalizeWebUrl('https://patleap.com/\nfoo').ok).toBe(false);
    expect(normalizeWebUrl('http:patleap.com').ok).toBe(false);
  });
});

describe('PATBEAM_WEB_PARTITION and patent presets', () => {
  it('uses the isolated persistent partition constant', () => {
    expect(PATBEAM_WEB_PARTITION).toBe('persist:patbeam-web');
  });

  it('exposes curated patent presets with valid normalized URLs', () => {
    expect(PATENT_WEB_PRESETS.map((p) => p.label)).toEqual([
      'PatLeap',
      'Espacenet',
      'EPO Register',
      'DPMAregister',
      'USPTO Patent Center',
    ]);

    for (const preset of PATENT_WEB_PRESETS) {
      const normalized = normalizeWebUrl(preset.url);
      expect(normalized.ok, `preset ${preset.label} should have a valid URL`).toBe(true);
      expect(preset.url.startsWith('https://')).toBe(true);
    }
  });

  it('supports configuring a custom PatLeap URL and falls back safely on invalid input', () => {
    const localPresets = createPatentWebPresets('localhost:3000/matters');
    expect(localPresets[0].url).toBe('http://localhost:3000/matters');

    const fallbackPresets = createPatentWebPresets('javascript:alert(1)');
    expect(fallbackPresets[0].url).toBe(DEFAULT_PATLEAP_URL);
  });
});
