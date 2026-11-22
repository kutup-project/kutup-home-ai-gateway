import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { api } from '../api'
import { fmtCount, fmtExact, fmtMs, locale } from '../format'
import type { DayUsage, KeyWithUsage, UsageGroup, UsageReport } from '../types'
import { Card } from '../ui/components/card'
import { PageBody, PageHeader, Section } from '../ui/components/page'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '../ui/components/select'
import { LoadingPanel } from '../ui/components/states'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '../ui/components/table'
import { Tabs, TabsList, TabsTrigger } from '../ui/components/tabs'
import { cn } from '../ui/lib/cn'

const RANGES = [7, 30, 90, 365, 0] as const
type Metric = 'tokens' | 'requests'

const ALL = 'all'

/** Usage over time from the daily totals (kept after the request log is pruned). */
export function UsagePage() {
  const { t } = useTranslation()
  const [days, setDays] = useState<number>(30)
  const [keyId, setKeyId] = useState(ALL)
  const [model, setModel] = useState(ALL)
  const [metric, setMetric] = useState<Metric>('tokens')
  const [view, setView] = useState<'chart' | 'table'>('chart')
  const [data, setData] = useState<UsageReport | null>(null)
  const [keys, setKeys] = useState<KeyWithUsage[]>([])

  useEffect(() => {
    api.keys().then(setKeys, () => setKeys([]))
  }, [])

  useEffect(() => {
    setData(null)
    api
      .usage({ days, key_id: keyId === ALL ? undefined : Number(keyId), model: model === ALL ? undefined : model })
      .then(setData, (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')))
  }, [days, keyId, model, t])

  const rangeLabel = (d: number) => (d === 0 ? t('usage.range.all') : t('usage.range.days', { count: d }))

  return (
    <PageBody>
      <PageHeader title={t('usage.title')} description={t('usage.description')} />

      {/* filters: one row above everything they affect */}
      <div className="flex flex-wrap items-center gap-3">
        <Select value={String(days)} onValueChange={(v) => setDays(Number(v))}>
          <SelectTrigger className="w-40" aria-label={t('usage.rangeLabel')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {RANGES.map((d) => (
              <SelectItem key={d} value={String(d)}>
                {rangeLabel(d)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Select value={keyId} onValueChange={setKeyId}>
          <SelectTrigger className="w-48" aria-label={t('usage.key')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ALL}>{t('usage.allKeys')}</SelectItem>
            {keys.map((k) => (
              <SelectItem key={k.key.id} value={String(k.key.id)}>
                {k.key.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Select value={model} onValueChange={setModel}>
          <SelectTrigger className="w-56" aria-label={t('usage.model')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ALL}>{t('usage.allModels')}</SelectItem>
            {(data?.models ?? []).map((m) => (
              <SelectItem key={m} value={m}>
                {m}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>

      {!data ? (
        <LoadingPanel label={t('common.loading')} />
      ) : (
        <>
          <StatTiles data={data} rangeLabel={rangeLabel(days)} />

          <Section
            title={metric === 'tokens' ? t('usage.tokensPerDay') : t('usage.requestsPerDay')}
            actions={
              <div className="flex flex-wrap items-center gap-2">
                <Tabs value={metric} onValueChange={(v) => setMetric(v as Metric)}>
                  <TabsList>
                    <TabsTrigger value="tokens">{t('usage.tokens')}</TabsTrigger>
                    <TabsTrigger value="requests">{t('usage.requests')}</TabsTrigger>
                  </TabsList>
                </Tabs>
                <Tabs value={view} onValueChange={(v) => setView(v as 'chart' | 'table')}>
                  <TabsList>
                    <TabsTrigger value="chart">{t('usage.chart')}</TabsTrigger>
                    <TabsTrigger value="table">{t('usage.table')}</TabsTrigger>
                  </TabsList>
                </Tabs>
              </div>
            }
          >
            <Card className="p-4">
              {view === 'chart' ? <DailyBars days={data.days} metric={metric} /> : <DailyTable days={data.days} />}
            </Card>
          </Section>

          <Section title={t('usage.byKey')}>
            <GroupTable rows={data.by_key} labelHead={t('usage.key')} empty={t('usage.deletedKey')} />
          </Section>
          <Section title={t('usage.byModel')}>
            <GroupTable rows={data.by_model} labelHead={t('usage.model')} empty="–" />
          </Section>
        </>
      )}
    </PageBody>
  )
}

// --- headline numbers ---

function StatTiles({ data, rangeLabel }: { data: UsageReport; rangeLabel: string }) {
  const { t } = useTranslation()
  const r = data.range
  const a = data.all_time
  const tokens = r.prompt_tokens + r.completion_tokens
  const perDay = data.days.length ? tokens / data.days.length : 0
  const errorShare = r.requests ? (r.errors / r.requests) * 100 : 0
  const tiles = [
    { label: t('usage.tile.tokens', { range: rangeLabel }), value: fmtCount(tokens), sub: t('usage.tile.split', { prompt: fmtCount(r.prompt_tokens), completion: fmtCount(r.completion_tokens) }) },
    { label: t('usage.tile.requests', { range: rangeLabel }), value: fmtCount(r.requests), sub: t('usage.tile.errors', { count: r.errors, share: errorShare.toFixed(1) }) },
    { label: t('usage.tile.perDay'), value: fmtCount(Math.round(perDay)), sub: t('usage.tile.latency', { ms: fmtMs(r.avg_latency_ms) }) },
    {
      label: t('usage.tile.allTime'),
      value: fmtCount(a.prompt_tokens + a.completion_tokens),
      sub: t('usage.tile.allTimeSub', { requests: fmtCount(a.requests), since: a.first_day ? fmtDay(a.first_day, true) : '–' }),
    },
  ]
  return (
    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4">
      {tiles.map((tile) => (
        <Card key={tile.label} className="space-y-1 p-4">
          <p className="text-xs font-medium text-muted-foreground">{tile.label}</p>
          <p className="text-2xl font-semibold tabular-nums">{tile.value}</p>
          <p className="text-xs text-muted-foreground">{tile.sub}</p>
        </Card>
      ))}
    </div>
  )
}

// --- the chart ---

/** "2026-11-04" -> "4 Nov" (or "4 Nov 2026"). */
function fmtDay(day: string, withYear = false): string {
  const [y, m, d] = day.split('-').map(Number)
  return new Date(y, m - 1, d).toLocaleDateString(locale(), {
    day: 'numeric',
    month: 'short',
    ...(withYear ? { year: 'numeric' } : {}),
  })
}

/** A round axis maximum and its ticks (1, 2, 2.5 or 5 × 10^n steps). */
function niceTicks(max: number, count = 4): number[] {
  if (max <= 0) return [0, 1]
  const raw = max / count
  const pow = 10 ** Math.floor(Math.log10(raw))
  const step = [1, 2, 2.5, 5, 10].map((s) => s * pow).find((s) => s >= raw) ?? raw
  const ticks: number[] = []
  for (let v = 0; v <= max + step * 0.001; v += step) ticks.push(v)
  if (ticks[ticks.length - 1] < max) ticks.push(ticks[ticks.length - 1] + step)
  return ticks
}

function useWidth<T extends HTMLElement>() {
  const ref = useRef<T>(null)
  const [width, setWidth] = useState(0)
  useEffect(() => {
    const el = ref.current
    if (!el) return
    const ro = new ResizeObserver(([e]) => setWidth(e.contentRect.width))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])
  return [ref, width] as const
}

const H = 240
const PAD = { top: 12, right: 8, bottom: 28, left: 52 }
const GAP = 2 // surface gap between stacked segments and between bars

/**
 * Stacked bars per day: prompt (series 1, at the baseline) and completion (series 2) tokens,
 * or one bar of requests. One y-axis; hover a day for its numbers.
 */
function DailyBars({ days, metric }: { days: DayUsage[]; metric: Metric }) {
  const { t } = useTranslation()
  const [ref, width] = useWidth<HTMLDivElement>()
  const [hover, setHover] = useState<number | null>(null)

  const series = useMemo(
    () =>
      metric === 'tokens'
        ? [
            { key: 'prompt_tokens' as const, label: t('usage.prompt'), color: 'var(--series-1)' },
            { key: 'completion_tokens' as const, label: t('usage.completion'), color: 'var(--series-2)' },
          ]
        : [{ key: 'requests' as const, label: t('usage.requests'), color: 'var(--series-1)' }],
    [metric, t],
  )
  const total = (d: DayUsage) => series.reduce((s, x) => s + d[x.key], 0)
  const ticks = niceTicks(Math.max(0, ...days.map(total)))
  const yMax = ticks[ticks.length - 1]

  const innerW = Math.max(0, width - PAD.left - PAD.right)
  const innerH = H - PAD.top - PAD.bottom
  const slot = days.length ? innerW / days.length : 0
  const barW = Math.max(1, Math.min(28, slot - GAP))
  const y = (v: number) => PAD.top + innerH - (v / yMax) * innerH
  // about one date label per 70px
  const labelEvery = Math.max(1, Math.ceil(days.length / Math.max(1, Math.floor(innerW / 70))))
  const hovered = hover != null ? days[hover] : null

  return (
    <div className="space-y-3">
      {/* legend only when there is more than one series; the title names a single one */}
      {series.length > 1 ? (
        <div className="flex flex-wrap gap-4 text-xs text-muted-foreground">
          {series.map((s) => (
            <span key={s.key} className="inline-flex items-center gap-1.5">
              <span className="size-2.5 rounded-sm" style={{ background: s.color }} aria-hidden />
              {s.label}
            </span>
          ))}
        </div>
      ) : null}

      <div ref={ref} className="relative" onMouseLeave={() => setHover(null)}>
        {width > 0 ? (
          <svg width={width} height={H} role="img" aria-label={t('usage.chartLabel')}>
            {ticks.map((v) => (
              <g key={v}>
                <line x1={PAD.left} x2={width - PAD.right} y1={y(v)} y2={y(v)} stroke="var(--border)" strokeWidth={1} />
                <text x={PAD.left - 8} y={y(v)} dy="0.32em" textAnchor="end" className="fill-muted-foreground text-[11px] tabular-nums">
                  {fmtCount(v)}
                </text>
              </g>
            ))}
            {days.map((d, i) => {
              const x = PAD.left + i * slot + (slot - barW) / 2
              let base = 0
              const parts = series.filter((s) => d[s.key] > 0)
              return (
                <g key={d.day} opacity={hover == null || hover === i ? 1 : 0.45}>
                  {parts.map((s, j) => {
                    const v = d[s.key]
                    const top = y(base + v)
                    const bottom = y(base)
                    base += v
                    const last = j === parts.length - 1
                    // gap between stacked segments; at least 1px so tiny values stay visible
                    const h = Math.max(1, bottom - top - (j > 0 ? GAP : 0))
                    const r = last ? Math.min(4, barW / 2, h) : 0
                    return (
                      <path
                        key={s.key}
                        d={roundedTop(x, bottom - (j > 0 ? GAP : 0) - h, barW, h, r)}
                        fill={s.color}
                      />
                    )
                  })}
                  {i % labelEvery === 0 ? (
                    <text x={PAD.left + i * slot + slot / 2} y={H - 8} textAnchor="middle" className="fill-muted-foreground text-[11px]">
                      {fmtDay(d.day)}
                    </text>
                  ) : null}
                  {/* hit target: the whole day column, bigger than the bar */}
                  <rect
                    x={PAD.left + i * slot}
                    y={PAD.top}
                    width={slot}
                    height={innerH}
                    fill="transparent"
                    onMouseEnter={() => setHover(i)}
                    onFocus={() => setHover(i)}
                    tabIndex={-1}
                  />
                </g>
              )
            })}
            <line x1={PAD.left} x2={width - PAD.right} y1={y(0)} y2={y(0)} stroke="var(--muted-foreground)" strokeOpacity={0.5} />
          </svg>
        ) : (
          <div style={{ height: H }} />
        )}

        {hovered && hover != null ? (
          <div
            className="pointer-events-none absolute top-2 z-10 min-w-44 rounded-md border border-border bg-popover px-3 py-2 text-xs text-popover-foreground shadow-md"
            style={
              PAD.left + hover * slot + slot / 2 > width / 2
                ? { right: width - (PAD.left + hover * slot) + 8 }
                : { left: PAD.left + (hover + 1) * slot + 8 }
            }
          >
            <p className="mb-1 font-medium">{fmtDay(hovered.day, true)}</p>
            {metric === 'tokens' ? (
              <>
                <Row color="var(--series-1)" label={t('usage.prompt')} value={fmtExact(hovered.prompt_tokens)} />
                <Row color="var(--series-2)" label={t('usage.completion')} value={fmtExact(hovered.completion_tokens)} />
                <Row label={t('usage.total')} value={fmtExact(hovered.prompt_tokens + hovered.completion_tokens)} strong />
              </>
            ) : null}
            <Row label={t('usage.requests')} value={fmtExact(hovered.requests)} strong={metric === 'requests'} />
            {hovered.errors ? <Row label={t('usage.errors')} value={fmtExact(hovered.errors)} /> : null}
          </div>
        ) : null}
      </div>
    </div>
  )
}

function Row({ label, value, color, strong }: { label: string; value: string; color?: string; strong?: boolean }) {
  return (
    <div className="flex items-center gap-2">
      {color ? <span className="size-2 rounded-sm" style={{ background: color }} aria-hidden /> : <span className="size-2" />}
      <span className="flex-1 text-muted-foreground">{label}</span>
      <span className={cn('tabular-nums', strong && 'font-semibold')}>{value}</span>
    </div>
  )
}

/** A bar whose top corners are rounded by `r` (the data end), square at the baseline. */
function roundedTop(x: number, y: number, w: number, h: number, r: number): string {
  if (r <= 0) return `M${x},${y}h${w}v${h}h${-w}Z`
  return `M${x},${y + h}V${y + r}Q${x},${y} ${x + r},${y}H${x + w - r}Q${x + w},${y} ${x + w},${y + r}V${y + h}Z`
}

// --- table views ---

function DailyTable({ days }: { days: DayUsage[] }) {
  const { t } = useTranslation()
  return (
    <div className="max-h-96 overflow-auto">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>{t('usage.day')}</TableHead>
            <TableHead className="text-right">{t('usage.prompt')}</TableHead>
            <TableHead className="text-right">{t('usage.completion')}</TableHead>
            <TableHead className="text-right">{t('usage.total')}</TableHead>
            <TableHead className="text-right">{t('usage.requests')}</TableHead>
            <TableHead className="text-right">{t('usage.errors')}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {[...days].reverse().map((d) => (
            <TableRow key={d.day}>
              <TableCell>{fmtDay(d.day, true)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(d.prompt_tokens)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(d.completion_tokens)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(d.prompt_tokens + d.completion_tokens)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(d.requests)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{d.errors ? fmtCount(d.errors) : '–'}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  )
}

function GroupTable({ rows, labelHead, empty }: { rows: UsageGroup[]; labelHead: string; empty: string }) {
  const { t } = useTranslation()
  if (rows.length === 0) return <p className="text-sm text-muted-foreground">{t('usage.none')}</p>
  return (
    <Card className="overflow-x-auto">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>{labelHead}</TableHead>
            <TableHead className="text-right">{t('usage.prompt')}</TableHead>
            <TableHead className="text-right">{t('usage.completion')}</TableHead>
            <TableHead className="text-right">{t('usage.total')}</TableHead>
            <TableHead className="text-right">{t('usage.requests')}</TableHead>
            <TableHead className="text-right">{t('usage.errors')}</TableHead>
            <TableHead className="text-right" title={t('models.speedHint')}>
              {t('usage.speed')}
            </TableHead>
            <TableHead className="text-right" title={t('models.speedHint')}>
              {t('usage.ttft')}
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((r, i) => (
            <TableRow key={`${r.key_id ?? ''}${r.label ?? ''}${i}`}>
              <TableCell className="font-medium">{r.label ?? <span className="text-muted-foreground">{empty}</span>}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(r.prompt_tokens)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(r.completion_tokens)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(r.prompt_tokens + r.completion_tokens)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtExact(r.requests)}</TableCell>
              <TableCell className="text-right font-mono text-xs">{r.errors ? fmtCount(r.errors) : '–'}</TableCell>
              <TableCell className="text-right font-mono text-xs">{r.tokens_per_sec != null ? r.tokens_per_sec.toFixed(1) : '–'}</TableCell>
              <TableCell className="text-right font-mono text-xs">{fmtMs(r.avg_ttft_ms)}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </Card>
  )
}
