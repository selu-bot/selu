import type { ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { BrainCircuit, MessagesSquare, Puzzle, RefreshCw, Settings2, ShieldCheck, Users } from 'lucide-react'
import { api } from '../../api'
import { defineTranslations, useTranslations } from '../../i18n'
import { EmptyState, PageHeader, StatusBadge } from '../../shared/ui'
import { connectionsApi } from '../connections/api'
import { connectorsApi } from '../connectors/api'
import { ManagementLoading, OverviewCard, OverviewGrid } from '../management/Management'
import { peopleApi } from '../people/api'
import { AppPageShell } from '../shell/AppPageShell'
import { skillsApi } from '../skills/api'
import { updatesApi } from '../updates/api'
import { FailingChecks } from './FailingChecks'
import './system.css'
import { aiServicesStatus, countText, messagingStatus, peopleStatus, skillsStatus, updatesStatus, type AreaTone } from './overview'

const messages = defineTranslations({
  title: 'System',
  description: 'Everything that keeps this Selu running, in one place. Most of it is set up once and then left alone.',
  open: 'Open',
  notAdminTitle: 'This part is looked after by an administrator',
  notAdminBody: 'System is where AI services, skills and people are set up for everyone. Your own settings are under “Your Selu”. If something needs changing here, ask the person who set up this Selu.',
  yourSelu: 'Go to Your Selu',
  aiServices: 'AI services',
  aiServicesBody: 'The services that do Selu’s thinking, which models it uses, and how much it has used.',
  aiNone: 'Not connected yet',
  aiNoModel: 'Choose a model',
  aiConnectedOne: '{count} connected',
  aiConnectedMany: '{count} connected',
  skills: 'Skills',
  skillsBody: 'What Selu can do for you beyond talking — add skills, connect them and decide what they may do.',
  skillsNone: 'None added yet',
  skillsSetupOne: '{count} needs set-up',
  skillsSetupMany: '{count} need set-up',
  skillsUpdateOne: '{count} update ready',
  skillsUpdateMany: '{count} updates ready',
  skillsReadyOne: '{count} skill',
  skillsReadyMany: '{count} skills',
  people: 'People',
  peopleBody: 'Who can sign in to this Selu, and who may change things here.',
  peopleOne: '{count} person',
  peopleMany: '{count} people',
  messaging: 'Messaging',
  messagingBody: 'Other places people can write to Selu from, such as Telegram or iMessage.',
  messagingNone: 'None set up',
  messagingOne: '{count} in use',
  messagingMany: '{count} in use',
  updates: 'Updates',
  updatesBody: 'Keep Selu current, and go back to the previous version if you need to.',
  updatesWaiting: 'Update ready',
  updatesWorking: 'Updating now',
  updatesCurrent: 'Up to date',
  version: 'Version {version}',
  settings: 'Settings',
  settingsBody: 'This Selu’s web address, private details shared by everyone, and stored files.',
  addressSet: 'Address set',
  addressMissing: 'No address yet',
}, {
  title: 'System',
  description: 'Alles, was dieses Selu am Laufen hält, an einem Ort. Das meiste richtest du einmal ein und lässt es dann in Ruhe.',
  open: 'Öffnen',
  notAdminTitle: 'Um diesen Bereich kümmert sich ein Administrator',
  notAdminBody: 'Unter System werden KI-Dienste, Skills und Personen für alle eingerichtet. Deine eigenen Einstellungen findest du unter „Dein Selu“. Wenn hier etwas geändert werden soll, frag die Person, die dieses Selu eingerichtet hat.',
  yourSelu: 'Zu Dein Selu',
  aiServices: 'KI-Dienste',
  aiServicesBody: 'Die Dienste, mit denen Selu denkt, welche Modelle es verwendet und wie viel es verbraucht hat.',
  aiNone: 'Noch nicht verbunden',
  aiNoModel: 'Modell auswählen',
  aiConnectedOne: '{count} verbunden',
  aiConnectedMany: '{count} verbunden',
  skills: 'Skills',
  skillsBody: 'Was Selu außer Reden noch für dich tun kann – Skills hinzufügen, verbinden und festlegen, was sie dürfen.',
  skillsNone: 'Noch keine hinzugefügt',
  skillsSetupOne: '{count} muss eingerichtet werden',
  skillsSetupMany: '{count} müssen eingerichtet werden',
  skillsUpdateOne: '{count} Aktualisierung bereit',
  skillsUpdateMany: '{count} Aktualisierungen bereit',
  skillsReadyOne: '{count} Skill',
  skillsReadyMany: '{count} Skills',
  people: 'Personen',
  peopleBody: 'Wer sich bei diesem Selu anmelden kann und wer hier etwas ändern darf.',
  peopleOne: '{count} Person',
  peopleMany: '{count} Personen',
  messaging: 'Nachrichten',
  messagingBody: 'Weitere Orte, von denen aus man Selu schreiben kann, zum Beispiel Telegram oder iMessage.',
  messagingNone: 'Nichts eingerichtet',
  messagingOne: '{count} in Verwendung',
  messagingMany: '{count} in Verwendung',
  updates: 'Aktualisierungen',
  updatesBody: 'Halte Selu aktuell und kehre bei Bedarf zur vorherigen Version zurück.',
  updatesWaiting: 'Aktualisierung bereit',
  updatesWorking: 'Wird gerade aktualisiert',
  updatesCurrent: 'Auf dem neuesten Stand',
  version: 'Version {version}',
  settings: 'Einstellungen',
  settingsBody: 'Die Webadresse dieses Selu, private Angaben für alle und gespeicherte Dateien.',
  addressSet: 'Adresse festgelegt',
  addressMissing: 'Noch keine Adresse',
})

type AreaPath = '/app/system/ai-services' | '/app/system/skills' | '/app/system/people' | '/app/system/messaging' | '/app/system/updates' | '/app/system/settings'
type Badge = { tone: AreaTone; text: string } | null

export function SystemPage() {
  const copy = useTranslations(messages)
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: 60_000 })
  const admin = session.data?.is_admin === true
  // Every card works without its status: a status that cannot be loaded is
  // simply left out, and the area's own page explains what is wrong.
  const quiet = { enabled: admin, retry: false, staleTime: 30_000 } as const
  const services = useQuery({ queryKey: ['providers'], queryFn: connectionsApi.list, ...quiet })
  const skills = useQuery({ queryKey: ['skills'], queryFn: skillsApi.list, ...quiet })
  const people = useQuery({ queryKey: ['people'], queryFn: peopleApi.list, ...quiet })
  const messaging = useQuery({ queryKey: ['connectors'], queryFn: connectorsApi.list, ...quiet })
  const update = useQuery({ queryKey: ['system-updates', 'status'], queryFn: updatesApi.status, ...quiet })
  const settings = useQuery({ queryKey: ['system-updates', 'settings'], queryFn: updatesApi.settings, ...quiet })

  if (session.isPending) return <AppPageShell active="system" width="wide"><PageHeader title={copy.title} /><ManagementLoading cards={6} /></AppPageShell>
  if (!admin) return <AppPageShell active="system" width="wide">
    <PageHeader title={copy.title} />
    <EmptyState icon={<ShieldCheck />} title={copy.notAdminTitle} description={copy.notAdminBody} action={<Link className="selu-ui-button is-secondary is-md system-link-button" to="/app/your-selu">{copy.yourSelu}</Link>} />
  </AppPageShell>

  const aiBadge: Badge = services.data ? (() => {
    const status = aiServicesStatus(services.data, skills.data ? Boolean(skills.data.default_model.model_id) : undefined)
    return { tone: status.tone, text: status.kind === 'none' ? copy.aiNone : status.kind === 'no-model' ? copy.aiNoModel : countText(status.count, copy.aiConnectedOne, copy.aiConnectedMany) }
  })() : null
  const skillsBadge: Badge = skills.data ? (() => {
    const status = skillsStatus(skills.data.installed)
    return { tone: status.tone, text: status.kind === 'none' ? copy.skillsNone : status.kind === 'setup' ? countText(status.count, copy.skillsSetupOne, copy.skillsSetupMany) : status.kind === 'update' ? countText(status.count, copy.skillsUpdateOne, copy.skillsUpdateMany) : countText(status.count, copy.skillsReadyOne, copy.skillsReadyMany) }
  })() : null
  const peopleBadge: Badge = people.data ? { tone: 'neutral', text: countText(peopleStatus(people.data).count, copy.peopleOne, copy.peopleMany) } : null
  const messagingBadge: Badge = messaging.data ? (() => {
    const status = messagingStatus(messaging.data.connectors)
    return { tone: status.tone, text: status.kind === 'none' ? copy.messagingNone : countText(status.count, copy.messagingOne, copy.messagingMany) }
  })() : null
  const updateBadge: Badge = update.data ? (() => {
    const status = updatesStatus(update.data)
    return { tone: status.tone, text: status.kind === 'working' ? copy.updatesWorking : status.kind === 'waiting' ? copy.updatesWaiting : copy.updatesCurrent }
  })() : null
  const settingsBadge: Badge = settings.data ? { tone: settings.data.public_origin ? 'success' : 'neutral', text: settings.data.public_origin ? copy.addressSet : copy.addressMissing } : null
  const installed = update.data?.installed_display || update.data?.installed_version

  const areas: Array<{ to: AreaPath; icon: ReactNode; title: string; body: string; badge: Badge; meta?: string }> = [
    { to: '/app/system/ai-services', icon: <BrainCircuit />, title: copy.aiServices, body: copy.aiServicesBody, badge: aiBadge },
    { to: '/app/system/skills', icon: <Puzzle />, title: copy.skills, body: copy.skillsBody, badge: skillsBadge },
    { to: '/app/system/people', icon: <Users />, title: copy.people, body: copy.peopleBody, badge: peopleBadge },
    { to: '/app/system/messaging', icon: <MessagesSquare />, title: copy.messaging, body: copy.messagingBody, badge: messagingBadge },
    { to: '/app/system/updates', icon: <RefreshCw />, title: copy.updates, body: copy.updatesBody, badge: updateBadge, meta: installed ? copy.version.replace('{version}', installed) : undefined },
    { to: '/app/system/settings', icon: <Settings2 />, title: copy.settings, body: copy.settingsBody, badge: settingsBadge },
  ]

  return <AppPageShell active="system" width="wide">
    <PageHeader title={copy.title} description={copy.description} />
    <OverviewGrid>{areas.map((area) => <OverviewCard
      key={area.to}
      icon={area.icon}
      status={area.badge && <StatusBadge tone={area.badge.tone}>{area.badge.text}</StatusBadge>}
      title={area.title}
      description={area.body}
      meta={area.meta}
      actions={<Link className="selu-ui-button is-secondary is-sm system-link-button" to={area.to} aria-label={`${copy.open}: ${area.title}`}>{copy.open}</Link>}
    />)}</OverviewGrid>
    <FailingChecks />
  </AppPageShell>
}
