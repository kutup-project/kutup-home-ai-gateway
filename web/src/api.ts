import i18n from './i18n'
import type { Admin, Dashboard, KeyLimits, KeyWithUsage, LogDetail, LogRow, Me, UpstreamInfo, UpstreamInput, UsageReport, VirtualKey } from './types'
import type { AppList } from './ui/components/app-switcher'

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message)
  }
}

// Server messages (English) -> message keys, so they show in the UI language.
const SERVER_ERRORS: Record<string, string> = {
  'not logged in': 'errors.notLoggedIn',
  'wrong passphrase': 'errors.wrongPassphrase',
  'too many attempts, wait a few minutes': 'errors.tooMany',
  'not found': 'errors.notFound',
  'internal error': 'errors.internal',
  'admins only': 'errors.adminsOnly',
  'username is taken': 'errors.usernameTaken',
  'a key with this name exists': 'errors.keyNameTaken',
  'you cannot delete yourself': 'errors.selfDelete',
  'the session is not holding an idle slot': 'errors.slotBusy',
  'limits cannot be negative': 'errors.negativeLimits',
  'an upstream with this name exists': 'errors.upstreamTaken',
  'the expiry date must be in the future': 'errors.expiryPast',
  'this user is already linked to a Kutup account': 'kutup.errorAlreadyLinked',
  'that Kutup account is linked to another user': 'kutup.errorInUse',
  'the Kutup sign-in service is not reachable': 'kutup.errorUnavailable',
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`/api${path}`, {
    method,
    credentials: 'same-origin',
    headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  if (!res.ok) {
    let msg = `HTTP ${res.status}`
    try {
      const data = (await res.json()) as { error?: string }
      if (data.error) msg = data.error
    } catch {
      // not JSON
    }
    const key = SERVER_ERRORS[msg]
    throw new ApiError(res.status, key ? i18n.t(key) : msg)
  }
  if (res.status === 204) return undefined as T
  return (await res.json()) as T
}

export const api = {
  me: () => request<Me>('GET', '/me'),
  login: (username: string, password: string) => request<void>('POST', '/login', { username, password }),
  /** ends the session; `redirect` is where to go to end the sign-in provider's session too */
  logout: () => request<{ redirect: string | null }>('POST', '/logout'),
  changePassword: (current: string, next: string) => request<void>('POST', '/me/password', { current, new: next }),

  dashboard: () => request<Dashboard>('GET', '/dashboard'),
  releaseSlot: (upstream: string, session: string) => request<void>('POST', '/slots/release', { upstream, session }),

  keys: () => request<KeyWithUsage[]>('GET', '/keys'),
  createKey: (name: string, expires_at: number | null) =>
    request<{ key: VirtualKey; secret: string }>('POST', '/keys', { name, expires_at }),
  updateKey: (
    id: number,
    patch: {
      name?: string
      enabled?: boolean
      allowed_models?: string[] | null
      limits?: KeyLimits
      note?: string | null
      log_bodies?: boolean
      expires_at?: number | null
    },
  ) => request<KeyWithUsage>('PATCH', `/keys/${id}`, patch),
  rotateKey: (id: number) => request<{ key: VirtualKey; secret: string }>('POST', `/keys/${id}/rotate`),
  deleteKey: (id: number) => request<void>('DELETE', `/keys/${id}`),

  logs: (q: { key_id?: number; errors?: boolean; before?: number }) => {
    const p = new URLSearchParams()
    if (q.key_id) p.set('key_id', String(q.key_id))
    if (q.errors) p.set('errors', 'true')
    if (q.before) p.set('before', String(q.before))
    return request<LogRow[]>('GET', `/logs?${p.toString()}`)
  },

  logDetail: (id: number) => request<LogDetail>('GET', `/logs/${id}`),

  usage: (q: { days: number; key_id?: number; model?: string }) => {
    const p = new URLSearchParams({ days: String(q.days) })
    if (q.key_id) p.set('key_id', String(q.key_id))
    if (q.model) p.set('model', q.model)
    return request<UsageReport>('GET', `/usage?${p.toString()}`)
  },

  upstreams: () => request<UpstreamInfo[]>('GET', '/upstreams'),
  refreshUpstreams: () => request<UpstreamInfo[]>('POST', '/upstreams/refresh'),
  createUpstream: (u: UpstreamInput) => request<UpstreamInfo[]>('POST', '/upstreams', u),
  updateUpstream: (id: number, u: UpstreamInput) => request<UpstreamInfo[]>('PATCH', `/upstreams/${id}`, u),
  deleteUpstream: (id: number) => request<void>('DELETE', `/upstreams/${id}`),

  admins: () => request<Admin[]>('GET', '/admins'),
  createAdmin: (username: string, password: string) => request<void>('POST', '/admins', { username, password }),
  deleteAdmin: (id: number) => request<void>('DELETE', `/admins/${id}`),
  /** starts linking the signed-in user to a Kutup account; go to the returned address */
  /** The app switcher's list; empty without a linked Kutup account. */
  apps: () => request<AppList>('GET', '/apps'),
  startKutupLink: () => request<{ url: string }>('POST', '/me/kutup-link'),
  linkUserKutup: (id: number, subject: string) => request<void>('PUT', `/admins/${id}/kutup-link`, { subject }),
  unlinkUserKutup: (id: number) => request<void>('DELETE', `/admins/${id}/kutup-link`),
}
