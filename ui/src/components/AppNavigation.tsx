import {
  CalendarDays, Globe2, LogOut, MessageCircleHeart, MoonStar, PanelLeftClose, PanelLeftOpen, Settings2,
  Sparkles, Sun, X, type LucideIcon,
} from 'lucide-react'
import { Link } from '@tanstack/react-router'
import { getLanguage, t } from '../i18n'
import { startScreenPath } from '../shared/preferences'
import { BrandMark } from './BrandMark'

/** The four places of the app. Every page belongs to one of them. */
export type AppSection = 'selu' | 'today' | 'your-selu' | 'system'

export type AppNavigationProps = {
  active: AppSection
  collapsed: boolean
  mobileOpen: boolean
  theme: 'light' | 'dark'
  isAdmin: boolean
  /** What this person calls their Selu, and how it looks. */
  seluName?: string
  look?: unknown
  onCollapse: () => void
  onCloseMobile: () => void
  onLanguage: () => void
  onTheme: () => void
  onLogout: () => void
}

export function AppNavigation(props: AppNavigationProps) {
  const { active, collapsed, isAdmin, mobileOpen, theme, seluName, look, onCollapse, onCloseMobile, onLanguage, onTheme, onLogout } = props
  const navClass = `app-navigation${collapsed ? ' is-collapsed' : ''}${mobileOpen ? ' is-mobile-open' : ''}`
  const name = seluName?.trim() || 'Selu'

  return <>
    {mobileOpen && <button className="nav-scrim" onClick={onCloseMobile} aria-label={t('closeNavigation')} />}
    <aside className={navClass} aria-label={t('mainNavigation')}>
      <div className="nav-brand-row">
        <Link to={startScreenPath()} className="brand-link" aria-label={t('home')}><BrandMark compact={collapsed} animated look={look} /></Link>
        <button className="icon-button nav-mobile-close" onClick={onCloseMobile} aria-label={t('closeNavigation')}><X /></button>
      </div>

      <nav className="nav-groups">
        <section className="nav-group">
          <RouteItem label={name} to="/app/selu" icon={MessageCircleHeart} active={active === 'selu'} collapsed={collapsed} />
          <RouteItem label={t('today')} to="/app/today" icon={CalendarDays} active={active === 'today'} collapsed={collapsed} />
          <RouteItem label={t('yourSelu')} to="/app/your-selu" icon={Sparkles} active={active === 'your-selu'} collapsed={collapsed} />
          {isAdmin && <RouteItem label={t('system')} to="/app/system" icon={Settings2} active={active === 'system'} collapsed={collapsed} />}
        </section>
      </nav>

      <div className="nav-footer">
        <button className="nav-item" onClick={onTheme} title={collapsed ? t('theme') : undefined}>
          {theme === 'dark' ? <Sun /> : <MoonStar />}<span>{theme === 'dark' ? t('lightMode') : t('darkMode')}</span>
        </button>
        <button className="nav-item" onClick={onLanguage} title={collapsed ? t('language') : undefined}>
          <Globe2 /><span>{getLanguage().toUpperCase()}</span>
        </button>
        <button className="nav-item sign-out" type="button" onClick={onLogout} title={collapsed ? t('signOut') : undefined}>
          <LogOut /><span>{t('signOut')}</span>
        </button>
        <button className="nav-item nav-collapse" onClick={onCollapse} title={collapsed ? t('expandNavigation') : t('collapseNavigation')}>
          {collapsed ? <PanelLeftOpen /> : <PanelLeftClose />}<span>{t('collapseNavigation')}</span>
        </button>
      </div>
    </aside>
  </>
}

function RouteItem({ label, to, icon: Icon, active, collapsed }: { label: string; to: '/app/selu' | '/app/today' | '/app/your-selu' | '/app/system'; icon: LucideIcon; active: boolean; collapsed: boolean }) {
  return <Link className={`nav-item${active ? ' is-active' : ''}`} to={to} aria-current={active ? 'page' : undefined} title={collapsed ? label : undefined}>
    <Icon /><span>{label}</span>{active && <i aria-hidden="true" />}
  </Link>
}

export function MobileBackButton({ onClick }: { onClick: () => void }) {
  return <button className="icon-button mobile-back" onClick={onClick} aria-label={t('backToConversations')}><span aria-hidden="true">‹</span></button>
}
