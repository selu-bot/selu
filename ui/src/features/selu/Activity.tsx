import { useEffect, useMemo, useRef } from 'react'
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Bell, BellOff, Clock3, Eye, Sparkles, type LucideIcon } from 'lucide-react'
import { api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import { Button } from '../../shared/ui'
import type { ActivityEntry } from '../home/forYouApi'
import { ManagementSection } from '../management/Management'
import { ACTIVITY_KEY, activityApi } from './activityApi'
import './Activity.css'

const messages = defineTranslations(
  {
    title: 'Activity',
    description: 'What {name} looked at, what it told you, and why it stayed quiet.',
    today: 'Today',
    yesterday: 'Yesterday',
    showCard: 'Show it',
    showOlder: 'Show older',
    loading: 'Loading…',
    empty: 'Nothing here yet',
    emptyBody: 'As soon as {name} has looked at something for you, you can read about it here.',
    loadError: 'Couldn’t load what {name} has been doing.',
    retry: 'Try again',
  },
  {
    title: 'Aktivität',
    description: 'Was {name} sich angesehen hat, was es dir gesagt hat und warum es still geblieben ist.',
    today: 'Heute',
    yesterday: 'Gestern',
    showCard: 'Anzeigen',
    showOlder: 'Ältere anzeigen',
    loading: 'Wird geladen…',
    empty: 'Hier steht noch nichts',
    emptyBody: 'Sobald {name} sich etwas für dich angesehen hat, kannst du es hier nachlesen.',
    loadError: 'Was {name} getan hat, konnte nicht geladen werden.',
    retry: 'Erneut versuchen',
  },
)

// A picture for each kind of entry. The sentence itself comes from the
// server; a kind this version does not know yet still reads fine.
const ICONS: Record<string, LucideIcon> = { looked: Eye, stayed_quiet: BellOff, told: Bell, held: Clock3 }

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
                return <li key={entry.id} className={`activity-entry is-${ICONS[entry.kind] ? entry.kind.replace('_', '-') : 'other'}`}>
                  <span className="activity-icon" aria-hidden="true"><Icon /></span>
                  <div className="activity-copy">
                    <p>{entry.summary}</p>
                    {entry.why && <small>{entry.why}</small>}
                    {entry.card_id && <Link to="/app/selu" search={{ card: entry.card_id }} className="text-link activity-card-link">{copy.showCard}</Link>}
                  </div>
                  <time dateTime={entry.created_at}>{formatInTimeZone(entry.created_at, locale, timezone, { hour: 'numeric', minute: '2-digit' })}</time>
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
  </div>
}
