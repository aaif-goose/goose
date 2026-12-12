const DEFAULT_SPELLCHECK_LANGUAGES = ['en-US', 'en-GB'] as const;

interface ParsedLocale {
  language: string;
  baseName: string;
  languageRegion?: string;
}

function stripScriptSubtag(locale: string): string {
  return locale
    .split('-')
    .filter((part) => !/^[A-Za-z]{4}$/.test(part))
    .join('-');
}

function parseLocale(rawLocale: string): ParsedLocale | undefined {
  const cleaned = rawLocale.trim().replace(/_/g, '-').split('@')[0];
  if (!cleaned) {
    return undefined;
  }

  try {
    const parsed = new Intl.Locale(cleaned);
    const language = parsed.language.toLowerCase();
    const baseName = stripScriptSubtag(parsed.baseName);
    const languageRegion = parsed.region ? `${language}-${parsed.region}` : undefined;
    return { language, baseName, languageRegion };
  } catch {
    const normalized = stripScriptSubtag(cleaned);
    const parts = normalized.split('-').filter(Boolean);
    const language = parts[0]?.toLowerCase();
    if (!language) {
      return undefined;
    }
    return {
      language,
      baseName: normalized,
      languageRegion: parts.length > 1 ? `${language}-${parts[1]}` : undefined,
    };
  }
}

function maximizeLocaleWithoutScript(baseLanguage: string): string | undefined {
  try {
    return stripScriptSubtag(new Intl.Locale(baseLanguage).maximize().toString());
  } catch {
    return undefined;
  }
}

export function resolveSpellCheckerLanguages(
  locale: string | undefined,
  availableLanguages: readonly string[]
): string[] {
  if (availableLanguages.length === 0) {
    return [];
  }

  const available = new Map(
    availableLanguages.map((language) => [language.toLowerCase(), language] as const)
  );
  const fallback = DEFAULT_SPELLCHECK_LANGUAGES.map((language) =>
    available.get(language.toLowerCase())
  ).filter((language): language is string => language !== undefined);

  const parsed = locale ? parseLocale(locale) : undefined;
  if (parsed) {
    if (parsed.baseName.includes('-')) {
      const exactMatch = available.get(parsed.baseName.toLowerCase());
      if (exactMatch) {
        return [exactMatch];
      }
      if (parsed.languageRegion) {
        const regionMatch = available.get(parsed.languageRegion.toLowerCase());
        if (regionMatch) {
          return [regionMatch];
        }
      }
    } else if (parsed.language === 'en' && fallback.length > 0) {
      return fallback;
    }

    const maximized = maximizeLocaleWithoutScript(parsed.language);
    if (maximized) {
      const regionalMatch = available.get(maximized.toLowerCase());
      if (regionalMatch) {
        return [regionalMatch];
      }
    }

    const baseMatch = available.get(parsed.language);
    if (baseMatch) {
      return [baseMatch];
    }
  }

  return fallback;
}
