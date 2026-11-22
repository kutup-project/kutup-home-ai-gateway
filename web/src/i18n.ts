import i18n from 'i18next'
import LanguageDetector from 'i18next-browser-languagedetector'
import { initReactI18next } from 'react-i18next'
import { en } from './locales/en'
import { tr } from './locales/tr'

/** Same key as the Kutup apps, so one choice holds on this origin. */
export const LANGUAGE_STORAGE_KEY = 'kutup-lang'

i18n.on('languageChanged', (lng) => {
  document.documentElement.lang = lng
  document.title = `${i18n.t('brand.name')} ${i18n.t('brand.app')}`
})

void i18n
  .use(LanguageDetector)
  .use(initReactI18next)
  .init({
    resources: { en: { translation: en }, tr: { translation: tr } },
    fallbackLng: 'en',
    supportedLngs: ['en', 'tr'],
    interpolation: { escapeValue: false },
    detection: {
      order: ['localStorage', 'navigator'],
      lookupLocalStorage: LANGUAGE_STORAGE_KEY,
      caches: ['localStorage'],
    },
  })

/** The active language for Intl date/number formatting. */
export const locale = () => (i18n.resolvedLanguage === 'tr' ? 'tr-TR' : 'en-GB')

export default i18n
