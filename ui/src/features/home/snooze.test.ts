import { describe, expect, it } from 'vitest'
import { snoozeChoices } from './snooze'

const ids = (now: string, timezone: string) => snoozeChoices(new Date(now), timezone).map((choice) => choice.id)
const until = (now: string, timezone: string, id: string) => snoozeChoices(new Date(now), timezone).find((choice) => choice.id === id)?.until.toISOString()

describe('when a card that is put away comes back', () => {
  it('offers an hour, this evening, tomorrow morning and a week', () => {
    // 10:30 in Berlin (UTC+1 in December).
    const now = '2026-12-14T09:30:20.000Z'
    expect(ids(now, 'Europe/Berlin')).toEqual(['hour', 'evening', 'tomorrow', 'week'])
    expect(until(now, 'Europe/Berlin', 'hour')).toBe('2026-12-14T10:30:00.000Z')
    expect(until(now, 'Europe/Berlin', 'evening')).toBe('2026-12-14T17:00:00.000Z')
    expect(until(now, 'Europe/Berlin', 'tomorrow')).toBe('2026-12-15T07:00:00.000Z')
    expect(until(now, 'Europe/Berlin', 'week')).toBe('2026-12-21T07:00:00.000Z')
  })

  it('goes by the person’s clock, not the browser’s', () => {
    // The same moment is 04:30 in New York.
    expect(until('2026-12-14T09:30:00.000Z', 'America/New_York', 'evening')).toBe('2026-12-14T23:00:00.000Z')
    expect(until('2026-12-14T09:30:00.000Z', 'America/New_York', 'tomorrow')).toBe('2026-12-15T13:00:00.000Z')
  })

  it('leaves out this evening once it is less than an hour away', () => {
    expect(ids('2026-12-14T16:10:00.000Z', 'Europe/Berlin')).toEqual(['hour', 'tomorrow', 'week'])
    expect(ids('2026-12-14T21:00:00.000Z', 'Europe/Berlin')).toEqual(['hour', 'tomorrow', 'week'])
  })

  it('only ever offers moments ahead, within the 30 days the server accepts', () => {
    const now = new Date('2026-12-14T22:59:00.000Z')
    for (const choice of snoozeChoices(now, 'Europe/Berlin')) {
      expect(choice.until.valueOf()).toBeGreaterThan(now.valueOf())
      expect(choice.until.valueOf()).toBeLessThan(now.valueOf() + 30 * 86_400_000)
    }
  })

  it('falls back to UTC for a timezone it does not know', () => {
    expect(until('2026-12-14T09:30:00.000Z', 'Not/AZone', 'tomorrow')).toBe('2026-12-15T08:00:00.000Z')
  })
})
