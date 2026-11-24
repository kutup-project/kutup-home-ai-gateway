import { en, type Messages } from './locales/en'
import { tr } from './locales/tr'

export interface Language {
  /** BCP 47 primary tag: i18next's key, `<html lang>`, the `kutup-lang` choice. */
  code: string
  /** In the language itself, as the language menu shows it. */
  name: string
  /** Locale for dates and numbers (Intl). */
  intl: string
  messages: Messages
}

/**
 * Every language the interface ships; the first is the fallback.
 *
 * Adding one: a file in `./locales` typed as `Messages` (the compiler lists what is missing),
 * and one line here. Nothing else names a language.
 */
export const LANGUAGES: readonly Language[] = [
  { code: 'en', name: 'English', intl: 'en-GB', messages: en },
  { code: 'tr', name: 'Türkçe', intl: 'tr-TR', messages: tr },
]

export const languageOf = (code: string | undefined): Language =>
  LANGUAGES.find((l) => code === l.code || code?.startsWith(`${l.code}-`)) ?? LANGUAGES[0]
