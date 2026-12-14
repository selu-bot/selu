import { describe, expect, it } from 'vitest'
import { isQuietTime } from './quietHours'

describe('quiet hours', () => {
  const at = (time: string) => new Date(`2026-12-14T${time}:00Z`)

  it('runs past midnight', () => {
    expect(isQuietTime(at('22:00'), '22:00', '07:00', 'UTC')).toBe(true)
    expect(isQuietTime(at('03:15'), '22:00', '07:00', 'UTC')).toBe(true)
    expect(isQuietTime(at('07:00'), '22:00', '07:00', 'UTC')).toBe(false)
    expect(isQuietTime(at('21:59'), '22:00', '07:00', 'UTC')).toBe(false)
  })

  it('works inside one day too', () => {
    expect(isQuietTime(at('13:30'), '13:00', '14:00', 'UTC')).toBe(true)
    expect(isQuietTime(at('14:00'), '13:00', '14:00', 'UTC')).toBe(false)
  })

  it('reads the clock in the person\'s timezone', () => {
    // 21:30 in UTC is 22:30 in Berlin in winter.
    expect(isQuietTime(at('21:30'), '22:00', '07:00', 'Europe/Berlin')).toBe(true)
    expect(isQuietTime(at('21:30'), '22:00', '07:00', 'UTC')).toBe(false)
  })

  it('is never quiet when the hours are missing, equal or unreadable', () => {
    expect(isQuietTime(at('03:00'), '07:00', '07:00', 'UTC')).toBe(false)
    expect(isQuietTime(at('03:00'), 'late', '07:00', 'UTC')).toBe(false)
    expect(isQuietTime(at('03:00'), '22:00', '07:00', 'Nowhere/Land')).toBe(false)
  })
})
