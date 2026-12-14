import { Link } from '@tanstack/react-router'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { dateKeyInTimeZone, formatInTimeZone } from '../../shared/dateTime'
import type { ActivityEntry, Home } from './forYouApi'

const messages = defineTranslations(
  { seeActivity: 'See what else I did', at: '{summary} · {time}' },
  { seeActivity: 'Was ich sonst getan habe', at: '{summary} · {time}' },
)

/** What the Selu did without telling: it looked, stayed quiet, or kept something for later. */
const QUIET_KINDS = ['stayed_quiet', 'looked', 'held']

/**
 * The newest thing the Selu did quietly, to show while nothing is open — the
 * answer to "is it even doing anything?". Entries arrive newest first.
 */
export function quietEntry(activity: ActivityEntry[] | undefined): ActivityEntry | null {
  return activity?.find((entry) => QUIET_KINDS.includes(entry.kind) && entry.summary.trim() !== '') ?? null
}

/** A time as people say it: the hour today, the weekday as well on other days. */
export function formatWhen(value: string, locale: string, timezone: string, now: number | Date = Date.now()) {
  const sameDay = dateKeyInTimeZone(value, timezone) === dateKeyInTimeZone(now, timezone)
  return formatInTimeZone(value, locale, timezone, sameDay ? { hour: 'numeric', minute: '2-digit' } : { weekday: 'short', hour: 'numeric', minute: '2-digit' })
}

/**
 * The quiet line: the Selu's own sentence about now ("All quiet."), then the
 * last thing it looked at and why it said nothing, and the way to the rest.
 */
export function QuietLine({ home, timezone, fallback }: { home: Home; timezone: string; fallback?: string }) {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const entry = quietEntry(home.activity)
  return <div className="quiet-line">
    <p className="quiet-line-status">{home.selu.status_line}</p>
    {entry
      ? <p className="quiet-line-entry">
        {copy.at.replace('{summary}', entry.summary).replace('{time}', formatWhen(entry.created_at, locale, timezone))}
        {entry.why && <span className="quiet-line-why">{entry.why}</span>}
      </p>
      : fallback && <p className="quiet-line-entry">{fallback}</p>}
    {home.activity.length > 0 && <Link to="/app/your-selu" hash="activity" className="text-link quiet-line-more">{copy.seeActivity}</Link>}
  </div>
}
