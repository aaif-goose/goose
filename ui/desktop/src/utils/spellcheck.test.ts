import { describe, expect, it } from 'vitest';
import { resolveSpellCheckerLanguages } from './spellcheck';

const ELECTRON_AVAILABLE_LANGUAGES = [
  'af',
  'bg',
  'ca',
  'cs',
  'cy',
  'da',
  'de',
  'de-DE',
  'el',
  'en',
  'en-AU',
  'en-CA',
  'en-GB',
  'en-GB-oxendict',
  'en-US',
  'es',
  'es-419',
  'es-AR',
  'es-ES',
  'es-MX',
  'es-US',
  'et',
  'fa',
  'fo',
  'fr',
  'fr-FR',
  'gl',
  'he',
  'hi',
  'hr',
  'hu',
  'hy',
  'id',
  'it',
  'it-IT',
  'ko',
  'lt',
  'lv',
  'nb',
  'nl',
  'pl',
  'pt',
  'pt-BR',
  'pt-PT',
  'ro',
  'ru',
  'sh',
  'sk',
  'sl',
  'sq',
  'sr',
  'sv',
  'ta',
  'tg',
  'tr',
  'uk',
  'vi',
];

describe('resolveSpellCheckerLanguages', () => {
  it('resolves bare UI locales to regional Hunspell dictionaries when available', () => {
    expect(resolveSpellCheckerLanguages('es', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['es-ES']);
    expect(resolveSpellCheckerLanguages('fr', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['fr-FR']);
    expect(resolveSpellCheckerLanguages('de', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['de-DE']);
    expect(resolveSpellCheckerLanguages('it', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['it-IT']);
    expect(resolveSpellCheckerLanguages('pt', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['pt-BR']);
  });

  it('preserves en-US and en-GB for bare English UI locale', () => {
    expect(resolveSpellCheckerLanguages('en', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-US',
      'en-GB',
    ]);
  });

  it('preserves explicit regional locales when supported', () => {
    expect(resolveSpellCheckerLanguages('es-MX', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['es-MX']);
    expect(resolveSpellCheckerLanguages('en-GB', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['en-GB']);
    expect(resolveSpellCheckerLanguages('pt-PT', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['pt-PT']);
  });

  it('falls back to maximized regional dictionary for unlisted regional variants', () => {
    expect(resolveSpellCheckerLanguages('es-CO', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['es-ES']);
    expect(resolveSpellCheckerLanguages('de-AT', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['de-DE']);
  });

  it('falls back to base language dictionaries when Electron has no regional variant', () => {
    expect(resolveSpellCheckerLanguages('nl', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['nl']);
    expect(resolveSpellCheckerLanguages('ru', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['ru']);
    expect(resolveSpellCheckerLanguages('tr', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['tr']);
    expect(resolveSpellCheckerLanguages('ko', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['ko']);
    expect(resolveSpellCheckerLanguages('hi', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['hi']);
    expect(resolveSpellCheckerLanguages('id', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['id']);
    expect(resolveSpellCheckerLanguages('vi', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['vi']);
  });

  it('normalizes underscores, script subtags, Unicode extensions, and POSIX modifiers', () => {
    expect(resolveSpellCheckerLanguages('es_MX', ELECTRON_AVAILABLE_LANGUAGES)).toEqual(['es-MX']);
    expect(resolveSpellCheckerLanguages('es-Latn-ES', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'es-ES',
    ]);
    expect(resolveSpellCheckerLanguages('es_ES@euro', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'es-ES',
    ]);
    expect(resolveSpellCheckerLanguages('en-GB-u-hc-h23', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-GB',
    ]);
    expect(
      resolveSpellCheckerLanguages('es-Latn-ES-u-ca-gregory', ELECTRON_AVAILABLE_LANGUAGES)
    ).toEqual(['es-ES']);
    expect(
      resolveSpellCheckerLanguages('en-GB-oxendict-u-hc-h23', ELECTRON_AVAILABLE_LANGUAGES)
    ).toEqual(['en-GB-oxendict']);
    expect(resolveSpellCheckerLanguages('en-u-hc-h23', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-US',
      'en-GB',
    ]);
  });

  it('falls back to English defaults for unsupported or missing locales', () => {
    expect(resolveSpellCheckerLanguages(undefined, ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-US',
      'en-GB',
    ]);
    expect(resolveSpellCheckerLanguages('zh-CN', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-US',
      'en-GB',
    ]);
    expect(resolveSpellCheckerLanguages('ja', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-US',
      'en-GB',
    ]);
    expect(resolveSpellCheckerLanguages('   ', ELECTRON_AVAILABLE_LANGUAGES)).toEqual([
      'en-US',
      'en-GB',
    ]);
  });

  it('returns empty array when no spellchecker dictionaries are available (e.g. macOS)', () => {
    expect(resolveSpellCheckerLanguages('es', [])).toEqual([]);
  });
});
