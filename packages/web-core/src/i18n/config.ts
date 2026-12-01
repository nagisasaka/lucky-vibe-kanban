import i18n from 'i18next';
import LanguageDetector from 'i18next-browser-languagedetector';
import { initReactI18next } from 'react-i18next';
import { catalogs } from './catalogs';
import {
  BROWSER_LANGUAGE,
  FALLBACK_LANGUAGE,
  matchUiLocale,
  resolveUiLocale,
  supportedLocales,
} from './languages';

const resources = Object.fromEntries(
  catalogs.map(({ locale, translations }) => [locale, translations])
);

i18n
  .use(LanguageDetector)
  .use(initReactI18next)
  .init({
    resources,
    fallbackLng: FALLBACK_LANGUAGE,
    defaultNS: 'common',
    returnEmptyString: false,
    debug: import.meta.env.DEV,
    supportedLngs: supportedLocales,
    load: 'currentOnly',
    interpolation: {
      escapeValue: false, // React already escapes
    },
    react: {
      useSuspense: false,
    },
    detection: {
      order: ['navigator'],
      // An unsupported preference must not hide a later supported preference.
      convertDetectedLanguage: (locale) => matchUiLocale(locale) ?? '',
      caches: [],
    },
  });

const updateDocumentLanguage = (language: string) => {
  if (typeof document !== 'undefined') {
    document.documentElement.lang = resolveUiLocale(language);
  }
};
i18n.on('languageChanged', updateDocumentLanguage);
updateDocumentLanguage(i18n.language || FALLBACK_LANGUAGE);

export function updateLanguageFromConfig(language: string) {
  return i18n.changeLanguage(
    language === BROWSER_LANGUAGE ? undefined : resolveUiLocale(language)
  );
}

// Read the same browser preference used by automatic UI selection, without
// changing the current UI language or detector caches.
export function detectBrowserNotificationLanguage(): 'en' | 'ja' {
  const detected = i18n.services.languageDetector?.detect();
  const codes = typeof detected === 'string' ? [detected] : (detected ?? []);
  const preferred = i18n.services.languageUtils.getBestMatchFromCodes(codes);
  return preferred && new Intl.Locale(preferred).language === 'ja'
    ? 'ja'
    : 'en';
}

export default i18n;
