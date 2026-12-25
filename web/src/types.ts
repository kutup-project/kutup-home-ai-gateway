export interface SessionUser {
  id: number
  username: string
  is_admin: boolean
}

export interface Me {
  user: SessionUser
  /** "Sign in with Kutup", when the server has it: its name, and whether this user is linked to an account there */
  kutup: { label: string; linked: boolean } | null
  version: string
}

export interface KeyLimits {
  hour_tokens: number | null
  day_tokens: number | null
  week_tokens: number | null
  month_tokens: number | null
  hour_requests: number | null
  day_requests: number | null
  week_requests: number | null
  month_requests: number | null
}

export interface VirtualKey extends KeyLimits {
  id: number
  name: string
  key_prefix: string
  enabled: boolean
  allowed_models: string[] | null
  note: string | null
  created_at: number
  last_used_at: number | null
  log_bodies: boolean
  /** Unix seconds; null = never expires. */
  expires_at: number | null
}

export interface WindowUsage {
  tokens: number
  requests: number
}

export type Window = 'hour' | 'day' | 'week' | 'month'
export const WINDOWS: Window[] = ['hour', 'day', 'week', 'month']
export type Usage = Record<Window, WindowUsage>

export interface KeyWithUsage {
  key: VirtualKey
  usage: Usage
  /** All-time totals. */
  total: WindowUsage
}

export interface LogRow {
  id: number
  key_id: number | null
  key_name: string | null
  upstream: string
  model: string
  endpoint: string
  stream: boolean
  session: string | null
  end_user: string | null
  started_at: number
  queued_ms: number
  latency_ms: number | null
  status: number
  error: string | null
  prompt_tokens: number | null
  completion_tokens: number | null
  /** The token counts are the gateway's estimate (no usage from the upstream). */
  usage_estimated: boolean
  has_body: boolean
}

/** Stored prompt and response of one request. */
export interface LogBody {
  request: string
  response: string | null
  reasoning: string | null
  tool_calls: string | null
  truncated: boolean
}

export interface LogDetail {
  log: LogRow
  body: LogBody | null
}

export interface DayUsage {
  day: string
  requests: number
  errors: number
  prompt_tokens: number
  completion_tokens: number
}

export interface UsageTotals {
  requests: number
  errors: number
  prompt_tokens: number
  completion_tokens: number
  avg_latency_ms: number | null
  first_day: string | null
}

export interface UsageGroup {
  key_id: number | null
  label: string | null
  requests: number
  errors: number
  prompt_tokens: number
  completion_tokens: number
  tokens_per_sec: number | null
  avg_ttft_ms: number | null
}

export interface UsageReport {
  since: string
  days: DayUsage[]
  range: UsageTotals
  all_time: UsageTotals
  by_key: UsageGroup[]
  by_model: UsageGroup[]
  models: string[]
}

export interface UsageRow {
  label: string | null
  requests: number
  errors: number
  prompt_tokens: number
  completion_tokens: number
  avg_latency_ms: number | null
  avg_ttft_ms: number | null
  prefill_tps: number | null
  decode_tps: number | null
}

export interface HeldSlot {
  session: string
  key_id: number | null
  in_flight: number
  held_secs: number
  idle_secs: number
  frees_in_secs: number | null
}

export interface QueuedRequest {
  session: string
  key_id: number | null
  waited_secs: number
}

export type UpstreamKind = 'openai' | 'crawl' | 'sandbox'

export interface SlotStatus {
  upstream: string
  kind?: UpstreamKind
  max_sessions: number
  idle_secs: number
  sleeping?: boolean
  sleep_idle_secs?: number
  held: HeldSlot[]
  queue: QueuedRequest[]
}

export interface Dashboard {
  slots: SlotStatus[]
  totals_24h: UsageRow
  by_key_24h: UsageRow[]
  by_model_24h: UsageRow[]
  by_key_model_24h: UsageRow[]
  by_key_7d: UsageRow[]
  recent_errors: LogRow[]
}

export interface ModelInfo {
  id: string
  upstream: string
  model: string
  context_length: number | null
  /** Average while generating (streamed, successful answers); null = no data yet. */
  tokens_per_sec: number | null
  avg_ttft_ms: number | null
}

export interface UpstreamInfo {
  /** Database id for endpoints added in the UI; null = from the config file. */
  id: number | null
  source: 'ui' | 'config'
  name: string
  kind?: UpstreamKind
  base_url: string
  api_key_set: boolean
  api_key_hint: string | null
  api_key_env: string | null
  max_sessions: number
  session_idle_secs: number
  queue_max: number
  queue_timeout_secs: number
  read_timeout_secs: number
  sleeping?: boolean
  sleep_idle_secs?: number
  ok: boolean
  error: string | null
  checked_at: number | null
  models: ModelInfo[]
}

export interface Admin {
  id: number
  username: string
  disabled: boolean
  created_at: number
  last_login_at: number | null
  /** Linked to an account of the sign-in provider. */
  kutup_linked: boolean
}

export const emptyLimits = (): KeyLimits => ({
  hour_tokens: null,
  day_tokens: null,
  week_tokens: null,
  month_tokens: null,
  hour_requests: null,
  day_requests: null,
  week_requests: null,
  month_requests: null,
})

/** Values for adding or editing an endpoint. api_key: undefined = unchanged, null = remove. */
export interface UpstreamInput {
  name?: string
  base_url: string
  api_key?: string | null
  max_sessions: number
  session_idle_secs: number
  queue_max: number
  queue_timeout_secs: number
  read_timeout_secs: number
}
