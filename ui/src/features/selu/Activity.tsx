import { useEffect, useMemo, useRef, useState } from 'react'
import { useInfiniteQuery, useMutation, useQuery, useQueryClient, type InfiniteData } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AlertTriangle, Bell, BellOff, Check, Clock3, Eye, ShieldQuestion, Sparkles, Trash2, Undo2, type LucideIcon } from 'lucide-react'
import { api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import { Button, ConfirmDialog } from '../../shared/ui'
import { HOME_KEY, type ActivityEntry } from '../home/forYouApi'
import { ManagementSection } from '../management/Management'
import { ACTIVITY_KEY, activityApi, openActivityEvents, type ActivityPage } from './activityApi'
import './Activity.css'

const messages = defineTranslations(
  {
    title: 'Activity',
    description: 'What {name} looked at, what it told you, what it did for you — and why it stayed quiet. Where it can, it takes things back when you ask.',
    today: 'Today',
    yesterday: 'Yesterday',
    showCard: 'Show it',
    showOlder: 'Show older',
    loading: 'Loading…',
    empty: 'Nothing here yet',
    emptyBody: 'As soon as {name} has looked at something for you, you can read about it here.',
    loadError: 'Couldn’t load what {name} has been doing.',
    retry: 'Try again',
    undo: 'Undo',
    undoWhat: 'Undo: {what}',
    undone: 'Taken back',
    undoing: 'Being taken back…',
    undoQueued: 'I’ll take this back as soon as your phone can be reached',
    undoError: 'Couldn’t take this back',
    textRemoved: 'The details are no longer kept.',
    remove: 'Delete',
    removeWhat: 'Delete: {what}',
    removeTitle: 'Delete this entry for good?',
    removeBody: 'It disappears from this list and can’t be brought back. What {name} did stays done.',
    removeUndoable: 'After that it can no longer be taken back from here.',
    removeCancel: 'Keep it',
    removed: 'Deleted',
    removeError: 'Couldn’t delete this',
  },
  {
    title: 'Aktivität',
    description: 'Was {name} sich angesehen hat, was es dir gesagt hat, was es für dich getan hat – und warum es still geblieben ist. Wo es geht, nimmt es Dinge auf Wunsch zurück.',
    today: 'Heute',
    yesterday: 'Gestern',
    showCard: 'Anzeigen',
    showOlder: 'Ältere anzeigen',
    loading: 'Wird geladen…',
    empty: 'Hier steht noch nichts',
    emptyBody: 'Sobald {name} sich etwas für dich angesehen hat, kannst du es hier nachlesen.',
    loadError: 'Was {name} getan hat, konnte nicht geladen werden.',
    retry: 'Erneut versuchen',
    undo: 'Rückgängig',
    undoWhat: 'Rückgängig: {what}',
    undone: 'Zurückgenommen',
    undoing: 'Wird zurückgenommen …',
    undoQueued: 'Ich nehme das zurück, sobald dein Handy erreichbar ist',
    undoError: 'Das konnte nicht zurückgenommen werden',
    textRemoved: 'Die Einzelheiten werden nicht mehr aufbewahrt.',
    remove: 'Löschen',
    removeWhat: 'Löschen: {what}',
    removeTitle: 'Diesen Eintrag endgültig löschen?',
    removeBody: 'Er verschwindet aus dieser Liste und lässt sich nicht zurückholen. Was {name} getan hat, bleibt getan.',
    removeUndoable: 'Danach lässt es sich von hier aus nicht mehr zurücknehmen.',
    removeCancel: 'Behalten',
    removed: 'Gelöscht',
    removeError: 'Das konnte nicht gelöscht werden',
  },
)

// A picture for each kind of entry. The sentence itself comes from the
// server; a kind this version does not know yet still reads fine.
const ICONS: Record<string, LucideIcon> = { looked: Eye, stayed_quiet: BellOff, told: Bell, held: Clock3, did: Check, asked: ShieldQuestion, undone: Undo2, failed: AlertTriangle }

/**
 * What an entry offers or says about taking it back: a button while it can
 * be, "being taken back" once asked and a phone still has to do it, "taken
 * back" afterwards, nothing for everything else.
 */
export function undoState(entry: Pick<ActivityEntry, 'can_undo' | 'undo' | 'undone_at'>): 'offered' | 'underway' | 'undone' | null {
  if (entry.undone_at) return 'undone'
  if (entry.undo === 'underway') return 'underway'
  return entry.can_undo ? 'offered' : null
}

/** The pages with one entry replaced by what the server answered. */
export function withEntry(pages: InfiniteData<ActivityPage, string> | undefined, entry: ActivityEntry) {
  if (!pages) return pages
  return { ...pages, pages: pages.pages.map((page) => ({ ...page, entries: page.entries.map((current) => current.id === entry.id ? entry : current) })) }
}

/** The pages without an entry that was deleted. */
export function withoutEntry(pages: InfiniteData<ActivityPage, string> | undefined, entryId: string) {
  if (!pages) return pages
  return { ...pages, pages: pages.pages.map((page) => ({ ...page, entries: page.entries.filter((current) => current.id !== entryId) })) }
}

/**
 * The pages with an entry that arrived on the stream: a new one goes where
 * its time puts it (the newest on top), one that is there already is replaced
 * — and moves when its time changed. An entry older than everything loaded
 * so far is left for "Show older".
 */
export function withLiveEntry(pages: InfiniteData<ActivityPage, string> | undefined, entry: ActivityEntry) {
  if (!pages || pages.pages.length === 0) return pages
  const without = pages.pages.map((page) => ({ ...page, entries: page.entries.filter((current) => current.id !== entry.id) }))
  const index = without.findIndex((page, at) => {
    const oldest = page.entries.at(-1)
    return oldest ? entry.created_at >= oldest.created_at : at === without.length - 1 && !page.next_before
  })
  // It belongs after the last page that is loaded: unless that is the end of the list, it comes with the next one.
  const target = index >= 0 ? index : without.at(-1)?.next_before ? -1 : without.length - 1
  if (target < 0) return { ...pages, pages: without }
  const entries = [...without[target].entries, entry].sort((left, right) => right.created_at.localeCompare(left.created_at))
  return { ...pages, pages: without.map((page, at) => at === target ? { ...page, entries } : page) }
}

export type ActivityDay = { key: string; anchor: string; entries: ActivityEntry[] }

/** The entries by the day they happened on in the person's timezone, in the order they came (newest first). */
export function groupActivityByDay(entries: ActivityEntry[], timezone: string): ActivityDay[] {
  const days: ActivityDay[] = []
  const seen = new Set<string>()
  for (const entry of entries) {
    if (seen.has(entry.id)) continue
    seen.add(entry.id)
    const key = dateKeyInTimeZone(entry.created_at, timezone)
    if (!key) continue
    const day = days.find((item) => item.key === key)
    if (day) day.entries.push(entry)
    else days.push({ key, anchor: entry.created_at, entries: [entry] })
  }
  return days
}

/** "Activity" under Your Selu: what the Selu did on its own, and why. */
export function Activity({ name }: { name: string }) {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity })
  const timezone = session.data?.timezone ?? 'UTC'
  const pages = useInfiniteQuery({
    queryKey: ACTIVITY_KEY,
    queryFn: ({ pageParam }) => activityApi.page(pageParam || undefined),
    initialPageParam: '',
    getNextPageParam: (last) => last.next_before ?? undefined,
  })
  const cache = useQueryClient()
  const notices = useNotices()
  // What the Selu does while the list is open shows up by itself: a new
  // entry on top, and one that was taken back — here or on the phone — says so.
  const cursor = pages.data?.pages[0]?.event_cursor
  useEffect(() => {
    if (cursor === undefined) return
    const source = openActivityEvents(
      cursor,
      (entry) => {
        cache.setQueryData<InfiniteData<ActivityPage, string>>(ACTIVITY_KEY, (current) => withLiveEntry(current, entry))
        void cache.invalidateQueries({ queryKey: HOME_KEY })
      },
      () => void cache.invalidateQueries({ queryKey: ACTIVITY_KEY }),
      (entryId) => {
        cache.setQueryData<InfiniteData<ActivityPage, string>>(ACTIVITY_KEY, (current) => withoutEntry(current, entryId))
        void cache.invalidateQueries({ queryKey: HOME_KEY })
      },
    )
    return () => source.close()
  }, [cache, cursor])
  // Deleting is for good, so it is asked once more.
  const [removing, setRemoving] = useState<ActivityEntry | null>(null)
  const remove = useMutation({
    mutationFn: (entry: ActivityEntry) => activityApi.remove(entry.id),
    onSuccess: (_, entry) => {
      cache.setQueryData<InfiniteData<ActivityPage, string>>(ACTIVITY_KEY, (current) => withoutEntry(current, entry.id))
      notices.success(copy.removed)
      void cache.invalidateQueries({ queryKey: HOME_KEY })
    },
    onError: (error) => {
      // It may be gone already: show what is true now.
      notices.error(error, copy.removeError)
      void cache.invalidateQueries({ queryKey: ACTIVITY_KEY })
    },
    onSettled: () => setRemoving(null),
  })
  const undo = useMutation({
    mutationFn: (entry: ActivityEntry) => activityApi.undo(entry.id),
    onSuccess: (result) => {
      // The entry itself says whether it is taken back or still being taken back.
      cache.setQueryData<InfiniteData<ActivityPage, string>>(ACTIVITY_KEY, (current) => withEntry(current, result.entry))
      if (result.status === 'queued') notices.info(copy.undoQueued)
      void cache.invalidateQueries({ queryKey: HOME_KEY })
    },
    onError: (error) => {
      // Somebody may have been quicker, or it is on its way already: show what is true now.
      notices.error(error, copy.undoError)
      void cache.invalidateQueries({ queryKey: ACTIVITY_KEY })
    },
  })
  const days = useMemo(() => groupActivityByDay(pages.data?.pages.flatMap((page) => page.entries) ?? [], timezone), [pages.data, timezone])
  const withName = (text: string) => text.replace('{name}', name)

  // Arriving from "See what else I did": bring the section into view once it has its content.
  const root = useRef<HTMLDivElement>(null)
  const arrived = useRef(false)
  const ready = !pages.isPending
  useEffect(() => {
    if (!ready || arrived.current || window.location.hash !== '#activity') return
    arrived.current = true
    root.current?.scrollIntoView({ block: 'start' })
  }, [ready])

  const now = Date.now()
  const dayLabel = (day: ActivityDay) => {
    if (day.key === dateKeyInTimeZone(now, timezone)) return copy.today
    if (day.key === dateKeyInTimeZone(now - 86_400_000, timezone)) return copy.yesterday
    return formatInTimeZone(day.anchor, locale, timezone, { weekday: 'long', month: 'long', day: 'numeric' })
  }

  return <div id="activity" ref={root} className="activity-anchor" tabIndex={-1}>
    <ManagementSection title={copy.title} description={withName(copy.description)}>
      <div aria-busy={pages.isPending || undefined}>
        {pages.isError && days.length === 0 && <p className="activity-note" role="status">
          {withName(copy.loadError)} <button type="button" className="activity-retry" onClick={() => void pages.refetch()}>{copy.retry}</button>
        </p>}
        {pages.isSuccess && days.length === 0 && <div className="activity-empty"><strong>{copy.empty}</strong><p>{withName(copy.emptyBody)}</p></div>}
        {days.length > 0 && <div className="activity-list">
          {days.map((day) => <section key={day.key} className="activity-day" aria-label={dayLabel(day)}>
            <h3>{dayLabel(day)}</h3>
            <ol>
              {day.entries.map((entry) => {
                const Icon = ICONS[entry.kind] ?? Sparkles
                const taking = undoState(entry)
                const busy = undo.isPending && undo.variables?.id === entry.id
                return <li key={entry.id} className={`activity-entry is-${ICONS[entry.kind] ? entry.kind.replace('_', '-') : 'other'}`}>
                  <span className="activity-icon" aria-hidden="true"><Icon /></span>
                  <div className="activity-copy">
                    <p>{entry.summary}</p>
                    {entry.why && <small>{entry.why}</small>}
                    {entry.text_removed && <small className="activity-text-removed">{copy.textRemoved}</small>}
                    {entry.card_id && <Link to="/app/selu" search={{ card: entry.card_id }} className="text-link activity-card-link">{copy.showCard}</Link>}
                    {taking === 'offered' && <div className="activity-undo">
                      <Button size="sm" leadingIcon={<Undo2 />} loading={busy} disabled={undo.isPending} aria-label={copy.undoWhat.replace('{what}', entry.summary)} onClick={() => undo.mutate(entry)}>{copy.undo}</Button>
                    </div>}
                    {(taking === 'undone' || taking === 'underway') && <span className="activity-undone" role="status">{taking === 'undone' ? copy.undone : copy.undoing}</span>}
                  </div>
                  <span className="activity-when">
                    <time dateTime={entry.created_at}>{formatInTimeZone(entry.created_at, locale, timezone, { hour: 'numeric', minute: '2-digit' })}</time>
                    <button type="button" className="activity-remove" disabled={remove.isPending || busy} aria-label={copy.removeWhat.replace('{what}', entry.summary)} title={copy.remove} onClick={() => setRemoving(entry)}><Trash2 aria-hidden="true" /></button>
                  </span>
                </li>
              })}
            </ol>
          </section>)}
        </div>}
        {pages.hasNextPage && <div className="activity-more">
          <Button size="sm" onClick={() => void pages.fetchNextPage()} loading={pages.isFetchingNextPage}>{pages.isFetchingNextPage ? copy.loading : copy.showOlder}</Button>
        </div>}
      </div>
    </ManagementSection>
    <ConfirmDialog open={Boolean(removing)} title={copy.removeTitle}
      message={removing && undoState(removing) === 'offered' ? `${withName(copy.removeBody)} ${copy.removeUndoable}` : withName(copy.removeBody)}
      confirmLabel={copy.remove} cancelLabel={copy.removeCancel} destructive busy={remove.isPending}
      onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing)} />
  </div>
}
