import { useCallback, useEffect, useState } from 'react'
import { Activity, Clock, Hourglass, Unlock } from 'lucide-react'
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

/** Live slots and queue per upstream (refreshed every 3 s) and the last 24 hours. */
export function DashboardPage() {
  const { t } = useTranslation()
  const [data, setData] = useState<Dashboard | null>(null)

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

  return (
    <PageBody>
      <PageHeader title={t('dash.title')} description={t('dash.description')} />
      {!data ? (
        <LoadingPanel label={t('common.loading')} />
      ) : (
        <>
          {data.slots.map((s) => (
            <SlotsCard key={s.upstream} status={s} onRelease={release} />
          ))}
          <Section title={t('dash.byKey')}>
            <UsageTable rows={data.by_key_24h} />
          </Section>
          <Section title={t('dash.byModel')}>
            <UsageTable rows={data.by_model_24h} />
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

function SlotsCard({ status: s, onRelease }: { status: SlotStatus; onRelease: (upstream: string, session: string) => void }) {
  const { t } = useTranslation()
  const free = Math.max(0, s.max_sessions - s.held.length)
  return (
    <Card className="p-5">
      <div className="mb-4 flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="font-display text-base font-semibold">
          {s.upstream} · {t('dash.slots')}
        </h2>
        <span className="text-sm text-muted-foreground">{t('dash.slotsOf', { used: s.held.length, max: s.max_sessions })}</span>
      </div>
      <ul className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
        {s.held.map((h) => (
          <li key={h.session} className="flex items-start gap-3 rounded-lg border border-border p-3">
            <span
              className={cn('mt-1 size-2.5 shrink-0 rounded-full', h.in_flight > 0 ? 'animate-pulse bg-status-ok motion-reduce:animate-none' : 'bg-status-warn')}
              aria-hidden
            />
            <div className="min-w-0 flex-1">
              <p className="truncate font-mono text-sm" title={h.session}>
                {h.session}
              </p>
              <p className="text-xs text-muted-foreground">
                {h.in_flight > 0 ? (
                  <span className="inline-flex items-center gap-1">
                    <Activity className="size-3" aria-hidden /> {t('dash.running', { count: h.in_flight })}
                  </span>
                ) : (
                  <span className="inline-flex items-center gap-1">
                    <Clock className="size-3" aria-hidden />
                    {t('dash.idleFor', { idle: fmtDuration(h.idle_secs), frees: fmtDuration(h.frees_in_secs ?? 0) })}
                  </span>
                )}
              </p>
            </div>
            {h.in_flight === 0 ? (
              <Button size="sm" variant="ghost" onClick={() => onRelease(s.upstream, h.session)} aria-label={`${t('dash.release')} ${h.session}`}>
                <Unlock />
                {t('dash.release')}
              </Button>
            ) : null}
          </li>
        ))}
        {Array.from({ length: free }, (_, i) => (
          <li key={`free-${i}`} className="flex items-center gap-3 rounded-lg border border-dashed border-border p-3 text-sm text-muted-foreground">
            <span className="size-2.5 rounded-full border-2 border-border" aria-hidden />
            {t('dash.free')}
          </li>
        ))}
      </ul>
      <p className="mt-3 text-xs text-muted-foreground">{t('dash.holdNote', { idle: fmtDuration(s.idle_secs) })}</p>

      <h3 className="mb-2 mt-5 text-sm font-semibold">
        {t('dash.queue')} {s.queue.length > 0 ? <Badge variant="warn">{s.queue.length}</Badge> : null}
      </h3>
      {s.queue.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t('dash.queueEmpty')}</p>
      ) : (
        <ol className="space-y-1.5">
          {s.queue.map((q, i) => (
            <li key={`${q.session}-${i}`} className="flex items-center gap-2 text-sm">
              <span className="w-6 text-right font-mono text-xs text-muted-foreground">{i + 1}.</span>
              <Hourglass className="size-3.5 text-status-warn" aria-hidden />
              <span className="min-w-0 flex-1 truncate font-mono" title={q.session}>
                {q.session}
              </span>
              <span className="text-xs text-muted-foreground">{t('dash.waiting', { secs: fmtDuration(q.waited_secs) })}</span>
            </li>
          ))}
        </ol>
      )}
    </Card>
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
            <TableHead className="text-right">{t('dash.avgLatency')}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((r) => (
            <TableRow key={r.label ?? '-'}>
              <TableCell className="font-medium">{r.label ?? '–'}</TableCell>
              <TableCell className="text-right font-mono">{fmtCount(r.requests)}</TableCell>
              <TableCell className={cn('text-right font-mono', r.errors > 0 && 'text-destructive')}>{fmtCount(r.errors)}</TableCell>
              <TableCell className="text-right font-mono">
                {fmtCount(r.prompt_tokens)} / {fmtCount(r.completion_tokens)}
              </TableCell>
              <TableCell className="text-right font-mono">{fmtMs(r.avg_latency_ms)}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </Card>
  )
}
