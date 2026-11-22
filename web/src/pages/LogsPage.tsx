import { useCallback, useEffect, useState } from 'react'
import { FileText, RefreshCw } from 'lucide-react'
import { LogDetailDialog } from '../features/LogDetailDialog'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { api } from '../api'
import { fmtCount, fmtMs, fmtTime } from '../format'
import type { KeyWithUsage, LogRow } from '../types'
import { Badge } from '../ui/components/badge'
import { Button } from '../ui/components/button'
import { Card } from '../ui/components/card'
import { Checkbox } from '../ui/components/checkbox'
import { Label } from '../ui/components/label'
import { PageBody, PageHeader } from '../ui/components/page'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '../ui/components/select'
import { EmptyState, LoadingPanel } from '../ui/components/states'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '../ui/components/table'

const PAGE = 100

export function LogsPage() {
  const { t } = useTranslation()
  const [rows, setRows] = useState<LogRow[] | null>(null)
  const [keys, setKeys] = useState<KeyWithUsage[]>([])
  const [keyId, setKeyId] = useState<string>('all')
  const [errors, setErrors] = useState(false)
  const [more, setMore] = useState(false)
  const [open, setOpen] = useState<number | null>(null)

  const load = useCallback(
    (before?: number) => {
      api
        .logs({ key_id: keyId === 'all' ? undefined : Number(keyId), errors, before })
        .then(
          (r) => {
            setRows((prev) => (before && prev ? [...prev, ...r] : r))
            setMore(r.length === PAGE)
          },
          (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')),
        )
    },
    [keyId, errors, t],
  )

  useEffect(() => load(), [load])
  useEffect(() => {
    api.keys().then(setKeys, () => setKeys([]))
  }, [])

  return (
    <PageBody>
      <PageHeader
        title={t('logs.title')}
        description={t('logs.description')}
        actions={
          <Button variant="outline" onClick={() => load()}>
            <RefreshCw />
            {t('common.refresh')}
          </Button>
        }
      />
      <div className="flex flex-wrap items-center gap-4">
        <Select value={keyId} onValueChange={setKeyId}>
          <SelectTrigger className="w-56" aria-label={t('logs.key')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">{t('logs.allKeys')}</SelectItem>
            {keys.map((k) => (
              <SelectItem key={k.key.id} value={String(k.key.id)}>
                {k.key.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <div className="flex items-center gap-2">
          <Checkbox id="errors-only" checked={errors} onCheckedChange={(c) => setErrors(c === true)} />
          <Label htmlFor="errors-only">{t('logs.errorsOnly')}</Label>
        </div>
      </div>
      {rows === null ? (
        <LoadingPanel label={t('common.loading')} />
      ) : rows.length === 0 ? (
        <EmptyState title={t('logs.empty')} description={t('logs.description')} />
      ) : (
        <>
          <Card className="overflow-x-auto">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t('logs.time')}</TableHead>
                  <TableHead>{t('logs.key')}</TableHead>
                  <TableHead>{t('logs.model')}</TableHead>
                  <TableHead>{t('logs.status')}</TableHead>
                  <TableHead className="text-right">{t('logs.tokens')}</TableHead>
                  <TableHead className="text-right">{t('logs.latency')}</TableHead>
                  <TableHead className="text-right">{t('logs.queued')}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((r) => (
                  <TableRow
                    key={r.id}
                    className="cursor-pointer hover:bg-muted/50"
                    tabIndex={0}
                    onClick={() => setOpen(r.id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') setOpen(r.id)
                    }}
                  >
                    <TableCell className="whitespace-nowrap font-mono text-xs">
                      {r.has_body ? <FileText className="mr-1.5 inline size-3.5 text-primary" aria-label={t('logs.hasBody')} /> : null}
                      {fmtTime(r.started_at, true)}
                    </TableCell>
                    <TableCell>
                      <span className="font-medium">{r.key_name ?? '–'}</span>
                      {r.session ? <span className="block max-w-48 truncate font-mono text-xs text-muted-foreground">{r.session}</span> : null}
                    </TableCell>
                    <TableCell className="font-mono text-xs">
                      {r.upstream}/{r.model}
                      <span className="block text-muted-foreground">
                        {r.endpoint}
                        {r.stream ? ' · stream' : ''}
                      </span>
                    </TableCell>
                    <TableCell>
                      <Badge variant={r.status < 400 ? 'ok' : 'danger'}>{r.status}</Badge>
                      {r.error ? (
                        <span className="mt-1 block max-w-64 truncate text-xs text-destructive" title={r.error}>
                          {r.error}
                        </span>
                      ) : null}
                    </TableCell>
                    <TableCell
                      className="whitespace-nowrap text-right font-mono text-xs"
                      title={r.usage_estimated ? t('logs.estimated') : undefined}
                    >
                      {r.usage_estimated ? '≈ ' : ''}
                      {fmtCount(r.prompt_tokens)} → {fmtCount(r.completion_tokens)}
                    </TableCell>
                    <TableCell className="text-right font-mono text-xs">{fmtMs(r.latency_ms)}</TableCell>
                    <TableCell className="text-right font-mono text-xs">{r.queued_ms > 0 ? fmtMs(r.queued_ms) : '–'}</TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </Card>
          {more ? (
            <div className="flex justify-center">
              <Button variant="outline" onClick={() => load(rows[rows.length - 1]?.id)}>
                {t('logs.more')}
              </Button>
            </div>
          ) : null}
        </>
      )}
      <LogDetailDialog id={open} onClose={() => setOpen(null)} />
    </PageBody>
  )
}
