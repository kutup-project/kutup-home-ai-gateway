import { useEffect, useState, type FormEvent } from 'react'
import { KeyRound } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { api } from '../api'
import { BrandLockup } from '../ui/components/brand'
import { Button } from '../ui/components/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../ui/components/card'
import { Field } from '../ui/components/field'
import { Input } from '../ui/components/input'
import { PasswordInput } from '../ui/components/password-input'
import { Alert } from '../ui/components/alert'
import { LanguageMenu } from '../ui/components/language-menu'
import { ThemeToggle } from '../ui/components/theme-toggle'

export function LoginPage({ onSignedIn }: { onSignedIn: () => void }) {
  const { t } = useTranslation()
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [options, setOptions] = useState<{ password: boolean; kutup: string | null }>({ password: true, kutup: null })
  const loginError = new URLSearchParams(window.location.search).get('login_error')
  useEffect(() => {
    fetch('/api/auth-options')
      .then((r) => (r.ok ? r.json() : null))
      .then((o) => o && setOptions(o))
      .catch(() => undefined)
  }, [])
  const kutup = () => {
    const next = window.location.pathname + window.location.search.replace(/[?&]login_error=[^&]*/, '')
    window.location.href = `/auth/kutup/login?next=${encodeURIComponent(next || '/')}`
  }

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      await api.login(username.trim(), password)
      setPassword('')
      onSignedIn()
    } catch (err) {
      setError(err instanceof Error ? err.message : t('login.failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex min-h-svh flex-col items-center justify-center gap-6 bg-muted px-4 py-10">
      <BrandLockup />
      <Card className="w-full max-w-sm">
        <CardHeader>
          <CardTitle as="h1">{t('login.title')}</CardTitle>
          <CardDescription>{t('login.description')}</CardDescription>
        </CardHeader>
        <CardContent>
          {options.kutup ? (
            <div className="mb-4 space-y-4">
              <Button type="button" className="w-full" onClick={kutup}>
                <KeyRound className="h-4 w-4" aria-hidden />
                {t('login.withKutup', { name: options.kutup })}
              </Button>
              {loginError ? <Alert variant="error">{t(`login.kutupError_${loginError}`, { defaultValue: t('login.failed') })}</Alert> : null}
              {options.password ? (
                <div className="flex items-center gap-3 text-xs text-muted-foreground">
                  <span className="h-px flex-1 bg-border" />
                  {t('login.or')}
                  <span className="h-px flex-1 bg-border" />
                </div>
              ) : null}
            </div>
          ) : null}
          {options.password ? <form className="space-y-4" onSubmit={submit}>
            <Field label={t('login.username')} required>
              {(p) => (
                <Input
                  {...p}
                  autoComplete="username"
                  autoCapitalize="none"
                  spellCheck={false}
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                  required
                  autoFocus
                />
              )}
            </Field>
            <Field label={t('login.passphrase')} required>
              {(p) => (
                <PasswordInput
                  {...p}
                  autoComplete="current-password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  required
                />
              )}
            </Field>
            {error ? <Alert variant="error">{error}</Alert> : null}
            <Button type="submit" className="w-full" disabled={busy}>
              {busy ? t('login.submitting') : t('login.submit')}
            </Button>
          </form> : null}
        </CardContent>
      </Card>
      <div className="flex items-center gap-2">
        <ThemeToggle onChrome={false} />
        <LanguageMenu onChrome={false} />
      </div>
    </div>
  )
}
