import i18n from './i18n'

export const locale = () => (i18n.resolvedLanguage === 'tr' ? 'tr-TR' : 'en-GB')

export function fmtCount(n: number | null | undefined): string {
  if (n == null) return '–'
  return new Intl.NumberFormat(locale(), { notation: n >= 100_000 ? 'compact' : 'standard', maximumFractionDigits: 1 }).format(n)
}

/** Exact number with grouping (tooltips and table views). */
export function fmtExact(n: number | null | undefined): string {
  if (n == null) return '–'
  return new Intl.NumberFormat(locale()).format(n)
}

/** Unix seconds or ms -> local date/time. */
export function fmtTime(ts: number | null | undefined, ms = false): string {
  if (!ts) return i18n.t('common.never')
  return new Date(ms ? ts : ts * 1000).toLocaleString(locale(), { dateStyle: 'short', timeStyle: 'medium' })
}

/** Seconds -> "45 s", "3 min", "1 h 5 min". */
export function fmtDuration(secs: number): string {
  if (secs < 60) return `${secs} s`
  const m = Math.floor(secs / 60)
  if (m < 60) return `${m} min`
  const h = Math.floor(m / 60)
  return m % 60 ? `${h} h ${m % 60} min` : `${h} h`
}

export function fmtMs(ms: number | null | undefined): string {
  if (ms == null) return '–'
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`
}
