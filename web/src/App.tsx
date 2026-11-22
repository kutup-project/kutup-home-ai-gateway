import { createContext, useCallback, useContext, useEffect, useState } from 'react'
import { Navigate, Route, Routes, useNavigate } from 'react-router-dom'
import { BarChart3, Cpu, KeyRound, LayoutDashboard, ScrollText, Settings, ShieldCheck } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { api } from './api'
import { AdminsPage } from './pages/AdminsPage'
import { DashboardPage } from './pages/DashboardPage'
import { KeysPage } from './pages/KeysPage'
import { LoginPage } from './pages/LoginPage'
import { LogsPage } from './pages/LogsPage'
import { UsagePage } from './pages/UsagePage'
import { ModelsPage } from './pages/ModelsPage'
import { SettingsPage } from './pages/SettingsPage'
import type { Me } from './types'
import { AppShell, SidebarNavLink } from './ui/components/app-shell'
import { AppSwitcher } from './ui/components/app-switcher'
import { LoadingPanel } from './ui/components/states'
import { UserMenu } from './ui/components/user-menu'
import { useAppList } from './ui/lib/use-app-list'

const SessionContext = createContext<Me | null>(null)

export function useSession(): Me {
  const me = useContext(SessionContext)
  if (!me) throw new Error('useSession outside a signed-in shell')
  return me
}

export function App() {
  const [me, setMe] = useState<Me | null | undefined>(undefined)
  const loadMe = useCallback(() => {
    api.me().then(setMe, () => setMe(null))
  }, [])
  useEffect(loadMe, [loadMe])

  if (me === undefined) return <LoadingPanel label="…" />
  if (me === null) return <LoginPage onSignedIn={loadMe} />
  return (
    <SessionContext.Provider value={me}>
      <Shell onSignedOut={() => setMe(null)} />
    </SessionContext.Provider>
  )
}

function Shell({ onSignedOut }: { onSignedOut: () => void }) {
  const me = useSession()
  const { t } = useTranslation()
  const navigate = useNavigate()
  const apps = useAppList(api.apps)
  const signOut = () => {
    void api
      .logout()
      .catch(() => null)
      .then((out) => {
        // a session that began with Kutup sign-in ends at the provider too
        if (out?.redirect) {
          window.location.href = out.redirect
          return
        }
        navigate('/', { replace: true })
        onSignedOut()
      })
  }
  return (
    <AppShell
      appName=""
      nav={
        <>
          <SidebarNavLink to="/" end icon={<LayoutDashboard />} label={t('nav.dashboard')} />
          <SidebarNavLink to="/keys" icon={<KeyRound />} label={t('nav.keys')} />
          <SidebarNavLink to="/usage" icon={<BarChart3 />} label={t('nav.usage')} />
          <SidebarNavLink to="/logs" icon={<ScrollText />} label={t('nav.logs')} />
          <SidebarNavLink to="/models" icon={<Cpu />} label={t('nav.models')} />
          <SidebarNavLink to="/admins" icon={<ShieldCheck />} label={t('nav.admins')} />
          <SidebarNavLink to="/settings" icon={<Settings />} label={t('nav.settings')} />
        </>
      }
      sidebarFooter={<p className="px-1 text-xs text-chrome-muted">kutup-ai-gateway {me.version}</p>}
      switcher={<AppSwitcher list={apps} />}
      headerEnd={<UserMenu name={me.user.username} address={t('nav.admins')} settingsHref="/settings" onSignOut={signOut} />}
    >
      <Routes>
        <Route path="/" element={<DashboardPage />} />
        <Route path="/keys" element={<KeysPage />} />
        <Route path="/usage" element={<UsagePage />} />
        <Route path="/logs" element={<LogsPage />} />
        <Route path="/models" element={<ModelsPage />} />
        <Route path="/admins" element={<AdminsPage />} />
        <Route path="/settings" element={<SettingsPage onSignOut={signOut} />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
    </AppShell>
  )
}
