import { describe, expect, it } from 'vitest'
import type { ActivityEntry } from '../home/forYouApi'
import { groupActivityByDay } from './Activity'
import { shareState, sharedThings } from './OnYourPhone'

const entry = (id: string, created_at: string, kind = 'looked'): ActivityEntry => ({ id, kind, summary: `Entry ${id}`, why: null, run_id: null, card_id: null, created_at })

describe('the activity list', () => {
  it('groups by the person’s own day and keeps the newest first', () => {
    const days = groupActivityByDay([
      entry('c', '2026-12-14T08:00:00.000Z'),
      // Half past midnight in Berlin: already the 14th there.
      entry('b', '2026-12-13T23:30:00.000Z'),
      entry('a', '2026-12-13T10:00:00.000Z'),
    ], 'Europe/Berlin')
    expect(days.map((day) => [day.key, day.entries.map((item) => item.id)])).toEqual([
      ['2026-12-14', ['c', 'b']],
      ['2026-12-13', ['a']],
    ])
  })

  it('shows an entry once when two pages overlap, and skips one without a readable time', () => {
    const days = groupActivityByDay([entry('a', '2026-12-14T08:00:00.000Z'), entry('a', '2026-12-14T08:00:00.000Z'), entry('x', 'not a time')], 'UTC')
    expect(days).toHaveLength(1)
    expect(days[0].entries.map((item) => item.id)).toEqual(['a'])
  })

  it('keeps a kind it does not know', () => {
    expect(groupActivityByDay([entry('a', '2026-12-14T08:00:00.000Z', 'undone')], 'UTC')[0].entries[0].kind).toBe('undone')
  })
})

describe('what a paired phone shares', () => {
  const copy = { calendar: 'Calendar', reminders: 'Reminders', contacts: 'Contacts', home: 'Home', music: 'Music', location: 'Location', notifications: 'Notifications' }

  it('reads the states a phone reports', () => {
    expect(shareState('full')).toBe('on')
    expect(shareState('provisional')).toBe('on')
    expect(shareState('limited')).toBe('some')
    expect(shareState('denied')).toBe('blocked')
    expect(shareState('restricted')).toBe('blocked')
    expect(shareState('unavailable')).toBe('unavailable')
    expect(shareState('off')).toBe('off')
    expect(shareState('not_asked')).toBe('off')
  })

  it('treats anything it does not know as not connected', () => {
    expect(shareState('something_new')).toBe('off')
    expect(shareState(null)).toBe('off')
    expect(shareState(3)).toBe('off')
    expect(shareState({ state: 'limited' })).toBe('some')
  })

  it('lists the phone’s own things first, then anything else by name, notifications last', () => {
    const things = sharedThings({ capabilities: { notifications: 'denied', music: 'not_asked', step_count: 'full', calendar: 'full', contacts: 'limited', air_quality: 'off' } }, copy)
    expect(things).toEqual([
      { id: 'calendar', label: 'Calendar', state: 'on' },
      { id: 'contacts', label: 'Contacts', state: 'some' },
      { id: 'music', label: 'Music', state: 'off' },
      { id: 'air_quality', label: 'Air quality', state: 'off' },
      { id: 'step_count', label: 'Step count', state: 'on' },
      { id: 'notifications', label: 'Notifications', state: 'blocked' },
    ])
  })

  it('copes with a phone that has reported nothing', () => {
    expect(sharedThings({ capabilities: {} }, copy)).toEqual([])
    expect(sharedThings({ capabilities: null }, copy)).toEqual([])
  })
})
