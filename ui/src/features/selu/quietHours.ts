/** Minutes since midnight for "HH:MM"; null when it is not a time of day. */
function minutes(value: string): number | null {
  const match = /^([01]?\d|2[0-3]):([0-5]\d)$/.exec(value.trim())
  return match ? Number(match[1]) * 60 + Number(match[2]) : null
}

/** The time of day at `now` in a timezone, as minutes since midnight. */
export function minutesInTimeZone(now: Date | number, timezone: string): number | null {
  try {
    const parts = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23', timeZone: timezone }).formatToParts(now)
    const hour = Number(parts.find((part) => part.type === 'hour')?.value)
    const minute = Number(parts.find((part) => part.type === 'minute')?.value)
    return Number.isFinite(hour) && Number.isFinite(minute) ? hour * 60 + minute : null
  } catch {
    return null
  }
}

/**
 * Whether `now` falls inside the quiet hours the person chose. The hours are
 * local times ("22:00" to "07:00") in the person's timezone and may run past
 * midnight. Equal start and end mean there are no quiet hours.
 */
export function isQuietTime(now: Date | number, start: string, end: string, timezone: string): boolean {
  const from = minutes(start)
  const to = minutes(end)
  const current = minutesInTimeZone(now, timezone)
  if (from === null || to === null || current === null || from === to) return false
  return from < to ? current >= from && current < to : current >= from || current < to
}
