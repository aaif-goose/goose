const DEFAULT_SPELLCHECK_LANGUAGES = ['en-US', 'en-GB'] as const;

function stripScriptSubtag(locale: string): string {
  return locale
    .split('-')
    .filter((part) => !/^[A-Za-z]{4}$/.test(part))
    .join('-');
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

  if (locale) {
    const normalized = stripScriptSubtag(locale.trim().replace(/_/g, '-').split('@')[0]);
    const parts = normalized.split('-').filter(Boolean);
    const base = parts[0]?.toLowerCase();

    if (base) {
      if (parts.length > 1) {
        const exactRegional = available.get(normalized.toLowerCase());
        if (exactRegional) {
          return [exactRegional];
        }
      } else if (base === 'en' && fallback.length > 0) {
        return fallback;
      }

      const maximized = maximizeLocaleWithoutScript(base);
      if (maximized) {
        const regionalMatch = available.get(maximized.toLowerCase());
        if (regionalMatch) {
          return [regionalMatch];
        }
      }

      const baseMatch = available.get(base);
      if (baseMatch) {
        return [baseMatch];
      }
    }
  }

  return fallback;
}
