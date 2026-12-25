import { useCallback, useEffect, useState } from 'react'
import { Activity, Clock, Gauge, Hourglass, Moon, Sun, Unlock, Zap } from 'lucide-react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { api } from '../api'
import { fmtCount, fmtDuration, fmtMs, fmtTime } from '../format'
import type { Dashboard, SlotStatus, UsageRow } from '../types'
import { Badge } from '../ui/components/badge'
import { Button } from '../ui/components/button'
import { Card } from '../ui/components/card'
import { PageBody, PageHeader, Section } from '../ui/components/page'
import { LoadingPanel } from '../ui/components/states'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '../ui/components/table'
import { cn } from '../ui/lib/cn'

type BreakdownTab = 'key_model' | 'key' | 'model'

function fmtTps(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v) || v <= 0) return '–'
  return v >= 100 ? Math.round(v).toLocaleString() : v.toFixed(1)
}

/** Live slots and queue per upstream (refreshed every 3 s) and the last 24 hours. */
export function DashboardPage() {
  const { t } = useTranslation()
  const [data, setData] = useState<Dashboard | null>(null)
  const [tab, setTab] = useState<BreakdownTab>('key_model')

  const load = useCallback(() => {
    api.dashboard().then(setData, () => {})
  }, [])
  useEffect(() => {
    load()
    const timer = setInterval(() => {
      if (!document.hidden) load()
    }, 3000)
    return () => clearInterval(timer)
  }, [load])

  const release = async (upstream: string, session: string) => {
    try {
      await api.releaseSlot(upstream, session)
      toast.success(t('dash.released'))
      load()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : t('errors.failed'))
    }
  }

  const toggleSleep = async (upstream: string, sleeping: boolean) => {
    try {
      if (sleeping) {
        await api.wakeUpstream(upstream)
      } else {
        await api.sleepUpstream(upstream)
      }
      load()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : t('errors.failed'))
    }
  }

  const rows =
    !data
      ? []
      : tab === 'key_model'
        ? data.by_key_model_24h
        : tab === 'key'
          ? data.by_key_24h
          : data.by_model_24h

  return (
    <PageBody>
      <PageHeader title={t('dash.title')} description={t('dash.description')} />
      {!data ? (
        <LoadingPanel label={t('common.loading')} />
      ) : (
        <>
          <div className="space-y-2.5">
            {data.slots.map((s) => (
              <CompactSlotsBar key={s.upstream} status={s} onRelease={release} onToggleSleep={toggleSleep} />
            ))}
          </div>

          <SpeedSummary totals={data.totals_24h} />

          <Section
            title={t('dash.speedTitle')}
            actions={
              <div className="inline-flex rounded-lg border border-border bg-muted/40 p-0.5 text-xs">
                <TabPill active={tab === 'key_model'} onClick={() => setTab('key_model')}>
                  {t('dash.tabKeyModel')}
                </TabPill>
                <TabPill active={tab === 'key'} onClick={() => setTab('key')}>
                  {t('dash.tabKey')}
                </TabPill>
                <TabPill active={tab === 'model'} onClick={() => setTab('model')}>
                  {t('dash.tabModel')}
                </TabPill>
              </div>
            }
          >
            <UsageTable rows={rows} />
          </Section>

          <Section title={t('dash.recentErrors')}>
            {data.recent_errors.length === 0 ? (
              <p className="text-sm text-muted-foreground">{t('dash.noErrors')}</p>
            ) : (
              <Card className="divide-y divide-border">
                {data.recent_errors.map((r) => (
                  <div key={r.id} className="flex flex-wrap items-baseline gap-x-3 gap-y-1 px-4 py-2.5 text-sm">
                    <Badge variant="danger">{r.status}</Badge>
                    <span className="font-mono text-xs text-muted-foreground">{fmtTime(r.started_at, true)}</span>
                    <span className="font-medium">{r.key_name ?? '–'}</span>
                    <span className="font-mono text-xs">{r.upstream}/{r.model}</span>
                    <span className="min-w-0 flex-1 truncate text-muted-foreground" title={r.error ?? ''}>
                      {r.error}
                    </span>
                  </div>
                ))}
              </Card>
            )}
          </Section>
        </>
      )}
    </PageBody>
  )
}

/**
 * Minimal, scannable slot strip: fits 8+ slots into one compact horizontal bar
 * and only expands active/idle session chips or queued requests when present.
 */
function CompactSlotsBar({
  status: s,
  onRelease,
  onToggleSleep,
}: {
  status: SlotStatus
  onRelease: (upstream: string, session: string) => void
  onToggleSleep: (upstream: string, sleeping: boolean) => void
}) {
  const { t } = useTranslation()
  const runningCount = s.held.filter((h) => h.in_flight > 0).length
  const idleCount = s.held.length - runningCount
  const freeCount = Math.max(0, s.max_sessions - s.held.length)

  return (
    <Card className="px-4 py-3">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <div className="flex items-center gap-2">
          <span className="font-display text-sm font-semibold">{s.upstream}</span>
          {s.kind && s.kind !== 'openai' ? <Badge variant="outline">{t('models.toolBadge')}</Badge> : null}
          <span className="font-mono text-xs text-muted-foreground">
            {s.held.length}/{s.max_sessions}
          </span>
          {(s.sleep_idle_secs ?? 0) > 0 || s.sleeping ? (
            <button
              type="button"
              onClick={() => onToggleSleep(s.upstream, Boolean(s.sleeping))}
              className={cn(
                'inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium transition-colors',
                s.sleeping
                  ? 'border-border bg-muted/60 text-muted-foreground hover:bg-muted'
                  : 'border-status-ok/30 bg-status-ok/10 text-status-ok hover:bg-status-ok/20',
              )}
              title={s.sleeping ? t('dash.wake') : t('dash.sleep')}
            >
              {s.sleeping ? <Moon className="size-3" aria-hidden /> : <Sun className="size-3" aria-hidden />}
              {s.sleeping ? t('dash.sleeping') : t('dash.awake')}
            </button>
          ) : null}
        </div>

        {/* Compact segmented slot indicator */}
        <div
          className="flex items-center gap-1"
          role="img"
          aria-label={t('dash.slotsOf', { used: s.held.length, max: s.max_sessions })}
        >
          {Array.from({ length: runningCount }, (_, i) => (
            <span
              key={`r-${i}`}
              className="h-2.5 w-5 animate-pulse rounded-full bg-status-ok motion-reduce:animate-none"
              title={t('dash.running', { count: 1 })}
            />
          ))}
          {Array.from({ length: idleCount }, (_, i) => (
            <span key={`i-${i}`} className="h-2.5 w-5 rounded-full bg-status-warn" />
          ))}
          {Array.from({ length: freeCount }, (_, i) => (
            <span key={`f-${i}`} className="h-2.5 w-5 rounded-full bg-muted ring-1 ring-inset ring-border" title={t('dash.free')} />
          ))}
        </div>

        <div className="ml-auto flex items-center gap-3 text-xs text-muted-foreground">
          {s.queue.length > 0 ? (
            <Badge variant="warn" className="gap-1">
              <Hourglass className="size-3" aria-hidden />
              {t('dash.queue')}: {s.queue.length}
            </Badge>
          ) : null}
          <span className="hidden sm:inline">
            {s.idle_secs === 0 ? t('dash.instantYield') : t('dash.holdNote', { idle: fmtDuration(s.idle_secs) })}
          </span>
        </div>
      </div>

      {s.held.length > 0 ? (
        <div className="mt-2.5 flex flex-wrap gap-1.5 border-t border-border/60 pt-2.5">
          {s.held.map((h) => (
            <div
              key={h.session}
              className="inline-flex max-w-full items-center gap-1.5 rounded-md border border-border bg-muted/40 px-2 py-1 text-xs"
              title={h.session}
            >
              <span
                className={cn(
                  'size-2 shrink-0 rounded-full',
                  h.in_flight > 0 ? 'animate-pulse bg-status-ok motion-reduce:animate-none' : 'bg-status-warn',
                )}
                aria-hidden
              />
              <span className="max-w-[11rem] truncate font-mono">{h.session}</span>
              <span className="text-muted-foreground">
                {h.in_flight > 0 ? (
                  <span className="inline-flex items-center gap-0.5">
                    <Activity className="size-3" aria-hidden />
                    {h.in_flight}
                  </span>
                ) : (
                  <span className="inline-flex items-center gap-0.5">
                    <Clock className="size-3" aria-hidden />
                    {fmtDuration(h.frees_in_secs ?? 0)}
                  </span>
                )}
              </span>
              {h.in_flight === 0 ? (
                <Button
                  size="icon"
                  variant="ghost"
                  className="size-5 -mr-1"
                  onClick={() => onRelease(s.upstream, h.session)}
                  aria-label={`${t('dash.release')} ${h.session}`}
                  title={t('dash.release')}
                >
                  <Unlock className="size-3" />
                </Button>
              ) : null}
            </div>
          ))}
        </div>
      ) : null}

      {s.queue.length > 0 ? (
        <ol className="mt-2 space-y-1 border-t border-border/60 pt-2">
          {s.queue.map((q, i) => (
            <li key={`${q.session}-${i}`} className="flex items-center gap-2 text-xs">
              <span className="w-5 text-right font-mono text-muted-foreground">{i + 1}.</span>
              <Hourglass className="size-3 text-status-warn" aria-hidden />
              <span className="min-w-0 flex-1 truncate font-mono" title={q.session}>
                {q.session}
              </span>
              <span className="text-muted-foreground">{t('dash.waiting', { secs: fmtDuration(q.waited_secs) })}</span>
            </li>
          ))}
        </ol>
      ) : null}
    </Card>
  )
}

function SpeedSummary({ totals }: { totals: UsageRow }) {
  const { t } = useTranslation()
  const decodeStr = fmtTps(totals.decode_tps)
  const prefillStr = fmtTps(totals.prefill_tps)
  return (
    <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
      <Card className="px-4 py-3">
        <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Zap className="size-3.5" aria-hidden />
          {t('dash.totalDecode')}
        </div>
        <p className="mt-1 font-mono text-xl font-semibold">
          {decodeStr === '–' ? '–' : t('dash.tokPerSec', { v: decodeStr })}
        </p>
      </Card>
      <Card className="px-4 py-3">
        <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Gauge className="size-3.5" aria-hidden />
          {t('dash.totalPrefill')}
        </div>
        <p className="mt-1 font-mono text-xl font-semibold">
          {prefillStr === '–' ? '–' : t('dash.tokPerSec', { v: prefillStr })}
        </p>
      </Card>
      <Card className="px-4 py-3">
        <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Clock className="size-3.5" aria-hidden />
          {t('dash.avgTtft')}
        </div>
        <p className="mt-1 font-mono text-xl font-semibold">{fmtMs(totals.avg_ttft_ms)}</p>
      </Card>
      <Card className="px-4 py-3">
        <div className="text-xs text-muted-foreground">{t('dash.tokens')}</div>
        <p className="mt-1 font-mono text-base font-semibold">
          {fmtCount(totals.prompt_tokens)} / {fmtCount(totals.completion_tokens)}
        </p>
        <p className="text-xs text-muted-foreground">
          {fmtCount(totals.requests)} {t('dash.requests').toLowerCase()}
        </p>
      </Card>
    </div>
  )
}

function TabPill({ active, onClick, children }: { active: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        'rounded-md px-2.5 py-1 font-medium transition-colors',
        active ? 'bg-background text-foreground shadow-xs' : 'text-muted-foreground hover:text-foreground',
      )}
    >
      {children}
    </button>
  )
}

function UsageTable({ rows }: { rows: UsageRow[] }) {
  const { t } = useTranslation()
  if (rows.length === 0) return <p className="text-sm text-muted-foreground">{t('dash.noTraffic')}</p>
  return (
    <Card className="overflow-x-auto">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead />
            <TableHead className="text-right">{t('dash.requests')}</TableHead>
            <TableHead className="text-right">{t('dash.errors')}</TableHead>
            <TableHead className="text-right">{t('dash.tokens')}</TableHead>
            <TableHead className="text-right">{t('dash.prefill')}</TableHead>
            <TableHead className="text-right">{t('dash.decode')}</TableHead>
            <TableHead className="text-right">{t('dash.avgTtft')}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((r) => {
            const p = fmtTps(r.prefill_tps)
            const d = fmtTps(r.decode_tps)
            return (
              <TableRow key={r.label ?? '-'}>
                <TableCell className="font-medium">{r.label ?? '–'}</TableCell>
                <TableCell className="text-right font-mono">{fmtCount(r.requests)}</TableCell>
                <TableCell className={cn('text-right font-mono', r.errors > 0 && 'text-destructive')}>{fmtCount(r.errors)}</TableCell>
                <TableCell className="text-right font-mono">
                  {fmtCount(r.prompt_tokens)} / {fmtCount(r.completion_tokens)}
                </TableCell>
                <TableCell className="text-right font-mono">{p === '–' ? '–' : t('dash.tokPerSec', { v: p })}</TableCell>
                <TableCell className="text-right font-mono">{d === '–' ? '–' : t('dash.tokPerSec', { v: d })}</TableCell>
                <TableCell className="text-right font-mono">{fmtMs(r.avg_ttft_ms)}</TableCell>
              </TableRow>
            )
          })}
        </TableBody>
      </Table>
    </Card>
  )
}
