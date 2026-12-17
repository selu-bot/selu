import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AlertTriangle } from 'lucide-react'
import { api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import { Button, ConfirmDialog, StatusBadge } from '../../shared/ui'
import { serverTime } from '../home/ForYou'
import { ManagementSection } from '../management/Management'
import { MEMORIES_KEY, memoriesApi } from './memoriesApi'
import { DESTINATIONS_KEY, WATCHING_KEY, destinationChoices, watchingApi, withChangedItem, type Destination, type WatchGroup, type WatchItem, type WatchList } from './watchingApi'
import '../management/final-management.css'
import './Activity.css'
import './WhatIWatch.css'

const messages = defineTranslations(
  {
    title: 'What I watch',
    description: 'What I keep an eye on for you, how often and why. I decide that myself, so there is nothing to switch on — but you can stop anything here.',
    loadError: 'Couldn’t load what I watch.',
    retry: 'Try again',
    empty: 'Nothing to watch yet',
    emptyBody: 'As soon as a skill that can keep an eye on something is set up, or a phone is paired, it shows up here on its own.',
    fromSkill: 'Skill',
    fromDevice: 'From your phone',
    watching: 'Watching',
    resting: 'Resting',
    stopped: 'Stopped',
    paused: 'Paused',
    busy: 'A lot going on',
    stoppedByYou: 'You stopped this. I won’t look here until you start it again.',
    notWatching: 'I’m not looking here at the moment.',
    pausedLine: 'I’m taking a break here and will try again a little later.',
    veryBusy: 'A lot is arriving here right now, so I’m going through it more slowly.',
    lastChecked: 'Last checked: {time}',
    neverChecked: 'Not checked yet',
    lastArrived: 'Last heard from: {time}',
    neverArrived: 'Nothing has arrived yet',
    addedBySelu: 'Added by me',
    stop: 'Stop watching this',
    start: 'Start again',
    onlyMine: 'Only on my machine',
    onlyMineHint: '“Only on my machine” means: what I see there is only read by AI that runs on your own machine, never by an online AI service.',
    needsNewer: 'Needs a newer Selu to watch things for you',
    unreadable: 'I can’t watch anything here at the moment, because I couldn’t make sense of how this is described.',
    partial: 'Something that could be watched here is missing, because part of how it is described didn’t make sense to me.',
    notSetUp: 'Not set up yet. Once it is, I can keep an eye on things here.',
    nothingHere: 'Nothing here to keep an eye on at the moment.',
    canWatch: 'What I could watch here:',
    openSkills: 'Open Skills',
    stopTitle: 'Stop watching “{thing}”?',
    stopBody: 'I won’t look here again until you start it again.',
    forgetToo: 'Also forget what I noticed there',
    forgetHint: 'Anything you marked with “That’s right” stays.',
    stopConfirm: 'Stop watching',
    cancel: 'Cancel',
    saveError: 'Couldn’t change that',
    forgetError: 'Stopped — but I couldn’t forget what I noticed there',
    forgetErrorBody: 'You can remove those notes yourself under “What I know”.',
    forgotOne: 'Forgot one thing I noticed there',
    forgotMany: 'Forgot {count} things I noticed there',
    forgotNone: 'There was nothing I had noticed there',
    whereTitle: 'Where new things go',
    whereBody: 'More than one place can take these. Choose where I put new ones — or let me ask you.',
    whereEvent: 'New calendar entries',
    whereTask: 'New reminders',
    whereAsk: 'Ask me each time',
    whereOnPhone: '{name} (on your phone)',
    whereChoose: 'Where do they go: {thing}',
    whereError: 'Couldn’t save your choice',
  },
  {
    title: 'Worauf ich achte',
    description: 'Worauf ich für dich achte, wie oft und warum. Das entscheide ich selbst, du musst also nichts einschalten – aber du kannst hier alles stoppen.',
    loadError: 'Worauf ich achte, konnte nicht geladen werden.',
    retry: 'Erneut versuchen',
    empty: 'Noch nichts, worauf ich achten kann',
    emptyBody: 'Sobald ein Skill eingerichtet ist, der auf etwas achten kann, oder ein Handy verbunden ist, steht es hier von selbst.',
    fromSkill: 'Skill',
    fromDevice: 'Von deinem Handy',
    watching: 'Achte darauf',
    resting: 'Ruht',
    stopped: 'Gestoppt',
    paused: 'Pausiert',
    busy: 'Viel los',
    stoppedByYou: 'Du hast das gestoppt. Ich schaue hier erst wieder hin, wenn du es wieder startest.',
    notWatching: 'Hier schaue ich gerade nicht hin.',
    pausedLine: 'Ich mache hier eine Pause und versuche es etwas später noch einmal.',
    veryBusy: 'Hier kommt gerade viel an, deshalb gehe ich es langsamer durch.',
    lastChecked: 'Zuletzt nachgesehen: {time}',
    neverChecked: 'Noch nicht nachgesehen',
    lastArrived: 'Zuletzt gemeldet: {time}',
    neverArrived: 'Noch nichts angekommen',
    addedBySelu: 'Von mir hinzugefügt',
    stop: 'Nicht mehr darauf achten',
    start: 'Wieder darauf achten',
    onlyMine: 'Nur auf meinem Rechner',
    onlyMineHint: '„Nur auf meinem Rechner“ heißt: Was ich dort sehe, liest nur eine KI, die auf deinem eigenen Rechner läuft, nie ein KI-Dienst im Internet.',
    needsNewer: 'Braucht ein neueres Selu, um für dich aufzupassen',
    unreadable: 'Hier kann ich gerade auf nichts achten, weil ich nicht verstanden habe, wie das beschrieben ist.',
    partial: 'Etwas, worauf ich hier achten könnte, fehlt, weil ich einen Teil der Beschreibung nicht verstanden habe.',
    notSetUp: 'Noch nicht eingerichtet. Danach kann ich hier für dich aufpassen.',
    nothingHere: 'Hier gibt es gerade nichts, worauf ich achten kann.',
    canWatch: 'Worauf ich hier achten könnte:',
    openSkills: 'Skills öffnen',
    stopTitle: 'Nicht mehr auf „{thing}“ achten?',
    stopBody: 'Ich schaue hier erst wieder hin, wenn du es wieder startest.',
    forgetToo: 'Auch vergessen, was mir dort aufgefallen ist',
    forgetHint: 'Was du mit „Stimmt“ bestätigt hast, bleibt.',
    stopConfirm: 'Nicht mehr darauf achten',
    cancel: 'Abbrechen',
    saveError: 'Das konnte nicht geändert werden',
    forgetError: 'Gestoppt – aber ich konnte nicht vergessen, was mir dort aufgefallen ist',
    forgetErrorBody: 'Du kannst diese Notizen selbst unter „Was ich weiß“ entfernen.',
    forgotOne: 'Eine Sache vergessen, die mir dort aufgefallen ist',
    forgotMany: '{count} Dinge vergessen, die mir dort aufgefallen sind',
    forgotNone: 'Dort war mir nichts aufgefallen',
    whereTitle: 'Wohin Neues kommt',
    whereBody: 'Dafür gibt es mehr als einen Ort. Wähle, wo ich Neues ablege – oder lass mich nachfragen.',
    whereEvent: 'Neue Termine',
    whereTask: 'Neue Erinnerungen',
    whereAsk: 'Frag mich jedes Mal',
    whereOnPhone: '{name} (auf deinem Handy)',
    whereChoose: 'Wohin damit: {thing}',
    whereError: 'Deine Auswahl konnte nicht gespeichert werden',
  },
)

type Copy = { [K in keyof typeof messages.en]: string }

/** A phrase the server sent, as the start of a line: "every 2 minutes" → "Every 2 minutes". */
export function asLine(phrase: string | null | undefined): string | null {
  const text = phrase?.trim()
  return text ? text[0].toLocaleUpperCase() + text.slice(1) : null
}

/**
 * What a row says under its name: how often, and why. Both are the server's
 * own words; only a stopped or paused row gets a sentence from here, because
 * then "how often" no longer applies.
 */
export function watchLines(item: Pick<WatchItem, 'state' | 'stopped_by_user' | 'how_often' | 'reason'>, copy: Pick<Copy, 'stoppedByYou' | 'notWatching' | 'pausedLine'>): { often: string | null; why: string | null } {
  if (item.state === 'stopped') return { often: item.stopped_by_user ? copy.stoppedByYou : copy.notWatching, why: null }
  if (item.state === 'paused') return { often: copy.pausedLine, why: null }
  return { often: asLine(item.how_often), why: asLine(item.reason) }
}

export type ProviderNotice = 'newer' | 'unreadable' | 'not_set_up' | 'partial' | 'nothing' | null
/** What has to be said about a whole group before (or instead of) its rows. */
export function providerNotice(group: WatchGroup): ProviderNotice {
  const { provider, items } = group
  if (provider.needs_newer_selu) return 'newer'
  if (provider.status === 'ignored') return 'unreadable'
  if (items.length === 0) return provider.origin === 'skill' ? 'not_set_up' : 'nothing'
  return provider.status === 'partial' ? 'partial' : null
}

/** What a provider says it can watch, for a group that watches nothing yet. */
export function declaredThings(group: WatchGroup) {
  return (group.provider.declared ?? []).filter((thing) => thing.name?.trim())
}

const TONE: Record<string, 'success' | 'neutral' | 'warning' | 'info'> = { watching: 'success', resting: 'neutral', stopped: 'neutral', paused: 'warning', busy: 'info' }
const STATE_COPY: Record<string, 'watching' | 'resting' | 'stopped' | 'paused' | 'busy'> = { watching: 'watching', resting: 'resting', stopped: 'stopped', paused: 'paused', busy: 'busy' }

/** "What I watch" under Your Selu: a window on what the Selu decided to keep an eye on, generated from what the server lists. */
export function WhatIWatch() {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const notices = useNotices()
  const cache = useQueryClient()
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  const timezone = session.data?.timezone ?? 'UTC'
  const list = useQuery({ queryKey: WATCHING_KEY, queryFn: watchingApi.list })
  const groups = list.data?.watching ?? []
  const [stopping, setStopping] = useState<WatchItem | null>(null)
  const [forget, setForget] = useState(false)

  const keep = (item: WatchItem) => cache.setQueryData<WatchList>(WATCHING_KEY, (current) => withChangedItem(current, item))
  const change = useMutation({
    mutationFn: ({ id, ...changes }: { id: string; stopped?: boolean; only_on_my_machine?: boolean }) => watchingApi.change(id, changes),
    onSuccess: keep,
    onError: (error) => notices.error(error, copy.saveError),
  })
  // Stopping first, forgetting second: if the second step fails the thing is
  // still stopped, and the person is told what is left to do.
  const stop = useMutation({
    mutationFn: async ({ id, alsoForget }: { id: string; alsoForget: boolean }) => {
      const item = await watchingApi.change(id, { stopped: true })
      keep(item)
      if (!alsoForget) return { removed: null }
      try {
        return { removed: (await memoriesApi.forgetNoticed(id)).removed }
      } catch {
        return { removed: null, forgetFailed: true }
      }
    },
    onSuccess: (result) => {
      setStopping(null)
      if (result.forgetFailed) { notices.notify({ kind: 'error', title: copy.forgetError, body: copy.forgetErrorBody }); return }
      if (result.removed === null) return
      void cache.invalidateQueries({ queryKey: MEMORIES_KEY })
      notices.success(result.removed === 0 ? copy.forgotNone : result.removed === 1 ? copy.forgotOne : copy.forgotMany.replace('{count}', String(result.removed)))
    },
    onError: (error) => notices.error(error, copy.saveError),
  })

  const when = (value: string) => {
    const moment = serverTime(value)
    const today = dateKeyInTimeZone(moment, timezone) === dateKeyInTimeZone(Date.now(), timezone)
    return formatInTimeZone(moment, locale, timezone, today ? { hour: 'numeric', minute: '2-digit' } : { dateStyle: 'medium', timeStyle: 'short' })
  }
  const lastSeen = (item: WatchItem) => {
    const polled = item.arrives === 'polled'
    if (!item.last_checked_at) return polled ? copy.neverChecked : copy.neverArrived
    return (polled ? copy.lastChecked : copy.lastArrived).replace('{time}', when(item.last_checked_at))
  }
  // The server's own sentence; the ones here are only for a server that sends none.
  const noticeText = (notice: Exclude<ProviderNotice, null>, group: WatchGroup) => group.provider.problem?.message?.trim()
    || (notice === 'newer' ? copy.needsNewer : notice === 'unreadable' ? copy.unreadable : notice === 'partial' ? copy.partial : notice === 'not_set_up' ? copy.notSetUp : copy.nothingHere)
  const busyId = change.isPending ? change.variables.id : null

  // "New events go to …": only shown where there is something to choose.
  const destinations = useQuery({ queryKey: DESTINATIONS_KEY, queryFn: watchingApi.destinations })
  const choices = destinationChoices(destinations.data)
  const choose = useMutation({
    mutationFn: ({ concept, providerId }: { concept: string; providerId: string | null }) => watchingApi.chooseDestination(concept, providerId),
    onSuccess: (all) => cache.setQueryData<Destination[]>(DESTINATIONS_KEY, all),
    onError: (error) => { notices.error(error, copy.whereError); void cache.invalidateQueries({ queryKey: DESTINATIONS_KEY }) },
  })
  const conceptName = (concept: string) => concept === 'event' ? copy.whereEvent : copy.whereTask

  return <ManagementSection title={copy.title} description={copy.description}>
    <div aria-busy={list.isPending || undefined}>
      {list.isError && groups.length === 0 && <p className="activity-note" role="status">
        {copy.loadError} <button type="button" className="activity-retry" onClick={() => void list.refetch()}>{copy.retry}</button>
      </p>}
      {list.isSuccess && groups.length === 0 && <div className="activity-empty"><strong>{copy.empty}</strong><p>{copy.emptyBody}</p></div>}
      {groups.length > 0 && <div className="watch-list">
        {groups.map((group) => {
          const notice = providerNotice(group)
          const origin = group.provider.origin === 'skill' ? copy.fromSkill : group.provider.origin === 'device' ? copy.fromDevice : null
          const headingId = `watch-${group.provider.id}`
          return <section key={group.provider.id} className="watch-group" aria-labelledby={headingId}>
            <header>
              <h3 id={headingId}>{group.provider.name}</h3>
              {origin && <span className="watch-origin">{origin}</span>}
            </header>
            {notice && <p className={`watch-notice${notice === 'not_set_up' || notice === 'nothing' ? '' : ' is-warning'}`}>
              {notice !== 'not_set_up' && notice !== 'nothing' && <AlertTriangle aria-hidden="true" />}
              <span>{noticeText(notice, group)}{group.provider.origin === 'skill' && session.data?.is_admin && <> <Link to="/app/system/skills" className="watch-link">{copy.openSkills}</Link></>}</span>
            </p>}
            {notice === 'not_set_up' && declaredThings(group).length > 0 && <div className="watch-declared">
              <p>{copy.canWatch}</p>
              <ul>{declaredThings(group).map((thing) => <li key={thing.id}>{thing.name}</li>)}</ul>
            </div>}
            {group.items.length > 0 && <ul>
              {group.items.map((item) => {
                const lines = watchLines(item, copy)
                const state = STATE_COPY[item.state]
                const stopped = item.state === 'stopped'
                const pending = busyId === item.id
                return <li key={item.id} className={`watch-row${stopped ? ' is-stopped' : ''}`}>
                  <div className="watch-copy">
                    <div className="watch-head">
                      <strong>{item.name}</strong>
                      {state && <StatusBadge tone={TONE[item.state]} dot={item.state === 'watching' || item.state === 'busy'}>{copy[state]}</StatusBadge>}
                    </div>
                    {lines.often && <p>{lines.often}</p>}
                    {lines.why && <p className="watch-why">{lines.why}</p>}
                    {item.problem && <p className="watch-problem"><AlertTriangle aria-hidden="true" /><span>{item.problem.message}</span></p>}
                    {item.very_busy && !stopped && <p className="watch-why">{copy.veryBusy}</p>}
                    <small>{lastSeen(item)}{item.added_by_selu && ` · ${copy.addedBySelu}`}</small>
                  </div>
                  <div className="watch-controls">
                    <label className="watch-private">
                      <span>{copy.onlyMine}</span>
                      <button type="button" role="switch" className="final-switch" aria-checked={item.only_on_my_machine} aria-label={`${copy.onlyMine}: ${item.name}`} disabled={pending}
                        onClick={() => change.mutate({ id: item.id, only_on_my_machine: !item.only_on_my_machine })} />
                    </label>
                    {item.stopped_by_user
                      ? <Button size="sm" loading={pending && change.variables?.stopped === false} disabled={pending} onClick={() => change.mutate({ id: item.id, stopped: false })}>{copy.start}</Button>
                      : <Button size="sm" disabled={pending} onClick={() => { setForget(false); setStopping(item) }}>{copy.stop}</Button>}
                  </div>
                </li>
              })}
            </ul>}
          </section>
        })}
        <p className="watch-footnote">{copy.onlyMineHint}</p>
      </div>}
    </div>
    {choices.length > 0 && <section className="watch-group watch-destinations" aria-labelledby="watch-destinations-title">
      <header><h3 id="watch-destinations-title">{copy.whereTitle}</h3></header>
      <p className="watch-destinations-hint">{copy.whereBody}</p>
      <ul>
        {choices.map((entry) => <li key={entry.concept} className="watch-row">
          <div className="watch-copy"><div className="watch-head"><strong>{conceptName(entry.concept)}</strong></div></div>
          <select className="selu-ui-control selu-ui-select watch-destination-select" value={entry.chosen ?? ''} aria-label={copy.whereChoose.replace('{thing}', conceptName(entry.concept))}
            disabled={choose.isPending} onChange={(event) => choose.mutate({ concept: entry.concept, providerId: event.target.value || null })}>
            <option value="">{copy.whereAsk}</option>
            {entry.options.map((option) => <option key={option.provider_id} value={option.provider_id}>{option.on_device ? copy.whereOnPhone.replace('{name}', option.name) : option.name}</option>)}
          </select>
        </li>)}
      </ul>
    </section>}
    <ConfirmDialog open={Boolean(stopping)} title={copy.stopTitle.replace('{thing}', stopping?.name ?? '')} message={copy.stopBody} confirmLabel={copy.stopConfirm} cancelLabel={copy.cancel} busy={stop.isPending}
      onCancel={() => setStopping(null)} onConfirm={() => stopping && stop.mutate({ id: stopping.id, alsoForget: forget })}>
      <label className="watch-forget">
        <input type="checkbox" checked={forget} disabled={stop.isPending} onChange={(event) => setForget(event.target.checked)} />
        <span><strong>{copy.forgetToo}</strong><small>{copy.forgetHint}</small></span>
      </label>
    </ConfirmDialog>
  </ManagementSection>
}
