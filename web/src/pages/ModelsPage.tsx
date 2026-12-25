import { useEffect, useState, type FormEvent } from 'react'
import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { api } from '../api'
import { fmtCount, fmtDuration, fmtMs, fmtTime } from '../format'
import type { UpstreamInfo, UpstreamInput } from '../types'
import { Badge } from '../ui/components/badge'
import { Button } from '../ui/components/button'
import { Card } from '../ui/components/card'
import { Checkbox } from '../ui/components/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '../ui/components/dialog'
import { Field } from '../ui/components/field'
import { Input } from '../ui/components/input'
import { Label } from '../ui/components/label'
import { PageBody, PageHeader } from '../ui/components/page'
import { PasswordInput } from '../ui/components/password-input'
import { LoadingPanel } from '../ui/components/states'

const fail = (e: unknown, fallback: string) => toast.error(e instanceof Error ? e.message : fallback)

export function ModelsPage() {
  const { t } = useTranslation()
  const [list, setList] = useState<UpstreamInfo[] | null>(null)
  const [busy, setBusy] = useState(false)
  // null = closed; 'new' = add; an upstream = edit
  const [editing, setEditing] = useState<UpstreamInfo | 'new' | null>(null)
  const [deleting, setDeleting] = useState<UpstreamInfo | null>(null)

  useEffect(() => {
    api.upstreams().then(setList, (e: unknown) => fail(e, t('errors.failed')))
  }, [t])

  const refresh = async () => {
    setBusy(true)
    try {
      setList(await api.refreshUpstreams())
    } catch (e) {
      fail(e, t('errors.failed'))
    } finally {
      setBusy(false)
    }
  }

  const remove = async () => {
    if (deleting?.id == null) return
    try {
      await api.deleteUpstream(deleting.id)
      setDeleting(null)
      setList(await api.upstreams())
    } catch (e) {
      fail(e, t('errors.failed'))
    }
  }

  return (
    <PageBody>
      <PageHeader
        title={t('models.title')}
        description={t('models.description')}
        actions={
          <div className="flex gap-2">
            <Button variant="outline" onClick={() => void refresh()} disabled={busy}>
              <RefreshCw className={busy ? 'animate-spin' : undefined} />
              {t('common.refresh')}
            </Button>
            <Button onClick={() => setEditing('new')}>
              <Plus />
              {t('models.add')}
            </Button>
          </div>
        }
      />
      {list === null ? (
        <LoadingPanel label={t('common.loading')} />
      ) : (
        list.map((u) => (
          <Card key={u.name} className="p-5">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="font-display text-base font-semibold">{u.name}</h2>
              {u.kind && u.kind !== 'openai' ? <Badge variant="outline">{t('models.toolBadge')}</Badge> : null}
              {u.ok ? <Badge variant="ok">{t('models.online')}</Badge> : <Badge variant="danger">{t('models.offline')}</Badge>}
              {u.source === 'config' ? <Badge variant="outline">{t('models.fromConfig')}</Badge> : null}
              <span className="min-w-0 truncate font-mono text-xs text-muted-foreground">{u.base_url}</span>
              {u.source === 'ui' ? (
                <span className="ml-auto flex gap-1">
                  <Button variant="ghost" size="icon" aria-label={t('models.editTitle', { name: u.name })} onClick={() => setEditing(u)}>
                    <Pencil />
                  </Button>
                  <Button variant="ghost" size="icon" aria-label={t('models.deleteTitle', { name: u.name })} onClick={() => setDeleting(u)}>
                    <Trash2 />
                  </Button>
                </span>
              ) : null}
            </div>
            <p className="mt-1 text-xs text-muted-foreground">
              {t('models.settings', {
                max: u.max_sessions,
                idle: fmtDuration(u.session_idle_secs),
                queue: u.queue_max,
                timeout: fmtDuration(u.queue_timeout_secs),
              })}
              {' · '}
              {t('models.checked', { when: fmtTime(u.checked_at) })}
              {u.api_key_hint ? ` · ${t('models.keySet', { hint: u.api_key_hint })}` : u.api_key_env ? ` · ${t('models.keyEnv', { env: u.api_key_env })}` : ''}
            </p>
            {u.error ? <p className="mt-2 text-sm text-destructive">{u.error}</p> : null}
            {u.models.length ? (
              <ul className="mt-4 divide-y divide-border rounded-lg border border-border">
                {u.models.map((m) => (
                  <li key={m.id} className="flex flex-wrap items-center gap-x-4 gap-y-1 px-3 py-2 text-sm">
                    <span className="min-w-0 flex-1 truncate font-mono">{m.id}</span>
                    {!u.kind || u.kind === 'openai' ? (
                      <>
                        <span className="text-xs text-muted-foreground" title={t('models.speedHint')}>
                          {t('models.speed')}: <span className="font-mono">{m.tokens_per_sec != null ? `${m.tokens_per_sec.toFixed(1)} tok/s` : '–'}</span>
                        </span>
                        <span className="text-xs text-muted-foreground" title={t('models.speedHint')}>
                          {t('models.ttft')}: <span className="font-mono">{fmtMs(m.avg_ttft_ms)}</span>
                        </span>
                        <span className="text-xs text-muted-foreground">
                          {t('models.context')}: <span className="font-mono">{m.context_length ? fmtCount(m.context_length) : t('models.unknown')}</span>
                        </span>
                      </>
                    ) : null}
                  </li>
                ))}
              </ul>
            ) : null}
          </Card>
        ))
      )}

      <UpstreamDialog
        target={editing}
        onClose={() => setEditing(null)}
        onSaved={(l) => {
          setList(l)
          setEditing(null)
        }}
      />

      <Dialog open={deleting !== null} onOpenChange={(o) => !o && setDeleting(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('models.deleteTitle', { name: deleting?.name ?? '' })}</DialogTitle>
            <DialogDescription>{t('models.deleteDescription')}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleting(null)}>
              {t('common.cancel')}
            </Button>
            <Button variant="destructive" onClick={() => void remove()}>
              {t('common.delete')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </PageBody>
  )
}

const DEFAULTS: UpstreamInput = {
  base_url: '',
  max_sessions: 3,
  session_idle_secs: 600,
  queue_max: 50,
  queue_timeout_secs: 600,
  read_timeout_secs: 600,
}

const NUMBER_FIELDS = [
  ['max_sessions', 'models.maxSessions', 1],
  ['session_idle_secs', 'models.idle', 0],
  ['queue_max', 'models.queueMax', 0],
  ['queue_timeout_secs', 'models.queueTimeout', 0],
  ['read_timeout_secs', 'models.readTimeout', 1],
] as const

function UpstreamDialog({
  target,
  onClose,
  onSaved,
}: {
  target: UpstreamInfo | 'new' | null
  onClose: () => void
  onSaved: (list: UpstreamInfo[]) => void
}) {
  const { t } = useTranslation()
  const isNew = target === 'new'
  const existing = target !== null && target !== 'new' ? target : null
  const [name, setName] = useState('')
  const [form, setForm] = useState<UpstreamInput>(DEFAULTS)
  const [apiKey, setApiKey] = useState('')
  const [removeKey, setRemoveKey] = useState(false)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (target === null) return
    setApiKey('')
    setRemoveKey(false)
    if (target === 'new') {
      setName('')
      setForm(DEFAULTS)
    } else {
      setName(target.name)
      setForm({
        base_url: target.base_url,
        max_sessions: target.max_sessions,
        session_idle_secs: target.session_idle_secs,
        queue_max: target.queue_max,
        queue_timeout_secs: target.queue_timeout_secs,
        read_timeout_secs: target.read_timeout_secs,
      })
    }
  }, [target])

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    // api_key: a new value replaces; "remove" clears; otherwise it is left unchanged
    const key = apiKey.trim() ? apiKey.trim() : removeKey ? null : undefined
    const body: UpstreamInput = { ...form, base_url: form.base_url.trim(), ...(key !== undefined ? { api_key: key } : {}) }
    try {
      const list = isNew ? await api.createUpstream({ ...body, name: name.trim() }) : await api.updateUpstream(existing?.id ?? 0, body)
      setApiKey('')
      toast.success(t('models.saved'))
      onSaved(list)
    } catch (err) {
      fail(err, t('errors.failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={target !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[90svh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{isNew ? t('models.addTitle') : t('models.editTitle', { name: existing?.name ?? '' })}</DialogTitle>
        </DialogHeader>
        <form className="space-y-4" onSubmit={submit} autoComplete="off">
          <Field label={t('models.name')} description={t('models.nameHint')} required>
            {(p) => (
              <Input
                {...p}
                value={name}
                maxLength={48}
                pattern="[A-Za-z0-9._\-]+"
                disabled={!isNew}
                onChange={(e) => setName(e.target.value)}
                required
                autoFocus={isNew}
              />
            )}
          </Field>
          <Field label={t('models.baseUrl')} description={t('models.baseUrlHint')} required>
            {(p) => (
              <Input
                {...p}
                type="url"
                className="font-mono text-sm"
                placeholder="https://api.example.com/v1"
                value={form.base_url}
                onChange={(e) => setForm((f) => ({ ...f, base_url: e.target.value }))}
                required
              />
            )}
          </Field>
          <Field
            label={t('models.apiKey')}
            description={existing?.api_key_hint ? t('models.apiKeyKeep', { hint: existing.api_key_hint }) : t('models.apiKeyHint')}
          >
            {(p) => <PasswordInput {...p} autoComplete="new-password" value={apiKey} disabled={removeKey} onChange={(e) => setApiKey(e.target.value)} />}
          </Field>
          {existing?.api_key_hint ? (
            <div className="flex items-center gap-2">
              <Checkbox id="remove-key" checked={removeKey} onCheckedChange={(c) => setRemoveKey(c === true)} />
              <Label htmlFor="remove-key">{t('models.removeKey')}</Label>
            </div>
          ) : null}
          <fieldset className="space-y-2">
            <legend className="text-sm font-medium">{t('models.limits')}</legend>
            <div className="grid gap-3 sm:grid-cols-2">
              {NUMBER_FIELDS.map(([field, label, min]) => (
                <Field key={field} label={t(label)}>
                  {(p) => (
                    <Input
                      {...p}
                      type="number"
                      inputMode="numeric"
                      min={min}
                      className="font-mono text-sm"
                      value={form[field]}
                      onChange={(e) => setForm((f) => ({ ...f, [field]: Math.max(min, Math.floor(Number(e.target.value) || 0)) }))}
                      required
                    />
                  )}
                </Field>
              ))}
            </div>
          </fieldset>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" disabled={busy || !name.trim() || !form.base_url.trim()}>
              {t('common.save')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
