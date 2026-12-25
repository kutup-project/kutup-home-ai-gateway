import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Check, Copy, KeyRound, MoreHorizontal, Pencil, Plus, Power, RefreshCw, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { api } from '../api'
import { fmtCount, fmtTime } from '../format'
import { WINDOWS, emptyLimits, type KeyLimits, type KeyWithUsage, type UpstreamInfo, type VirtualKey } from '../types'
import { Badge } from '../ui/components/badge'
import { Button } from '../ui/components/button'
import { Card } from '../ui/components/card'
import { Checkbox } from '../ui/components/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '../ui/components/dialog'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '../ui/components/dropdown-menu'
import { Field } from '../ui/components/field'
import { Input } from '../ui/components/input'
import { Label } from '../ui/components/label'
import { PageBody, PageHeader } from '../ui/components/page'
import { EmptyState, LoadingPanel } from '../ui/components/states'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '../ui/components/table'
import { Textarea } from '../ui/components/textarea'

/** Unix seconds -> "YYYY-MM-DD" in local time (for <input type="date">). */
function toDateInput(secs: number | null): string {
  if (!secs) return ''
  const d = new Date(secs * 1000)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`
}

/** "YYYY-MM-DD" -> unix seconds at the end of that day, local time; '' = no expiry. */
function fromDateInput(v: string): number | null {
  if (!v) return null
  const t = new Date(`${v}T23:59:59`).getTime()
  return Number.isFinite(t) ? Math.floor(t / 1000) : null
}

function tomorrow(): string {
  return toDateInput(Math.floor(Date.now() / 1000) + 86_400)
}

type Pending =
  | { kind: 'edit'; item: KeyWithUsage }
  | { kind: 'rotate'; key: VirtualKey }
  | { kind: 'delete'; key: VirtualKey }
  | null

export function KeysPage() {
  const { t } = useTranslation()
  const [keys, setKeys] = useState<KeyWithUsage[] | null>(null)
  const [creating, setCreating] = useState(false)
  const [secret, setSecret] = useState<{ name: string; value: string } | null>(null)
  const [pending, setPending] = useState<Pending>(null)

  const load = useCallback(() => {
    api.keys().then(setKeys, (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')))
  }, [t])
  useEffect(load, [load])

  const act = async (fn: () => Promise<unknown>, done?: string) => {
    try {
      await fn()
      if (done) toast.success(done)
      load()
      return true
    } catch (e) {
      toast.error(e instanceof Error ? e.message : t('errors.failed'))
      return false
    }
  }

  return (
    <PageBody>
      <PageHeader
        title={t('keys.title')}
        description={t('keys.description')}
        actions={
          <Button onClick={() => setCreating(true)}>
            <Plus />
            {t('keys.create')}
          </Button>
        }
      />
      {keys === null ? (
        <LoadingPanel label={t('common.loading')} />
      ) : keys.length === 0 ? (
        <EmptyState title={t('keys.empty')} description={t('keys.description')} />
      ) : (
        <Card className="overflow-x-auto">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t('keys.name')}</TableHead>
                <TableHead>{t('keys.prefix')}</TableHead>
                <TableHead>{t('keys.status')}</TableHead>
                <TableHead>{t('keys.models')}</TableHead>
                <TableHead className="text-right" title={t('keys.usageTotal')}>
                  {t('keys.today')}
                </TableHead>
                <TableHead>{t('keys.lastUsed')}</TableHead>
                <TableHead>
                  <span className="sr-only">{t('keys.actions', { name: '' })}</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {keys.map((item) => {
                const k = item.key
                const expired = k.expires_at !== null && k.expires_at * 1000 <= Date.now()
                return (
                  <TableRow key={k.id} className={k.enabled ? undefined : 'text-muted-foreground'}>
                    <TableCell className="font-medium">
                      {k.name}
                      {k.note ? <span className="block max-w-56 truncate text-xs font-normal text-muted-foreground">{k.note}</span> : null}
                    </TableCell>
                    <TableCell className="font-mono text-xs">{k.key_prefix}…</TableCell>
                    <TableCell className="whitespace-nowrap">
                      {!k.enabled ? (
                        <Badge variant="warn">{t('keys.disabled')}</Badge>
                      ) : expired ? (
                        <Badge variant="danger">{t('keys.expired')}</Badge>
                      ) : (
                        <Badge variant="ok">{t('keys.enabled')}</Badge>
                      )}
                      {k.log_bodies ? (
                        <Badge variant="outline" className="ml-1.5">
                          {t('keys.logsContent')}
                        </Badge>
                      ) : null}
                      {k.expires_at !== null && !expired ? (
                        <span className="block text-xs text-muted-foreground">
                          {t('keys.expiresOn', { date: new Date(k.expires_at * 1000).toLocaleDateString() })}
                        </span>
                      ) : null}
                    </TableCell>
                    <TableCell className="max-w-56 truncate font-mono text-xs" title={k.allowed_models?.join(', ')}>
                      {k.allowed_models ? k.allowed_models.join(', ') || t('common.none') : t('keys.allModels')}
                    </TableCell>
                    <TableCell className="whitespace-nowrap text-right font-mono text-xs">
                      {fmtCount(item.total.requests)} · {fmtCount(item.total.tokens)} tok
                    </TableCell>
                    <TableCell className="whitespace-nowrap text-xs">{fmtTime(k.last_used_at)}</TableCell>
                    <TableCell className="text-right">
                      <DropdownMenu>
                        <DropdownMenuTrigger asChild>
                          <Button variant="ghost" size="icon" aria-label={t('keys.actions', { name: k.name })}>
                            <MoreHorizontal />
                          </Button>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent align="end">
                          <DropdownMenuItem onSelect={() => setPending({ kind: 'edit', item })}>
                            <Pencil />
                            {t('keys.edit')}
                          </DropdownMenuItem>
                          <DropdownMenuItem onSelect={() => void act(() => api.updateKey(k.id, { enabled: !k.enabled }), t('keys.saved'))}>
                            <Power />
                            {k.enabled ? t('keys.disable') : t('keys.enable')}
                          </DropdownMenuItem>
                          <DropdownMenuItem onSelect={() => setPending({ kind: 'rotate', key: k })}>
                            <RefreshCw />
                            {t('keys.rotate')}
                          </DropdownMenuItem>
                          <DropdownMenuSeparator />
                          <DropdownMenuItem className="text-destructive focus:text-destructive" onSelect={() => setPending({ kind: 'delete', key: k })}>
                            <Trash2 />
                            {t('common.delete')}
                          </DropdownMenuItem>
                        </DropdownMenuContent>
                      </DropdownMenu>
                    </TableCell>
                  </TableRow>
                )
              })}
            </TableBody>
          </Table>
        </Card>
      )}

      <CreateKeyDialog
        open={creating}
        onOpenChange={setCreating}
        onCreated={(name, value) => {
          setSecret({ name, value })
          load()
        }}
      />
      <SecretDialog secret={secret} onClose={() => setSecret(null)} />
      <EditKeyDialog item={pending?.kind === 'edit' ? pending.item : null} onClose={() => setPending(null)} onSaved={load} />

      <Dialog open={pending?.kind === 'rotate'} onOpenChange={(o) => !o && setPending(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('keys.rotateTitle', { name: pending?.kind === 'rotate' ? pending.key.name : '' })}</DialogTitle>
            <DialogDescription>{t('keys.rotateDescription')}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setPending(null)}>
              {t('common.cancel')}
            </Button>
            <Button
              onClick={() => {
                if (pending?.kind !== 'rotate') return
                const k = pending.key
                void api.rotateKey(k.id).then(
                  (r) => {
                    setPending(null)
                    setSecret({ name: k.name, value: r.secret })
                    load()
                  },
                  (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')),
                )
              }}
            >
              <RefreshCw />
              {t('keys.rotate')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={pending?.kind === 'delete'} onOpenChange={(o) => !o && setPending(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('keys.deleteTitle', { name: pending?.kind === 'delete' ? pending.key.name : '' })}</DialogTitle>
            <DialogDescription>{t('keys.deleteDescription')}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setPending(null)}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                if (pending?.kind !== 'delete') return
                const id = pending.key.id
                void act(() => api.deleteKey(id)).then(() => setPending(null))
              }}
            >
              {t('common.delete')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </PageBody>
  )
}

function CreateKeyDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean
  onOpenChange: (o: boolean) => void
  onCreated: (name: string, secret: string) => void
}) {
  const { t } = useTranslation()
  const [name, setName] = useState('')
  const [expires, setExpires] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    if (open) {
      setName('')
      setExpires('')
    }
  }, [open])
  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    try {
      const r = await api.createKey(name.trim(), fromDateInput(expires))
      onOpenChange(false)
      toast.success(t('keys.created'))
      onCreated(r.key.name, r.secret)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('errors.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('keys.createTitle')}</DialogTitle>
          <DialogDescription>{t('keys.createDescription')}</DialogDescription>
        </DialogHeader>
        <form className="space-y-4" onSubmit={submit}>
          <Field label={t('keys.name')} required>
            {(p) => <Input {...p} value={name} maxLength={64} onChange={(e) => setName(e.target.value)} required autoFocus />}
          </Field>
          <Field label={t('keys.expires')} description={t('keys.expiresHint')}>
            {(p) => <Input {...p} type="date" min={tomorrow()} value={expires} onChange={(e) => setExpires(e.target.value)} />}
          </Field>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" disabled={busy || !name.trim()}>
              <KeyRound />
              {t('keys.create')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** Shows a new key exactly once. */
function SecretDialog({ secret, onClose }: { secret: { name: string; value: string } | null; onClose: () => void }) {
  const { t } = useTranslation()
  const [copied, setCopied] = useState(false)
  useEffect(() => setCopied(false), [secret])
  return (
    <Dialog open={secret !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('keys.secretTitle')}</DialogTitle>
          <DialogDescription>{t('keys.secretDescription')}</DialogDescription>
        </DialogHeader>
        <div className="flex items-center gap-2">
          <code className="min-w-0 flex-1 select-all break-all rounded-md border border-border bg-muted px-3 py-2 font-mono text-sm">{secret?.value}</code>
          <Button
            variant="outline"
            size="icon"
            aria-label={copied ? t('common.copied') : t('common.copy')}
            onClick={() => {
              if (!secret) return
              void navigator.clipboard?.writeText(secret.value).then(() => setCopied(true))
            }}
          >
            {copied ? <Check /> : <Copy />}
          </Button>
        </div>
        <DialogFooter>
          <Button onClick={onClose}>{t('common.close')}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function EditKeyDialog({ item, onClose, onSaved }: { item: KeyWithUsage | null; onClose: () => void; onSaved: () => void }) {
  const { t } = useTranslation()
  const [name, setName] = useState('')
  const [allModels, setAllModels] = useState(true)
  const [models, setModels] = useState<string[]>([])
  const [limits, setLimits] = useState<KeyLimits>(emptyLimits())
  const [note, setNote] = useState('')
  const [logBodies, setLogBodies] = useState(false)
  const [expires, setExpires] = useState('')
  const [upstreams, setUpstreams] = useState<UpstreamInfo[]>([])
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!item) return
    const k = item.key
    setName(k.name)
    setAllModels(k.allowed_models === null)
    setModels(k.allowed_models ?? [])
    setLimits({
      hour_tokens: k.hour_tokens,
      day_tokens: k.day_tokens,
      week_tokens: k.week_tokens,
      month_tokens: k.month_tokens,
      hour_requests: k.hour_requests,
      day_requests: k.day_requests,
      week_requests: k.week_requests,
      month_requests: k.month_requests,
    })
    setNote(k.note ?? '')
    setLogBodies(k.log_bodies)
    setExpires(toDateInput(k.expires_at))
    api.upstreams().then(setUpstreams, () => setUpstreams([]))
  }, [item])

  const known = new Set(upstreams.flatMap((u) => [`${u.name}/*`, ...u.models.map((m) => m.id)]))
  // entries for endpoints or models that are gone, so they can be unticked
  const stale = models.filter((m) => !known.has(m))
  const toggle = (m: string, on: boolean) => setModels((list) => (on ? [...list, m] : list.filter((x) => x !== m)))

  const setLimit = (field: keyof KeyLimits, raw: string) => {
    const n = raw.trim() === '' ? null : Math.max(0, Math.floor(Number(raw)))
    setLimits((l) => ({ ...l, [field]: Number.isFinite(n) ? n : null }))
  }

  const save = async () => {
    if (!item) return
    setBusy(true)
    try {
      await api.updateKey(item.key.id, {
        name: name.trim(),
        allowed_models: allModels ? null : models,
        limits,
        note: note.trim() || null,
        log_bodies: logBodies,
        ...(expires !== toDateInput(item.key.expires_at) ? { expires_at: fromDateInput(expires) } : {}),
      })
      toast.success(t('keys.saved'))
      onSaved()
      onClose()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : t('errors.failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={item !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[90svh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t('keys.editTitle', { name: item?.key.name ?? '' })}</DialogTitle>
        </DialogHeader>
        <div className="space-y-5">
          <Field label={t('keys.name')} required>
            {(p) => <Input {...p} value={name} maxLength={64} onChange={(e) => setName(e.target.value)} />}
          </Field>

          <fieldset className="space-y-2">
            <legend className="text-sm font-medium">{t('keys.models')}</legend>
            <div className="flex items-center gap-2">
              <Checkbox id="all-models" checked={allModels} onCheckedChange={(c) => setAllModels(c === true)} />
              <Label htmlFor="all-models">{t('keys.allModels')}</Label>
            </div>
            {allModels && upstreams.some((u) => u.kind && u.kind !== 'openai') ? (
              <p className="pl-6 text-xs text-muted-foreground">{t('keys.toolsHint')}</p>
            ) : null}
            {!allModels ? (
              <div className="space-y-3 pl-6">
                {upstreams.map((u) => {
                  const wild = `${u.name}/*`
                  const whole = models.includes(wild)
                  return (
                    <div key={u.name} className="space-y-1.5">
                      <div className="flex items-center gap-2">
                        <Checkbox id={`m-${wild}`} checked={whole} onCheckedChange={(c) => toggle(wild, c === true)} />
                        <Label htmlFor={`m-${wild}`} className="text-sm">
                          {t('keys.allOf', { name: u.name })}
                        </Label>
                        {u.kind && u.kind !== 'openai' ? <Badge variant="outline">{t('models.toolBadge')}</Badge> : null}
                      </div>
                      {!whole ? (
                        <ul className="grid gap-1.5 pl-6 sm:grid-cols-2">
                          {u.models.map((m) => (
                            <li key={m.id} className="flex items-center gap-2">
                              <Checkbox id={`m-${m.id}`} checked={models.includes(m.id)} onCheckedChange={(c) => toggle(m.id, c === true)} />
                              <Label htmlFor={`m-${m.id}`} className="font-mono text-xs">
                                {m.id}
                              </Label>
                            </li>
                          ))}
                        </ul>
                      ) : null}
                    </div>
                  )
                })}
                {stale.length ? (
                  <ul className="grid gap-1.5 sm:grid-cols-2">
                    {stale.map((m) => (
                      <li key={m} className="flex items-center gap-2">
                        <Checkbox id={`m-${m}`} checked onCheckedChange={(c) => toggle(m, c === true)} />
                        <Label htmlFor={`m-${m}`} className="font-mono text-xs text-muted-foreground">
                          {m}
                        </Label>
                      </li>
                    ))}
                  </ul>
                ) : null}
              </div>
            ) : null}
          </fieldset>

          <fieldset className="space-y-2">
            <legend className="text-sm font-medium">{t('keys.limits')}</legend>
            <p className="text-xs text-muted-foreground">{t('keys.limitsHint')}</p>
            <table className="w-full border-separate border-spacing-x-2 border-spacing-y-1.5 text-sm">
              <thead>
                <tr className="text-left text-xs uppercase tracking-wide text-muted-foreground">
                  <th />
                  <th className="font-semibold">{t('limit.tokens')}</th>
                  <th className="font-semibold">{t('limit.requests')}</th>
                  <th className="font-semibold">{t('keys.usage')}</th>
                </tr>
              </thead>
              <tbody>
                {WINDOWS.map((w) => (
                  <tr key={w}>
                    <th scope="row" className="whitespace-nowrap pr-2 text-left font-medium">
                      {t(`window.${w}`)}
                    </th>
                    {(['tokens', 'requests'] as const).map((kind) => {
                      const field = `${w}_${kind}` as keyof KeyLimits
                      return (
                        <td key={kind}>
                          <Input
                            type="number"
                            min={0}
                            inputMode="numeric"
                            className="h-8 font-mono text-sm"
                            placeholder="∞"
                            aria-label={`${t(`window.${w}`)} ${t(`limit.${kind}`)}`}
                            value={limits[field] ?? ''}
                            onChange={(e) => setLimit(field, e.target.value)}
                          />
                        </td>
                      )
                    })}
                    <td className="whitespace-nowrap font-mono text-xs text-muted-foreground">
                      {item ? `${fmtCount(item.usage[w].tokens)} · ${fmtCount(item.usage[w].requests)}` : ''}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </fieldset>

          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <Checkbox id="log-bodies" checked={logBodies} onCheckedChange={(c) => setLogBodies(c === true)} />
              <Label htmlFor="log-bodies">{t('keys.logBodies')}</Label>
            </div>
            <p className="pl-6 text-xs text-muted-foreground">{t('keys.logBodiesHint')}</p>
          </div>

          <Field label={t('keys.expires')} description={t('keys.expiresHint')}>
            {(p) => <Input {...p} type="date" min={tomorrow()} value={expires} onChange={(e) => setExpires(e.target.value)} />}
          </Field>

          <Field label={t('keys.note')}>
            {(p) => <Textarea {...p} rows={2} maxLength={500} value={note} onChange={(e) => setNote(e.target.value)} />}
          </Field>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button onClick={() => void save()} disabled={busy || !name.trim()}>
            {t('common.save')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
