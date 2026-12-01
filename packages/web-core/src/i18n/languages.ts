import { catalogs } from './catalogs';

export const BROWSER_LANGUAGE = 'BROWSER';
export const FALLBACK_LANGUAGE = 'en';

const names = new Map(catalogs.map(({ locale, name }) => [locale, name]));
export const supportedLocales = [...names.keys()];

export function canonicalLocale(language: string): string | undefined {
  try {
    return Intl.getCanonicalLocales(language.replace(/_/g, '-'))[0];
  } catch {
    return undefined;
  }
}

export function matchUiLocale(
  language: string,
  available: readonly string[] = supportedLocales
): string | undefined {
  const canonical = canonicalLocale(language);
  if (!canonical) return undefined;
  if (available.includes(canonical)) return canonical;

  const locale = new Intl.Locale(canonical);
  const { language: base, region } = locale;
  const likely = locale.maximize();
  const likelyScript = likely.script;
  const defaultRegion = !region && likely.region;
  const candidates = [
    locale.baseName,
    region && likelyScript && `${base}-${likelyScript}-${region}`,
    likelyScript && `${base}-${likelyScript}`,
    region && `${base}-${region}`,
    base,
    defaultRegion && likelyScript && `${base}-${likelyScript}-${defaultRegion}`,
    defaultRegion && `${base}-${defaultRegion}`,
  ];
  return candidates.find(
    (candidate): candidate is string =>
      !!candidate &&
      available.includes(candidate) &&
      new Intl.Locale(candidate).maximize().script === likelyScript
  );
}

/** Locale used for LVK UI formatting, with English as the final fallback. */
export function resolveUiLocale(language: string): string {
  return matchUiLocale(language) ?? FALLBACK_LANGUAGE;
}

export function getLanguageSelection(
  saved: string | undefined,
  browserLabel: string,
  unavailableLabel: (locale: string, language: string) => string
) {
  const options = [
    { value: BROWSER_LANGUAGE, label: browserLabel },
    ...catalogs.map(({ locale, name }) => ({ value: locale, label: name })),
  ];
  const canonical = saved && canonicalLocale(saved);
  if (!saved || saved === BROWSER_LANGUAGE) return { value: saved, options };
  if (canonical && names.has(canonical)) return { value: canonical, options };

  const effective = resolveUiLocale(saved);
  options.push({
    value: saved,
    label: unavailableLabel(saved, names.get(effective) ?? effective),
  });
  return { value: saved, options };
}
