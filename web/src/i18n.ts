import i18n from 'i18next'
import LanguageDetector from 'i18next-browser-languagedetector'
import { initReactI18next } from 'react-i18next'
import { LANGUAGES, languageOf } from './languages'

/** Same key as the Kutup apps, so one choice holds on this origin. */
export const LANGUAGE_STORAGE_KEY = 'kutup-lang'

i18n.on('languageChanged', (lng) => {
  document.documentElement.lang = lng
  // Also a cookie, so that what a server writes itself (pages, exports) can follow the choice.
  document.cookie = `${LANGUAGE_STORAGE_KEY}=${encodeURIComponent(lng)}; Path=/; Max-Age=31536000; SameSite=Lax; Secure`
  document.title = `${i18n.t('brand.name')} ${i18n.t('brand.app')}`
})

void i18n
  .use(LanguageDetector)
  .use(initReactI18next)
  .init({
    resources: Object.fromEntries(LANGUAGES.map((l) => [l.code, { translation: l.messages }])),
    fallbackLng: LANGUAGES[0].code,
    supportedLngs: LANGUAGES.map((l) => l.code),
    interpolation: { escapeValue: false },
    detection: {
      order: ['localStorage', 'navigator'],
      lookupLocalStorage: LANGUAGE_STORAGE_KEY,
      caches: ['localStorage'],
    },
  })

/** The active language for Intl date/number formatting. */
export const locale = () => languageOf(i18n.resolvedLanguage).intl

export default i18n
