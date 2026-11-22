import { useEffect, useState } from 'react'
import type { AppList } from '../components/app-switcher'

/** As long as the server keeps a list. */
const MAX_AGE_MS = 60_000

/*
 * The app switcher's list: fetched once per page load and again when the window gets the focus
 * with a list older than a minute. A failed request keeps what is shown; the menu is never worth
 * an error message. The same file in every Kutup Home app that has `GET /api/apps`.
 */
export function useAppList(load: () => Promise<AppList>): AppList | null {
  const [list, setList] = useState<AppList | null>(null)
  useEffect(() => {
    let mounted = true
    let askedAt = -Infinity
    const refresh = () => {
      if (Date.now() - askedAt < MAX_AGE_MS) return
      askedAt = Date.now()
      load().then(
        (next) => {
          if (mounted) setList(next)
        },
        () => undefined,
      )
    }
    refresh()
    window.addEventListener('focus', refresh)
    return () => {
      mounted = false
      window.removeEventListener('focus', refresh)
    }
  }, [load])
  return list
}
