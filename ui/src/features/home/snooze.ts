import { minutesInTimeZone } from '../selu/quietHours'

export type SnoozeChoice = { id: 'hour' | 'evening' | 'tomorrow' | 'week'; until: Date }

const MINUTE = 60_000
const EVENING = 18 * 60
const MORNING = 8 * 60

/**
 * When a card that is put away may come back: in an hour, this evening (while
 * the evening is still more than an hour off), tomorrow morning, or in a week.
 * Evening and morning are the person's own clock, not the browser's. On the
 * two nights a year the clocks change, "morning" lands an hour off.
 */
export function snoozeChoices(now: Date | number, timezone: string): SnoozeChoice[] {
  const start = Math.floor(new Date(now).valueOf() / MINUTE) * MINUTE
  const local = minutesInTimeZone(start, timezone) ?? minutesInTimeZone(start, 'UTC') ?? 0
  const at = (minutesFromNow: number) => new Date(start + minutesFromNow * MINUTE)
  const tomorrowMorning = 24 * 60 - local + MORNING
  const choices: SnoozeChoice[] = [{ id: 'hour', until: at(60) }]
  if (EVENING - local > 60) choices.push({ id: 'evening', until: at(EVENING - local) })
  choices.push({ id: 'tomorrow', until: at(tomorrowMorning) })
  choices.push({ id: 'week', until: at(tomorrowMorning + 6 * 24 * 60) })
  return choices
}
