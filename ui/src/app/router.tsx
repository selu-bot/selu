import { Outlet, createRootRouteWithContext, createRoute, createRouter, lazyRouteComponent, redirect } from '@tanstack/react-router'
import type { QueryClient } from '@tanstack/react-query'
import type { AuthState } from '../api'
import { t } from '../i18n'
import { getBasePath } from '../shared/paths'
import { LoginPage, SetupPage, authStateQuery } from '../features/auth/AuthPages'
import { TodayPage } from '../features/home/TodayPage'
import { SeluChatPage } from '../features/seluchat/SeluChatPage'
import { startScreenPath } from '../shared/preferences'
import { ChatPage } from '../features/chat/ChatPage'

export type AuthDestination = '/app' | '/app/login' | '/app/setup' | null

export function resolveAuthRedirect(status: AuthState['status'], pathname: string): AuthDestination {
  const isLogin = pathname.endsWith('/app/login')
  const isSetup = pathname.endsWith('/app/setup')
  if (status === 'setup_required') return isSetup ? null : '/app/setup'
  if (status === 'anonymous') return isLogin ? null : '/app/login'
  return isLogin || isSetup ? '/app' : null
}

type RouterContext = { queryClient: QueryClient }
const rootRoute = createRootRouteWithContext<RouterContext>()({
  component: Outlet,
  errorComponent: ({ error }) => <RouteError error={error} />,
  notFoundComponent: () => <RouteError error={new Error(t('pageNotFound'))} />,
})
const appRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: 'app',
  component: Outlet,
  pendingComponent: RouteLoading,
  beforeLoad: async ({ context, location }) => {
    const auth = await context.queryClient.ensureQueryData(authStateQuery)
    const destination = resolveAuthRedirect(auth.status, location.pathname)
    if (destination) throw redirect({ to: destination, replace: true })
    return { auth }
  },
})
// `/app` opens the way in this browser chose: the Selu chat or Today.
const startRoute = createRoute({
  getParentRoute: () => appRoute,
  path: '/',
  beforeLoad: () => { throw redirect({ to: startScreenPath(), replace: true }) },
})
const loginRoute = createRoute({ getParentRoute: () => appRoute, path: 'login', component: LoginPage })
const setupRoute = createRoute({ getParentRoute: () => appRoute, path: 'setup', component: SetupPage })
// The first minutes after the account exists: AI service, the Selu's name, a phone. Reachable again by address.
const welcomeRoute = createRoute({ getParentRoute: () => appRoute, path: 'welcome', component: lazyRouteComponent(() => import('../features/welcome/WelcomePage'), 'WelcomePage') })
const seluRoute = createRoute({ getParentRoute: () => appRoute, path: 'selu', validateSearch: seluSearch, component: SeluChatRoute })
const todayRoute = createRoute({ getParentRoute: () => appRoute, path: 'today', component: TodayPage })
const conversationsRoute = createRoute({ getParentRoute: () => appRoute, path: 'conversations', component: () => <ChatPage conversationId={null} /> })
const yourSeluRoute = createRoute({ getParentRoute: () => appRoute, path: 'your-selu', component: lazyRouteComponent(() => import('../features/selu/YourSeluPage'), 'YourSeluPage') })
const feedbackRoute = createRoute({ getParentRoute: () => appRoute, path: 'feedback', component: lazyRouteComponent(() => import('../features/feedback/FeedbackPage'), 'FeedbackPage') })
const systemRoute = createRoute({ getParentRoute: () => appRoute, path: 'system', component: lazyRouteComponent(() => import('../features/system/SystemPage'), 'SystemPage') })
const skillsRoute = createRoute({ getParentRoute: () => appRoute, path: 'system/skills', component: lazyRouteComponent(() => import('../features/skills/SkillsPage'), 'SkillsPage') })
const aiServicesRoute = createRoute({ getParentRoute: () => appRoute, path: 'system/ai-services', component: lazyRouteComponent(() => import('../features/connections/ConnectionsPage'), 'ConnectionsPage') })
const peopleRoute = createRoute({ getParentRoute: () => appRoute, path: 'system/people', component: lazyRouteComponent(() => import('../features/people/PeoplePage'), 'PeoplePage') })
const updatesRoute = createRoute({ getParentRoute: () => appRoute, path: 'system/updates', component: lazyRouteComponent(() => import('../features/updates/UpdatesPage'), 'UpdatesPage') })
const settingsRoute = createRoute({ getParentRoute: () => appRoute, path: 'system/settings', component: lazyRouteComponent(() => import('../features/settings/SettingsPage'), 'SettingsPage') })
// A test page for the animated Selu. It is reachable by address only and not linked from the navigation.
const characterPreviewRoute = createRoute({ getParentRoute: () => appRoute, path: 'character-preview', component: lazyRouteComponent(() => import('../features/character/CharacterPreviewPage'), 'CharacterPreviewPage') })
const conversationRoute = createRoute({
  getParentRoute: () => appRoute,
  path: 'conversations/$conversationId',
  component: ConversationRoute,
})
function ConversationRoute() {
  const { conversationId } = conversationRoute.useParams()
  return <ChatPage conversationId={conversationId} />
}

/** `card`: the card to arrive at. `reply`: arrive answering it. */
export function seluSearch(search: Record<string, unknown>): { card?: string; reply?: true } {
  if (typeof search.card !== 'string' || !search.card) return {}
  return search.reply === true || search.reply === 'true' ? { card: search.card, reply: true } : { card: search.card }
}

function SeluChatRoute() {
  const { card, reply } = seluRoute.useSearch()
  return <SeluChatPage cardId={card ?? null} answering={reply === true} />
}

export const routeTree = rootRoute.addChildren([
  appRoute.addChildren([
    startRoute, loginRoute, setupRoute, welcomeRoute, seluRoute, todayRoute, conversationsRoute, conversationRoute,
    yourSeluRoute, feedbackRoute, systemRoute, skillsRoute, aiServicesRoute, peopleRoute,
    updatesRoute, settingsRoute, characterPreviewRoute,
  ]),
])

export function createAppRouter(queryClient: QueryClient, basepath = getBasePath()) {
  return createRouter({ routeTree, context: { queryClient }, basepath, defaultPreload: 'intent', defaultPendingMs: 120 })
}

function RouteLoading() {
  return <main className="route-state" aria-busy="true"><span className="route-spinner" /><h1>{t('loading')}</h1><p>{t('loadingPage')}</p></main>
}

function RouteError({ error }: { error: Error }) {
  return <main className="route-state" role="alert"><span className="route-error-mark">!</span><h1>{t('somethingWentWrong')}</h1><p>{error.message || t('tryAgain')}</p><button onClick={() => window.location.reload()}>{t('tryAgainAction')}</button></main>
}

declare module '@tanstack/react-router' {
  interface Register { router: ReturnType<typeof createAppRouter> }
}
