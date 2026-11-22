import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Trash2, UserPlus } from 'lucide-react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { useSession } from '../App'
import { api } from '../api'
import { fmtTime } from '../format'
import type { Admin } from '../types'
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

  const load = useCallback(() => {
    api.admins().then(setAdmins, (e: unknown) => toast.error(e instanceof Error ? e.message : t('errors.failed')))
  }, [t])
  useEffect(load, [load])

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
                  </TableCell>
                  <TableCell className="text-xs">{fmtTime(a.last_login_at)}</TableCell>
                  <TableCell className="text-right">
                    {a.id !== me.user.id ? (
                      <Button variant="ghost" size="icon" aria-label={t('admins.deleteTitle', { name: a.username })} onClick={() => setDeleting(a)}>
                        <Trash2 />
                      </Button>
                    ) : null}
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </Card>
      )}

      <AddAdminDialog open={adding} onOpenChange={setAdding} onAdded={load} />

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
