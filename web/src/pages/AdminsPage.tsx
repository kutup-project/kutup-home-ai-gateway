import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Link2, Link2Off, Trash2, UserPlus } from 'lucide-react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { useSession } from '../App'
import { api } from '../api'
import { fmtTime } from '../format'
import type { Admin } from '../types'
import { Badge } from '../ui/components/badge'
import { Button } from '../ui/components/button'
import { Card } from '../ui/components/card'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '../ui/components/dialog'
import { Field } from '../ui/components/field'
import { Input } from '../ui/components/input'
import { PageBody, PageHeader } from '../ui/components/page'
import { PasswordInput } from '../ui/components/password-input'
import { LoadingPanel } from '../ui/components/states'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '../ui/components/table'

export function AdminsPage() {
  const me = useSession()
  const { t } = useTranslation()
  const [admins, setAdmins] = useState<Admin[] | null>(null)
  const [adding, setAdding] = useState(false)
  const [deleting, setDeleting] = useState<Admin | null>(null)
  const [linking, setLinking] = useState<Admin | null>(null)
  // "Sign in with Kutup" is configured: users can be linked to an account there
  const kutup = me.kutup !== null

  const load = useCallback(() => {
    api.admins().then(setAdmins, (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')))
  }, [t])
  useEffect(load, [load])

  const unlink = (a: Admin) => {
    void api.unlinkUserKutup(a.id).then(
      () => {
        toast.success(t('kutup.adminUnlinked', { name: a.username }))
        load()
      },
      (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')),
    )
  }

  return (
    <PageBody width="prose">
      <PageHeader
        title={t('admins.title')}
        description={t('admins.description')}
        actions={
          <Button onClick={() => setAdding(true)}>
            <UserPlus />
            {t('admins.add')}
          </Button>
        }
      />
      {admins === null ? (
        <LoadingPanel label={t('common.loading')} />
      ) : (
        <Card className="overflow-x-auto">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t('admins.username')}</TableHead>
                <TableHead>{t('admins.lastLogin')}</TableHead>
                <TableHead />
              </TableRow>
            </TableHeader>
            <TableBody>
              {admins.map((a) => (
                <TableRow key={a.id}>
                  <TableCell className="font-medium">
                    {a.username} {a.id === me.user.id ? <span className="text-muted-foreground">{t('admins.you')}</span> : null}
                    {kutup && a.kutup_linked ? <Badge className="ml-1">{t('kutup.badge')}</Badge> : null}
                  </TableCell>
                  <TableCell className="text-xs">{fmtTime(a.last_login_at)}</TableCell>
                  <TableCell>
                    {/* every row has the same slots, so the buttons line up in columns */}
                    <div className="flex items-center justify-end gap-1">
                      {kutup ? (
                        a.kutup_linked ? (
                          <Button variant="ghost" size="icon" aria-label={t('kutup.adminUnlink')} title={t('kutup.adminUnlink')} onClick={() => unlink(a)}>
                            <Link2Off />
                          </Button>
                        ) : (
                          <Button variant="ghost" size="icon" aria-label={t('kutup.adminLink')} title={t('kutup.adminLink')} onClick={() => setLinking(a)}>
                            <Link2 />
                          </Button>
                        )
                      ) : null}
                      <Button
                        variant="ghost"
                        size="icon"
                        className={a.id === me.user.id ? 'invisible' : undefined}
                        disabled={a.id === me.user.id}
                        aria-hidden={a.id === me.user.id}
                        aria-label={t('admins.deleteTitle', { name: a.username })}
                        onClick={() => setDeleting(a)}
                      >
                        <Trash2 />
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </Card>
      )}

      <AddAdminDialog open={adding} onOpenChange={setAdding} onAdded={load} />
      <LinkKutupDialog user={linking} onClose={() => setLinking(null)} onLinked={load} />

      <Dialog open={deleting !== null} onOpenChange={(o) => !o && setDeleting(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('admins.deleteTitle', { name: deleting?.username ?? '' })}</DialogTitle>
            <DialogDescription>{t('admins.deleteDescription')}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleting(null)}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                if (!deleting) return
                void api.deleteAdmin(deleting.id).then(
                  () => {
                    setDeleting(null)
                    load()
                  },
                  (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')),
                )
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

function AddAdminDialog({ open, onOpenChange, onAdded }: { open: boolean; onOpenChange: (o: boolean) => void; onAdded: () => void }) {
  const { t } = useTranslation()
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    if (open) {
      setUsername('')
      setPassword('')
    }
  }, [open])
  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    try {
      await api.createAdmin(username.trim(), password)
      toast.success(t('admins.added'))
      onOpenChange(false)
      onAdded()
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
          <DialogTitle>{t('admins.add')}</DialogTitle>
        </DialogHeader>
        <form className="space-y-4" onSubmit={submit}>
          <Field label={t('admins.username')} required>
            {(p) => <Input {...p} value={username} autoComplete="off" autoCapitalize="none" onChange={(e) => setUsername(e.target.value)} required autoFocus />}
          </Field>
          <Field label={t('admins.passphrase')} required description={t('admins.passphraseHint')}>
            {(p) => <PasswordInput {...p} autoComplete="new-password" minLength={12} value={password} onChange={(e) => setPassword(e.target.value)} required />}
          </Field>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" disabled={busy}>
              {t('admins.add')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** An admin links a user to a Kutup account by the account's subject. */
function LinkKutupDialog({ user, onClose, onLinked }: { user: Admin | null; onClose: () => void; onLinked: () => void }) {
  const { t } = useTranslation()
  const [subject, setSubject] = useState('')
  const [busy, setBusy] = useState(false)
  // the name stays in the title while the dialog closes
  const [name, setName] = useState('')
  useEffect(() => {
    if (user) {
      setSubject('')
      setName(user.username)
    }
  }, [user])
  const submit = async (e: FormEvent) => {
    e.preventDefault()
    if (!user) return
    setBusy(true)
    try {
      await api.linkUserKutup(user.id, subject.trim())
      toast.success(t('kutup.adminLinked', { name: user.username }))
      onClose()
      onLinked()
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t('errors.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={user !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('kutup.adminLinkTitle', { name })}</DialogTitle>
          <DialogDescription>{t('kutup.adminLinkDescription')}</DialogDescription>
        </DialogHeader>
        <form className="space-y-4" onSubmit={submit}>
          <Field label={t('kutup.subject')} required>
            {(p) => (
              <Input {...p} value={subject} maxLength={255} autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={(e) => setSubject(e.target.value)} required autoFocus />
            )}
          </Field>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" disabled={busy || subject.trim() === ''}>
              {t('kutup.adminLinkSave')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
