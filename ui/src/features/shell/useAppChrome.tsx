import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { api } from '../../api'
import { AppNavigation, type AppSection } from '../../components/AppNavigation'
import { getLanguage, setLanguage, type Language } from '../../i18n'
import { useStoredBoolean, useTheme } from '../../shared/preferences'
import { ALL_CARDS_KEY, forYouApi, isOpenCard } from '../home/forYouApi'
import { PERSONA_KEY, seluApi } from '../selu/api'

export type { AppSection }

export function useAppChrome(active: AppSection) {
  const cache = useQueryClient()
  const navigate = useNavigate()
  const [mobileNavigation, setMobileNavigation] = useState(false)
  const [navCollapsed, setNavCollapsed] = useStoredBoolean('selu.navigation.collapsed', false)
  const [theme, setTheme] = useTheme()
  const [language, setLanguageState] = useState<Language>(getLanguage)
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  // The navigation shows this person's own Selu: its name and its look.
  const persona = useQuery({ queryKey: PERSONA_KEY, queryFn: seluApi.persona, staleTime: 60_000 })
  // What waits on Today is counted beside its name, on every page.
  const cards = useQuery({ queryKey: ALL_CARDS_KEY, queryFn: forYouApi.allCards })
  const waiting = cards.data?.cards.filter(isOpenCard).length ?? 0
  useEffect(() => {
    if (localStorage.getItem('selu.language') || !session.data) return
    const preferred: Language = session.data.language.toLowerCase().startsWith('de') ? 'de' : 'en'
    setLanguage(preferred)
    setLanguageState(preferred)
  }, [session.data])
  const logout = async () => {
    await api.logout()
    cache.clear()
    await navigate({ to: '/app/login', replace: true })
  }

  const navigation = <AppNavigation
    active={active}
    collapsed={navCollapsed}
    mobileOpen={mobileNavigation}
    theme={theme}
    isAdmin={session.data?.is_admin ?? false}
    seluName={persona.data?.name}
    look={persona.data?.look}
    waiting={waiting}
    onCollapse={() => setNavCollapsed(!navCollapsed)}
    onCloseMobile={() => setMobileNavigation(false)}
    onLanguage={() => {
      const next = language === 'de' ? 'en' : 'de'
      setLanguage(next)
      setLanguageState(next)
    }}
    onTheme={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
    onLogout={() => void logout()}
  />

  return { navigation, navCollapsed, language, openMobileNavigation: () => setMobileNavigation(true), session, persona }
}
