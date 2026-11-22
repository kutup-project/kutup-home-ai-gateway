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
import { LocaleToggle } from '../ui/components/locale-toggle'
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

  // "Sign in with …" is configured: its label, to offer linking the account to this user
  const [provider, setProvider] = useState<string | null>(null)
  useEffect(() => {
    fetch('/api/auth-options')
      .then((r) => (r.ok ? r.json() : null))
      .then((o: { kutup: string | null } | null) => setProvider(o?.kutup ?? null))
      .catch(() => undefined)
  }, [])
  const params = new URLSearchParams(window.location.search)
  const linkError = params.get('link_error')
  const linkDone = params.get('linked') === '1'
  const startLink = () => {
    window.location.href = '/auth/kutup/login?link=1'
  }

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
          <LocaleToggle onChrome={false} />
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

        {/* last on the page: it appears once the sign-in options are known, and nothing below it moves */}
        {provider ? (
          <Section
            title={t('settings.link', { name: provider })}
            description={
              me.user.oidc_linked ? t('settings.linked', { name: provider }) : t('settings.linkDescription', { name: provider })
            }
          >
            {linkDone ? <Alert variant="info">{t('settings.linkDone')}</Alert> : null}
            {linkError ? (
              <Alert variant="error">{t(`settings.linkError_${linkError}`, { defaultValue: t('settings.linkError_failed') })}</Alert>
            ) : null}
            {me.user.oidc_linked ? null : (
              <Button variant="outline" onClick={startLink}>
                {t('settings.linkAction', { name: provider })}
              </Button>
            )}
          </Section>
        ) : null}
      </PageBody>
    </div>
  )
}
