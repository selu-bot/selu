import { useEffect, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AlertTriangle, Plus, Trash2 } from 'lucide-react'
import { api, ApiError } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { describeError, useNotices } from '../../notices'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import { Button, ConfirmDialog, Field, Input, StatusBadge } from '../../shared/ui'
import { serverTime } from '../home/ForYou'
import { ManagementSection, ManagementSheet } from '../management/Management'
import { MEMORIES_KEY, memoriesApi } from './memoriesApi'
import { DESTINATIONS_KEY, WATCHING_KEY, anyRetrying, connectableSkill, destinationChoices, nextTryAt, problemHelp, rowConnects, watchingApi, withChangedItem, withoutItem, type Destination, type WatchGroup, type WatchItem, type WatchList } from './watchingApi'
import '../management/final-management.css'
import './Activity.css'
import { ConnectSkillSheet } from './WhatICanDo'
import './WhatIWatch.css'

const messages = defineTranslations(
  {
    title: 'What I watch',
    description: 'What I keep an eye on for you, how often and why. I decide that myself, so there is nothing to switch on — but you can stop anything here.',
    loadError: 'Couldn’t load what I watch.',
    retry: 'Try again',
    trying: 'I’m trying again right now …',
    nextTry: 'I’ll try again by myself around {time}.',
    sinceLine: 'I haven’t been able to read this since {time}.',
    readAgain: 'I can read this again',
    stillNot: 'I still can’t read this',
    stillTrying: 'This is taking a little longer. I’ll keep trying.',
    retryError: 'Couldn’t try again',
    fixAsk: 'The person who looks after this Selu can put this right under Skills.',
    empty: 'Nothing to watch yet',
    emptyBody: 'As soon as a skill that can keep an eye on something is set up, or a phone is paired, it shows up here on its own. You can also give me a web page or a feed to watch.',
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
    connect: 'Connect',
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
    suggested: 'Suggestion',
    suggestedLine: 'I came across this and could keep an eye on it for you. I haven’t looked at it yet — shall I?',
    startSuggested: 'Start',
    noThanks: 'No thanks',
    addedByYou: 'Added by you',
    live: 'Live',
    liveReconnecting: 'The live connection dropped. I’m connecting again and look in from time to time until then.',
    liveWaiting: 'I’m already listening in as many places at once as I can, so for now I look in here from time to time.',
    add: 'Add a page or feed',
    addTitle: 'What else should I watch?',
    addDescription: 'Give me the address of a web page or a feed. I look at it regularly and tell you when something new there is worth your time.',
    address: 'Address',
    addressHint: 'Copy it from the address bar of your browser.',
    addressMissing: 'Enter an address first.',
    watchName: 'Name',
    optional: 'optional',
    watchNameHint: 'Leave it empty and I use the page’s own title.',
    addConfirm: 'Start watching',
    addError: 'Couldn’t add this',
    alreadyWatching: 'I’m already watching this',
    close: 'Close',
    remove: 'Remove',
    removeWhat: 'Remove: {thing}',
    removeTitle: 'Remove “{thing}”?',
    removeBody: 'I stop watching it and it leaves this list. You can add it again at any time.',
    removed: 'Removed',
    removeError: 'Couldn’t remove it',
    declineError: 'Couldn’t put this aside',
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
    trying: 'Ich versuche es gerade noch einmal …',
    nextTry: 'Ich versuche es gegen {time} von selbst wieder.',
    sinceLine: 'Seit {time} kann ich das nicht lesen.',
    readAgain: 'Das kann ich wieder lesen',
    stillNot: 'Das kann ich noch immer nicht lesen',
    stillTrying: 'Das dauert etwas länger. Ich versuche es weiter.',
    retryError: 'Erneut versuchen hat nicht geklappt',
    fixAsk: 'Wer sich um dieses Selu kümmert, kann das unter Skills in Ordnung bringen.',
    empty: 'Noch nichts, worauf ich achten kann',
    emptyBody: 'Sobald ein Skill eingerichtet ist, der auf etwas achten kann, oder ein Handy verbunden ist, steht es hier von selbst. Du kannst mir auch eine Webseite oder einen Feed nennen, auf den ich achten soll.',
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
    connect: 'Verbinden',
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
    suggested: 'Vorschlag',
    suggestedLine: 'Darauf bin ich gestoßen und könnte für dich darauf achten. Ich habe noch nicht hineingeschaut – soll ich?',
    startSuggested: 'Starten',
    noThanks: 'Nein danke',
    addedByYou: 'Von dir hinzugefügt',
    live: 'Live',
    liveReconnecting: 'Die Live-Verbindung ist abgebrochen. Ich verbinde mich neu und schaue so lange von Zeit zu Zeit nach.',
    liveWaiting: 'Ich höre schon an so vielen Stellen gleichzeitig zu, wie ich kann. Hier schaue ich deshalb vorerst von Zeit zu Zeit nach.',
    add: 'Seite oder Feed hinzufügen',
    addTitle: 'Worauf soll ich noch achten?',
    addDescription: 'Gib mir die Adresse einer Webseite oder eines Feeds. Ich schaue regelmäßig nach und sage dir Bescheid, wenn dort etwas Neues deine Zeit wert ist.',
    address: 'Adresse',
    addressHint: 'Kopiere sie aus der Adresszeile deines Browsers.',
    addressMissing: 'Gib zuerst eine Adresse ein.',
    watchName: 'Name',
    optional: 'optional',
    watchNameHint: 'Lass es leer, dann nehme ich den Titel der Seite.',
    addConfirm: 'Darauf achten',
    addError: 'Das konnte nicht hinzugefügt werden',
    alreadyWatching: 'Darauf achte ich schon',
    close: 'Schließen',
    remove: 'Entfernen',
    removeWhat: 'Entfernen: {thing}',
    removeTitle: '„{thing}“ entfernen?',
    removeBody: 'Ich achte dann nicht mehr darauf und es verschwindet aus dieser Liste. Du kannst es jederzeit wieder hinzufügen.',
    removed: 'Entfernt',
    removeError: 'Das konnte nicht entfernt werden',
    declineError: 'Das konnte nicht beiseitegelegt werden',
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
export function watchLines(item: Pick<WatchItem, 'state' | 'stopped_by_user' | 'how_often' | 'reason'>, copy: Pick<Copy, 'stoppedByYou' | 'notWatching' | 'pausedLine' | 'suggestedLine'>): { often: string | null; why: string | null } {
  // Nothing is looked at yet: the row asks, and says why the Selu thought of it.
  if (item.state === 'suggested') return { often: copy.suggestedLine, why: asLine(item.reason) }
  if (item.state === 'stopped') return { often: item.stopped_by_user ? copy.stoppedByYou : copy.notWatching, why: null }
  if (item.state === 'paused') return { often: copy.pausedLine, why: null }
  return { often: asLine(item.how_often), why: asLine(item.reason) }
}

/** Who added a page or a feed, for the small line under a row; nothing for what came with a skill or a phone. */
export function addedByLine(item: Pick<WatchItem, 'added_by' | 'added_by_selu'>, copy: Pick<Copy, 'addedBySelu' | 'addedByYou'>): string | null {
  if (item.added_by === 'selu' || (item.added_by == null && item.added_by_selu)) return copy.addedBySelu
  return item.added_by === 'user' ? copy.addedByYou : null
}

/**
 * What is to be said when something that could arrive the moment it happens
 * does not right now. While it does, the server's own "how often" says so.
 */
export function liveLine(item: Pick<WatchItem, 'live'>, copy: Pick<Copy, 'liveReconnecting' | 'liveWaiting'>): string | null {
  return item.live === 'reconnecting' ? copy.liveReconnecting : item.live === 'waiting' ? copy.liveWaiting : null
}

/** An address as it is shown: without the scheme, a leading "www." and a lone trailing slash. Null for anything that is not a web address. */
export function shownAddress(address: string | null | undefined): { href: string; text: string } | null {
  const href = address?.trim()
  if (!href || !/^https?:\/\//i.test(href)) return null
  return { href, text: href.replace(/^https?:\/\/(www\.)?/i, '').replace(/\/$/, '') }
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

/**
 * What a provider says it can watch, for a group that watches nothing yet:
 * what it looks at on a timer, what it keeps up to date and what it reports
 * the moment it happens. The list is of names, so each name is said once.
 */
export function declaredThings(group: WatchGroup) {
  return namedOnce(group.provider.declared ?? [])
}

/** Things with a name, each name once — the first one wins, however it is capitalised. */
export function namedOnce<T extends { name: string }>(things: T[]): T[] {
  const seen = new Set<string>()
  return things.filter((thing) => {
    const name = thing.name?.trim().toLocaleLowerCase()
    if (!name || seen.has(name)) return false
    seen.add(name)
    return true
  })
}

const TONE: Record<string, 'success' | 'neutral' | 'warning' | 'info'> = { watching: 'success', resting: 'neutral', stopped: 'neutral', paused: 'warning', busy: 'info', suggested: 'info' }
const STATE_COPY: Record<string, 'watching' | 'resting' | 'stopped' | 'paused' | 'busy' | 'suggested'> = { watching: 'watching', resting: 'resting', stopped: 'stopped', paused: 'paused', busy: 'busy', suggested: 'suggested' }

/** "What I watch" under Your Selu: a window on what the Selu decided to keep an eye on, generated from what the server lists. */
/** The server no longer has what was to be removed: somebody removed it elsewhere first. */
export function alreadyRemoved(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404 && error.code === 'source.not_found'
}

export function WhatIWatch() {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const notices = useNotices()
  const cache = useQueryClient()
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  const timezone = session.data?.timezone ?? 'UTC'
  // While a look is running on a row, the list is asked for again until it is over.
  const list = useQuery({ queryKey: WATCHING_KEY, queryFn: watchingApi.list, refetchInterval: (query) => anyRetrying(query.state.data) ? 3000 : false })
  const groups = list.data?.watching ?? []
  const [stopping, setStopping] = useState<WatchItem | null>(null)
  const [forget, setForget] = useState(false)
  const [adding, setAdding] = useState(false)
  const [removing, setRemoving] = useState<WatchItem | null>(null)
  // The skill whose form is open: "Connect" on a group or a row leads straight to it.
  const [connecting, setConnecting] = useState<string | null>(null)

  const keep = (item: WatchItem) => cache.setQueryData<WatchList>(WATCHING_KEY, (current) => withChangedItem(current, item))
  const change = useMutation({
    mutationFn: ({ id, ...changes }: { id: string; stopped?: boolean; only_on_my_machine?: boolean }) => watchingApi.change(id, changes),
    onSuccess: keep,
    onError: (error) => notices.error(error, copy.saveError),
  })
  // "Try again": the row comes back well, still with its sentence, or still trying.
  const retry = useMutation({
    mutationFn: ({ id }: { id: string }) => watchingApi.retry(id),
    onSuccess: (item) => {
      keep(item)
      if (!item.problem) notices.success(copy.readAgain, item.name)
      else if (item.problem.retrying) notices.notify({ kind: 'info', title: copy.stillTrying, body: item.name })
      else notices.notify({ kind: 'info', title: copy.stillNot, body: item.problem.message })
    },
    onError: (error) => { notices.error(error, copy.retryError); void cache.invalidateQueries({ queryKey: WATCHING_KEY }) },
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

  // A page or a feed goes for good. "No thanks" to a suggestion takes it out of the list without
  // asking twice; the server keeps it as declined, so the Selu does not suggest it again.
  const remove = useMutation({
    mutationFn: ({ item }: { item: WatchItem; declined: boolean }) => watchingApi.remove(item.id),
    onSuccess: (_result, { item, declined }) => {
      setRemoving(null)
      cache.setQueryData<WatchList>(WATCHING_KEY, (current) => withoutItem(current, item.id))
      void cache.invalidateQueries({ queryKey: WATCHING_KEY })
      if (!declined) notices.success(copy.removed, item.name)
    },
    onError: (error, { item, declined }) => {
      setRemoving(null)
      // Gone already — removed on the phone or in another window. That is what was asked for:
      // the row leaves the list and nothing is called an error.
      if (alreadyRemoved(error)) cache.setQueryData<WatchList>(WATCHING_KEY, (current) => withoutItem(current, item.id))
      else notices.error(error, declined ? copy.declineError : copy.removeError)
      void cache.invalidateQueries({ queryKey: WATCHING_KEY })
    },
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
  const busyId = change.isPending ? change.variables.id : remove.isPending ? remove.variables.item.id : retry.isPending ? retry.variables.id : null

  // "New events go to …": only shown where there is something to choose.
  const destinations = useQuery({ queryKey: DESTINATIONS_KEY, queryFn: watchingApi.destinations })
  const choices = destinationChoices(destinations.data)
  const choose = useMutation({
    mutationFn: ({ concept, providerId }: { concept: string; providerId: string | null }) => watchingApi.chooseDestination(concept, providerId),
    onSuccess: (all) => cache.setQueryData<Destination[]>(DESTINATIONS_KEY, all),
    onError: (error) => { notices.error(error, copy.whereError); void cache.invalidateQueries({ queryKey: DESTINATIONS_KEY }) },
  })
  const conceptName = (concept: string) => concept === 'event' ? copy.whereEvent : copy.whereTask

  return <ManagementSection title={copy.title} description={copy.description}
    actions={<Button size="sm" leadingIcon={<Plus />} onClick={() => setAdding(true)}>{copy.add}</Button>}>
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
          const connectable = connectableSkill(group)
          return <section key={group.provider.id} className="watch-group" aria-labelledby={headingId}>
            <header>
              <h3 id={headingId}>{group.provider.name}</h3>
              {origin && <span className="watch-origin">{origin}</span>}
            </header>
            {notice && <p className={`watch-notice${notice === 'not_set_up' || notice === 'nothing' ? '' : ' is-warning'}`}>
              {notice !== 'not_set_up' && notice !== 'nothing' && <AlertTriangle aria-hidden="true" />}
              <span>{noticeText(notice, group)}{group.provider.origin === 'skill' && !connectable && session.data?.is_admin && <> <Link to="/app/system/skills" className="watch-link">{copy.openSkills}</Link></>}</span>
              {connectable && <Button size="sm" variant="primary" className="watch-connect" aria-label={`${copy.connect}: ${group.provider.name}`} onClick={() => setConnecting(connectable)}>{copy.connect}</Button>}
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
                const suggested = item.state === 'suggested'
                const pending = busyId === item.id
                const address = shownAddress(item.address)
                const notLive = suggested || stopped ? null : liveLine(item, copy)
                const addedBy = addedByLine(item, copy)
                const help = stopped || suggested ? null : problemHelp(item)
                const connects = help === 'fix' ? rowConnects(group, item) : null
                const trying = Boolean(item.problem?.retrying) || (retry.isPending && retry.variables.id === item.id)
                const nextTry = nextTryAt(item, Date.now())
                return <li key={item.id} className={`watch-row${stopped ? ' is-stopped' : ''}`}>
                  <div className="watch-copy">
                    <div className="watch-head">
                      <strong>{item.name}</strong>
                      {state && <StatusBadge tone={TONE[item.state]} dot={item.state === 'watching' || item.state === 'busy'}>{copy[state]}</StatusBadge>}
                      {item.live === 'listening' && <StatusBadge tone="success" dot={false}>{copy.live}</StatusBadge>}
                    </div>
                    {address && <a className="watch-address" href={address.href} target="_blank" rel="noopener noreferrer">{address.text}</a>}
                    {lines.often && <p>{lines.often}</p>}
                    {lines.why && <p className="watch-why">{lines.why}</p>}
                    {item.problem && <p className="watch-problem"><AlertTriangle aria-hidden="true" /><span>{item.problem.message}{help === 'fix' && !connects && <> {session.data?.is_admin
                      ? <Link to="/app/system/skills" className="watch-link">{copy.openSkills}</Link>
                      : copy.fixAsk}</>}</span></p>}
                    {help === 'retry' && <p className="watch-why" role="status">{trying
                      ? copy.trying
                      : [item.problem?.since ? copy.sinceLine.replace('{time}', when(item.problem.since)) : null, nextTry ? copy.nextTry.replace('{time}', when(nextTry)) : null].filter(Boolean).join(' ')}</p>}
                    {notLive && <p className="watch-why">{notLive}</p>}
                    {item.very_busy && !stopped && <p className="watch-why">{copy.veryBusy}</p>}
                    <small>{[suggested ? null : lastSeen(item), addedBy].filter(Boolean).join(' · ')}</small>
                  </div>
                  {suggested ? <div className="watch-controls">
                    <Button size="sm" variant="primary" loading={pending && change.isPending} disabled={pending} onClick={() => change.mutate({ id: item.id, stopped: false })}>{copy.startSuggested}</Button>
                    <Button size="sm" variant="ghost" loading={pending && remove.isPending} disabled={pending} onClick={() => remove.mutate({ item, declined: true })}>{copy.noThanks}</Button>
                  </div> : <div className="watch-controls">
                    <label className="watch-private">
                      <span>{copy.onlyMine}</span>
                      <button type="button" role="switch" className="final-switch" aria-checked={item.only_on_my_machine} aria-label={`${copy.onlyMine}: ${item.name}`} disabled={pending}
                        onClick={() => change.mutate({ id: item.id, only_on_my_machine: !item.only_on_my_machine })} />
                    </label>
                    {connects && <Button size="sm" variant="primary" aria-label={`${copy.connect}: ${group.provider.name}`} onClick={() => setConnecting(connects)}>{copy.connect}</Button>}
                    {help === 'retry' && <Button size="sm" loading={trying} disabled={pending || trying} aria-label={`${copy.retry}: ${item.name}`} onClick={() => retry.mutate({ id: item.id })}>{copy.retry}</Button>}
                    {item.stopped_by_user
                      ? <Button size="sm" loading={pending && change.variables?.stopped === false} disabled={pending} onClick={() => change.mutate({ id: item.id, stopped: false })}>{copy.start}</Button>
                      : <Button size="sm" disabled={pending} onClick={() => { setForget(false); setStopping(item) }}>{copy.stop}</Button>}
                    {item.removable && <Button size="sm" variant="ghost" leadingIcon={<Trash2 />} disabled={pending} aria-label={copy.removeWhat.replace('{thing}', item.name)} onClick={() => setRemoving(item)}>{copy.remove}</Button>}
                  </div>}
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
    <AddWatchSheet open={adding} copy={copy} onClose={() => setAdding(false)} />
    <ConnectSkillSheet skillId={connecting} onClose={() => setConnecting(null)} />
    <ConfirmDialog open={Boolean(removing)} title={copy.removeTitle.replace('{thing}', removing?.name ?? '')} message={copy.removeBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending}
      onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate({ item: removing, declined: false })} />
    <ConfirmDialog open={Boolean(stopping)} title={copy.stopTitle.replace('{thing}', stopping?.name ?? '')} message={copy.stopBody} confirmLabel={copy.stopConfirm} cancelLabel={copy.cancel} busy={stop.isPending}
      onCancel={() => setStopping(null)} onConfirm={() => stopping && stop.mutate({ id: stopping.id, alsoForget: forget })}>
      <label className="watch-forget">
        <input type="checkbox" checked={forget} disabled={stop.isPending} onChange={(event) => setForget(event.target.checked)} />
        <span><strong>{copy.forgetToo}</strong><small>{copy.forgetHint}</small></span>
      </label>
    </ConfirmDialog>
  </ManagementSection>
}

/** The sheet for adding a page or a feed by its address. What goes wrong is said next to the address, where the person typed it. */
function AddWatchSheet({ open, copy, onClose }: { open: boolean; copy: Copy; onClose: () => void }) {
  const cache = useQueryClient()
  const notices = useNotices()
  const [address, setAddress] = useState('')
  const [name, setName] = useState('')
  const [problem, setProblem] = useState('')
  const add = useMutation({
    mutationFn: () => watchingApi.add(address.trim(), name.trim() || undefined),
    onSuccess: ({ item, already_watched }) => {
      // The same address again is not an error: it is simply there already.
      if (already_watched) notices.info(copy.alreadyWatching, item.name)
      void cache.invalidateQueries({ queryKey: WATCHING_KEY })
      onClose()
    },
    onError: (error) => setProblem(describeError(error, copy.addError).body),
  })
  useEffect(() => {
    if (!open) { setAddress(''); setName(''); setProblem('') }
  }, [open])
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (!address.trim()) { setProblem(copy.addressMissing); return }
    if (!add.isPending) add.mutate()
  }

  return <ManagementSheet open={open} title={copy.addTitle} description={copy.addDescription} closeLabel={copy.close} onClose={onClose} busy={add.isPending}
    actions={<><Button onClick={onClose} disabled={add.isPending}>{copy.cancel}</Button><Button variant="primary" type="submit" form="add-watch-form" loading={add.isPending}>{copy.addConfirm}</Button></>}>
    <form id="add-watch-form" className="management-form" onSubmit={submit} noValidate>
      <Field label={copy.address} hint={copy.addressHint} error={problem || undefined}>
        <Input type="url" inputMode="url" value={address} maxLength={2000} placeholder="https://" autoComplete="off" autoCapitalize="none" spellCheck={false}
          onChange={(event) => { setAddress(event.target.value); setProblem('') }} />
      </Field>
      <Field label={copy.watchName} optional={copy.optional} hint={copy.watchNameHint}>
        <Input value={name} maxLength={80} autoComplete="off" onChange={(event) => setName(event.target.value)} />
      </Field>
    </form>
  </ManagementSheet>
}
