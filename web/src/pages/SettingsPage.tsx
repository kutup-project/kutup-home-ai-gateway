import { useEffect, useState, type FormEvent } from 'react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import { useSession } from '../App'
import { api } from '../api'
import { Alert } from '../ui/components/alert'
import { Button } from '../ui/components/button'
import { Card, CardContent } from '../ui/components/card'
import { Field } from '../ui/components/field'
import { PageBody, PageHeader, Section } from '../ui/components/page'
import { PasswordInput } from '../ui/components/password-input'
import { LanguageMenu } from '../ui/components/language-menu'
import { ThemeToggle } from '../ui/components/theme-toggle'

export function SettingsPage({ onSignOut }: { onSignOut: () => void }) {
  const me = useSession()
  const { t } = useTranslation()
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [again, setAgain] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const mismatch = again.length > 0 && next !== again

  const changePassword = async (e: FormEvent) => {
    e.preventDefault()
    if (next !== again) return
    setBusy(true)
    setError(null)
    try {
      await api.changePassword(current, next)
      setCurrent('')
      setNext('')
      setAgain('')
      toast.success(t('settings.changed'))
    } catch (err) {
      setError(err instanceof Error ? err.message : t('settings.changeFailed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="px-4 py-6 md:px-8 md:py-8">
      <PageBody width="prose">
        <PageHeader
          title={t('settings.title')}
          description={t('settings.signedInAs', { name: me.user.username })}
        />

        <Section title={t('settings.appearance')} description={t('settings.appearanceDescription')}>
          <ThemeToggle onChrome={false} />
        </Section>

        <Section title={t('settings.language')} description={t('settings.languageDescription')}>
          <LanguageMenu onChrome={false} />
        </Section>

        <Section title={t('settings.passphrase')} description={t('settings.passphraseDescription')}>
          <Card>
            <CardContent className="pt-5">
              <form className="max-w-sm space-y-4" onSubmit={changePassword}>
                <Field label={t('settings.current')} required>
                  {(p) => (
                    <PasswordInput
                      {...p}
                      autoComplete="current-password"
                      value={current}
                      onChange={(e) => setCurrent(e.target.value)}
                      required
                    />
                  )}
                </Field>
                <Field label={t('settings.new')} required>
                  {(p) => (
                    <PasswordInput
                      {...p}
                      autoComplete="new-password"
                      minLength={12}
                      value={next}
                      onChange={(e) => setNext(e.target.value)}
                      required
                    />
                  )}
                </Field>
                <Field label={t('settings.again')} required error={mismatch ? t('settings.mismatch') : undefined}>
                  {(p) => (
                    <PasswordInput
                      {...p}
                      autoComplete="new-password"
                      minLength={12}
                      value={again}
                      onChange={(e) => setAgain(e.target.value)}
                      required
                    />
                  )}
                </Field>
                {error ? <Alert variant="error">{error}</Alert> : null}
                <Button type="submit" disabled={busy || mismatch}>
                  {t('settings.change')}
                </Button>
              </form>
            </CardContent>
          </Card>
        </Section>

        <Section title={t('settings.session')}>
          <Button variant="outline" onClick={onSignOut}>
            {t('shell.signOut')}
          </Button>
        </Section>

        <Section title={t('settings.about')} description={t('settings.version', { version: me.version })}>
          <a className="text-sm underline underline-offset-4" href="/THIRD-PARTY-LICENSES.txt" target="_blank" rel="noreferrer">
            {t('settings.licenses')}
          </a>
        </Section>

        {me.kutup ? <KutupSection label={me.kutup.label} linked={me.kutup.linked} /> : null}
      </PageBody>
    </div>
  )
}

/** Linking this user to a Kutup account ("Sign in with Kutup"); the result comes back as `?kutup_link=`. */
function KutupSection({ label, linked }: { label: string; linked: boolean }) {
  const { t } = useTranslation()
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    const url = new URL(window.location.href)
    const outcome = url.searchParams.get('kutup_link')
    if (!outcome) return
    url.searchParams.delete('kutup_link')
    window.history.replaceState(null, '', url.pathname + url.search + url.hash)
    if (outcome === 'linked') toast.success(t('kutup.link_linked'))
    else setError(t(`kutup.link_${outcome}`, { defaultValue: t('kutup.link_failed') }))
  }, [t])

  const start = async () => {
    setBusy(true)
    setError(null)
    try {
      const { url } = await api.startKutupLink()
      window.location.href = url
    } catch (err) {
      setError(err instanceof Error ? err.message : t('kutup.link_failed'))
      setBusy(false)
    }
  }

  return (
    <Section title={t('kutup.title', { name: label })} description={t('kutup.description', { name: label })}>
      <p className="text-sm">{linked ? t('kutup.linked', { name: label }) : t('kutup.notLinked')}</p>
      {error ? <Alert variant="error">{error}</Alert> : null}
      {linked ? null : (
        <Button variant="outline" onClick={start} disabled={busy}>
          {t('kutup.link', { name: label })}
        </Button>
      )}
    </Section>
  )
}
