import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { api } from '../api'
import { fmtCount, fmtMs, fmtTime } from '../format'
import type { LogDetail } from '../types'
import { Alert } from '../ui/components/alert'
import { Badge } from '../ui/components/badge'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '../ui/components/dialog'
import { LoadingPanel } from '../ui/components/states'
import { cn } from '../ui/lib/cn'

interface Msg {
  role: string
  content: unknown
  tool_calls?: { function?: { name?: string; arguments?: string } }[]
  name?: string
  tool_call_id?: string
}

/** Text of a chat message's content (string, or OpenAI content parts). */
function textOf(content: unknown): string {
  if (typeof content === 'string') return content
  if (Array.isArray(content))
    return content
      .map((p) => (p && typeof p === 'object' && 'text' in p ? String((p as { text: unknown }).text) : '[non-text part]'))
      .join('\n')
  return content == null ? '' : JSON.stringify(content, null, 2)
}

const ROLE_STYLE: Record<string, string> = {
  system: 'border-l-primary/60 bg-muted/40',
  user: 'border-l-status-ok bg-muted/20',
  assistant: 'border-l-status-neutral',
  tool: 'border-l-status-warn bg-muted/30',
}

/** One logged request: metadata, then the conversation as sent and the model's answer. */
export function LogDetailDialog({ id, onClose }: { id: number | null; onClose: () => void }) {
  const { t } = useTranslation()
  const [data, setData] = useState<LogDetail | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    setData(null)
    setError(null)
    if (id === null) return
    api.logDetail(id).then(setData, (e: unknown) => setError(e instanceof Error ? e.message : t('errors.failed')))
  }, [id, t])

  let request: Record<string, unknown> | null = null
  if (data?.body) {
    try {
      request = JSON.parse(data.body.request) as Record<string, unknown>
    } catch {
      request = null // cut at the size limit: shown raw below
    }
  }
  const messages = (request?.messages as Msg[] | undefined) ?? []
  const prompt = typeof request?.prompt === 'string' ? request.prompt : null
  const tools = (request?.tools as { function?: { name?: string } }[] | undefined)?.map((x) => x.function?.name).filter(Boolean)
  const toolCalls = data?.body?.tool_calls ? (JSON.parse(data.body.tool_calls) as { name: string; arguments: string }[]) : []

  return (
    <Dialog open={id !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[92svh] overflow-y-auto sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t('logs.detailTitle', { id: id ?? '' })}</DialogTitle>
          {data ? (
            <DialogDescription className="flex flex-wrap items-center gap-x-3 gap-y-1">
              <Badge variant={data.log.status < 400 ? 'ok' : 'danger'}>{data.log.status}</Badge>
              <span className="font-mono text-xs">{fmtTime(data.log.started_at, true)}</span>
              <span>{data.log.key_name ?? '–'}</span>
              <span className="font-mono text-xs">
                {data.log.upstream}/{data.log.model}
              </span>
              <span className="font-mono text-xs" title={data.log.usage_estimated ? t('logs.estimated') : undefined}>
                {data.log.usage_estimated ? '≈ ' : ''}
                {fmtCount(data.log.prompt_tokens)} → {fmtCount(data.log.completion_tokens)} tok · {fmtMs(data.log.latency_ms)}
                {data.log.queued_ms > 0 ? ` · ${t('logs.queued')} ${fmtMs(data.log.queued_ms)}` : ''}
              </span>
            </DialogDescription>
          ) : null}
        </DialogHeader>

        {error ? <Alert variant="error">{error}</Alert> : null}
        {!data && !error ? <LoadingPanel label={t('common.loading')} /> : null}
        {data && !data.body ? <Alert variant="info">{t('logs.noBody')}</Alert> : null}

        {data?.body ? (
          <div className="space-y-5">
            {data.body.truncated ? <Alert variant="warn">{t('logs.truncated')}</Alert> : null}
            {data.log.error ? <Alert variant="error">{data.log.error}</Alert> : null}

            <section className="space-y-2">
              <h3 className="text-sm font-semibold">{t('logs.request')}</h3>
              {tools?.length ? (
                <p className="text-xs text-muted-foreground">
                  {t('logs.tools')}: <span className="font-mono">{tools.join(', ')}</span>
                </p>
              ) : null}
              {messages.map((m, i) => (
                <div key={i} className={cn('rounded-md border border-border border-l-4 p-3', ROLE_STYLE[m.role] ?? '')}>
                  <p className="mb-1 font-mono text-xs uppercase tracking-wide text-muted-foreground">
                    {m.role}
                    {m.name ? ` · ${m.name}` : ''}
                    {m.tool_call_id ? ` · ${m.tool_call_id}` : ''}
                  </p>
                  {textOf(m.content) ? <pre className="whitespace-pre-wrap break-words font-sans text-sm">{textOf(m.content)}</pre> : null}
                  {m.tool_calls?.map((c, j) => (
                    <pre key={j} className="mt-1 whitespace-pre-wrap break-words rounded bg-muted p-2 font-mono text-xs">
                      {c.function?.name}({c.function?.arguments})
                    </pre>
                  ))}
                </div>
              ))}
              {prompt ? <pre className="whitespace-pre-wrap break-words rounded-md border border-border p-3 text-sm">{prompt}</pre> : null}
              {!request ? (
                <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words rounded-md border border-border p-3 font-mono text-xs">
                  {data.body.request}
                </pre>
              ) : null}
            </section>

            <section className="space-y-2">
              <h3 className="text-sm font-semibold">{t('logs.response')}</h3>
              {data.body.reasoning ? (
                <details className="rounded-md border border-border p-3">
                  <summary className="cursor-pointer text-xs font-medium text-muted-foreground">{t('logs.thinking')}</summary>
                  <pre className="mt-2 whitespace-pre-wrap break-words font-sans text-xs text-muted-foreground">{data.body.reasoning}</pre>
                </details>
              ) : null}
              {data.body.response ? (
                <pre className="whitespace-pre-wrap break-words rounded-md border border-border border-l-4 border-l-primary p-3 font-sans text-sm">
                  {data.body.response}
                </pre>
              ) : null}
              {toolCalls.length ? (
                <div className="space-y-1">
                  <p className="text-xs font-medium text-muted-foreground">{t('logs.toolCalls')}</p>
                  {toolCalls.map((c, i) => (
                    <pre key={i} className="whitespace-pre-wrap break-words rounded bg-muted p-2 font-mono text-xs">
                      {c.name}({c.arguments})
                    </pre>
                  ))}
                </div>
              ) : null}
            </section>

            {request ? (
              <details>
                <summary className="cursor-pointer text-xs text-muted-foreground">{t('logs.rawRequest')}</summary>
                <pre className="mt-2 max-h-80 overflow-auto rounded-md border border-border p-3 font-mono text-xs">{data.body.request}</pre>
              </details>
            ) : null}
          </div>
        ) : null}
      </DialogContent>
    </Dialog>
  )
}
