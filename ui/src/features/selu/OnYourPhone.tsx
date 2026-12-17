import { useQuery } from '@tanstack/react-query'
import { Smartphone } from 'lucide-react'
import { api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import { StatusBadge } from '../../shared/ui'
import { serverTime } from '../home/ForYou'
import { ManagementSection } from '../management/Management'
import { DEVICES_KEY, activityApi, type PairedDevice } from './activityApi'
import './Activity.css'

const messages = defineTranslations(
  {
    title: 'On your phone',
    description: 'What each paired phone shares with {name}. You change this on the phone itself, in the Selu app under “On this device”.',
    empty: 'No phone paired yet',
    emptyBody: 'Pair one further down under “Phone”. What it shares with {name} then shows up here.',
    loadError: 'Couldn’t load your phones.',
    retry: 'Try again',
    lastShared: 'Last shared: {time}',
    neverShared: 'Has not shared anything yet',
    nothingListed: 'This phone has not said yet what it shares.',
    shares: 'What it shares',
    on: 'On',
    some: 'Some',
    off: 'Not connected',
    blocked: 'Not allowed on the phone',
    unavailable: 'Not available on this phone',
  },
  {
    title: 'Auf deinem Handy',
    description: 'Was jedes verbundene Handy mit {name} teilt. Ändern kannst du das auf dem Handy selbst, in der Selu-App unter „Auf diesem Gerät“.',
    empty: 'Noch kein Handy verbunden',
    emptyBody: 'Verbinde eines weiter unten unter „Handy“. Was es mit {name} teilt, steht dann hier.',
    loadError: 'Deine Handys konnten nicht geladen werden.',
    retry: 'Erneut versuchen',
    lastShared: 'Zuletzt geteilt: {time}',
    neverShared: 'Hat noch nichts geteilt',
    nothingListed: 'Dieses Handy hat noch nicht gemeldet, was es teilt.',
    shares: 'Was es teilt',
    on: 'An',
    some: 'Teilweise',
    off: 'Nicht verbunden',
    blocked: 'Auf dem Handy nicht erlaubt',
    unavailable: 'Auf diesem Handy nicht verfügbar',
  },
)

export type ShareState = 'on' | 'some' | 'off' | 'blocked' | 'unavailable'
export type SharedThing = { id: string; label: string; state: ShareState }

const NOTIFICATIONS = 'notifications'

/** What a state the phone reported means for the person. Anything unknown counts as not connected. */
export function shareState(value: unknown): ShareState {
  const state = typeof value === 'string' ? value : value && typeof value === 'object' && 'state' in value ? String((value as { state: unknown }).state) : value === true ? 'full' : ''
  switch (state) {
    case 'full': case 'authorized': case 'on': case 'provisional': case 'ephemeral': return 'on'
    case 'limited': case 'some': case 'partial': return 'some'
    case 'denied': case 'restricted': return 'blocked'
    case 'unavailable': return 'unavailable'
    default: return 'off'
  }
}

/** A name for something the server has no name for yet: its id, made readable. */
function readable(id: string) {
  const words = id.replace(/[_.-]+/g, ' ').trim()
  return words ? words[0].toLocaleUpperCase() + words.slice(1) : id
}

/**
 * What a phone shares, as rows, named by the server (`shares[].label`): the
 * things it can share by name, whether it may notify last. Nothing here knows
 * what a phone can share.
 */
export function sharedThings(device: Pick<PairedDevice, 'shares'>): SharedThing[] {
  const rows = (device.shares ?? []).map((share): SharedThing => ({ id: share.id, label: share.label?.trim() || readable(share.id), state: shareState(share.state) }))
  const things = rows.filter((row) => row.id !== NOTIFICATIONS).sort((left, right) => left.label.localeCompare(right.label))
  return [...things, ...rows.filter((row) => row.id === NOTIFICATIONS)]
}

const TONE: Record<ShareState, 'success' | 'info' | 'neutral' | 'warning'> = { on: 'success', some: 'info', off: 'neutral', blocked: 'warning', unavailable: 'neutral' }

/** "On your phone" under Your Selu: what each paired phone shares, read-only. */
export function OnYourPhone({ name }: { name: string }) {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  const timezone = session.data?.timezone ?? 'UTC'
  const devices = useQuery({ queryKey: DEVICES_KEY, queryFn: activityApi.devices })
  const phones = devices.data?.devices ?? []
  const withName = (text: string) => text.replace('{name}', name)
  const when = (value: string) => {
    const moment = serverTime(value)
    const today = dateKeyInTimeZone(moment, timezone) === dateKeyInTimeZone(Date.now(), timezone)
    return formatInTimeZone(moment, locale, timezone, today ? { hour: 'numeric', minute: '2-digit' } : { dateStyle: 'medium', timeStyle: 'short' })
  }

  return <ManagementSection title={copy.title} description={withName(copy.description)}>
    <div aria-busy={devices.isPending || undefined}>
      {devices.isError && phones.length === 0 && <p className="activity-note" role="status">
        {copy.loadError} <button type="button" className="activity-retry" onClick={() => void devices.refetch()}>{copy.retry}</button>
      </p>}
      {devices.isSuccess && phones.length === 0 && <div className="activity-empty phone-empty"><strong>{copy.empty}</strong><p>{withName(copy.emptyBody)}</p></div>}
      {phones.length > 0 && <div className="phone-list">
        {phones.map((phone) => {
          const things = sharedThings(phone)
          return <article key={phone.id} className="phone-card" aria-labelledby={`phone-${phone.id}`}>
            <header>
              <span className="phone-icon" aria-hidden="true"><Smartphone /></span>
              <div>
                <h3 id={`phone-${phone.id}`}>{phone.name}</h3>
                <p>{phone.last_context_at ? copy.lastShared.replace('{time}', when(phone.last_context_at)) : copy.neverShared}</p>
              </div>
            </header>
            {things.length > 0
              ? <ul aria-label={copy.shares}>
                {things.map((thing) => <li key={thing.id}><span>{thing.label}</span><StatusBadge tone={TONE[thing.state]} dot={thing.state === 'on' || thing.state === 'some'}>{copy[thing.state]}</StatusBadge></li>)}
              </ul>
              : <p className="phone-nothing">{copy.nothingListed}</p>}
          </article>
        })}
      </div>}
    </div>
  </ManagementSection>
}
